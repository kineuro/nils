// SPDX-License-Identifier: AGPL-3.0-only

//! Which joint answers the pack allows (record 45, S1): the constraints an
//! `axes` question freezes when a campaign is made, so an answer that the
//! pack forbids is refused whoever gives it, and a later pack does not move
//! the ground under a campaign already running.
//!
//! Four facts of the pack say what may hold together, and all four are
//! already the pack's own words:
//!
//! - **the vocabulary**: a value of an axis is one the axis declares, named
//!   by its identity (its label is taken too, and read as the identity);
//! - **the kind of the axis**: a single-valued axis holds one value or none,
//!   a multi-valued one a set;
//! - **the exclusion groups**: at most one member of a group holds
//!   (`group:` on a value, `IR_CONTRAST` of the modifiers among them);
//! - **the schema implications** `nils pack shape` reports: a clause that
//!   reads other axes' values and nothing else, such as `technique =
//!   MPRAGE` setting `base = T1w`. Its condition holding on an answer means
//!   the rule fires, so the answer must hold what the rule writes.
//!
//! Only what the asked axes can decide is frozen: an implication that reads
//! an axis the question does not ask, or writes one, cannot be judged from
//! the answer and is left out; so is one whose rule set is a route entered
//! on anything but axis values, since whether it fires depends on the stack.
//!
//! Record 48 adds two more, written beside the axes rather than read out
//! of the rules (pack contract 6):
//!
//! - **the exclusions**: a value on one axis ruling values of another out,
//!   hard, such as construct `SWI` ruling out every spin-echo technique;
//! - **the hints**: what is usual and not always so, such as a BOLD series
//!   being T2*-weighted, which a reader shows with its reason and nothing
//!   enforces.
//!
//! The constraints are JSON, in identities throughout, so the registry,
//! which knows no pack, checks an answer against them
//! (`nils_registry::campaign`). The condition language is the axis subset of
//! the pack's own: `true`, `false`, `{axis, is}`, `{axis, missing_or}`,
//! `{all: [..]}`, `{any: [..]}` and `{not: ..}`.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::expr::Expr;
use crate::pack::Pack;
use crate::rules::{Axis, Clause, Which};

/// An axis the question asks about, and what the pack says of it.
fn axis<'a>(pack: &'a Pack, name: &str) -> Result<(usize, &'a Axis), String> {
    pack.axes
        .iter()
        .enumerate()
        .find(|(_, a)| a.name == name)
        .ok_or_else(|| {
            format!(
                "{name} is not an axis of {}; its axes are {}",
                pack.id(),
                pack.axes
                    .iter()
                    .map(|a| a.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

/// A value as the pack writes it in a condition (its stored form) or as a
/// person names it (identity or label), as the identity.
fn identity(a: &Axis, value: &str) -> Option<String> {
    a.values
        .iter()
        .find(|v| v.id == value || v.label == value)
        .map(|v| v.id.clone())
        .or_else(|| a.id_of(value).map(str::to_string))
        // an identity the value had before a rename (record 48)
        .or_else(|| a.value_index(value).map(|i| a.values[i].id.clone()))
}

/// An axis-only expression as the constraint language writes it, or none
/// when it reads anything but the asked axes' values.
fn condition(pack: &Pack, e: &Expr, asked: &[usize]) -> Option<Value> {
    Some(match e {
        Expr::Lit(b) => json!(b),
        Expr::Axis { axis, value } if asked.contains(axis) => {
            let a = &pack.axes[*axis];
            json!({"axis": a.name, "is": identity(a, value)?})
        }
        Expr::AxisMissingOr { axis, value } if asked.contains(axis) => {
            let a = &pack.axes[*axis];
            json!({"axis": a.name, "missing_or": identity(a, value)?})
        }
        Expr::All(xs) => {
            json!({"all": xs.iter().map(|x| condition(pack, x, asked)).collect::<Option<Vec<_>>>()?})
        }
        Expr::Any(xs) => {
            json!({"any": xs.iter().map(|x| condition(pack, x, asked)).collect::<Option<Vec<_>>>()?})
        }
        Expr::Not(x) => json!({"not": condition(pack, x, asked)?}),
        _ => return None,
    })
}

/// The constraints of an `axes` question over `axes`: the vocabulary (the
/// values given, each checked against the pack, or every value of the
/// axis), which axes are multi-valued, the exclusion groups and the
/// implications among the asked axes. Refused for an axis the pack does not
/// have or a value its axis does not declare.
pub fn constraints(
    pack: &Pack,
    axes: &[String],
    values: &BTreeMap<String, Vec<String>>,
) -> Result<Value, String> {
    if axes.is_empty() {
        return Err("an axes question names at least one axis".into());
    }
    let mut asked: Vec<usize> = Vec::new();
    let mut vocabulary = serde_json::Map::new();
    let mut multi: Vec<&str> = Vec::new();
    let mut groups = serde_json::Map::new();
    for name in axes {
        let (i, a) = axis(pack, name)?;
        if asked.contains(&i) {
            return Err(format!("the question names {name} twice"));
        }
        asked.push(i);
        let listed: Vec<String> = match values.get(name) {
            Some(given) => given
                .iter()
                .map(|v| {
                    identity(a, v)
                        .ok_or_else(|| format!("{v} is not a value of {name} in {}", pack.id()))
                })
                .collect::<Result<_, _>>()?,
            None => a.values.iter().map(|v| v.id.clone()).collect(),
        };
        vocabulary.insert(name.clone(), json!(listed));
        if a.multi {
            multi.push(&a.name);
        }
        let mut by_group: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for v in &a.values {
            if let Some(g) = &v.group {
                by_group.entry(g).or_default().push(&v.id);
            }
        }
        if !by_group.is_empty() {
            groups.insert(name.clone(), json!(by_group));
        }
    }
    for name in values.keys() {
        if !axes.contains(name) {
            return Err(format!(
                "values names {name}, which the question does not ask"
            ));
        }
    }
    let mut implications = Vec::new();
    for set in &pack.rule_sets {
        // a route entered on anything but axis values fires on some stacks
        // and not others, which no answer says
        let entered = match &set.enter_when {
            None => None,
            Some(e) => match condition(pack, e, &asked) {
                Some(c) => Some(c),
                None => continue,
            },
        };
        for rule in &set.rules {
            for (ci, c) in rule.clauses.iter().enumerate() {
                if !rule.restates(ci) {
                    continue;
                }
                let Clause::When { expr, .. } = c else {
                    continue;
                };
                let Some(mut when) = condition(pack, expr, &asked) else {
                    continue;
                };
                let mut all = Vec::new();
                if let Some(e) = &entered {
                    all.push(e.clone());
                }
                if let Some(r) = &rule.requires {
                    match condition(pack, r, &asked) {
                        Some(r) => all.push(r),
                        None => continue,
                    }
                }
                if !all.is_empty() {
                    all.push(when);
                    when = json!({"all": all});
                }
                let mut then = Vec::new();
                for s in &rule.sets {
                    if !asked.contains(&s.axis) {
                        continue;
                    }
                    let a = &pack.axes[s.axis];
                    for v in &s.values {
                        let Which::Fixed(i) = v.value else {
                            continue;
                        };
                        let mut t = json!({"axis": a.name, "value": a.values[i].id});
                        if let Some(w) = &v.when {
                            match condition(pack, w, &asked) {
                                Some(w) => t["when"] = w,
                                None => continue,
                            }
                        }
                        then.push(t);
                    }
                }
                if then.is_empty() {
                    continue;
                }
                implications.push(json!({
                    "rule": format!("{}/{}", set.name, rule.id),
                    "when": when,
                    "then": then,
                }));
            }
        }
    }
    let (excludes, hints) = cross(pack, &asked);
    Ok(json!({
        "pack": pack.id(),
        "values": vocabulary,
        "multi": multi,
        "groups": groups,
        "implications": implications,
        "excludes": excludes,
        "hints": hints,
    }))
}

/// Record 48: the pack's cross-axis exclusions and hints among the `asked`
/// axes (indices into the pack's axes), in the constraint language: an
/// exclusion `{id, when, axis, values, why}` whose values are identities,
/// and a hint `{id, when, axis, value, why}`. One whose condition reads an
/// axis not asked, or whose other side is not asked, cannot be judged from
/// the answer and is left out.
pub fn cross(pack: &Pack, asked: &[usize]) -> (Vec<Value>, Vec<Value>) {
    let excludes = pack
        .excludes
        .iter()
        .filter(|x| asked.contains(&x.axis))
        .filter_map(|x| {
            let a = &pack.axes[x.axis];
            Some(json!({
                "id": x.id,
                "when": condition(pack, &x.when, asked)?,
                "axis": a.name,
                "values": x.values.iter().map(|i| a.values[*i].id.clone()).collect::<Vec<_>>(),
                "why": x.why,
            }))
        })
        .collect();
    let hints = pack
        .hints
        .iter()
        .filter(|h| asked.contains(&h.axis))
        .filter_map(|h| {
            let a = &pack.axes[h.axis];
            Some(json!({
                "id": h.id,
                "when": condition(pack, &h.when, asked)?,
                "axis": a.name,
                "value": a.values[h.value].id,
                "why": h.why,
            }))
        })
        .collect();
    (excludes, hints)
}

/// A condition of the constraint language on decided values: true, false,
/// or unknown where it reads an axis the map does not name.
fn holds(e: &Value, a: &BTreeMap<String, Vec<String>>) -> Option<bool> {
    match e {
        Value::Bool(b) => Some(*b),
        Value::Object(m) => {
            if let Some(axis) = m.get("axis").and_then(Value::as_str) {
                let held = a.get(axis)?;
                if let Some(v) = m.get("is").and_then(Value::as_str) {
                    return Some(held.iter().any(|x| x == v));
                }
                if let Some(v) = m.get("missing_or").and_then(Value::as_str) {
                    return Some(held.is_empty() || held.iter().any(|x| x == v));
                }
                return None;
            }
            if let Some(list) = m.get("all").and_then(Value::as_array) {
                let each: Vec<Option<bool>> = list.iter().map(|x| holds(x, a)).collect();
                if each.contains(&Some(false)) {
                    return Some(false);
                }
                return each.iter().all(|x| *x == Some(true)).then_some(true);
            }
            if let Some(list) = m.get("any").and_then(Value::as_array) {
                let each: Vec<Option<bool>> = list.iter().map(|x| holds(x, a)).collect();
                if each.contains(&Some(true)) {
                    return Some(true);
                }
                return each.iter().all(|x| *x == Some(false)).then_some(false);
            }
            if let Some(x) = m.get("not") {
                return holds(x, a).map(|b| !b);
            }
            None
        }
        _ => None,
    }
}

/// The axes a condition of the constraint language reads.
fn axes_of(e: &Value, into: &mut Vec<String>) {
    match e {
        Value::Object(m) => {
            if let Some(a) = m.get("axis").and_then(Value::as_str)
                && !into.iter().any(|x| x == a)
            {
                into.push(a.to_string());
            }
            for v in m.values() {
                axes_of(v, into);
            }
        }
        Value::Array(xs) => xs.iter().for_each(|x| axes_of(x, into)),
        _ => {}
    }
}

/// One constraint of the pack that a stack's decided values break.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Broken {
    /// `excluded` (an exclusion between axes) or `implied` (an implication
    /// whose value the stack lacks).
    pub kind: &'static str,
    /// The exclusion's id, or the implication's `set/rule`.
    pub id: String,
    pub why: String,
    /// The pack's sources for it, where it names them.
    pub sources: Vec<String>,
    /// Every axis the constraint reads or writes, which is every axis the
    /// break casts doubt on.
    pub axes: Vec<String>,
    /// The constraint as a campaign freezes it.
    pub constraint: Value,
}

/// Record 48: the constraints the rules' own answer must keep, over every
/// class-phase axis: what [`broken`] reads. Worked out once per run.
pub fn class_constraints(pack: &Pack) -> Value {
    let axes: Vec<String> = pack
        .axes
        .iter()
        .filter(|a| a.phase == crate::rules::AxisPhase::Class)
        .map(|a| a.name.clone())
        .collect();
    constraints(pack, &axes, &BTreeMap::new()).unwrap_or(Value::Null)
}

/// Record 48: which of the pack's exclusions and implications a stack's
/// decided values break. `decided` holds every class-phase axis by name,
/// its values as identities, an axis nothing decided as an empty list. An
/// exclusion is broken where its condition holds and the stack holds a value
/// it rules out; an implication where its condition holds and the axis it
/// sets holds another value (a single-valued axis left empty says nothing,
/// a multi-valued one that lacks the value breaks it).
///
/// `decided_by` names, per axis, the rule set whose rule wrote it. An
/// implication of that same set is not broken by the set's own answer: a
/// rule set is ordered and its first firing rule decides, so an earlier rule
/// of it (a localizer in the intent cascade, INV2 before MPRAGE in base)
/// winning over a later one is the set doing what it says. What is broken is
/// one set's answer contradicting another's.
pub fn broken(
    pack: &Pack,
    constraints: &Value,
    decided: &BTreeMap<String, Vec<String>>,
    decided_by: &BTreeMap<String, String>,
) -> Vec<Broken> {
    let multi = |axis: &str| pack.axes.iter().any(|a| a.name == axis && a.multi);
    let mut out = Vec::new();
    for x in constraints["excludes"].as_array().into_iter().flatten() {
        if holds(&x["when"], decided) != Some(true) {
            continue;
        }
        let Some(axis) = x["axis"].as_str() else {
            continue;
        };
        let ruled: Vec<&str> = x["values"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !decided
            .get(axis)
            .is_some_and(|held| held.iter().any(|v| ruled.contains(&v.as_str())))
        {
            continue;
        }
        let id = x["id"].as_str().unwrap_or_default().to_string();
        let mut axes = Vec::new();
        axes_of(&x["when"], &mut axes);
        if !axes.iter().any(|a| a == axis) {
            axes.push(axis.to_string());
        }
        out.push(Broken {
            kind: "excluded",
            sources: pack
                .excludes
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.sources.clone())
                .unwrap_or_default(),
            why: x["why"].as_str().unwrap_or_default().to_string(),
            id,
            axes,
            constraint: x.clone(),
        });
    }
    for imp in constraints["implications"].as_array().into_iter().flatten() {
        if holds(&imp["when"], decided) != Some(true) {
            continue;
        }
        for t in imp["then"].as_array().into_iter().flatten() {
            if !t["when"].is_null() && holds(&t["when"], decided) != Some(true) {
                continue;
            }
            let (Some(axis), Some(value)) = (t["axis"].as_str(), t["value"].as_str()) else {
                continue;
            };
            let Some(held) = decided.get(axis) else {
                continue;
            };
            if held.iter().any(|v| v == value) || (held.is_empty() && !multi(axis)) {
                continue;
            }
            let id = imp["rule"].as_str().unwrap_or_default().to_string();
            let set = id.split_once('/').map_or("", |(s, _)| s);
            if decided_by.get(axis).is_some_and(|by| by == set) {
                continue;
            }
            let why = id
                .split_once('/')
                .and_then(|(set, rule)| {
                    pack.rule_sets
                        .iter()
                        .find(|s| s.name == set)?
                        .rules
                        .iter()
                        .find(|r| r.id == rule)?
                        .why
                        .clone()
                })
                .unwrap_or_else(|| format!("the pack sets {axis} to {value} here"));
            let mut axes = Vec::new();
            axes_of(&imp["when"], &mut axes);
            if !axes.iter().any(|a| a == axis) {
                axes.push(axis.to_string());
            }
            out.push(Broken {
                kind: "implied",
                id,
                why,
                sources: Vec::new(),
                axes,
                constraint: imp.clone(),
            });
        }
    }
    out
}

/// 7b: one line a reader's prompt can be built from, for every value, and
/// where it came from: its description where the pack gives one, else the
/// names it goes by, else its label. Record 58 P1 (amended 2026-12-12)
/// shows it as the value's meaning on a verify item.
pub fn meaning(v: &crate::rules::AxisValue) -> (String, &'static str) {
    match &v.description {
        Some(d) => (d.clone(), "description"),
        None if !v.terms.is_empty() => (v.terms.join(", "), "terms"),
        None => (v.label.clone(), "label"),
    }
}

/// Record 48, the reader's search: every name a person may know each value
/// of the asked axes by, so typing a vendor's name finds the value. Per axis,
/// per value the question asks: its `label` where it differs from the
/// identity, its `description` where the pack gives one, its `meaning`
/// (one line for every value: the description, else its terms, else its
/// label, with `meaning_from` saying which), its `terms` (the
/// pack's display synonyms) and its `keywords` (the words the pack's rules
/// read for it, after any overlay, less the words only a route's rule
/// reads as its cue for a whole combination). Generic vocabulary of the pack, the same
/// for every stack, so it is served on a blind item alike. An axis the pack
/// does not have, or a value its axis does not declare, is left out.
pub fn vocabulary(pack: &Pack, values: &BTreeMap<String, Vec<String>>) -> Value {
    let mut out = serde_json::Map::new();
    for (name, listed) in values {
        let Ok((_, a)) = axis(pack, name) else {
            continue;
        };
        let mut per = serde_json::Map::new();
        for id in listed {
            let Some(v) = a.values.iter().find(|v| &v.id == id) else {
                continue;
            };
            let mut seen: Vec<String> = Vec::new();
            let mut fresh = |list: &[String]| -> Vec<String> {
                let mut kept = Vec::new();
                for t in list {
                    let t = t.trim();
                    let folded = t.to_lowercase();
                    if t.is_empty() || seen.contains(&folded) || folded == v.id.to_lowercase() {
                        continue;
                    }
                    seen.push(folded);
                    kept.push(t.to_string());
                }
                kept
            };
            let terms = fresh(&v.terms);
            // a route's cue for a whole combination is no name of each value it sets
            let own: Vec<String> = v
                .keywords
                .iter()
                .filter(|k| !v.route_words.contains(&k.trim().to_lowercase()))
                .cloned()
                .collect();
            let keywords = fresh(&own);
            let mut e = json!({"terms": terms, "keywords": keywords});
            if v.label != v.id {
                e["label"] = json!(v.label);
            }
            if let Some(d) = &v.description {
                e["description"] = json!(d);
            }
            let (meaning, from) = meaning(v);
            e["meaning"] = json!(meaning);
            e["meaning_from"] = json!(from);
            per.insert(v.id.clone(), e);
        }
        out.insert(name.clone(), Value::Object(per));
    }
    Value::Object(out)
}

/// 7b, the audit's rehearsal: every other name an answer may give a value
/// of each asked axis by, to the identity the question takes, so a reader
/// whose prompt was written under an earlier vocabulary is translated, not
/// guessed: a value's former identities (a rename), its label and the
/// form rows store where they differ from the identity (`SPACE` is
/// `3D-TSE`, `HASTE` is `SS-TSE`), and `none`, the word earlier prompts
/// gave for "this axis has no value", to null, which is how an answer says
/// it (on a multi-valued axis an empty list says it too). A name two
/// values share is left out, and so is `none` where a value is named so.
/// The identities themselves are not listed: they are the question's
/// values.
pub fn earlier_names(pack: &Pack, axes: &[String]) -> Value {
    let mut out = serde_json::Map::new();
    for name in axes {
        let Ok((_, a)) = axis(pack, name) else {
            continue;
        };
        let mut seen: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut shared: Vec<String> = Vec::new();
        for (i, v) in a.values.iter().enumerate() {
            let mut names: Vec<String> = v.aliases.clone();
            names.push(v.label.clone());
            names.push(a.stored(i).to_string());
            for n in names {
                if n.is_empty() || a.values.iter().any(|x| x.id == n) {
                    continue;
                }
                match seen.get(&n) {
                    Some(Some(id)) if id != &v.id => shared.push(n),
                    Some(_) => {}
                    None => {
                        seen.insert(n, Some(v.id.clone()));
                    }
                }
            }
        }
        for n in shared {
            seen.remove(&n);
        }
        let named_none = a.values.iter().enumerate().any(|(i, v)| {
            v.id.eq_ignore_ascii_case("none")
                || v.label.eq_ignore_ascii_case("none")
                || a.stored(i).eq_ignore_ascii_case("none")
        });
        if !named_none {
            seen.insert("none".into(), None);
        }
        out.insert(name.clone(), json!(seen));
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mri() -> Pack {
        let dir = crate::shipped_mri();
        crate::load(&dir, None).expect("the MRI pack loads")
    }

    #[test]
    fn the_mri_pack_freezes_its_groups_and_its_implications() {
        let pack = mri();
        let axes: Vec<String> = ["base", "technique", "modifier"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let c = constraints(&pack, &axes, &BTreeMap::new()).unwrap();
        assert_eq!(c["multi"], json!(["modifier"]));
        let ir = c["groups"]["modifier"]["IR_CONTRAST"].as_array().unwrap();
        assert!(ir.contains(&json!("FLAIR")) && ir.contains(&json!("STIR")));
        // technique MPRAGE sets base T1w, and says so as an implication
        let mprage = c["implications"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["when"] == json!({"axis": "technique", "is": "MPRAGE"}))
            .expect("the MPRAGE implication");
        assert_eq!(mprage["then"], json!([{"axis": "base", "value": "T1w"}]));
        // an implication is frozen only when the question asks what it reads
        let only_base = constraints(&pack, &["base".to_string()], &BTreeMap::new()).unwrap();
        assert!(
            only_base["implications"]
                .as_array()
                .unwrap()
                .iter()
                .all(|i| !i["when"].to_string().contains("technique"))
        );
        // a value the axis does not declare is refused, and a label is read as its identity
        let mut values = BTreeMap::new();
        values.insert("base".to_string(), vec!["T3w".to_string()]);
        assert!(constraints(&pack, &["base".to_string()], &values).is_err());
        values.insert("base".to_string(), vec!["T2*w".to_string()]);
        let c = constraints(&pack, &["base".to_string()], &values).unwrap();
        assert_eq!(c["values"]["base"], json!(["T2starw"]));
        assert!(constraints(&pack, &["colour".to_string()], &BTreeMap::new()).is_err());
    }

    /// 7b: the names an earlier vocabulary used read as the values.
    #[test]
    fn earlier_names_translate_to_the_values() {
        let pack = mri();
        let axes: Vec<String> = ["base", "technique", "modifier"]
            .iter()
            .map(|a| a.to_string())
            .collect();
        let e = earlier_names(&pack, &axes);
        assert_eq!(e["base"]["none"], Value::Null);
        assert!(e["base"].get("none").is_some(), "{e}");
        assert_eq!(e["base"]["T2*w"], "T2starw");
        assert_eq!(e["technique"]["SPACE"], "3D-TSE");
        assert_eq!(e["technique"]["HASTE"], "SS-TSE");
        assert_eq!(e["technique"]["SSTSE"], "SS-TSE");
        // an identity is the question's own word, never listed here
        assert!(e["technique"].get("SS-TSE").is_none(), "{e}");
        assert_eq!(e["modifier"]["none"], Value::Null);
    }

    /// 7b: every value of every axis says a one-line meaning, so a reader's
    /// prompt can be built from the served question alone.
    #[test]
    fn every_value_says_its_meaning() {
        let pack = mri();
        let mut values = BTreeMap::new();
        for a in ["base", "technique", "modifier", "construct", "provenance"] {
            let axis = pack.axes.iter().find(|x| x.name == a).unwrap();
            values.insert(
                a.to_string(),
                axis.values.iter().map(|v| v.id.clone()).collect::<Vec<_>>(),
            );
        }
        let v = vocabulary(&pack, &values);
        for (axis, listed) in &values {
            for id in listed {
                let m = v[axis][id]["meaning"].as_str().unwrap_or_default();
                assert!(!m.is_empty(), "{axis}.{id}: {}", v[axis][id]);
            }
        }
        // the values the rehearsal's prompt lacked
        assert_eq!(v["base"]["ASL"]["meaning_from"], "description");
        assert!(v["base"]["Unknown"]["meaning"].is_string());
        assert_eq!(
            v["construct"]["DisplayComposite"]["meaning_from"],
            "description"
        );
        assert_eq!(v["base"]["T2w"]["meaning"], "T2, T2 weighted");
        assert_eq!(v["base"]["T2w"]["meaning_from"], "terms");
    }

    #[test]
    fn the_vocabulary_finds_a_value_by_a_vendors_name() {
        let pack = mri();
        let mut values = BTreeMap::new();
        values.insert(
            "technique".to_string(),
            vec!["MPRAGE".to_string(), "3D-TSE".to_string()],
        );
        values.insert("base".to_string(), vec!["T2starw".to_string()]);
        values.insert("colour".to_string(), vec!["red".to_string()]);
        let v = vocabulary(&pack, &values);
        let words = |axis: &str, value: &str, list: &str| -> Vec<String> {
            v[axis][value][list]
                .as_array()
                .unwrap_or_else(|| panic!("{axis}.{value}.{list} in {v}"))
                .iter()
                .map(|x| x.as_str().unwrap().to_lowercase())
                .collect()
        };
        // the pack's rules read ir spgr for MPRAGE, and a person knows it as MP-RAGE or tfl3d;
        // a word both lists hold is served once, as a term
        assert!(words("technique", "MPRAGE", "keywords").contains(&"ir spgr".to_string()));
        assert!(words("technique", "MPRAGE", "terms").contains(&"bravo".to_string()));
        assert!(!words("technique", "MPRAGE", "keywords").contains(&"bravo".to_string()));
        assert!(words("technique", "MPRAGE", "terms").contains(&"mp-rage".to_string()));
        // record 48: bare TFL is TurboFLASH, 2D or 3D, and only tfl3d is an MPRAGE
        assert!(words("technique", "MPRAGE", "terms").contains(&"tfl3d".to_string()));
        assert!(!words("technique", "MPRAGE", "terms").contains(&"tfl".to_string()));
        // a word said twice is served once, and never the identity itself
        let all: Vec<String> = [
            words("technique", "MPRAGE", "terms"),
            words("technique", "MPRAGE", "keywords"),
        ]
        .concat();
        assert!(!all.contains(&"mprage".to_string()), "{all:?}");
        let mut unique = all.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), all.len());
        // a label that differs from the identity is said
        assert_eq!(v["technique"]["3D-TSE"]["label"], "SPACE");
        assert_eq!(v["base"]["T2starw"]["label"], "T2*w");
        assert!(v["technique"]["MPRAGE"].get("label").is_none());
        // longhand keyword rules count: base's words come from rules/base.yml
        assert!(words("base", "T2starw", "keywords").contains(&"t2*-w".to_string()));
        // only what the question asks, and nothing of an axis the pack lacks
        assert!(v["technique"].get("TSE").is_none());
        assert!(v.get("colour").is_none());
    }

    #[test]
    fn a_route_s_cue_is_no_name_of_every_value_it_sets() {
        let pack = mri();
        let mut values = BTreeMap::new();
        values.insert(
            "technique".to_string(),
            vec![
                "EPI".to_string(),
                "SE-EPI".to_string(),
                "GRE-EPI".to_string(),
            ],
        );
        values.insert(
            "base".to_string(),
            vec!["SWI".to_string(), "T2starw".to_string()],
        );
        let v = vocabulary(&pack, &values);
        let words = |axis: &str, value: &str| -> Vec<String> {
            ["terms", "keywords"]
                .iter()
                .flat_map(|l| v[axis][value][*l].as_array().cloned().unwrap_or_default())
                .map(|x| x.as_str().unwrap().to_lowercase())
                .collect()
        };
        // EPIMix reads swi for its 3D EPI SWI, yet SWI is no name of EPI
        assert!(!words("technique", "EPI").contains(&"swi".to_string()));
        assert!(!words("technique", "SE-EPI").contains(&"iso dwi".to_string()));
        assert!(!words("technique", "GRE-EPI").contains(&"t2star".to_string()));
        // the SWI route's words for its outputs are no name of base SWI
        for w in ["minip", "magnitude", "qsm", "r2star"] {
            assert!(!words("base", "SWI").contains(&w.to_string()), "{w}");
        }
        // base's own rules still find base SWI by its words
        assert!(words("base", "SWI").contains(&"swan".to_string()));
        // the packs door still shows every word that reaches the value
        let (_, technique) = axis(&pack, "technique").unwrap();
        let epi = technique.values.iter().find(|x| x.id == "EPI").unwrap();
        assert!(epi.keywords.contains(&"swi".to_string()));
        assert_eq!(epi.route_words, vec!["swi".to_string()]);
        // a word the axis file lists for the value stays its name, though a route reads it too
        values.insert("construct".to_string(), vec!["MyelinMap".to_string()]);
        let v = vocabulary(&pack, &values);
        let kw: Vec<String> = v["construct"]["MyelinMap"]["keywords"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().to_lowercase())
            .collect();
        assert!(kw.contains(&"myelin".to_string()), "{kw:?}");
    }

    #[test]
    fn the_mri_pack_freezes_its_exclusions_and_hints_among_the_asked_axes() {
        let pack = mri();
        let axes: Vec<String> = ["technique", "base", "construct", "post_contrast"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let c = constraints(&pack, &axes, &BTreeMap::new()).unwrap();
        // construct SWI rules out the whole spin-echo family, by identity
        let swi = c["excludes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == "swi-construct-not-spin-echo")
            .expect("the SWI exclusion");
        assert_eq!(swi["when"], json!({"axis": "construct", "is": "SWI"}));
        assert_eq!(swi["axis"], "technique");
        let ruled: Vec<&str> = swi["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for v in ["TSE", "3D-TSE", "SS-TSE", "IR-TSE", "SE", "MDME"] {
            assert!(ruled.contains(&v), "{v} in {ruled:?}");
        }
        assert!(!ruled.contains(&"GRASE") && !ruled.contains(&"GRE"));
        // a hint says what is usual and why
        let bold = c["hints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["id"] == "bold-usually-t2star")
            .expect("the BOLD hint");
        assert_eq!(bold["axis"], "base");
        assert_eq!(bold["value"], "T2starw");
        assert!(bold["why"].as_str().unwrap().contains("spin-echo"));
        // the hint over modifier is left out when modifier is not asked
        assert!(
            c["hints"]
                .as_array()
                .unwrap()
                .iter()
                .all(|h| h["id"] != "megre-usually-t2star")
        );
        // the approved implications: a diffusion map is DWI, an MP2RAGE
        // output is an MP2RAGE, a DSC or DCE series had contrast
        let imps = c["implications"].as_array().unwrap();
        let find = |rule: &str| {
            imps.iter()
                .find(|i| i["rule"] == rule)
                .unwrap_or_else(|| panic!("{rule} in {imps:?}"))
        };
        assert_eq!(
            find("base/construct:diffusion")["then"],
            json!([{"axis": "base", "value": "DWI"}])
        );
        // pack 0.9.0: an MP2RAGE inversion has no base, which no
        // implication writes (an exclusion of every base value says it)
        assert!(imps.iter().all(|i| i["rule"] != "base/construct:inversion"));
        assert!(imps.iter().all(|i| i["rule"] != "base/construct:inv2"));
        assert_eq!(
            find("implied_technique/construct:mp2rage")["then"],
            json!([{"axis": "technique", "value": "MP2RAGE"}])
        );
        assert_eq!(
            find("post_contrast/perfusion")["then"],
            json!([{"axis": "post_contrast", "value": "given"}])
        );
        // a multi-echo GRE is T2*-weighted only usually, so no implication says so
        assert!(
            imps.iter()
                .all(|i| !i["when"].to_string().contains("\"ME-GRE\""))
        );
        // only what the asked axes decide
        let two = constraints(
            &pack,
            &["technique".to_string(), "base".to_string()],
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(
            two["excludes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|x| !x["when"].to_string().contains("construct"))
        );
    }

    #[test]
    fn a_renamed_value_still_reads_by_its_old_identity() {
        let pack = mri();
        let mut values = BTreeMap::new();
        values.insert("technique".to_string(), vec!["ASL-EPI".to_string()]);
        let c = constraints(&pack, &["technique".to_string()], &values).unwrap();
        assert_eq!(c["values"]["technique"], json!(["ASL"]));
        let t = pack.axes.iter().find(|a| a.name == "technique").unwrap();
        assert_eq!(t.value_index("ASL-EPI"), t.value_index("ASL"));
        assert!(t.value_index("ASL").is_some());
        // DCE is a technique of its own, and takes the word dce
        let dce = &t.values[t.value_index("DCE").unwrap()];
        assert!(dce.keywords.iter().any(|k| k == "dce"));
        let dsc = &t.values[t.value_index("Perfusion-EPI").unwrap()];
        assert!(!dsc.keywords.iter().any(|k| k == "dce"));
    }

    #[test]
    fn a_stack_s_answer_breaks_an_exclusion_and_an_implication() {
        let pack = mri();
        let c = class_constraints(&pack);
        let decided = |pairs: &[(&str, &[&str])]| -> BTreeMap<String, Vec<String>> {
            let mut m: BTreeMap<String, Vec<String>> = pack
                .axes
                .iter()
                .filter(|a| a.phase == crate::rules::AxisPhase::Class)
                .map(|a| (a.name.clone(), Vec::new()))
                .collect();
            for (a, vs) in pairs {
                m.insert(a.to_string(), vs.iter().map(|v| v.to_string()).collect());
            }
            m
        };
        let b = broken(
            &pack,
            &c,
            &decided(&[("technique", &["TSE"]), ("base", &["T2starw"])]),
            &BTreeMap::new(),
        );
        assert_eq!(b.len(), 1, "{b:?}");
        assert_eq!(
            (b[0].kind, b[0].id.as_str()),
            ("excluded", "t2star-not-spin-echo")
        );
        assert_eq!(b[0].sources, ["P8", "IM2"]);
        assert!(
            b[0].axes.contains(&"base".to_string()) && b[0].axes.contains(&"technique".to_string())
        );
        // an implication whose value the answer contradicts
        let b = broken(
            &pack,
            &c,
            &decided(&[("technique", &["MPRAGE"]), ("base", &["T2w"])]),
            &BTreeMap::new(),
        );
        assert_eq!(
            (b[0].kind, b[0].id.as_str()),
            ("implied", "base/technique:MPRAGE")
        );
        assert!(b[0].why.contains("T1w"), "{b:?}");
        // the same set's own order is no break: base decided by base itself
        let mut by = BTreeMap::new();
        by.insert("base".to_string(), "base".to_string());
        assert!(
            broken(
                &pack,
                &c,
                &decided(&[("technique", &["MPRAGE"]), ("base", &["T2w"])]),
                &by
            )
            .is_empty()
        );
        // a single-valued axis left empty says nothing; a legal answer breaks nothing
        assert!(
            broken(
                &pack,
                &c,
                &decided(&[("technique", &["MPRAGE"])]),
                &BTreeMap::new()
            )
            .is_empty()
        );
        assert!(
            broken(
                &pack,
                &c,
                &decided(&[("technique", &["GRE"]), ("base", &["T2starw"])]),
                &BTreeMap::new()
            )
            .is_empty()
        );
    }

    /// MRI pack 0.20.1: a Philips SWIp image of combined echoes is
    /// comb-ME-GRE with base SWI, as are its MIP and minIP (record 48, case
    /// 2; the SWI route since pack 0.9.0). Pack 0.20.0 read the base rule
    /// for comb-ME-GRE as implying T2*w on every stack, and its first
    /// reclassify of the archive raised 299 `classify.implied` items on
    /// exactly these answers. Any other comb-ME-GRE stays T2*w.
    #[test]
    fn an_swi_image_of_combined_echoes_breaks_no_implication() {
        let pack = mri();
        let c = class_constraints(&pack);
        let decided = |pairs: &[(&str, &[&str])]| -> BTreeMap<String, Vec<String>> {
            let mut m: BTreeMap<String, Vec<String>> = pack
                .axes
                .iter()
                .filter(|a| a.phase == crate::rules::AxisPhase::Class)
                .map(|a| (a.name.clone(), Vec::new()))
                .collect();
            for (a, vs) in pairs {
                m.insert(a.to_string(), vs.iter().map(|v| v.to_string()).collect());
            }
            m
        };
        // the SWI route wrote base, construct and technique
        let mut by = BTreeMap::new();
        for axis in ["base", "construct", "technique", "provenance"] {
            by.insert(axis.to_string(), "swi".to_string());
        }
        for (provenance, construct) in [
            ("SWIRecon", "SWI"),
            ("SWIRecon", "MIP"),
            ("ProjectionDerived", "MinIP"),
        ] {
            let b = broken(
                &pack,
                &c,
                &decided(&[
                    ("provenance", &[provenance]),
                    ("technique", &["comb-ME-GRE"]),
                    ("construct", &[construct]),
                    ("base", &["SWI"]),
                ]),
                &by,
            );
            assert!(b.is_empty(), "{construct}: {b:?}");
        }
        // the implication still holds where the image is no SWI output
        let b = broken(
            &pack,
            &c,
            &decided(&[
                ("provenance", &["RawRecon"]),
                ("technique", &["comb-ME-GRE"]),
                ("base", &["T2w"]),
            ]),
            &BTreeMap::new(),
        );
        assert_eq!(b.len(), 1, "{b:?}");
        assert_eq!(
            (b[0].kind, b[0].id.as_str()),
            ("implied", "base/technique:comb-ME-GRE")
        );
    }

    /// Nima's read, 2026-09-27: on an MP2RAGE second inversion the reader
    /// greyed INV2 out; the desk was the cause. Pack 0.9.0 then ruled that
    /// both inversions take base none: the whole answer with no base is
    /// legal, UNI stays T1w, and any base beside an inversion breaks the one
    /// exclusion that says so.
    #[test]
    fn an_mp2rage_inversion_is_a_legal_answer_with_no_base() {
        let pack = mri();
        let c = class_constraints(&pack);
        let decided = |pairs: &[(&str, &[&str])]| -> BTreeMap<String, Vec<String>> {
            let mut m: BTreeMap<String, Vec<String>> = pack
                .axes
                .iter()
                .filter(|a| a.phase == crate::rules::AxisPhase::Class)
                .map(|a| (a.name.clone(), Vec::new()))
                .collect();
            for (a, vs) in pairs {
                m.insert(a.to_string(), vs.iter().map(|v| v.to_string()).collect());
            }
            m
        };
        let none = BTreeMap::new();
        for (construct, base) in [("INV2", None), ("INV1", None), ("Uniform", Some("T1w"))] {
            let bases: Vec<&str> = base.into_iter().collect();
            let b = broken(
                &pack,
                &c,
                &decided(&[
                    ("provenance", &["RawRecon"]),
                    ("technique", &["MP2RAGE"]),
                    ("construct", &[construct]),
                    ("base", &bases),
                    ("post_contrast", &["not_given"]),
                    ("body_part", &["brain"]),
                ]),
                &none,
            );
            assert!(b.is_empty(), "{construct} with {base:?}: {b:?}");
        }
        // any base beside an inversion is the one break, and it names the rule
        for (construct, base) in [("INV2", "PDw"), ("INV2", "T1w"), ("INV1", "T1w")] {
            let b = broken(
                &pack,
                &c,
                &decided(&[
                    ("technique", &["MP2RAGE"]),
                    ("construct", &[construct]),
                    ("base", &[base]),
                ]),
                &none,
            );
            assert_eq!(b.len(), 1, "{construct} with {base}: {b:?}");
            assert_eq!(
                (b[0].kind, b[0].id.as_str()),
                ("excluded", "mp2rage-inversion-no-base")
            );
        }
        // a reading campaign's question freezes it, and INV2 is ruled out on
        // no axis but the base
        let axes: Vec<String> = [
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
        let q = constraints(&pack, &axes, &BTreeMap::new()).unwrap();
        for x in q["excludes"].as_array().unwrap() {
            if x["when"].to_string().contains("INV2") {
                assert_eq!(x["id"], "mp2rage-inversion-no-base");
                assert_eq!(x["axis"], "base");
                assert_eq!(x["values"].as_array().unwrap().len(), 12, "{x}");
            }
        }
        let rules: Vec<&str> = q["implications"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["rule"].as_str().unwrap())
            .collect();
        for r in [
            "implied_technique/construct:mp2rage",
            "base/technique:MP2RAGE",
        ] {
            assert!(rules.contains(&r), "{r} in {rules:?}");
        }
    }
}
