// SPDX-License-Identifier: AGPL-3.0-only

//! Record 58 P1, amended 2026-12-12 (Wave 7b spec §12.2): the reason a
//! verify item shows under every asked axis, for the value it holds, in the
//! parts that exist: the header facts the deciding clause read and the
//! words it matched, the deciding rule's `why`, and the value's meaning
//! from the pack. It is built from the evidence line, which a verify item
//! never sends, and it never names a rule or a rule set.
//!
//! A planted value carries a reason made as the true one is: the axis's own
//! facts and words, a sentence only where the stack's own decision on the
//! axis has one, then that of the first rule of the deciding rule's own set
//! that sets the planted value, and the planted value's meaning, so that
//! only its argument fails. A value a built-in table or a vote decided has
//! no sentence, true or planted, so a sentence never tells a plant apart. On an A/B axis each side carries its own: the value
//! the stack holds the reason of its decision, another the words of the
//! rater or the source that gave it, and every one its meaning.
//!
//! Where no rule decided an axis and the pack's default gave the value the
//! stack holds, that value's reason says so (`default`), and no other entry
//! does. A plant never lands on such an axis ([`by_default`]): the decision
//! there has no facts, words or sentence for a planted value to borrow, so
//! it would show itself. One test, [`giver`], says what gave a value for
//! both.
//!
//! A reason's words are written as the file's own text writes them, where
//! the text the same response sends holds them, else as the pack folds
//! them ([`as_written`]): the desk marks them in that text, where `T2` is
//! never the pack's `t2w`. They are spelled once, on the decision, so a
//! planted value and the side of an A/B axis the stack holds carry exactly
//! the words of the value the stack holds.

use std::collections::{BTreeMap, BTreeSet};

use nils_pack::Pack;
use nils_pack::rules::Which;
use nils_registry::campaign::{self, Answer, Campaign, Joint, Question};
use nils_registry::schema::Type;
use nils_registry::{Param, Store};
use serde_json::{Map, Value, json};

use crate::campaigns::{Side, campaign_err};
use crate::serve::Reply;

/// What no value means: whether the axis was decided to hold none or
/// nothing is filled in, no value is given.
const NO_VALUE: &str = "No value is given for this axis.";

/// What one verify item's reasons are built from.
pub(crate) struct Item<'a> {
    pub campaign: &'a Campaign,
    pub question: &'a Question,
    pub item: i64,
    pub stack: i64,
    /// The pack served, whose `why` sentences and meanings are shown.
    pub pack: Option<&'a Pack>,
    /// A caller at detail quasi or above, who is shown the words a clause
    /// matched and anyone's own words, as on the evidence line.
    pub quasi: bool,
    /// A campaign made to show the pictures alone: no header fact, no word
    /// of the file's text and no one's own words (which may quote the file)
    /// are shown.
    pub file_hidden: bool,
    /// The proposal shown, a planted value in it.
    pub shown: Option<&'a str>,
    /// A and B, where two sources disagree, in the order shown.
    pub sides: Option<&'a [Side; 2]>,
    /// The file's text this same response sends (`texts`), none where it
    /// sends none: all that a reason's words are spelled from, so they
    /// show the caller no text the response withholds.
    pub texts: Option<&'a Map<String, Value>>,
    /// The maker the response's physics names: which of the file's fields
    /// the pack folds for it.
    pub maker: &'a str,
}

/// What a reason's words are spelled from ([`as_written`]): the pack whose
/// folds matched them, and the file's text this response sends with its
/// maker.
#[derive(Clone, Copy, Default)]
struct Spelling<'a> {
    pack: Option<&'a Pack>,
    texts: Option<&'a Map<String, Value>>,
    maker: &'a str,
}

/// One reason as the door sends it. Every entry has these parts, in this
/// order, whatever it stands for, so no part tells a planted value apart.
struct Reason {
    value: Value,
    facts: Vec<Value>,
    words: Vec<String>,
    rule: Option<String>,
    means: String,
    means_whole: Option<String>,
    said: Option<String>,
    /// Whether the pack's default gave the value: true only on the value
    /// the stack holds, where no rule decided its axis.
    default: bool,
}

impl Reason {
    fn as_json(&self) -> Value {
        json!({
            "value": self.value,
            "facts": self.facts,
            "words": self.words,
            "rule": self.rule,
            "means": self.means,
            "means_whole": self.means_whole,
            "said": self.said,
            "default": self.default,
        })
    }
}

/// The stack's decision on one axis, as its evidence line holds it.
#[derive(Default)]
struct Decision {
    /// The values in force, by identity, sorted.
    values: Vec<String>,
    /// The words and facts of the rule that decided, where it gave the
    /// value in force (none for the pack's default, and none where a
    /// person decided otherwise than the rules).
    words: Vec<String>,
    facts: Vec<Value>,
    /// That rule's `why`, where the served pack judged the stack.
    rule: Option<String>,
    /// The rule set of the rule whose `why` that is: where a planted value
    /// on the axis finds its own sentence.
    rule_set: Option<String>,
    /// The own words of the person who decided, at detail quasi or above;
    /// never who they are.
    said: Option<String>,
    /// Whether the pack's default gave the values in force ([`giver`]).
    default: bool,
}

/// What gave the value in force on one axis of a stack's evidence line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Giver {
    /// A rule, whose facts, words and sentence argue for the value.
    Rule,
    /// The pack's default (`source = default`): no rule decided the axis.
    PackDefault,
    /// Neither: nothing is named as deciding, or what is named gave
    /// another value than the one in force, as where a person decided
    /// otherwise than the rules.
    Neither,
}

/// What gave the value in force on an axis, from the axis's entry on the
/// evidence line and, by axis, whether its deciding entry gave the value
/// in force ([`crate::reader::evidence`]): the pack's default where that
/// entry's source is the default's, else a rule. The one test of "the
/// pack's default gave it" (record 58 P1, amended 2026-12-12): the mark on
/// the verify screen ([`decision_of`]) and the axes a plant passes over
/// ([`by_default`]) both read it, so they cannot disagree.
fn giver(entry: &Value, in_force: &BTreeMap<String, bool>) -> Giver {
    let d = &entry["decided"];
    let gave_it = entry["axis"]
        .as_str()
        .and_then(|a| in_force.get(a))
        .copied()
        .unwrap_or(false);
    if d.is_null() || !gave_it {
        Giver::Neither
    } else if d["source"] == "default" {
        Giver::PackDefault
    } else {
        Giver::Rule
    }
}

/// The axes of a stack whose value in force the pack's default gave
/// ([`giver`]), which a plant of a verify item never lands on (spec
/// §12.3): read from the stack's evidence line by the same test as the
/// mark, so a plant is never chosen where the reason says the default gave
/// the value. Neither the pack served nor the detail changes what is in
/// force or what decided, so the line is read plain. No axis for a stack
/// never classified.
pub(crate) fn by_default(
    store: &mut Store,
    stack: i64,
    pack: Option<&Pack>,
) -> Result<BTreeSet<String>, Reply> {
    let Some((doc, in_force)) = crate::reader::evidence(store, stack, pack, false)? else {
        return Ok(BTreeSet::new());
    };
    Ok(doc["axes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| giver(e, &in_force) == Giver::PackDefault)
        .filter_map(|e| e["axis"].as_str().map(str::to_string))
        .collect())
}

/// The reasons of a verify item: per asked axis a list, one entry for the
/// value filled in, or on an axis A and B disagree on one per side in the
/// order shown.
pub(crate) fn of_item(store: &mut Store, it: &Item<'_>) -> Result<Value, Reply> {
    let held = decisions(store, it)?;
    let plant =
        nils_registry::verify::planted_item(store, it.campaign.id, it.item)?.filter(|p| p.fixed());
    let planted = plant.as_ref().and_then(|p| p.axis.clone());
    let sides: Option<Vec<(Joint, &Side)>> = it
        .sides
        .map(|pair| pair.iter().map(|s| (joint(it.question, &s.0), s)).collect());
    // the raters' answers on the stack, read once and only for a side a
    // rater gave
    let mut raters: Option<Vec<(Joint, Answer)>> = None;
    let none = Decision::default();
    let mut out: Vec<(String, Vec<Reason>)> = Vec::new();
    for axis in campaign::axes_of(it.question) {
        let decision = held.get(&axis).unwrap_or(&none);
        let split = sides
            .as_ref()
            .filter(|s| s[0].0.get(&axis) != s[1].0.get(&axis));
        let entries: Vec<Reason> = match split {
            Some(pair) => {
                let mut entries = Vec::new();
                for (j, side) in pair {
                    let values = values_on(j, &axis);
                    let own = own_words(store, it, side, &axis, &values, &mut raters)?;
                    let value = value_of(it.question, &side.0, &axis, &values);
                    entries.push(candidate(it.pack, &axis, value, &values, decision, own));
                }
                entries
            }
            None => {
                // the value filled in: the proposal's, else A's
                let text = it
                    .shown
                    .or_else(|| it.sides.map(|s| s[0].0.as_str()))
                    .unwrap_or_default();
                let values = values_on(&joint(it.question, text), &axis);
                let value = value_of(it.question, text, &axis, &values);
                let plant = planted.as_deref() == Some(axis.as_str());
                vec![filled(it.pack, &axis, value, &values, decision, plant)]
            }
        };
        out.push((axis, entries));
    }
    // no rule is named: anyone's words that name one of the pack's rules or
    // routes are left out, as the evidence line's names are
    let rules = rule_names(it.pack);
    for r in out.iter_mut().flat_map(|(_, l)| l.iter_mut()) {
        if r.said.as_deref().is_some_and(|t| names_any(t, &rules)) {
            r.said = None;
        }
    }
    // the value a plant replaced is never shown: a sentence that names it,
    // the rule's on another axis (a base the replaced technique implies)
    // or anyone's words, is left out of every reason of the item
    if let Some(p) = &plant
        && let (Some(axis), Some(replaced)) = (&p.axis, &p.true_value)
    {
        let names = names_of(it.pack, axis, replaced);
        for r in out.iter_mut().flat_map(|(_, l)| l.iter_mut()) {
            if r.rule.as_deref().is_some_and(|t| names_any(t, &names)) {
                r.rule = None;
            }
            if r.said.as_deref().is_some_and(|t| names_any(t, &names)) {
                r.said = None;
            }
        }
    }
    Ok(Value::Object(
        out.into_iter()
            .map(|(axis, l)| {
                (
                    axis,
                    json!(l.iter().map(Reason::as_json).collect::<Vec<_>>()),
                )
            })
            .collect(),
    ))
}

/// The names a value of an axis goes by in a sentence, lower case: its
/// identity, its label and what a row stores, for each of the values a
/// text holds.
fn names_of(pack: Option<&Pack>, axis: &str, values: &str) -> Vec<String> {
    let mut out = Vec::new();
    for v in values.split(',').map(str::trim).filter(|v| !v.is_empty()) {
        out.push(v.to_lowercase());
        if let Some(x) = pack
            .and_then(|p| p.axes.iter().find(|a| a.name == axis))
            .and_then(|a| a.values.iter().find(|x| x.id == v))
        {
            out.push(x.label.to_lowercase());
            if let Some(s) = &x.stored {
                out.push(s.to_lowercase());
            }
        }
    }
    out.retain(|n| !n.trim().is_empty());
    out.sort();
    out.dedup();
    out
}

/// The names of the pack's rules that no plain word spells, in lower case:
/// each rule as `<set>/<rule>`, each rule's identity with a `:` or an `_`,
/// and each route (a rule set that is no axis) named so. A name that is a
/// plain word (a route called `swi`) is a word of the trade as well, and
/// stays.
fn rule_names(pack: Option<&Pack>) -> Vec<String> {
    let Some(pack) = pack else {
        return Vec::new();
    };
    let coined = |n: &str| n.contains(':') || n.contains('_');
    let mut out = Vec::new();
    for set in &pack.rule_sets {
        if coined(&set.name) && !pack.axes.iter().any(|a| a.name == set.name) {
            out.push(set.name.to_lowercase());
        }
        for rule in &set.rules {
            if coined(&rule.id) {
                out.push(rule.id.to_lowercase());
            }
            out.push(format!("{}/{}", set.name, rule.id).to_lowercase());
        }
    }
    out.retain(|n| !n.trim().is_empty());
    out.sort();
    out.dedup();
    out
}

/// Whether a text names any of the names as a word of its own, in any
/// case. A hyphen or an underscore joins a word, as in a value's name
/// (`IR-TSE` names no `TSE`).
fn names_any(text: &str, names: &[String]) -> bool {
    let joins = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    let t = text.to_lowercase();
    names.iter().any(|n| {
        t.match_indices(n.as_str()).any(|(i, _)| {
            let before = t[..i].chars().next_back();
            let after = t[i + n.len()..].chars().next();
            !before.is_some_and(joins) && !after.is_some_and(joins)
        })
    })
}

/// The reason of the value filled in on an axis. The value the stack holds
/// has its decision's reason, marked where the pack's default gave it; a
/// planted one the decision's facts and words, a sentence where the
/// decision has one (that of the deciding set's first rule that sets the
/// planted value), its meaning and no one's words; any other only its
/// meaning. Only the value the stack holds, never a planted one, is marked.
fn filled(
    pack: Option<&Pack>,
    axis: &str,
    value: Value,
    values: &[String],
    held: &Decision,
    plant: bool,
) -> Reason {
    let (means, means_whole) = meaning(pack, axis, values);
    if plant {
        return Reason {
            value,
            facts: held.facts.clone(),
            words: held.words.clone(),
            rule: match (pack, held.rule_set.as_deref()) {
                (Some(p), Some(set)) => why_setting(p, set, axis, values),
                _ => None,
            },
            means,
            means_whole,
            said: None,
            default: false,
        };
    }
    if values == held.values {
        return Reason {
            value,
            facts: held.facts.clone(),
            words: held.words.clone(),
            rule: held.rule.clone(),
            means,
            means_whole,
            said: held.said.clone(),
            default: held.default,
        };
    }
    Reason {
        value,
        facts: Vec::new(),
        words: Vec::new(),
        rule: None,
        means,
        means_whole,
        said: None,
        default: false,
    }
}

/// The reason of one side of an A/B axis: the value the stack holds has
/// its decision's reason, marked where the pack's default gave it, any
/// other the words of whoever gave it and no mark; each its meaning, and a
/// side no one gave words for its meaning alone.
fn candidate(
    pack: Option<&Pack>,
    axis: &str,
    value: Value,
    values: &[String],
    held: &Decision,
    own: Option<String>,
) -> Reason {
    let (means, means_whole) = meaning(pack, axis, values);
    if values == held.values {
        return Reason {
            value,
            facts: held.facts.clone(),
            words: held.words.clone(),
            rule: held.rule.clone(),
            means,
            means_whole,
            said: own.or_else(|| held.said.clone()),
            default: held.default,
        };
    }
    Reason {
        value,
        facts: Vec::new(),
        words: Vec::new(),
        rule: None,
        means,
        means_whole,
        said: own,
        default: false,
    }
}

/// Each axis's decision on the stack, from its evidence line. A rule's
/// sentence is taken only where the served pack is the one that judged the
/// stack, whose sentences are then the ones that decided. Its words are
/// spelled by the served pack's folds where it is the pack that judged the
/// stack, in any version: another pack's folds did not match them.
fn decisions(store: &mut Store, it: &Item<'_>) -> Result<BTreeMap<String, Decision>, Reply> {
    let mut out = BTreeMap::new();
    let Some((doc, in_force)) = crate::reader::evidence(store, it.stack, it.pack, it.quasi)? else {
        return Ok(out);
    };
    let judged = it.pack.is_some_and(|p| {
        doc["pack"].as_str() == Some(p.name.as_str())
            && doc["version"].as_str() == Some(p.version.to_string().as_str())
    });
    let spelling = Spelling {
        pack: it
            .pack
            .filter(|p| doc["pack"].as_str() == Some(p.name.as_str())),
        texts: it.texts,
        maker: it.maker,
    };
    for e in doc["axes"].as_array().into_iter().flatten() {
        let Some(axis) = e["axis"].as_str() else {
            continue;
        };
        let mut decision = decision_of(
            e,
            &in_force,
            it.pack.filter(|_| judged),
            it.file_hidden,
            spelling,
        );
        let set_by = &e["set_by"];
        decision.said = match set_by["decision"].as_i64() {
            Some(id) if it.quasi && !it.file_hidden && set_by["kind"] == "person" => {
                typed_why(store, id)?
            }
            _ => None,
        };
        out.insert(axis.to_string(), decision);
    }
    Ok(out)
}

/// One axis's decision from its entry on the evidence line, but for anyone's
/// own words, which the registry holds: the values in force; where a rule
/// gave them ([`giver`]), its facts and its words as the file's text writes
/// them ([`as_written`]), none of either on a campaign that hides the file,
/// and its `why` from `judged`, the served pack where it is the one that
/// judged the stack; where the pack's default gave them, the mark and
/// nothing else.
fn decision_of(
    e: &Value,
    in_force: &BTreeMap<String, bool>,
    judged: Option<&Pack>,
    file_hidden: bool,
    spelling: Spelling<'_>,
) -> Decision {
    let d = &e["decided"];
    let gave = giver(e, in_force);
    // a rule gave the value in force; the pack's default is no rule
    let by_rule = gave == Giver::Rule;
    let (words, facts) = if by_rule && !file_hidden {
        let (words, facts) = crate::ab::reason_parts(d);
        let facts = facts
            .into_iter()
            .map(|f| json!({"key": f.key, "name": f.name, "value": f.value}))
            .collect();
        (as_written(words, spelling), facts)
    } else {
        (Vec::new(), Vec::new())
    };
    let (rule, rule_set) = match (judged, d["rule_set"].as_str(), d["rule"].as_str()) {
        (Some(p), Some(set), Some(rule)) if by_rule => match why_of(p, set, rule) {
            Some(why) => (Some(why), Some(set.to_string())),
            None => (None, None),
        },
        _ => (None, None),
    };
    Decision {
        values: sorted(ids_of(&e["value"])),
        words,
        facts,
        rule,
        rule_set,
        said: None,
        default: gave == Giver::PackDefault,
    }
}

/// The words a deciding clause matched as the file's own text writes them
/// (record 58 P1, amended 2026-12-12): each as every run of the text this
/// response sends that the pack folds into it writes it
/// ([`nils_pack::words::as_written`]), in order, each once (in any case,
/// [`nils_pack::words::same_writing`]); as the pack
/// writes it where no run does, and every word so where the response sends
/// no text of the file or no pack that judged the stack is served. The one
/// place a reason's words are spelled, on the decision: the value the stack
/// holds, a planted value (which borrows them) and the side of an A/B axis
/// the stack holds all carry the decision's, so they never differ.
fn as_written(words: Vec<String>, spelling: Spelling<'_>) -> Vec<String> {
    let (Some(pack), Some(texts)) = (spelling.pack, spelling.texts) else {
        return words;
    };
    let texts: Vec<(&str, &str)> = texts
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|t| (k.as_str(), t)))
        .collect();
    let mut out: Vec<String> = Vec::new();
    for word in &words {
        for w in nils_pack::words::as_written(pack, word, &texts, spelling.maker) {
            if !out.iter().any(|o| nils_pack::words::same_writing(o, &w)) {
                out.push(w);
            }
        }
    }
    out
}

/// A person's own words on a decision: its `why` where the person gave it
/// (a review's decision), none where the engine wrote the line, which a
/// campaign's close does (it names who adjudicated) and an import does (it
/// names who imported, and keeps the import's version as the author's). A
/// model's proposal a person accepted or corrected on the proposals page
/// keeps the engine's line, which names the model, with the person's note
/// after it: the note alone is theirs ([`note_after_proposal`]).
fn typed_why(store: &mut Store, decision: i64) -> Result<Option<String>, Reply> {
    let sql = format!(
        "SELECT why, campaign_id, author_version FROM {} WHERE id = {}",
        store.qualified("decision"),
        store.dialect().param(1, Type::Int)
    );
    let Some(r) = store.query_opt(&sql, &[Param::Int(decision)])? else {
        return Ok(None);
    };
    if r.opt_int(1)?.is_some() || r.opt_text(2)?.is_some() {
        return Ok(None);
    }
    let Some(why) = r.opt_text(0)?.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    Ok(match note_after_proposal(why) {
        Some(note) => note.map(str::to_string),
        None => Some(why.to_string()),
    })
}

/// Where a decision's `why` is the line the proposals page writes for a
/// model's proposal a person accepted or corrected (`accepted
/// <name>@<version>'s <value> at <p> (run <n>)...`, `corrected ... to
/// <value>...`), the person's note it ends with after `: `, or none; not
/// such a line, None.
fn note_after_proposal(why: &str) -> Option<Option<&str>> {
    let rest = why
        .strip_prefix("accepted ")
        .or_else(|| why.strip_prefix("corrected "))?;
    let (model, _) = rest.split_once("'s ")?;
    if !model.contains('@') || model.contains(char::is_whitespace) {
        return None;
    }
    Some(
        rest.split_once(": ")
            .map(|(_, note)| note.trim())
            .filter(|n| !n.is_empty()),
    )
}

/// The words of whoever gave a side, at detail quasi or above: the
/// reasons a suggestion brought in carries for the axis, the latest first,
/// else, for a side a rater of an audit gave, the reasons that rater kept
/// with their answer, found through the draw the campaign settles (the
/// draw's raters' campaign, the stack's answer whose value on the axis the
/// side holds, one that holds the side whole first).
fn own_words(
    store: &mut Store,
    it: &Item<'_>,
    side: &Side,
    axis: &str,
    values: &[String],
    raters: &mut Option<Vec<(Joint, Answer)>>,
) -> Result<Option<String>, Reply> {
    if !it.quasi || it.file_hidden {
        return Ok(None);
    }
    if let Some(t) = side
        .1
        .iter()
        .find_map(|s| s.reasons.as_ref().and_then(|r| text_of(&r[axis])))
    {
        return Ok(Some(t));
    }
    let by_rater = side
        .1
        .iter()
        .any(|s| s.source.as_deref() == Some(nils_registry::audit_draw::RATER_SOURCE));
    if !by_rater {
        return Ok(None);
    }
    if raters.is_none() {
        *raters = Some(raters_answers(store, it.campaign.id, it.stack)?);
    }
    let mut fitting: Vec<&(Joint, Answer)> = raters
        .iter()
        .flatten()
        .filter(|(j, _)| values_on(j, axis) == values)
        .collect();
    fitting.sort_by_key(|(_, a)| (a.value.as_deref() != Some(side.0.as_str()), a.id));
    Ok(fitting
        .iter()
        .find_map(|(_, a)| a.reasons.as_ref().and_then(|r| text_of(&r[axis]))))
}

/// The raters' answers now on a stack in the raters' campaign of the draw
/// a verify campaign settles, each rater's latest and never an
/// adjudicator's, as the draw reads them
/// (`nils_registry::audit_draw::raters_answers`), each read against that
/// campaign's question; none where the campaign settles no draw.
fn raters_answers(
    store: &mut Store,
    campaign: i64,
    stack: i64,
) -> Result<Vec<(Joint, Answer)>, Reply> {
    let Some(raters) =
        nils_registry::audit_draw::of_settle(store, campaign)?.and_then(|d| d.campaign_id)
    else {
        return Ok(Vec::new());
    };
    let Some(c) = campaign::get(store, raters).map_err(campaign_err)? else {
        return Ok(Vec::new());
    };
    let q = c.question().map_err(campaign_err)?;
    let mut latest: std::collections::BTreeMap<String, Answer> = std::collections::BTreeMap::new();
    for a in campaign::current_answers_on_stack(store, raters, stack).map_err(campaign_err)? {
        if a.role == "rater" {
            latest.insert(a.principal.clone(), a);
        }
    }
    Ok(latest
        .into_values()
        .map(|a| (joint(&q, a.value.as_deref().unwrap_or_default()), a))
        .collect())
}

/// A value of the question read per axis: an axes answer's joint, an axis
/// answer's value on its axis.
fn joint(question: &Question, text: &str) -> Joint {
    match question {
        Question::Axis { axis, .. } => {
            let mut j = Joint::new();
            j.insert(
                axis.clone(),
                text.split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
                    .collect(),
            );
            j
        }
        Question::Axes {
            axes, constraints, ..
        } => campaign::stored_joint_of(axes, constraints, text).unwrap_or_else(|_| {
            // a question of one axis may carry the axis's value bare
            let mut j = Joint::new();
            if let [axis] = axes.as_slice()
                && !text.trim_start().starts_with('{')
            {
                j.insert(
                    axis.clone(),
                    text.split(',')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_string)
                        .collect(),
                );
            }
            j
        }),
        _ => Joint::new(),
    }
}

fn values_on(j: &Joint, axis: &str) -> Vec<String> {
    sorted(j.get(axis).cloned().unwrap_or_default())
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v.dedup();
    v
}

/// The value on an axis as an answer sends it, and as the item's proposal
/// and its A and B show it: an axes answer's value on the axis, an axis
/// answer's text.
fn value_of(question: &Question, text: &str, axis: &str, values: &[String]) -> Value {
    match question {
        Question::Axes { constraints, .. } => serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|v| v.get(axis).cloned())
            .unwrap_or_else(|| {
                let multi = constraints["multi"]
                    .as_array()
                    .is_some_and(|m| m.iter().any(|a| a == axis));
                match values {
                    _ if multi => json!(values),
                    [] => Value::Null,
                    [one] => json!(one),
                    many => json!(many.join(",")),
                }
            }),
        _ => {
            let t = text.trim();
            if t.is_empty() { Value::Null } else { json!(t) }
        }
    }
}

/// The identities an evidence line's value holds.
fn ids_of(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => vec![s.trim().to_string()],
        Value::Array(l) => l
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
            .collect(),
        _ => Vec::new(),
    }
}

/// A text that says something, trimmed.
fn text_of(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// A rule's `why`, by its rule set and its id, where it has one.
fn why_of(pack: &Pack, set: &str, rule: &str) -> Option<String> {
    pack.rule_sets
        .iter()
        .find(|s| s.name == set)?
        .rules
        .iter()
        .find(|r| r.id == rule)?
        .why
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .map(str::to_string)
}

/// The `why` of the first rule of a rule set, in the set's order, that sets
/// any of the values on the axis and has one: what a planted value is argued
/// by, from the set whose rule decided the stack's own value on the axis, so
/// the planted reason is made as the true one was; none where no rule of the
/// set does, or the set is no rules file's (a built-in table, a vote).
fn why_setting(pack: &Pack, set: &str, axis: &str, values: &[String]) -> Option<String> {
    let a = pack.axes.iter().position(|x| x.name == axis)?;
    let wanted: Vec<usize> = values
        .iter()
        .filter_map(|v| pack.axes[a].values.iter().position(|x| x.id == *v))
        .collect();
    if wanted.is_empty() {
        return None;
    }
    let set = pack.rule_sets.iter().find(|s| s.name == set)?;
    set.rules.iter().find_map(|rule| {
        let why = rule
            .why
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty())?;
        sets_any(set, rule, a, &wanted).then(|| why.to_string())
    })
}

/// Whether a rule of a set can set any of the wanted values (by position)
/// on the axis (by position), as a fixed value or through one of the set's
/// derivations.
fn sets_any(
    set: &nils_pack::rules::RuleSet,
    rule: &nils_pack::rules::Rule,
    axis: usize,
    wanted: &[usize],
) -> bool {
    rule.sets
        .iter()
        .filter(|s| s.axis == axis)
        .flat_map(|s| &s.values)
        .any(|v| match v.value {
            Which::Fixed(i) => wanted.contains(&i),
            Which::Derived(d) => set
                .derives
                .get(d)
                .is_some_and(|x| x.cases.iter().any(|c| wanted.contains(&c.value))),
            Which::Nothing => false,
        })
}

/// What the values mean, from the served pack (`nils_pack::legal::meaning`:
/// a value's description, else its terms, else its label): the first
/// sentence, and the whole where it is longer, else null. Several values
/// are each named before their meaning; a value the pack does not have
/// means its own name, and no value says so.
fn meaning(pack: Option<&Pack>, axis: &str, values: &[String]) -> (String, Option<String>) {
    if values.is_empty() {
        return (NO_VALUE.to_string(), None);
    }
    let of = |v: &str| -> String {
        pack.and_then(|p| p.axes.iter().find(|a| a.name == axis))
            .and_then(|a| {
                a.values
                    .iter()
                    .find(|x| x.id == v)
                    .or_else(|| a.values.iter().find(|x| x.label == v))
            })
            .map(|x| nils_pack::legal::meaning(x).0.trim().to_string())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| v.to_string())
    };
    let (means, whole) = match values {
        [one] => {
            let whole = of(one);
            (first_sentence(&whole).to_string(), whole)
        }
        many => {
            let parts: Vec<(String, String)> = many
                .iter()
                .map(|v| {
                    let whole = of(v);
                    (
                        format!("{v}: {}", first_sentence(&whole)),
                        format!("{v}: {whole}"),
                    )
                })
                .collect();
            (
                parts
                    .iter()
                    .map(|(f, _)| f.as_str())
                    .collect::<Vec<_>>()
                    .join("; "),
                parts
                    .iter()
                    .map(|(_, w)| w.as_str())
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        }
    };
    let whole = (whole != means).then_some(whole);
    (means, whole)
}

/// The first sentence of a text: up to the first full stop, question mark
/// or exclamation mark outside brackets that a space or the end follows,
/// an abbreviation's stop not counted; the whole text where there is none.
fn first_sentence(text: &str) -> &str {
    const ABBREVIATIONS: [&str; 4] = ["e.g", "i.e", "vs", "cf"];
    let text = text.trim();
    let mut depth = 0i32;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            '.' | '!' | '?' if depth <= 0 => {
                let ends = chars.peek().is_none_or(|(_, n)| n.is_whitespace());
                let word = text[..i].rsplit(char::is_whitespace).next().unwrap_or("");
                if ends && !ABBREVIATIONS.contains(&word.to_lowercase().as_str()) {
                    return &text[..i + c.len_utf8()];
                }
            }
            _ => {}
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_sentence_ends_at_a_stop_outside_brackets() {
        assert_eq!(
            first_sentence("A spin echo (fast, e.g. TSE). Its images are working scans."),
            "A spin echo (fast, e.g. TSE)."
        );
        assert_eq!(
            first_sentence("a weighting word decided the base"),
            "a weighting word decided the base"
        );
        assert_eq!(
            first_sentence("Read at 1.5 T, e.g. on a scanner. Then more."),
            "Read at 1.5 T, e.g. on a scanner."
        );
        assert_eq!(first_sentence("  One sentence.  "), "One sentence.");
    }

    #[test]
    fn the_pack_s_coined_rule_names_are_named_and_its_plain_words_are_not() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs/mri");
        let pack = nils_pack::load(&dir, None).expect("the MRI pack loads");
        let names = rule_names(Some(&pack));
        let set = pack
            .rule_sets
            .iter()
            .find(|s| {
                s.rules
                    .iter()
                    .any(|r| r.id.contains('_') || r.id.contains(':'))
            })
            .expect("a rule with a coined name");
        let rule = set
            .rules
            .iter()
            .find(|r| r.id.contains('_') || r.id.contains(':'))
            .unwrap();
        let said = format!("as {} has it", rule.id.to_uppercase());
        assert!(names_any(&said, &names), "{said}");
        let said = format!("{}/{} fired", set.name, set.rules[0].id);
        assert!(names_any(&said, &names), "{said}");
        // the words of the trade a route may be named after stay words
        for word in ["an SWI phase image", "a long echo time, read on the images"] {
            assert!(!names_any(word, &names), "{word}");
        }
        assert!(rule_names(None).is_empty());
    }

    #[test]
    fn a_proposal_s_line_keeps_only_the_person_s_note() {
        assert_eq!(
            note_after_proposal("accepted bp-head@1's neck at 0.812 (run 222)"),
            Some(None)
        );
        assert_eq!(
            note_after_proposal(
                "accepted bp-head@1's neck at 0.812 (run 222); band at or above 0.800 for run 222: the coil"
            ),
            Some(Some("the coil"))
        );
        assert_eq!(
            note_after_proposal("corrected s1@3's TSE at 0.640 (run 7) to MPRAGE: the inversion"),
            Some(Some("the inversion"))
        );
        assert_eq!(
            note_after_proposal("a long echo time, read on the images"),
            None
        );
        assert_eq!(note_after_proposal("accepted it: the TE is long"), None);
        assert_eq!(
            note_after_proposal("accepted the model's value: long TE"),
            None
        );
    }

    #[test]
    fn a_value_is_named_as_a_word_of_its_own_in_any_case() {
        let names = names_of(None, "technique", "MPRAGE");
        assert!(names_any("the MPRAGE technique implies a T1w base", &names));
        assert!(names_any("an mprage, read by its inversion", &names));
        assert!(!names_any("an MP2RAGE or an MPRAGEX", &names));
        let names = names_of(None, "technique", "TSE");
        assert!(names_any("a TSE, or a fast spin echo", &names));
        assert!(!names_any("an IR-TSE readout", &names));
        assert!(!names_any("a TSEX", &names));
    }

    #[test]
    fn a_meaning_is_its_first_sentence_and_the_whole_only_where_longer() {
        assert_eq!(
            meaning(None, "base", &["T1w".to_string()]),
            ("T1w".to_string(), None)
        );
        assert_eq!(meaning(None, "base", &[]), (NO_VALUE.to_string(), None));
        let (means, whole) = meaning(None, "modifier", &["FS".to_string(), "MT".to_string()]);
        assert_eq!(means, "FS: FS; MT: MT");
        assert_eq!(whole, None);
    }

    #[test]
    fn a_reason_has_the_same_parts_in_the_same_order_whatever_it_stands_for() {
        let keys = |r: &Reason| -> Vec<String> {
            r.as_json().as_object().unwrap().keys().cloned().collect()
        };
        let empty = Reason {
            value: Value::Null,
            facts: Vec::new(),
            words: Vec::new(),
            rule: None,
            means: NO_VALUE.to_string(),
            means_whole: None,
            said: None,
            default: false,
        };
        let full = Reason {
            value: json!("T1w"),
            facts: vec![json!({"key": "echo_time", "name": "TE", "value": "9"})],
            words: vec!["t1".to_string()],
            rule: Some("a short echo".to_string()),
            means: "T1-weighted.".to_string(),
            means_whole: Some("T1-weighted. More.".to_string()),
            said: Some("short TE".to_string()),
            default: true,
        };
        assert_eq!(keys(&empty), keys(&full));
        assert_eq!(
            keys(&full),
            [
                "value",
                "facts",
                "words",
                "rule",
                "means",
                "means_whole",
                "said",
                "default"
            ]
        );
    }

    /// The MRI pack, as a door serves it.
    fn mri() -> Pack {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs/mri");
        nils_pack::load(&dir, None).expect("the MRI pack loads")
    }

    /// An axis's entry on an evidence line, decided as given, and whether
    /// what it names as deciding gave the value in force.
    fn line(
        axis: &str,
        value: &str,
        decided: Value,
        gave_it: bool,
    ) -> (Value, BTreeMap<String, bool>) {
        (
            json!({"axis": axis, "value": value, "decided": decided, "set_by": {"kind": "rule"}}),
            BTreeMap::from([(axis.to_string(), gave_it)]),
        )
    }

    /// The pack's default deciding an axis, as the evidence line names it:
    /// the axis's own set, a rule of no file. It carries a fact and words
    /// here so that leaving them out is the test's doing.
    fn by_the_default(axis: &str) -> Value {
        json!({"rule_set": axis, "rule": "default", "tier": "default", "source": "default",
               "header": {"echo_time": 100}, "matched": "t2 flair"})
    }

    fn one(v: &str) -> Vec<String> {
        vec![v.to_string()]
    }

    #[test]
    fn the_value_the_pack_s_default_gave_is_marked_and_has_no_facts_words_or_sentence() {
        let pack = mri();
        let (e, in_force) = line("provenance", "RawRecon", by_the_default("provenance"), true);
        assert_eq!(giver(&e, &in_force), Giver::PackDefault);
        let held = decision_of(&e, &in_force, Some(&pack), false, Spelling::default());
        assert!(held.default);
        let r = filled(
            Some(&pack),
            "provenance",
            json!("RawRecon"),
            &one("RawRecon"),
            &held,
            false,
        );
        assert!(r.default);
        assert!(r.facts.is_empty(), "{}", r.as_json());
        assert!(r.words.is_empty(), "{}", r.as_json());
        assert!(r.rule.is_none(), "{}", r.as_json());
        assert!(!r.means.is_empty());
        assert_eq!(r.as_json()["default"], true);
    }

    #[test]
    fn a_value_a_rule_gave_is_not_marked() {
        let pack = mri();
        let set = pack
            .rule_sets
            .iter()
            .find(|s| s.name == "base")
            .expect("the base rules");
        let rule = set
            .rules
            .iter()
            .find(|r| r.why.as_deref().is_some_and(|w| !w.trim().is_empty()))
            .expect("a base rule with a sentence");
        let (e, in_force) = line(
            "base",
            "T2w",
            json!({"rule_set": "base", "rule": rule.id, "tier": "keywords", "source": "text",
                   "header": {"echo_time": 100}, "matched": "t2"}),
            true,
        );
        assert_eq!(giver(&e, &in_force), Giver::Rule);
        let held = decision_of(&e, &in_force, Some(&pack), false, Spelling::default());
        assert!(!held.default);
        let r = filled(Some(&pack), "base", json!("T2w"), &one("T2w"), &held, false);
        assert!(!r.default);
        assert_eq!(r.words, ["t2"]);
        assert_eq!(r.facts.len(), 1, "{}", r.as_json());
        assert!(r.rule.is_some(), "{}", r.as_json());
        assert_eq!(r.as_json()["default"], false);
        // the default named as deciding where a person holds another value:
        // neither the default nor a rule gave what is in force
        let (e, in_force) = line(
            "provenance",
            "SWIRecon",
            by_the_default("provenance"),
            false,
        );
        assert_eq!(giver(&e, &in_force), Giver::Neither);
        let held = decision_of(&e, &in_force, Some(&pack), false, Spelling::default());
        assert!(!held.default);
        let r = filled(
            Some(&pack),
            "provenance",
            json!("SWIRecon"),
            &one("SWIRecon"),
            &held,
            false,
        );
        assert!(!r.default);
        // nothing named as deciding
        let (e, in_force) = line("provenance", "RawRecon", Value::Null, true);
        assert_eq!(giver(&e, &in_force), Giver::Neither);
    }

    #[test]
    fn a_planted_value_and_a_side_the_stack_does_not_hold_are_not_marked() {
        let pack = mri();
        let (e, in_force) = line("provenance", "RawRecon", by_the_default("provenance"), true);
        let held = decision_of(&e, &in_force, Some(&pack), false, Spelling::default());
        assert!(held.default);
        let (raw, swi) = (one("RawRecon"), one("SWIRecon"));
        // a value planted, and any other value filled in
        for plant in [true, false] {
            let r = filled(
                Some(&pack),
                "provenance",
                json!("SWIRecon"),
                &swi,
                &held,
                plant,
            );
            assert!(!r.default, "planted {plant}: {}", r.as_json());
            assert_eq!(r.as_json()["default"], false);
        }
        // A and B: the side the stack holds is marked, the other is not
        let held_side = candidate(
            Some(&pack),
            "provenance",
            json!("RawRecon"),
            &raw,
            &held,
            None,
        );
        assert!(held_side.default);
        let other = candidate(
            Some(&pack),
            "provenance",
            json!("SWIRecon"),
            &swi,
            &held,
            Some("a phase image".to_string()),
        );
        assert!(!other.default, "{}", other.as_json());
        assert_eq!(other.as_json()["default"], false);
    }

    /// The file's text as a response sends it in `texts`.
    fn sent(pairs: &[(&str, &str)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect()
    }

    #[test]
    fn a_planted_value_carries_the_held_value_s_words_as_the_file_writes_them() {
        let pack = mri();
        let (e, in_force) = line(
            "base",
            "T2w",
            json!({"rule_set": "base", "rule": "keywords:T2w", "tier": "keywords",
                   "source": "text", "header": {"echo_time": 100}, "matched": "t2w"}),
            true,
        );
        let texts = sent(&[
            ("series_description", "Demo T2 TSE cor"),
            ("protocol_name", "demo_t2w_tse"),
            ("image_type", "ORIGINAL\\PRIMARY\\T2"),
        ]);
        let spelling = Spelling {
            pack: Some(&pack),
            texts: Some(&texts),
            maker: "SIEMENS",
        };
        let held = decision_of(&e, &in_force, Some(&pack), false, spelling);
        assert_eq!(held.words, ["T2", "t2w"]);
        let (t2, pd) = (one("T2w"), one("PDw"));
        let shown = filled(Some(&pack), "base", json!("T2w"), &t2, &held, false);
        let planted = filled(Some(&pack), "base", json!("PDw"), &pd, &held, true);
        let side = candidate(Some(&pack), "base", json!("T2w"), &t2, &held, None);
        assert_eq!(shown.words, ["T2", "t2w"]);
        for r in [&planted, &side] {
            assert_eq!(r.words, shown.words, "{}", r.as_json());
            assert_eq!(r.facts, shown.facts, "{}", r.as_json());
        }
        assert_eq!(planted.as_json()["words"], json!(["T2", "t2w"]));
        // no text sent, or no pack that judged the stack served: the words
        // as the pack writes them, planted or not
        for spelling in [
            Spelling {
                texts: None,
                ..spelling
            },
            Spelling {
                pack: None,
                ..spelling
            },
            Spelling::default(),
        ] {
            let held = decision_of(&e, &in_force, Some(&pack), false, spelling);
            assert_eq!(held.words, ["t2w"]);
            let planted = filled(Some(&pack), "base", json!("PDw"), &pd, &held, true);
            assert_eq!(planted.words, held.words);
        }
        // a campaign that shows the pictures alone: no word at all
        let held = decision_of(&e, &in_force, Some(&pack), true, spelling);
        assert!(held.words.is_empty());
        let planted = filled(Some(&pack), "base", json!("PDw"), &pd, &held, true);
        assert!(planted.words.is_empty());
    }

    #[test]
    fn a_planted_value_is_argued_by_the_deciding_set_s_own_rules_alone() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs/mri");
        let pack = nils_pack::load(&dir, None).expect("the MRI pack loads");
        let mut checked = 0;
        let mut seen = std::collections::BTreeSet::new();
        for set in pack
            .rule_sets
            .iter()
            .filter(|s| seen.insert(s.name.clone()))
        {
            for (a, axis) in pack.axes.iter().enumerate() {
                for (i, v) in axis.values.iter().enumerate() {
                    let first = set.rules.iter().find_map(|r| {
                        r.why
                            .as_deref()
                            .map(str::trim)
                            .filter(|w| !w.is_empty() && sets_any(set, r, a, &[i]))
                            .map(str::to_string)
                    });
                    let got =
                        why_setting(&pack, &set.name, &axis.name, std::slice::from_ref(&v.id));
                    assert_eq!(got, first, "{}: {} {}", set.name, axis.name, v.id);
                    checked += usize::from(first.is_some());
                }
            }
        }
        assert!(checked > 0, "some value is argued by a rule of its set");
        // a decision no rules file made (a built-in table, a vote) argues
        // no planted value
        let none = why_setting(&pack, "no-such-set", "technique", &["TSE".to_string()]);
        assert_eq!(none, None);
    }
}
