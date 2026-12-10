// SPDX-License-Identifier: AGPL-3.0-only

//! `nils serve` (Wave 4a §11.1): the one door. One route per operation,
//! resource-shaped, versioned under `/api`; a POST that does anything heavy
//! answers 202 with a job id, and progress and results are read from the
//! job; server-sent events carry progress for display and are never the
//! execution context. What the door exposes in this wave is exactly what
//! the command line has: selection, release, handover, review, jobs,
//! custody, status, audit, and `GET /api/capabilities` with the contract
//! versions, the loaded pack versions and the registry epoch (C26).
//!
//! The store is blocking and stays so (§13.6): the server runs it behind a
//! pool, one registry connection per handler thread. A request is handled
//! by whichever thread receives it, with that thread's registry.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, atomic::AtomicUsize, atomic::Ordering};
use std::time::{Duration, Instant};

use nils_registry::home::Home;
use nils_registry::{Registry, Store};
use tiny_http::{Header, Method, Request, Response, StatusCode};

use crate::grants::{Access, Detail, Need, Step};
use crate::intake::{self, Intake};
use crate::{Exit, ServeArgs, fail, usage};

/// The contract versions this binary speaks, read from the checked-in
/// contracts at build time so that the door and the document cannot drift.
pub(crate) const OPENAPI_VERSION: &str = include_str!("../../../../contracts/openapi/VERSION");
const REVIEW_ITEM_VERSION: &str = include_str!("../../../../contracts/review-item/VERSION");
// Wave 4c §6.7: the suite vocabulary and the MCP door, each versioned.
pub(crate) const SUITE_VERSION: &str = include_str!("../../../../contracts/suite/VERSION");
const MCP_VERSION: &str = include_str!("../../../../contracts/mcp/VERSION");
const PACK_CONTRACT_VERSION: &str = include_str!("../../../../contracts/pack/VERSION");
const MODEL_CONTRACT_VERSION: &str = include_str!("../../../../contracts/model/VERSION");

/// The claims an OIDC token carries that the engine reads; `grants` and
/// `detail` (the suite contract, version 2) are read from the rest.
#[derive(Debug, Clone, serde::Deserialize)]
struct Claims {
    sub: String,
    exp: u64,
    #[serde(default)]
    groups: Vec<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    preferred_username: Option<String>,
    #[serde(default)]
    name: Option<String>,
    /// RFC 8693: who is acting for the subject, when a token was exchanged.
    #[serde(default)]
    act: Option<serde_json::Value>,
    #[serde(flatten)]
    rest: HashMap<String, serde_json::Value>,
}

/// The `oidc` mode (D8): the engine validates the token against the
/// issuer's keys and its audience, takes the grants and detail it carries,
/// adds what its groups are bound to, and keeps no user table beyond a
/// cache of claims for the token's lifetime.
struct Oidc {
    /// Wave 4c §5.3: the issuers the engine trusts, each with its own
    /// audience and keys; a token is verified against the one it names.
    trusts: Vec<Trust>,
    groups_claim: String,
    /// group -> what `--role` binds it to: a grant, or a ladder name or
    /// `assist` as its set; a group bound twice holds both
    bindings: HashMap<String, Access>,
    /// token -> what was verified, until the token expires
    cache: std::sync::Mutex<ClaimsCache>,
    /// The floor between two fetches of one issuer's keys, in seconds.
    refetch_floor: u64,
}

type Key = (
    Option<String>,
    jsonwebtoken::DecodingKey,
    jsonwebtoken::Algorithm,
);

/// Where an issuer's keys come from: a file the deployment keeps current,
/// or the issuer's own URL, refetched on a key id the engine does not hold.
enum Jwks {
    File(PathBuf),
    Url(String),
}

/// One trusted issuer (Wave 4c §5.3).
struct Trust {
    issuer: String,
    audience: String,
    /// The issuer's host, which is the node half of the principal.
    node: String,
    /// Whether a subject that already holds `@` is the principal as it
    /// stands: the desk's own entry, which qualifies its subjects itself.
    /// Any other entry qualifies every subject by its host, so a provider
    /// whose subjects are mail addresses keeps its people's principals, and
    /// no issuer names a principal under another issuer's host.
    keep_subject: bool,
    jwks: Jwks,
    keys: std::sync::Mutex<Vec<Key>>,
    fetched: std::sync::Mutex<Instant>,
}

/// How long the engine waits between asking an issuer for keys it holds
/// none of. Short, so the first token after the issuer comes up is
/// verified; not nothing, so an issuer that stays down does not cost every
/// request a fetch of its own. Longer than a fetch can take, so two are
/// never in flight at once.
const EMPTY_FLOOR: u64 = 5;

impl Trust {
    /// Fetch the keys again, when they come from a URL and the floor has
    /// passed; true when the key list was replaced.
    ///
    /// The floor drops to `EMPTY_FLOOR` while the engine holds no key at
    /// all. That is the state it starts in when its issuer was not up yet,
    /// and waiting out a minute there would refuse every token meanwhile.
    /// It drops rather than goes, because an issuer that stays down would
    /// otherwise cost every request a fetch of its own.
    fn refetch(&self, floor: u64) -> bool {
        let Jwks::Url(_) = &self.jwks else {
            return false;
        };
        let floor = if self.keys.lock().map(|k| k.is_empty()).unwrap_or(false) {
            floor.min(EMPTY_FLOOR)
        } else {
            floor
        };
        let mut fetched = match self.fetched.lock() {
            Ok(f) => f,
            Err(_) => return false,
        };
        if fetched.elapsed().as_secs() < floor {
            return false;
        }
        // Stamped before the fetch and unlocked before it too, so that a
        // request arriving while an issuer is being asked reads the stamp
        // and is refused at once, rather than queueing behind the network.
        *fetched = Instant::now();
        drop(fetched);
        match load_jwks(&self.jwks) {
            Ok(keys) => {
                if let Ok(mut held) = self.keys.lock() {
                    *held = keys;
                }
                true
            }
            Err(e) => {
                eprintln!(
                    "nils serve: the keys of {} could not be refetched: {e}",
                    self.issuer
                );
                false
            }
        }
    }
}

/// The keys of a JWKS document, from a file or a URL; a shared secret is
/// skipped, because the engine holds no secrets.
fn load_jwks(jwks: &Jwks) -> Result<Vec<Key>, String> {
    let (text, name) = match jwks {
        Jwks::File(path) => (
            std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?,
            path.display().to_string(),
        ),
        Jwks::Url(url) => {
            // Bounded on purpose. This runs on a request handler when the
            // engine holds no key of an issuer, and an issuer that is down
            // must cost that request a moment, not the connect timeout of
            // whatever the default happens to be.
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_connect(Some(std::time::Duration::from_secs(2)))
                .timeout_global(Some(std::time::Duration::from_secs(4)))
                .build()
                .into();
            let mut response = agent.get(url).call().map_err(|e| format!("{url}: {e}"))?;
            (
                response
                    .body_mut()
                    .read_to_string()
                    .map_err(|e| format!("{url}: {e}"))?,
                url.clone(),
            )
        }
    };
    let set: jsonwebtoken::jwk::JwkSet =
        serde_json::from_str(&text).map_err(|e| format!("{name}: not a JWKS document: {e}"))?;
    let mut keys = Vec::new();
    for jwk in &set.keys {
        let Ok(key) = jsonwebtoken::DecodingKey::from_jwk(jwk) else {
            continue;
        };
        let algorithm = match &jwk.algorithm {
            jsonwebtoken::jwk::AlgorithmParameters::RSA(_) => jsonwebtoken::Algorithm::RS256,
            jsonwebtoken::jwk::AlgorithmParameters::EllipticCurve(_) => {
                jsonwebtoken::Algorithm::ES256
            }
            jsonwebtoken::jwk::AlgorithmParameters::OctetKeyPair(_) => {
                jsonwebtoken::Algorithm::EdDSA
            }
            // A shared secret is not OIDC: the engine holds no secrets.
            _ => continue,
        };
        keys.push((jwk.common.key_id.clone(), key, algorithm));
    }
    if keys.is_empty() {
        return Err(format!("{name}: no RSA, EC or EdDSA key to verify with"));
    }
    Ok(keys)
}

/// What the engine keeps of a token it verified, until the token expires:
/// the principal, the grants and detail, and (Wave 4c §5.9) the display
/// name and mail beside the subject, which are listed in custody and are
/// never a key.
#[derive(Clone)]
struct Known {
    principal: String,
    access: Access,
    exp: u64,
    display: Option<String>,
    /// Record 58 P1: the account's name the token carried (`name`), as
    /// the desk's issuer mints the display name a site gave the account.
    name: Option<String>,
    email: Option<String>,
    /// The `act` claim's subject, when the token was exchanged.
    act: Option<String>,
    /// The registered model the actor runs, when the issuer bound one into
    /// the `act` claim (`act.model`: an id, a digest or `name@version`).
    act_model: Option<String>,
}
type ClaimsCache = HashMap<String, Known>;

/// Who a request is from.
enum Auth {
    /// The local user, as the command line would record it.
    Off,
    /// A bearer token names the caller and what it holds.
    Token(HashMap<String, (String, Access)>),
    /// An OIDC token names the caller, and its grants, detail and groups say
    /// what they may do.
    Oidc(Box<Oidc>),
}

/// A caller: who, what they hold, and how much of a record they see.
pub(crate) struct Caller {
    pub(crate) principal: String,
    pub(crate) access: Access,
    /// Wave 4c §5.9: the display name and mail the token carried, kept
    /// beside the subject and never a key.
    pub(crate) display: Option<String>,
    /// Record 58 P1 (Wave 7b spec §12.5): the account's name the token
    /// carried (`name`), which Results and Pace show a reader by.
    pub(crate) name: Option<String>,
    pub(crate) email: Option<String>,
    /// Wave 4c §5.5: who acts for the principal on this call; absent is
    /// its own value.
    pub(crate) actor: serde_json::Value,
    /// Wave 4c §5.5: the downgrade only ceiling the call named, if any.
    pub(crate) ceiling: Option<Step>,
    /// Wave 4c §6.3: the `Idempotency-Key` the call carried, if any.
    pub(crate) idempotency_key: Option<String>,
}

impl Caller {
    /// Record 48, D1 of the move: this caller as the engine itself reads a
    /// selection's keys for it, with the certificate's grant beside its
    /// own. Never answers the caller; only a freeze uses it.
    pub(crate) fn reading_sealed(&self) -> Caller {
        let mut access = self.access.clone();
        access.grants.insert(crate::grants::UNSEALED);
        Caller {
            principal: self.principal.clone(),
            access,
            display: self.display.clone(),
            name: self.name.clone(),
            email: self.email.clone(),
            actor: self.actor.clone(),
            ceiling: self.ceiling,
            idempotency_key: None,
        }
    }

    /// Record 58 P1: the name the caller's account goes by, as their token
    /// said it: `name`, else the display name; none from a plain token.
    pub(crate) fn account_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .or(self.display.as_deref())
            .map(str::trim)
            .filter(|n| !n.is_empty())
    }

    /// Whether the caller passes a door that needs `need` at `detail`, or
    /// the refusal, which names what was needed. A caller that holds no
    /// grant is refused at every door, whatever the door needs (Wave 4b
    /// §12.4: never defaulted to a reader).
    pub(crate) fn allowed(&self, what: &str, need: Need, detail: Detail) -> Result<(), Reply> {
        let principal = &self.principal;
        if self.access.is_empty() {
            return Err(Reply::error(
                403,
                format!(
                    "{what}: {principal} holds no grant; an installer binds grants before a caller reads"
                ),
            ));
        }
        if !need.met(&self.access) {
            return Err(Reply::error(
                403,
                format!(
                    "{what} needs {}; {principal} holds {}",
                    need.words(),
                    self.access.list().join(", ")
                ),
            ));
        }
        if self.access.detail < detail {
            return Err(Reply::error(
                403,
                format!(
                    "{what} needs detail {}; {principal} sees {}",
                    detail.name(),
                    self.access.detail.name()
                ),
            ));
        }
        Ok(())
    }
}

impl Auth {
    fn parse(args: &ServeArgs) -> Result<Auth, Exit> {
        match args.auth.as_str() {
            "off" => Ok(Auth::Off),
            "token" => {
                let mut tokens = HashMap::new();
                let mut given: Vec<String> = args.token.clone();
                if let Ok(env) = std::env::var("NILS_TOKENS") {
                    given.extend(token_entries(&env));
                }
                for t in given {
                    let Some((token, rest)) = t.split_once('=') else {
                        return Err(usage(format!("{t} is not TOKEN=user@node[:grants]")));
                    };
                    // `user@node:reader,kvasir:see`: ladder names, which stand
                    // for their sets, and grants, added up; no suffix is
                    // everything, and an empty suffix is nothing, so its
                    // caller is refused at every door (Wave 4b §12.4)
                    let (who, access) = match rest.split_once(':') {
                        Some((who, list)) => (
                            who,
                            Access::of_list(list).map_err(|item| usage(not_a_grant(&item)))?,
                        ),
                        None => {
                            // Wave 4c §6.1: the shortest form is the widest one.
                            eprintln!(
                                "nils serve: the token for {rest} names no grants and therefore holds every grant and detail sensitive; a machine token that should hold less is written {rest}:pipelines:work,release:work"
                            );
                            (rest, Access::everything())
                        }
                    };
                    let Some(p) = nils_registry::principal::Principal::parse(who) else {
                        return Err(usage(format!("{who} is not a principal, user@node")));
                    };
                    if token.len() < 16 {
                        return Err(usage("a token is at least 16 characters"));
                    }
                    tokens.insert(token.to_string(), (p.to_string(), access));
                }
                if tokens.is_empty() {
                    return Err(usage(
                        "--auth token needs at least one --token TOKEN=user@node, or NILS_TOKENS",
                    ));
                }
                Ok(Auth::Token(tokens))
            }
            "oidc" => {
                // Wave 4c §5.3: a trust list; the three single flags of
                // Wave 4b are sugar for one entry, which keeps no subject.
                let mut specs: Vec<(String, String, Jwks, bool)> = Vec::new();
                for t in &args.oidc_trust {
                    let (mut issuer, mut audience, mut jwks) = (None, None, None);
                    let mut keep_subject = false;
                    for part in t.split(',') {
                        let Some((k, v)) = part.split_once('=') else {
                            return Err(usage(format!(
                                "{t} is not issuer=URL,audience=ID,jwks=URL[,keep_subject=true]"
                            )));
                        };
                        let v = v.trim().to_string();
                        match k.trim() {
                            "issuer" => issuer = Some(v),
                            "audience" => audience = Some(v),
                            "jwks" => {
                                jwks =
                                    Some(if v.starts_with("https://") || v.starts_with("http://") {
                                        Jwks::Url(v)
                                    } else {
                                        Jwks::File(PathBuf::from(v))
                                    })
                            }
                            "keep_subject" => {
                                keep_subject = match v.as_str() {
                                    "true" => true,
                                    "false" => false,
                                    other => {
                                        return Err(usage(format!(
                                            "keep_subject is true or false, not {other}"
                                        )));
                                    }
                                }
                            }
                            other => {
                                return Err(usage(format!(
                                    "{other} is not a part of --oidc-trust: issuer, audience, jwks, keep_subject"
                                )));
                            }
                        }
                    }
                    match (issuer, audience, jwks) {
                        (Some(i), Some(a), Some(j)) => specs.push((i, a, j, keep_subject)),
                        _ => {
                            return Err(usage(format!(
                                "{t}: --oidc-trust names issuer, audience and jwks together"
                            )));
                        }
                    }
                }
                match (&args.oidc_issuer, &args.oidc_audience, &args.oidc_jwks) {
                    (Some(i), Some(a), Some(j)) => {
                        specs.push((i.clone(), a.clone(), Jwks::File(j.clone()), false));
                    }
                    (None, None, None) => {}
                    _ => {
                        return Err(usage(
                            "--oidc-issuer, --oidc-audience and --oidc-jwks go together; or name an issuer as --oidc-trust issuer=URL,audience=ID,jwks=URL",
                        ));
                    }
                }
                if specs.is_empty() {
                    return Err(usage(
                        "--auth oidc needs an issuer: --oidc-trust issuer=URL,audience=ID,jwks=URL (repeatable), or --oidc-issuer, --oidc-audience and --oidc-jwks together",
                    ));
                }
                let mut trusts = Vec::new();
                for (issuer, audience, jwks, keep_subject) in specs {
                    // A file that cannot be read is a fault in the
                    // configuration and stops the engine here. A URL that
                    // does not answer is a matter of order: the issuer may
                    // simply not be up yet, and in a container run it often
                    // is not, so the engine starts holding no key of that
                    // issuer and fetches when the first token arrives.
                    let keys = match load_jwks(&jwks) {
                        Ok(keys) => keys,
                        Err(e) => match &jwks {
                            Jwks::File(_) => return Err(usage(e)),
                            Jwks::Url(_) => {
                                eprintln!(
                                    "nils serve: {issuer} did not answer for its keys yet ({e}); the engine starts without them and asks again when a token arrives"
                                );
                                Vec::new()
                            }
                        },
                    };
                    let node = issuer
                        .trim_start_matches("https://")
                        .trim_start_matches("http://")
                        .split('/')
                        .next()
                        .unwrap_or("issuer")
                        .to_string();
                    trusts.push(Trust {
                        issuer,
                        audience,
                        node,
                        keep_subject,
                        jwks,
                        keys: std::sync::Mutex::new(keys),
                        fetched: std::sync::Mutex::new(Instant::now()),
                    });
                }
                let mut bindings: HashMap<String, Access> = HashMap::new();
                for r in &args.role {
                    let Some((group, bound)) = r.split_once('=') else {
                        return Err(usage(format!("{r} is not GROUP=GRANT")));
                    };
                    let Some(access) = Access::named(bound.trim()) else {
                        return Err(usage(not_a_grant(bound.trim())));
                    };
                    bindings
                        .entry(group.trim().to_string())
                        .or_default()
                        .add(&access);
                }
                Ok(Auth::Oidc(Box::new(Oidc {
                    trusts,
                    groups_claim: args.oidc_groups_claim.clone(),
                    bindings,
                    cache: std::sync::Mutex::new(HashMap::new()),
                    refetch_floor: args.jwks_refetch_secs.unwrap_or(60),
                })))
            }
            other => Err(usage(format!("--auth is off, token or oidc, not {other}"))),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Auth::Off => "off",
            Auth::Token(_) => "token",
            Auth::Oidc(_) => "oidc",
        }
    }

    /// The caller of a request, or why not.
    fn caller(&self, request: &Request) -> Result<Caller, Reply> {
        let bearer = || -> Result<String, Reply> {
            let header = request
                .headers()
                .iter()
                .find(|h| h.field.equiv("Authorization"))
                .map(|h| h.value.as_str().to_string());
            let Some(value) = header else {
                return Err(Reply::error(401, "a bearer token is required"));
            };
            Ok(value
                .strip_prefix("Bearer ")
                .unwrap_or("")
                .trim()
                .to_string())
        };
        let caller = match self {
            Auth::Off => Caller {
                principal: crate::actor(),
                access: Access::everything(),
                display: None,
                name: None,
                email: None,
                actor: nils_registry::actor::absent(),
                ceiling: None,
                idempotency_key: None,
            },
            Auth::Token(tokens) => {
                let token = bearer()?;
                match tokens.get(&token) {
                    Some((p, access)) => Caller {
                        principal: p.clone(),
                        access: access.clone(),
                        display: None,
                        name: None,
                        email: None,
                        actor: nils_registry::actor::absent(),
                        ceiling: None,
                        idempotency_key: None,
                    },
                    None => return Err(Reply::error(401, "the token names nobody")),
                }
            }
            Auth::Oidc(oidc) => {
                let token = bearer()?;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let cached = oidc
                    .cache
                    .lock()
                    .ok()
                    .and_then(|c| c.get(&token).filter(|k| k.exp > now).cloned());
                let known = match cached {
                    Some(k) => k,
                    None => oidc.verify(&token, now)?,
                };
                let actor = match &known.act {
                    Some(sub) => {
                        let mut a = serde_json::json!({ "kind": "agent", "name": sub });
                        if let Some(m) = &known.act_model {
                            a["model"] = serde_json::Value::String(m.clone());
                        }
                        a
                    }
                    None => nils_registry::actor::absent(),
                };
                Caller {
                    principal: known.principal,
                    access: known.access,
                    display: known.display,
                    name: known.name,
                    email: known.email,
                    actor,
                    ceiling: None,
                    idempotency_key: None,
                }
            }
        };
        narrow(caller, request)
    }
}

/// The calls one turn of an assistant may make by default (wave 7b §18):
/// a turn that answers takes a few dozen; one past this loops.
pub(crate) const TURN_CALLS: u32 = 64;

/// The turn cap this server holds (`nils serve --turn-calls`), 0 for none.
static TURN_CAP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(TURN_CALLS);

/// The calls each turn made, by principal, conversation and turn, with
/// when the turn last called; a turn quiet for an hour is forgotten.
type Turns = std::sync::Mutex<HashMap<String, (u32, Instant)>>;
static TURNS: std::sync::OnceLock<Turns> = std::sync::OnceLock::new();

/// Counted calls since the last sweep of `TURNS`; the sweep runs every
/// `TURN_SWEEP_EVERY` calls, not on each.
static TURN_INSERTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
const TURN_SWEEP_EVERY: u32 = 256;

/// Wave 7b §18: a call of an assistant's turn past the turn cap, refused
/// with 429 and words a model reads as "answer now". A turn is what the
/// actor names (`turn`, with its `conversation`); a call that names none
/// is never counted.
fn turn_refused(caller: &Caller) -> Option<Reply> {
    let cap = TURN_CAP.load(Ordering::Relaxed);
    let turn = caller
        .actor
        .get("turn")
        .filter(|t| t.is_string() || t.is_number())?;
    if cap == 0 {
        return None;
    }
    let key = format!(
        "{}\n{}\n{}",
        caller.principal, caller.actor["conversation"], turn
    );
    let turns = TURNS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut turns = turns.lock().ok()?;
    let now = Instant::now();
    if TURN_INSERTS
        .fetch_add(1, Ordering::Relaxed)
        .is_multiple_of(TURN_SWEEP_EVERY)
    {
        turns.retain(|_, (_, at)| now.duration_since(*at) < Duration::from_secs(3600));
    }
    let entry = turns.entry(key).or_insert((0, now));
    entry.0 = entry.0.saturating_add(1);
    entry.1 = now;
    (entry.0 > cap).then(|| {
        Reply::error(
            429,
            format!(
                "this turn has made {cap} calls, the most one turn may make; answer with what the calls so far found, or say what is still unknown"
            ),
        )
    })
}

/// Wave 4c §5.5: the two headers a call may carry. `X-Nils-Ceiling` names a
/// ladder step and can only narrow: the caller keeps the grants of the
/// step's set and the assistant, and detail is lowered to the step's.
/// `X-Nils-Actor` names who acts for the principal and is recorded with the
/// ceiling inside it.
fn narrow(mut caller: Caller, request: &Request) -> Result<Caller, Reply> {
    let header = |name: &'static str| -> Option<String> {
        request
            .headers()
            .iter()
            .find(|h| h.field.equiv(name))
            .map(|h| h.value.as_str().trim().to_string())
            .filter(|v| !v.is_empty())
    };
    if let Some(actor) = header("X-Nils-Actor") {
        let value: serde_json::Value = serde_json::from_str(&actor)
            .map_err(|e| Reply::error(400, format!("X-Nils-Actor is not a JSON object: {e}")))?;
        if !value.is_object() || !value["kind"].is_string() {
            return Err(Reply::error(
                400,
                "X-Nils-Actor is a JSON object with a kind: person, agent or model",
            ));
        }
        // Record 42 S1: what the token proves the header cannot raise. A
        // token that acts for an agent (its `act` claim) may name the agent
        // or a model it runs, and never a person, nor leave the actor absent,
        // which is read as a person at a keyboard. The header cannot rename
        // the actor the claim proves, and a model is the one the issuer bound
        // into the claim (`act.model`) or none: an agent's token names no
        // model of its own choosing.
        let mut value = value;
        if let Some(proven @ ("agent" | "model")) = caller.actor["kind"].as_str() {
            let asked = value["kind"].as_str().unwrap_or("").to_string();
            let asked = asked.as_str();
            let rank = nils_registry::review::rank;
            if !matches!(asked, "agent" | "model") || rank(asked) > rank(proven) {
                return Err(Reply::error(
                    403,
                    format!(
                        "the token acts for {}; X-Nils-Actor cannot make it {}",
                        with_article(proven),
                        with_article(asked)
                    ),
                ));
            }
            let proven_name = caller.actor.get("name").and_then(|n| n.as_str());
            match (value.get("name").filter(|n| !n.is_null()), proven_name) {
                (Some(said), Some(name)) if said.as_str() != Some(name) => {
                    return Err(Reply::error(
                        403,
                        format!("the token acts as {name}; X-Nils-Actor cannot name it {said}"),
                    ));
                }
                (None, Some(name)) => value["name"] = serde_json::Value::from(name),
                _ => {}
            }
            let carried = caller.actor.get("model").filter(|m| !m.is_null()).cloned();
            let said = value.get("model").filter(|m| !m.is_null()).cloned();
            match (said, carried) {
                (Some(said), Some(carried)) if said != carried => {
                    return Err(Reply::error(
                        403,
                        format!(
                            "the token carries the model {carried}; X-Nils-Actor cannot name {said}"
                        ),
                    ));
                }
                (Some(said), None) => {
                    return Err(Reply::error(
                        403,
                        format!(
                            "the token carries no model, so X-Nils-Actor cannot name {said}; the issuer binds the model an agent runs into the act claim (act.model)"
                        ),
                    ));
                }
                (None, Some(carried)) => value["model"] = carried,
                _ => {}
            }
            if asked == "model" && value.get("model").is_none_or(|m| m.is_null()) {
                return Err(Reply::error(
                    403,
                    "the token carries no model, so it cannot act as one; the issuer binds the model an agent runs into the act claim (act.model)",
                ));
            }
        }
        caller.actor = value;
    }
    if let Some(ceiling) = header("X-Nils-Ceiling") {
        let Some(step) = Step::parse(&ceiling) else {
            return Err(Reply::error(
                400,
                format!(
                    "X-Nils-Ceiling {ceiling} is not a ladder name: reader, reviewer, operator or admin"
                ),
            ));
        };
        caller.access.narrow(step);
        caller.ceiling = Some(step);
        caller.actor["ceiling"] = serde_json::Value::String(step.name().to_string());
    }
    if let Some(key) = header("Idempotency-Key") {
        if key.len() > 256 {
            return Err(Reply::error(
                400,
                "Idempotency-Key is at most 256 characters",
            ));
        }
        caller.idempotency_key = Some(key);
    }
    // Counted last, so a call the checks above refuse is not a call of the turn.
    if let Some(refused) = turn_refused(&caller) {
        return Err(refused);
    }
    Ok(caller)
}

/// `NILS_TOKENS`: the entries `--token` takes, separated by commas. A piece
/// that holds no `=` continues the entry before it, since an entry always
/// holds one and a ladder name or a grant never does, so an entry's own list
/// survives, as in `T1=bo@lab:reader,kvasir:see`. A piece before any entry
/// stays on its own, to be refused as it was.
fn token_entries(env: &str) -> Vec<String> {
    let mut entries: Vec<String> = Vec::new();
    for piece in env.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match entries.last_mut() {
            Some(last) if !piece.contains('=') && last.contains('=') => {
                last.push(',');
                last.push_str(piece);
            }
            _ => entries.push(piece.to_string()),
        }
    }
    entries
}

/// The refusal of a name that is neither a ladder name nor a grant.
fn not_a_grant(name: &str) -> String {
    format!(
        "{name} is neither a ladder name nor a grant: reader, reviewer, operator, admin, assist, or a grant such as query:see or kvasir:work"
    )
}

impl Oidc {
    /// Verify a token against the issuer it names, refetching that
    /// issuer's keys once on a key id the engine does not hold.
    fn verify(&self, token: &str, now: u64) -> Result<Known, Reply> {
        let header = jsonwebtoken::decode_header(token)
            .map_err(|e| Reply::error(401, format!("not a token: {e}")))?;
        let mut last = String::from("no key of any trusted issuer verifies it");
        let mut found: Option<(Claims, &Trust)> = None;
        'trusts: for trust in &self.trusts {
            for attempt in 0..2 {
                let keys: Vec<Key> = match trust.keys.lock() {
                    Ok(k) => k.clone(),
                    Err(_) => break,
                };
                // An empty list holds nothing, not even a token that names
                // no key: that is the state the engine starts in when its
                // issuer was not up yet, and it is what the refetch is for.
                let holds_kid = !keys.is_empty()
                    && header
                        .kid
                        .as_ref()
                        .is_none_or(|h| keys.iter().any(|(k, _, _)| k.as_ref() == Some(h)));
                if holds_kid {
                    for (kid, key, algorithm) in &keys {
                        if let (Some(k), Some(h)) = (kid, &header.kid)
                            && k != h
                        {
                            continue;
                        }
                        let mut validation = jsonwebtoken::Validation::new(*algorithm);
                        validation.set_issuer(&[trust.issuer.as_str()]);
                        validation.set_audience(&[trust.audience.as_str()]);
                        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
                        match jsonwebtoken::decode::<Claims>(token, key, &validation) {
                            Ok(data) => {
                                found = Some((data.claims, trust));
                                break 'trusts;
                            }
                            Err(e) => last = e.to_string(),
                        }
                    }
                    break;
                }
                // A key id the engine does not hold: the issuer may have
                // rotated, so fetch once, then read the keys again.
                if attempt == 0 && trust.refetch(self.refetch_floor) {
                    continue;
                }
                last = format!(
                    "no key named {} of any trusted issuer",
                    header.kid.as_deref().unwrap_or("")
                );
                break;
            }
        }
        let Some((claims, trust)) = found else {
            return Err(Reply::error(401, format!("the token is refused: {last}")));
        };
        let oidc = self;
        {
            // The groups: the standard claim, or the one the deployment names.
            let groups: Vec<String> = if oidc.groups_claim == "groups" {
                claims.groups.clone()
            } else {
                claims
                    .rest
                    .get(&oidc.groups_claim)
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|g| g.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            // The suite contract, version 2: the grants and the detail the
            // token carries, taken as they are, and what its groups are
            // bound to, added up with the highest detail holding. Wave 4b
            // §12.4: a token left with no grant is refused at every door,
            // never defaulted to a reader.
            let access = Access::of_token(
                claims.rest.get("grants"),
                claims.rest.get("detail"),
                &groups,
                &oidc.bindings,
            );
            // The audit principal is the subject (§11.2), at the issuer's
            // node; a subject that already names its node is the principal
            // as it stands, but only from an entry that keeps subjects, as
            // the desk's own entry does.
            let principal = if trust.keep_subject && claims.sub.contains('@') {
                claims.sub.clone()
            } else {
                format!("{}@{}", claims.sub, trust.node)
            };
            let known =
                Known {
                    principal,
                    access,
                    exp: claims.exp,
                    display: claims.preferred_username.clone().or(claims.name.clone()),
                    name: claims.name.clone(),
                    email: claims.email.clone(),
                    act: claims
                        .act
                        .as_ref()
                        .and_then(|a| a.get("sub"))
                        .and_then(|s| s.as_str())
                        .map(String::from),
                    act_model: claims.act.as_ref().and_then(|a| a.get("model")).and_then(
                        |m| match m {
                            serde_json::Value::String(s) if !s.trim().is_empty() => {
                                Some(s.trim().to_string())
                            }
                            serde_json::Value::Number(n) => Some(n.to_string()),
                            _ => None,
                        },
                    ),
                };
            if let Ok(mut cache) = oidc.cache.lock() {
                cache.retain(|_, k| k.exp > now);
                cache.insert(token.to_string(), known.clone());
            }
            Ok(known)
        }
    }
}

/// What a route answers.
pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) body: serde_json::Value,
    /// Headers beside the content type: the MCP door's `WWW-Authenticate`
    /// carries the metadata a client fetches next (RFC 9728).
    pub(crate) headers: Vec<(String, String)>,
    /// A body that is not JSON, sent as it stands (a notification's empty
    /// answer).
    pub(crate) empty: bool,
    /// Wave 5 §12.7: bytes with their own content type, the instance door's
    /// tiles and renders; `body` is ignored when set.
    pub(crate) raw: Option<Box<(String, Vec<u8>)>>,
    /// Record 42 S4: a file sent as it stands, streamed from its place
    /// rather than read whole; its content type is among `headers`.
    pub(crate) file: Option<Box<std::path::PathBuf>>,
}

impl Reply {
    /// Bytes with a content type, and any headers beside it.
    pub(crate) fn raw(content_type: &str, bytes: Vec<u8>, headers: Vec<(String, String)>) -> Reply {
        Reply {
            status: 200,
            body: serde_json::Value::Null,
            headers,
            empty: false,
            raw: Some(Box::new((content_type.to_string(), bytes))),
            file: None,
        }
    }
    /// A file with a content type, streamed from where it lies.
    pub(crate) fn file(
        content_type: &str,
        path: std::path::PathBuf,
        mut headers: Vec<(String, String)>,
    ) -> Reply {
        headers.insert(0, ("Content-Type".to_string(), content_type.to_string()));
        Reply {
            status: 200,
            body: serde_json::Value::Null,
            headers,
            empty: false,
            raw: None,
            file: Some(Box::new(path)),
        }
    }
    pub(crate) fn ok(body: serde_json::Value) -> Reply {
        Reply {
            status: 200,
            body,
            headers: Vec::new(),
            empty: false,
            raw: None,
            file: None,
        }
    }
    pub(crate) fn accepted(body: serde_json::Value) -> Reply {
        Reply {
            status: 202,
            body,
            headers: Vec::new(),
            empty: false,
            raw: None,
            file: None,
        }
    }
    pub(crate) fn created(body: serde_json::Value) -> Reply {
        Reply {
            status: 201,
            body,
            headers: Vec::new(),
            empty: false,
            raw: None,
            file: None,
        }
    }
    /// An error, with its disclosure (Wave 5 section 12.6): `internal` for
    /// a 5xx, whose text names the engine's own failure; `safe` otherwise,
    /// for a message built from document, set, field and door names and
    /// counts. A message that could carry a value of a person is built
    /// with `gated` instead.
    pub(crate) fn error(status: u16, message: impl Into<String>) -> Reply {
        let disclosure = if status >= 500 { "internal" } else { "safe" };
        Reply {
            status,
            body: serde_json::json!({ "error": message.into(), "disclosure": disclosure }),
            headers: Vec::new(),
            empty: false,
            raw: None,
            file: None,
        }
    }
    /// An error whose text may carry a value of a person: a subject code,
    /// a display code, a header value, a name, a path under a source root.
    /// A desk renders it through the projection door with its audit row.
    pub(crate) fn gated(status: u16, message: impl Into<String>) -> Reply {
        Reply {
            status,
            body: serde_json::json!({ "error": message.into(), "disclosure": "gated" }),
            headers: Vec::new(),
            empty: false,
            raw: None,
            file: None,
        }
    }
    /// The same reply with one more header.
    pub(crate) fn with(mut self, name: &str, value: impl Into<String>) -> Reply {
        self.headers.push((name.to_string(), value.into()));
        self
    }
    /// A reply with no body at all: what a notification is answered with.
    pub(crate) fn nothing(status: u16) -> Reply {
        Reply {
            status,
            body: serde_json::Value::Null,
            headers: Vec::new(),
            empty: true,
            raw: None,
            file: None,
        }
    }
}

impl From<Exit> for Reply {
    fn from(e: Exit) -> Reply {
        let status = if e.code == crate::USAGE { 400 } else { 500 };
        Reply::error(status, e.message)
    }
}

impl From<nils_registry::Error> for Reply {
    fn from(e: nils_registry::Error) -> Reply {
        Reply::error(500, e.to_string())
    }
}

impl From<nils_ask::handle::HandleError> for Reply {
    fn from(e: nils_ask::handle::HandleError) -> Reply {
        Reply::error(500, e.to_string())
    }
}

/// What every handler shares.
pub(crate) struct Doors {
    pub(crate) home: Home,
    auth: Auth,
    pub(crate) pack_dir: Option<std::path::PathBuf>,
    /// The bound address, for the capabilities.
    pub(crate) node: String,
    started: Instant,
    served: AtomicUsize,
    /// Wave 4b §12.4: the ask doors' reader DSN, the caps, the pack.
    pub(crate) ask_dsn: Option<String>,
    pub(crate) ask_caps: nils_catalog::Caps,
    pub(crate) ask_pack: String,
    /// Wave 4b §12.3: the authorization servers the MCP door's metadata
    /// names (RFC 9728), and the address it is reached at, which is the
    /// resource that metadata identifies.
    pub(crate) mcp_authorization_servers: Vec<String>,
    pub(crate) bound: String,
    /// Wave 4c §6.5: the assistant installed beside this engine, if one is.
    pub(crate) assist: Option<String>,
    /// Wave 5 §10.4: the supervisor on this host, if one is.
    pub(crate) supervisor: Option<String>,
    /// Wave 4c §6.1: the cap on open event streams, and how many are open;
    /// every stream pins a worker for its life.
    pub(crate) event_streams: usize,
    streams_open: AtomicUsize,
    /// Wave 4c §6.5: the ingest locations the deployment registered, by
    /// name; a job that walks a tree names one of these, never a path.
    pub(crate) ingest_roots: std::collections::BTreeMap<String, PathBuf>,
    /// Wave 4c §6.5: where the backup job writes.
    pub(crate) backup_dir: Option<PathBuf>,
    /// Record 55, decision 6: the registry's populations the Main scans map
    /// scores a pick within a kind against, kept between asks of this
    /// server's registry until its stacks or axes change.
    pub(crate) pick_references: nils_classify::main_scans::References,
}

impl Doors {
    /// The locations `@name` names now: those the deployment gave, then
    /// every active source place by its own name, read from the registry
    /// on each call, so a dataset added while the engine runs is read by
    /// its name without a restart. A given name wins over a place's, and a
    /// place whose folder a given location already is stays that location.
    pub(crate) fn ingest_roots_now(
        &self,
        store: &mut nils_registry::store::Store,
    ) -> std::collections::BTreeMap<String, PathBuf> {
        let real =
            |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let given: Vec<PathBuf> = self.ingest_roots.values().map(|p| real(p)).collect();
        let mut roots = self.ingest_roots.clone();
        for (name, path) in crate::dataset::place_roots(store) {
            if !given.contains(&real(&path)) {
                roots.entry(name).or_insert(path);
            }
        }
        roots
    }

    /// Record 48 R2: whether a caller's principal is an identity the engine
    /// verified (a token it holds, or a trusted issuer's subject), and not
    /// the local user name `--auth off` takes.
    pub(crate) fn identity_verified(&self) -> bool {
        !matches!(self.auth, Auth::Off)
    }
}

pub fn serve(home: &Home, args: ServeArgs) -> Result<(), Exit> {
    if !home.exists() {
        return Err(usage(format!("no registry in {}", home.dir().display())));
    }
    // Wave 4c §6.1: where an assistant is installed, the ask doors run as
    // their own SELECT only role, which on Postgres is a DSN and not a
    // session setting.
    if args.assist.is_some() && args.ask_dsn.is_none() {
        let registry = crate::open(home)?;
        if format!("{:?}", registry.config().backend).to_lowercase() == "postgres" {
            return Err(usage(
                "--assist names an assistant, so the ask doors need their own SELECT only role on Postgres: pass --ask-dsn (Wave 4c section 6.1)",
            ));
        }
    }
    // 2026-10-02: the watchdog is fed from here while the engine starts,
    // and the soft limit on open files is raised to the hard one
    let watchdog = Watchdog::start();
    TURN_CAP.store(args.turn_calls, Ordering::Relaxed);
    let files = intake::raise_file_limit();
    let auth = Auth::parse(&args)?;
    // §12: a fresh install has no --pack-dir, so the packs are looked for
    // where an installer leaves them; without any, the engine still serves
    // and the doors that need a pack say so.
    let pack_dir = crate::pack_dir(home, args.pack_dir.clone()).ok();
    // the Data page's speed (2026-10-15): every pack is loaded, its corpus
    // run, before the doors open, so that no request pays for it
    // one spelling of a value in a row: the pack this engine serves is the
    // one every registry it opens writes and reads by
    crate::spelling::serve_from(pack_dir.clone(), &args.ask_pack);
    if let Some(d) = &pack_dir {
        warm_packs(d, &args.ask_pack);
    }
    let server =
        listen(&args.bind).map_err(|e| fail(format!("cannot listen on {}: {e}", args.bind)))?;
    let bound = server
        .server_addr()
        .to_ip()
        .map(|a| a.to_string())
        .unwrap_or_else(|| args.bind.clone());
    println!(
        "nils serve   {bound}   auth {}   workers {}   registry {}   packs {}",
        auth.name(),
        args.workers.max(1),
        home.dir().display(),
        pack_dir
            .as_ref()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| "none".to_string())
    );
    if let Some(files) = files {
        crate::pyramid::TILE_READS.set_at_once(crate::pyramid::tile_reads_for(files));
    }
    if let Some(files) = files
        && files < intake::files_wanted(args.workers.max(1))
    {
        eprintln!(
            "nils serve: open files are limited to {files}, and {} handlers may want {}; raise LimitNOFILE in the engine's unit",
            args.workers.max(1),
            intake::files_wanted(args.workers.max(1))
        );
    }
    // record 49 A4: the starter catalog, seeded where the setting allows;
    // a failure is said and the engine serves on
    // (never a panic: a caller that read the listening line and closed
    // the pipe is not a reason to stop)
    // wave 7b §18: while the registry is migrated, where this binary's
    // schema is newer, every door answers 503 with the migration's
    // progress, so a supervisor that waits for the new version waits for
    // the migration rather than roll it back
    let opening = std::sync::atomic::AtomicBool::new(true);
    std::thread::scope(|scope| {
        scope.spawn(|| answer_while_starting(&server, &opening));
        if let Ok(mut registry) = home.open() {
            let line = crate::starter::at_start(&mut registry);
            let _ =
                std::io::Write::write_all(&mut std::io::stdout(), format!("{line}\n").as_bytes());
            // 2026-10-11: the look for a container runtime runs behind the
            // doors from here on, never on a door's thread
            crate::pipelines::look_behind(&mut registry);
        }
        opening.store(false, Ordering::SeqCst);
    });
    let ask_caps = match &args.ask_caps {
        Some(text) => {
            let over: serde_json::Value = serde_json::from_str(text)
                .map_err(|e| usage(format!("--ask-caps is not a JSON object: {e}")))?;
            let mut base = serde_json::to_value(nils_catalog::Caps::default()).unwrap_or_default();
            for (k, v) in over.as_object().into_iter().flatten() {
                base[k] = v.clone();
            }
            serde_json::from_value(base).map_err(|e| usage(format!("--ask-caps: {e}")))?
        }
        None => nils_catalog::Caps::default(),
    };
    let doors = Arc::new(Doors {
        home: home.clone(),
        auth,
        pack_dir: pack_dir.clone(),
        node: nils_registry::job::hostname(),
        started: Instant::now(),
        served: AtomicUsize::new(0),
        ask_dsn: args.ask_dsn.clone(),
        ask_caps,
        ask_pack: args.ask_pack.clone(),
        mcp_authorization_servers: args.mcp_authorization_server.clone(),
        bound: bound.clone(),
        assist: args.assist.clone(),
        supervisor: args.supervisor.clone(),
        event_streams: args
            .event_streams
            .unwrap_or_else(|| (args.workers / 2).max(1)),
        streams_open: AtomicUsize::new(0),
        ingest_roots: {
            let mut roots = std::collections::BTreeMap::new();
            for r in &args.ingest_root {
                let Some((name, path)) = r.split_once('=') else {
                    return Err(usage(format!("{r} is not NAME=PATH")));
                };
                let path = PathBuf::from(path.trim());
                if !path.is_absolute() || !path.is_dir() {
                    return Err(usage(format!(
                        "--ingest-root {name}: {} is not an absolute directory",
                        path.display()
                    )));
                }
                roots.insert(name.trim().to_string(), path);
            }
            roots
        },
        backup_dir: args.backup_dir.clone(),
        pick_references: Default::default(),
    });
    // and the sources door's document read once behind the doors, so the
    // Data page's first visit after a start finds it kept
    {
        let home = home.clone();
        std::thread::spawn(move || {
            if let Ok(mut registry) = home.open() {
                let _ = crate::sources::document_kept(&mut registry, crate::sources::RECENT);
                // and the cohorts' list (2026-11-12): the registry's copy
                // taken over, gathered again where it moved
                let _ = crate::cohorts::list(&mut registry);
            }
        });
    }
    let limit = args.requests;
    // A job a door queues runs without anyone starting a worker by hand. A
    // registry's queue has one worker, so where another already holds it,
    // this one waits and looks again.
    let stop_queue = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Record 49 A1: pipeline runs have a lane of their own beside it, so a
    // long run never holds up a digest, a classify or a release.
    // Record 55 H2: and the pictures lane, the previews and the pyramids
    // made in the background after a sort, at a low priority and with half
    // the workers.
    let queue: Vec<std::thread::JoinHandle<()>> = if args.worker {
        [
            nils_registry::job::Lane::Main,
            nils_registry::job::Lane::Pipelines,
            nils_registry::job::Lane::Pictures,
        ]
        .into_iter()
        .map(|lane| {
            let home = home.clone();
            let roots = args.ingest_root.clone();
            let stop = Arc::clone(&stop_queue);
            let packs = pack_dir.clone();
            // lab 26b, finding 4: a job this engine queues runs with the
            // workers the engine was started with, where the caller
            // named none
            let workers = if lane == nils_registry::job::Lane::Pictures {
                (args.workers / 2).max(1)
            } else {
                args.workers.max(1)
            };
            std::thread::spawn(move || {
                queue_worker(&home, &roots, workers, lane, packs.as_deref(), &stop)
            })
        })
        .collect()
    } else {
        Vec::new()
    };
    // Wave 5 §10.3: the backup schedule beside the queue that runs what it
    // queues, where there is a directory to write to.
    let schedule = args.backup_dir.clone().filter(|_| args.worker).map(|dir| {
        let home = home.clone();
        let stop = Arc::clone(&stop_queue);
        std::thread::spawn(move || crate::schedule::run(&home, &dir, &stop))
    });
    // 2026-10-02: one thread takes every request from the socket and queues
    // it, the handlers take from the queue (crate::intake says why), and a
    // handler that panics answers 500 and takes the next.
    let intake: Arc<Intake<Request>> = Arc::new(Intake::new(args.workers.max(1)));
    let trouble = Arc::new(intake::Trouble::default());
    let health = Arc::new(Health {
        doors: Arc::clone(&doors),
        intake: Arc::clone(&intake),
        trouble: Arc::clone(&trouble),
    });
    let taker = {
        let health = Arc::clone(&health);
        std::thread::Builder::new()
            .name("nils-intake".to_string())
            .spawn(move || take_requests(&server, &health))
            .map_err(|e| fail(format!("cannot start the intake: {e}")))?
    };
    watchdog.serving(&bound, Arc::clone(&trouble));
    let mut handles = Vec::new();
    for _ in 0..args.workers.max(1) {
        let doors = Arc::clone(&doors);
        let intake = Arc::clone(&intake);
        let trouble = Arc::clone(&trouble);
        handles.push(std::thread::spawn(move || {
            // One registry per handler thread: the pool of §13.6, and the
            // ask doors' reader, pack and catalog beside it.
            let mut registry: Option<Registry> = None;
            let mut used = Instant::now();
            let mut ask_state = crate::ask_doors::AskState::default();
            loop {
                let Some(mut taken) = intake.take(Duration::from_millis(250)) else {
                    if intake.stopped()
                        || limit.is_some_and(|n| doors.served.load(Ordering::SeqCst) >= n)
                    {
                        return;
                    }
                    continue;
                };
                let Some(request) = taken.job.take() else {
                    continue;
                };
                let n = doors.served.fetch_add(1, Ordering::SeqCst) + 1;
                let door = format!("{} {}", request.method(), door_of(request.url()));
                let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if PANIC_ON.as_deref() == Some(door_of(request.url())) {
                        panic!("asked to panic on {}", door_of(request.url()));
                    }
                    // a connection the database closed (a restart of Postgres)
                    // is opened again, never kept: kept, it failed every
                    // request its thread took with a 500 until the engine
                    // restarted. One idle for a while is asked first, since a
                    // closed connection looks open until a call meets it.
                    if registry.as_mut().is_some_and(|r| {
                        r.store().is_closed()
                            || (used.elapsed() >= IDLE_CHECK && !r.store().answers(ANSWER_WITHIN))
                    }) {
                        registry = None;
                    }
                    used = Instant::now();
                    if registry.is_none() {
                        registry = doors.home.open().ok().map(crate::spelling::attached);
                    }
                    let Some(reg) = registry.as_mut() else {
                        let _ = respond(
                            request,
                            Reply::error(500, "the registry could not be opened"),
                        );
                        return;
                    };
                    handle(&doors, reg, &mut ask_state, request);
                    if reg.store().is_closed() {
                        registry = None;
                    }
                }));
                if handled.is_err() {
                    // The request was answered 500 as it was dropped. What
                    // this thread held may be half done, so it is let go: the
                    // registry connection and the ask doors' state are opened
                    // afresh by the next request.
                    registry = None;
                    ask_state = crate::ask_doors::AskState::default();
                    nils_registry::actor::clear();
                    trouble.panics.fetch_add(1, Ordering::Relaxed);
                    PANICKED.say(|| {
                        format!("a request handler panicked on {door}; it was answered 500 and the engine serves on")
                    });
                }
                drop(taken);
                // the handler that served the last of `--requests` ends; the
                // others end when they find nothing to take, as before, so a
                // caller that keeps asking is still answered meanwhile
                if limit.is_some_and(|max| n >= max) {
                    return;
                }
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    intake.stop();
    watchdog.stopping();
    let _ = taker.join();
    // a request that came in after the last handler ended (the end of
    // `--requests`, or a stop) is answered, never dropped: dropped, its
    // caller read an empty 500 (2026-10-12)
    for request in intake.drain() {
        let _ = respond(request, stopping());
    }
    stop_queue.store(true, Ordering::SeqCst);
    for q in queue {
        let _ = q.join();
    }
    if let Some(schedule) = schedule {
        let _ = schedule.join();
    }
    Ok(())
}

/// A door as the journal may name it: the path without its query, and
/// numbers kept, so an id is said but nothing a caller wrote in a query.
fn door_of(url: &str) -> &str {
    url.split_once('?').map_or(url, |(p, _)| p)
}

/// A door that panics, for the test that a handler's panic is answered 500
/// and the engine serves on: the path in `NILS_SERVE_TEST_PANIC_ON`, which
/// nothing but that test sets.
static PANIC_ON: std::sync::LazyLock<Option<String>> =
    std::sync::LazyLock::new(|| std::env::var("NILS_SERVE_TEST_PANIC_ON").ok());

static PANICKED: intake::Said = intake::Said::new();
static NOT_ACCEPTED: intake::Said = intake::Said::new();
static TURNED_AWAY: intake::Said = intake::Said::new();
static FILES_SHORT: intake::Said = intake::Said::new();
static NOT_LIVE: intake::Said = intake::Said::new();
static INTAKE_PANICKED: intake::Said = intake::Said::new();

/// What the health door reads.
struct Health {
    doors: Arc<Doors>,
    intake: Arc<Intake<Request>>,
    trouble: Arc<intake::Trouble>,
}

/// What a request is answered once the engine serves no more: never an
/// empty 500, which is what a dropped request reads as (2026-10-12).
fn stopping() -> Reply {
    let mut reply = Reply::error(
        503,
        "the engine is stopping and serves no more requests; ask again once it is back",
    );
    reply
        .headers
        .push(("Retry-After".to_string(), "1".to_string()));
    reply
}

/// The intake: every request from the socket into the queue, the health
/// door answered here, an accept error counted and said. It ends when the
/// handlers stop the intake; nothing else ends it, a panic included. What
/// the socket had taken in by then is answered that the engine stops.
fn take_requests(server: &tiny_http::Server, health: &Health) {
    take_until_stopped(server, health);
    while let Ok(Some(request)) = server.try_recv() {
        let _ = respond(request, stopping());
    }
}

fn take_until_stopped(server: &tiny_http::Server, health: &Health) {
    while !health.intake.stopped() {
        let step = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match server.recv_timeout(Duration::from_millis(250)) {
                Ok(Some(request)) => queue_request(request, health),
                Ok(None) => {}
                Err(e) => {
                    // the accept loop goes on by itself (vendor/tiny_http);
                    // the error is counted and said here
                    health.trouble.accept_errors.fetch_add(1, Ordering::Relaxed);
                    let files = files_said();
                    NOT_ACCEPTED.say(|| {
                        format!("a connection was not accepted: {e}{files}; the engine accepts again after a pause")
                    });
                }
            }
        }));
        if step.is_err() {
            health.trouble.panics.fetch_add(1, Ordering::Relaxed);
            INTAKE_PANICKED
                .say(|| "the intake panicked on a request and takes the next".to_string());
        }
    }
}

/// How many descriptors are open against the limit, for a line that says a
/// shortage: ", 1024 of 1024 open files".
fn files_said() -> String {
    match (intake::open_files(), intake::file_limit()) {
        (Some(open), Some((soft, _))) => format!(", {open} of {soft} open files"),
        _ => String::new(),
    }
}

fn queue_request(request: Request, health: &Health) {
    let url = request.url().to_string();
    if *request.method() == Method::Get && door_of(&url) == "/api/health" {
        let reply = health_reply(health);
        // answered on a thread of its own: a connection that waits on an
        // earlier answer must not hold up the intake
        let _ = std::thread::Builder::new()
            .name("nils-health".to_string())
            .spawn(move || {
                let _ = respond(request, reply);
            });
        return;
    }
    let bearer = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Authorization"))
        .map(|h| h.value.as_str().to_string());
    let remote = request.remote_addr().map(|a| a.ip().to_string());
    let kind = intake::kind_of(
        request.method().as_str(),
        &url,
        bearer.as_deref(),
        remote.as_deref(),
    );
    if let Err(request) = health.intake.push(kind, request) {
        TURNED_AWAY.say(|| {
            format!(
                "a client had {} pictures waiting; the next was answered 503",
                intake::PICTURES_WAITING_PER_CLIENT
            )
        });
        let mut reply = Reply::error(
            503,
            "too many of this client's pictures are waiting; ask again in a moment",
        );
        reply
            .headers
            .push(("Retry-After".to_string(), "1".to_string()));
        let _ = respond(request, reply);
    }
}

/// The health door: no token, numbers only. `live` is whether requests are
/// being taken; `ready` adds whether the engine has descriptors to spare.
/// 200 when ready, 503 when not, so a container's health check reads it too.
fn health_reply(health: &Health) -> Reply {
    let doc = health_doc(health);
    let status = if doc["ready"] == true { 200 } else { 503 };
    let mut reply = Reply::ok(doc);
    reply.status = status;
    reply
        .headers
        .push(("Cache-Control".to_string(), "no-store".to_string()));
    reply
}

fn health_doc(health: &Health) -> serde_json::Value {
    let q = health.intake.snapshot();
    let open = intake::open_files();
    let limit = intake::file_limit().map(|(soft, _)| soft);
    let mut why = Vec::new();
    if let Some(stalled) = q.stalled_for {
        why.push(format!(
            "{} requests have waited {} s while no handler took or finished one",
            q.waiting,
            stalled.as_secs()
        ));
    }
    let live = why.is_empty();
    if let (Some(open), Some(limit)) = (open, limit)
        && (open as u64) * 10 >= limit * 9
    {
        why.push(format!("{open} of {limit} open files are in use"));
        FILES_SHORT.say(|| format!("{open} of {limit} open files are in use"));
    }
    if !live {
        NOT_LIVE.say(|| format!("not live: {}", why.join("; ")));
    }
    let (tiles_total, tiles_failed) = crate::pyramid::TILE_READS.total();
    let [(slab_bytes, slab_cap), (render_bytes, render_cap)] = crate::pyramid::caches_held();
    let t = &health.trouble;
    serde_json::json!({
        "live": live,
        "ready": why.is_empty(),
        "why": why,
        "version": env!("CARGO_PKG_VERSION"),
        "up_seconds": health.doors.started.elapsed().as_secs(),
        "served": health.doors.served.load(Ordering::Relaxed),
        "handlers": {
            "count": q.workers,
            "busy": q.busy,
            "waiting": q.waiting,
            "picture_slots": q.picture_slots,
            "pictures_running": q.pictures_running,
            "pictures_waiting": q.pictures_waiting,
            "picture_clients": q.clients,
            "pictures_turned_away": q.refused,
        },
        "files": { "open": open, "limit": limit },
        "tile_reads": {
            "open": crate::pyramid::TILE_READS.open(),
            "at_once": crate::pyramid::TILE_READS.at_once(),
            "peak": crate::pyramid::TILE_READS.peak(),
            "total": tiles_total,
            "failed": tiles_failed,
        },
        "slabs": {
            "reading": crate::pyramid::TILE_READS.slabs_reading(),
            "cache_bytes": slab_bytes,
            "cache_cap": slab_cap,
        },
        "renders": { "cache_bytes": render_bytes, "cache_cap": render_cap },
        "previews": { "open": crate::preview::open_count(), "cap": crate::preview::OPEN_FILES },
        "trouble": {
            "accept_errors": t.accept_errors.load(Ordering::Relaxed),
            "panics": t.panics.load(Ordering::Relaxed),
            "health_probes_failed": t.health_probes_failed.load(Ordering::Relaxed),
        },
    })
}

/// systemd's notifications and watchdog, where the engine runs under them.
/// While the engine starts (opening the registry, binding), the watchdog is
/// fed as it is; once it serves, it is fed only when the engine's own health
/// door, asked over the engine's own socket, says it is live.
struct Watchdog {
    notify: Option<intake::Notify>,
    serving: Arc<std::sync::atomic::AtomicU8>,
    probe: Probe,
}

/// Where the watchdog asks once the engine serves, and where it counts a
/// failed answer.
type Probe = Arc<std::sync::Mutex<Option<(String, Arc<intake::Trouble>)>>>;

const STARTING: u8 = 0;
const SERVING: u8 = 1;
const STOPPING: u8 = 2;

impl Watchdog {
    fn start() -> Watchdog {
        let notify = intake::Notify::from_env();
        let serving = Arc::new(std::sync::atomic::AtomicU8::new(STARTING));
        let probe: Probe = Arc::new(std::sync::Mutex::new(None));
        if let (Some(every), Some(n)) = (intake::watchdog_every(), notify.as_ref()) {
            let n = n.clone();
            let serving = Arc::clone(&serving);
            let probe = Arc::clone(&probe);
            let tick = (every / 3).max(Duration::from_millis(100));
            let _ = std::thread::Builder::new()
                .name("nils-watchdog".to_string())
                .spawn(move || {
                    loop {
                        match serving.load(Ordering::SeqCst) {
                            STOPPING => return,
                            STARTING => {
                                let _ = n.send("WATCHDOG=1");
                            }
                            _ => {
                                let target = probe.lock().ok().and_then(|p| p.clone());
                                if let Some((addr, trouble)) = target {
                                    match intake::probe(&addr, tick.min(Duration::from_secs(10))) {
                                    Ok(()) => {
                                        let _ = n.send("WATCHDOG=1");
                                    }
                                    Err(why) => {
                                        trouble.health_probes_failed.fetch_add(1, Ordering::Relaxed);
                                        NOT_LIVE.say(|| {
                                            format!("the engine's own health door at {addr} failed: {why}; the watchdog is not fed, so systemd restarts the engine if this goes on")
                                        });
                                    }
                                    }
                                }
                            }
                        }
                        std::thread::sleep(tick);
                    }
                });
        }
        Watchdog {
            notify,
            serving,
            probe,
        }
    }

    fn serving(&self, bound: &str, trouble: Arc<intake::Trouble>) {
        if let Ok(mut p) = self.probe.lock() {
            *p = Some((intake::self_address(bound), trouble));
        }
        self.serving.store(SERVING, Ordering::SeqCst);
        if let Some(n) = &self.notify {
            let _ = n.send(&format!("READY=1\nSTATUS=serving {bound}"));
        }
    }

    fn stopping(&self) {
        self.serving.store(STOPPING, Ordering::SeqCst);
        if let Some(n) = &self.notify {
            let _ = n.send("STOPPING=1");
        }
    }
}

/// Load every pack in the folder, each on a thread of its own, and the
/// served one as the reader keeps it: a pack's load runs its whole corpus,
/// a second or more, which the first request after a start paid before
/// (the Data page's speed, 2026-10-15). A pack that does not load is said
/// by the door that needs it, as before.
fn warm_packs(dir: &std::path::Path, served: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let packs: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("pack.yml").is_file())
        .collect();
    std::thread::scope(|s| {
        for p in &packs {
            s.spawn(move || {
                let _ = nils_pack::load(p, None);
            });
        }
    });
    let _ = crate::reader::served_pack(Some(dir), served);
}

/// How long a handler's registry connection may sit idle before the next
/// request asks it whether it still answers: one round trip, and a burst
/// of requests (a gallery's pictures, a volume's slabs) asks once.
const IDLE_CHECK: Duration = Duration::from_secs(2);
/// How long that question waits for the answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(2);

/// The doors' listener, its connections sending without delay (TCP_NODELAY,
/// which the accepted connections take from the listener). A response is
/// written as its head and then its body; on a connection the desk keeps
/// open, the body otherwise waits for the acknowledgement of the head,
/// which the other side delays by some 40 ms, so every picture and every
/// manifest a reader's page asked for arrived 40 ms late.
/// What every door answers while the engine migrates its registry as it
/// starts (wave 7b §18): 503, with the migration's progress. A request
/// while it opens a registry it need not migrate waits for the doors, as
/// it always did.
pub(crate) fn starting_body(progress: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "error": "the engine is starting; ask again shortly",
        "disclosure": "safe",
        "starting": {"migrating": progress},
    })
}

/// The progress to answer with: the migration's own while it runs, and
/// once it has ended the last one seen with `finished: true`, until the
/// doors open, so a supervisor that polls never reads "no migration" in
/// the gap between the migration's end and the doors' opening. `None`
/// where no migration was seen (a start that migrates nothing queues
/// requests as it always did).
fn starting_progress(
    now: Option<serde_json::Value>,
    last: &mut Option<serde_json::Value>,
) -> Option<serde_json::Value> {
    match now {
        Some(now) => {
            *last = Some(now.clone());
            Some(now)
        }
        None => last.as_mut().map(|seen| {
            seen["finished"] = serde_json::json!(true);
            seen.clone()
        }),
    }
}

fn answer_while_starting(server: &tiny_http::Server, opening: &std::sync::atomic::AtomicBool) {
    let mut last = None;
    while opening.load(Ordering::SeqCst) {
        let Some(progress) = starting_progress(nils_registry::migrate::progress(), &mut last)
        else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        let Ok(Some(request)) = server.recv_timeout(Duration::from_millis(100)) else {
            continue;
        };
        let body = starting_body(
            starting_progress(nils_registry::migrate::progress(), &mut last).unwrap_or(progress),
        )
        .to_string();
        let response = tiny_http::Response::from_string(body)
            .with_status_code(503)
            .with_header(
                tiny_http::Header::from_bytes("Content-Type", "application/json").expect("header"),
            )
            .with_header(tiny_http::Header::from_bytes("Retry-After", "5").expect("header"));
        let _ = request.respond(response);
    }
}

fn listen(bind: &str) -> Result<tiny_http::Server, String> {
    let listener = std::net::TcpListener::bind(bind).map_err(|e| e.to_string())?;
    no_delay(&listener);
    tiny_http::Server::from_listener(listener, None).map_err(|e| e.to_string())
}

#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "setsockopt reads one int through the pointer it is given"
)]
fn no_delay(listener: &std::net::TcpListener) {
    use std::os::fd::AsRawFd;
    let on: libc::c_int = 1;
    // SAFETY: a valid socket, an int option of the size given
    let _ = unsafe {
        libc::setsockopt(
            listener.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_NODELAY,
            (&on as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
}

#[cfg(not(unix))]
fn no_delay(_: &std::net::TcpListener) {}

/// The queue's worker beside the doors: it takes the queue when no other
/// worker holds it and runs what is queued; when another worker has it, or
/// the registry cannot be opened, it looks again a little later.
fn queue_worker(
    home: &Home,
    roots: &[String],
    workers: usize,
    lane: nils_registry::job::Lane,
    pack_dir: Option<&std::path::Path>,
    stop: &std::sync::atomic::AtomicBool,
) {
    let stopped = || stop.load(Ordering::SeqCst);
    while !stopped() {
        let outcome = match home.open().map(crate::spelling::attached) {
            Ok(mut registry) => {
                let store = registry.store();
                match crate::worker::claim(store, false, lane) {
                    Ok(worker) => crate::worker::run(
                        home,
                        store,
                        worker,
                        &crate::worker::Options {
                            once: false,
                            every: 5,
                            ingest_roots: roots,
                            workers: Some(workers),
                            quiet: true,
                            lane,
                            pack_dir,
                        },
                        &stopped,
                    )
                    .map(|_| ())
                    .map_err(|e| e.message),
                    Err(nils_registry::job::Error::Busy { .. }) => Ok(()),
                    Err(e) => Err(e.to_string()),
                }
            }
            Err(e) => Err(e.to_string()),
        };
        if let Err(why) = outcome {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "nils serve: the {} lane's worker: {why}",
                lane.name()
            );
        }
        for _ in 0..30 {
            if stopped() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

fn respond(request: Request, reply: Reply) -> std::io::Result<()> {
    if let Some(path) = &reply.file {
        let file = match std::fs::File::open(path.as_path()) {
            Ok(f) => f,
            Err(e) => {
                return respond(
                    request,
                    Reply::error(500, format!("the file will not open: {e}")),
                );
            }
        };
        let mut response = Response::from_file(file)
            .with_status_code(StatusCode(reply.status))
            .with_chunked_threshold(usize::MAX);
        for (name, value) in &reply.headers {
            if let Ok(h) = Header::from_bytes(name.as_bytes(), value.as_bytes()) {
                response = response.with_header(h);
            }
        }
        return request.respond(response);
    }
    if let Some(raw) = reply.raw {
        let (content_type, bytes) = *raw;
        let mut response = Response::from_data(bytes)
            .with_status_code(StatusCode(reply.status))
            .with_chunked_threshold(usize::MAX)
            .with_header(
                Header::from_bytes("Content-Type", content_type.as_bytes()).expect("header"),
            );
        for (name, value) in &reply.headers {
            if let Ok(h) = Header::from_bytes(name.as_bytes(), value.as_bytes()) {
                response = response.with_header(h);
            }
        }
        return request.respond(response);
    }
    let text = if reply.empty {
        String::new()
    } else {
        serde_json::to_string_pretty(&reply.body).unwrap_or_default()
    };
    // Always a content length, never a chunked body: a client that reads
    // the bytes it was told about (the notebook, a script, the tests) gets
    // the whole document, and the ask doors answer above the 32 KB default.
    let mut response = Response::from_string(text)
        .with_status_code(StatusCode(reply.status))
        .with_chunked_threshold(usize::MAX)
        .with_header(Header::from_bytes("Content-Type", "application/json").expect("header"));
    for (name, value) in &reply.headers {
        if let Ok(h) = Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            response = response.with_header(h);
        }
    }
    request.respond(response)
}

/// Undo the percent-encoding of one query key or value (record 45: every
/// door reads its query decoded, once, here). Percent-decoding only: a `+`
/// stays a `+`, since it means one in a time's offset (`+02:00`) and may in
/// a principal; a space comes as `%20`.
pub(crate) fn decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn handle(
    doors: &Doors,
    registry: &mut Registry,
    ask: &mut crate::ask_doors::AskState,
    mut request: Request,
) {
    let method = request.method().clone();
    let url = request.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
    let query: HashMap<String, String> = query
        .split('&')
        .filter(|kv| !kv.is_empty())
        .filter_map(|kv| kv.split_once('=').map(|(k, v)| (decoded(k), decoded(v))))
        .collect();
    let mut body = String::new();
    // Record 42 S4: a derivative's body is a file, read by its door once
    // the caller passes and streamed into its place, never into memory.
    let upload = method == Method::Post && path == "/api/derivatives";
    // Gate T31, step 15.7: an archive of dcm2niix given whole is bytes,
    // read by its door once the caller holds the install's grant.
    let tool_file = method == Method::Post
        && matches!(
            segments(path).as_slice(),
            ["api", "tools", _, "install-file"]
        );
    // A body rides on a POST and on a PUT (the selection door); reading
    // it only on a POST was why a PUT selection could carry no document.
    if matches!(method, Method::Post | Method::Put) && !upload && !tool_file {
        let _ = request.as_reader().read_to_string(&mut body);
    }
    if path == "/api/events" && method == Method::Get {
        // Display plumbing: the open jobs, every second, until the client
        // goes away. Never the execution context.
        let all = query.get("all").is_some_and(|a| a == "1" || a == "true");
        events(doors, registry, request, all);
        return;
    }
    let caller = doors.auth.caller(&request);
    // Wave 4c §5.5: the actor of this call, read by every writer of
    // provenance on this thread.
    if let Ok(c) = &caller {
        nils_registry::actor::set(c.actor.clone());
    }
    if upload {
        let reply = match &caller {
            Ok(c) => match crate::derivatives::upload(registry, c, &query, &mut request) {
                Ok(r) | Err(r) => r,
            },
            Err(_) => caller.err().expect("an error"),
        };
        nils_registry::actor::clear();
        let _ = respond(request, reply);
        return;
    }
    if tool_file {
        let reply = match &caller {
            Ok(c) => match crate::tools::install_file(
                doors.home.dir(),
                registry,
                c,
                &segments(path),
                &mut request,
            ) {
                Ok(r) | Err(r) => r,
            },
            Err(_) => caller.err().expect("an error"),
        };
        nils_registry::actor::clear();
        let _ = respond(request, reply);
        return;
    }
    // Wave 4b §12.3: the MCP door and its public metadata, before the
    // older doors and before a refusal, so a client learns where to
    // authenticate from the answer it gets.
    if let Some(reply) = crate::mcp::route(
        doors,
        registry,
        ask,
        caller.as_ref().ok(),
        method.as_str(),
        path,
        &body,
    ) {
        nils_registry::actor::clear();
        let _ = respond(request, reply);
        return;
    }
    let asked_etag = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("If-None-Match"))
        .map(|h| h.value.as_str().to_string());
    let mut reply = match caller {
        Ok(caller) => route(doors, registry, ask, &caller, &method, path, &query, &body),
        Err(reply) => reply,
    };
    nils_registry::actor::clear();
    // record 55 H2: a door that wrote may have queued a job, which a worker
    // of this process starts now rather than at its next look
    if method != Method::Get && reply.status < 400 {
        crate::worker::wake();
    }
    // record 55 H2: a picture the browser holds already, by its ETag, is
    // answered 304 with no body
    if reply.status == 200
        && let Some(asked) = asked_etag
        && let Some((_, etag)) = reply.headers.iter().find(|(k, _)| k == "ETag")
        && asked.split(',').any(|t| t.trim() == etag)
    {
        let headers: Vec<(String, String)> = reply
            .headers
            .iter()
            .filter(|(k, _)| matches!(k.as_str(), "ETag" | "Cache-Control"))
            .cloned()
            .collect();
        reply = Reply::nothing(304);
        reply.headers = headers;
    }
    let _ = respond(request, reply);
}

/// One ask door called from inside the engine: what the MCP door's tools
/// run. The grants, the reader and the caps are the doors' own.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ask_call(
    doors: &Doors,
    registry: &mut Registry,
    ask: &mut crate::ask_doors::AskState,
    caller: &Caller,
    method: &str,
    path: &str,
    query: &HashMap<String, String>,
    body: &str,
) -> Reply {
    let segs = segments(path);
    match crate::ask_doors::route(doors, registry, ask, caller, method, &segs, query, body) {
        Some(Ok(reply)) | Some(Err(reply)) => reply,
        None => Reply::error(404, format!("{method} {path} is not an ask door")),
    }
}

pub(crate) fn json_body(body: &str) -> Result<serde_json::Value, Reply> {
    if body.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str(body).map_err(|e| Reply::error(400, format!("the body is not JSON: {e}")))
}

fn segments(path: &str) -> Vec<&str> {
    path.trim_matches('/').split('/').collect()
}

#[allow(clippy::too_many_arguments)]
fn route(
    doors: &Doors,
    registry: &mut Registry,
    ask: &mut crate::ask_doors::AskState,
    caller: &Caller,
    method: &Method,
    path: &str,
    query: &HashMap<String, String>,
    body: &str,
) -> Reply {
    let reply = match routed(doors, registry, ask, caller, method, path, query, body) {
        Ok(r) => r,
        Err(r) => r,
    };
    // #458 and the Data page's speed: a write to a place or a dataset (a
    // declaration, an explore, a move, the originals' act, a step's run
    // asked for) can change what a folder holds or how it is read, and what
    // the sources door answers. Once the door has written (its answer a
    // success, its writes committed), the kept layouts, the kept sources
    // document and the datasets' kept counts are read again; a read, or a
    // door that refused, forgets nothing.
    if writes_a_place(method, path) && (200..300).contains(&reply.status) {
        crate::dataset::forget_layouts();
        crate::sources::forget();
        crate::dataset_summary::forget();
        crate::viewer::forget();
    }
    // 2026-11-12: a commit puts staged decisions in force, which changes
    // what waits for a person at the sources door and the summary; the
    // stamp carries it too (a commit at the command line runs in another
    // process), and this makes the very next request count again
    if commits_decisions(method, path) && (200..300).contains(&reply.status) {
        crate::sources::forget();
        crate::dataset_summary::forget();
        crate::viewer::forget();
    }
    reply
}

/// Whether a request is one of the doors that write a place or a dataset.
fn writes_a_place(method: &Method, path: &str) -> bool {
    *method != Method::Get
        && *method != Method::Head
        && (path.starts_with("/api/places") || path.starts_with("/api/datasets"))
}

/// Whether a request is the door that puts staged decisions in force.
fn commits_decisions(method: &Method, path: &str) -> bool {
    let segs = segments(path);
    *method == Method::Post && matches!(segs.as_slice(), ["api", "decisions", _, "commit"])
}

#[allow(clippy::too_many_arguments)]
fn routed(
    doors: &Doors,
    registry: &mut Registry,
    ask: &mut crate::ask_doors::AskState,
    caller: &Caller,
    method: &Method,
    path: &str,
    query: &HashMap<String, String>,
    body: &str,
) -> Result<Reply, Reply> {
    let principal = caller.principal.as_str();
    let segs = segments(path);
    // Wave 4b §12.2: the ask doors check their own grants, from the same
    // table as every other door.
    if let Some(r) = crate::ask_doors::route(
        doors,
        registry,
        ask,
        caller,
        method.as_str(),
        &segs,
        query,
        body,
    ) {
        return r;
    }
    let get = *method == Method::Get;
    let post = *method == Method::Post;
    let put = *method == Method::Put;
    // What the door needs (the suite contract, version 2). The instance
    // doors gate their detail themselves, with a gated refusal (Wave 5
    // §12.7), so only the grant is checked here.
    let (need, detail) = door(method.as_str(), &segs);
    let detail = if matches!(segs.as_slice(), ["api", "instances", ..]) {
        Detail::Plain
    } else {
        detail
    };
    caller.allowed(path, need, detail)?;
    // record 55 H3: a result checked directly, and its check withdrawn
    if let Some(r) = crate::checks::direct_route(registry, caller, post, &segs, body) {
        return r;
    }
    // record 42 S4: the derivative doors that read
    if let Some(r) = crate::derivatives::route(registry, caller, get, &segs, query) {
        return r;
    }
    // record 43: the pipeline catalog and its runs
    // a run names a unit by its subject or session only at detail quasi
    let quasi = caller.allowed(path, need, Detail::Quasi).is_ok();
    // a pipeline is named by its id or `name@version`, which a client may
    // send percent-encoded (`volumes%401`): its segments are decoded once
    // here, as the query is
    let decoded_segs: Vec<String> = segs.iter().map(|s| decoded(s)).collect();
    let pipeline_segs: Vec<&str> = decoded_segs.iter().map(String::as_str).collect();
    // record 55 H2: a pipeline added, the lane and the secrets, before the
    // catalog's own words take `lane` or `secrets` for a pipeline's id
    if let Some(r) =
        crate::pipelines::setup_route(doors.home.dir(), registry, method.as_str(), &segs, body)
    {
        return r;
    }
    // gate T31, step 22.8: the clinical vocabulary and importer
    if let Some(r) = crate::clinical_doors::route(
        registry,
        doors.pack_dir.as_deref(),
        caller,
        method.as_str(),
        &segs,
        body,
    ) {
        return r;
    }
    // gate T31, step 15.8: the runtime and the starter catalog
    if let Some(r) =
        crate::pipelines::runtime_route(registry, principal, method.as_str(), &segs, body)
    {
        return r;
    }
    // record 55 H2: the kept session schemes
    if let Some(r) = crate::session_schemes::route(registry, method.as_str(), &segs, body) {
        return r;
    }
    if let Some(r) = crate::pipelines::route(registry, caller, quasi, get, &pipeline_segs, query) {
        return r;
    }
    // 2026-10-12: the tools the engine runs beside itself, and an admin's
    // install of dcm2niix
    if let Some(r) = crate::tools::route(
        doors.home.dir(),
        registry,
        &caller.principal,
        get,
        post,
        &segs,
    ) {
        return r;
    }
    // record 57 P5: the software place, its installs, registrations,
    // verifications, acceptances and removals
    if let Some(r) = crate::software::route(
        doors.home.dir(),
        registry,
        &caller.principal,
        method.as_str(),
        &segs,
        body,
    ) {
        return r;
    }
    // record 49 A3: the pre-flight of a run
    if let Some(r) = crate::preflight::route(
        &doors.home,
        doors.pack_dir.as_deref(),
        registry,
        quasi,
        post,
        &pipeline_segs,
        body,
    ) {
        return r;
    }
    // Wave 7b A7: the workflow catalog, the plan, the runs, and provenance
    if let Some(r) = crate::workflows::route(
        &doors.home,
        doors.pack_dir.as_deref(),
        registry,
        caller,
        quasi,
        method.as_str(),
        &pipeline_segs,
        query,
        body,
    ) {
        return r;
    }
    // a session id, `<subject>@<label>`, arrives percent-encoded (`%40`),
    // so the door reads the decoded segments as the pipelines doors do
    if let Some(r) = crate::provenance::route(registry, caller, quasi, get, &pipeline_segs) {
        return r;
    }
    // record 58 P4: the yield funnel of a selection through a pipeline
    if let Some(r) = crate::funnel::route(
        &doors.home,
        doors.pack_dir.as_deref(),
        registry,
        get,
        &segs,
        query,
    ) {
        return r;
    }
    // record 56 §6.4, §6.5: the pack's quality, the proposed rule changes
    // and their adoption
    if let Some(r) =
        crate::rule_changes::route(doors, registry, caller, method.as_str(), &segs, query, body)
    {
        return r;
    }
    // UX round 1: what models proposed, per model and axis, and a campaign
    // of what one left below its threshold
    if let Some(r) =
        crate::proposal_doors::route(doors, registry, caller, method.as_str(), &segs, query, body)
    {
        return r;
    }
    // UX round 5: a model's proposals as a grid, narrowed by value and by
    // probability, accepted in one move
    if let Some(r) = crate::proposal_grid::route(
        doors,
        registry,
        caller,
        quasi,
        method.as_str(),
        &segs,
        query,
        body,
    ) {
        return r;
    }
    // UX round 2: where each axis label of a scan or a visit came from,
    // and the scans sorted again
    if let Some(r) = crate::origins::route(
        doors,
        registry,
        caller,
        quasi,
        method.as_str(),
        &segs,
        query,
        body,
    ) {
        return r;
    }
    // record 56 §6.3: Review round 1, the questions answered as a grid of
    // scans; a key is read decoded, as a pipeline's name is
    if let Some(r) = crate::review_questions::route(
        doors,
        registry,
        caller,
        method.as_str(),
        &pipeline_segs,
        query,
        body,
        quasi,
    ) {
        return r;
    }
    // record 55 D3, D6, D7: System 1 in the review rule, blind first, and
    // the audit stream
    if let Some(r) = crate::review_rule::route(
        doors,
        registry,
        caller,
        method.as_str(),
        &segs,
        query,
        body,
        quasi,
    ) {
        return r;
    }
    // site participation (2026-11-01)
    if let Some(r) =
        crate::participate::route(doors, registry, caller, method.as_str(), &segs, query, body)
    {
        return r;
    }
    // record 42: the campaigns and the label sets
    if let Some(r) = crate::campaigns::route(
        doors,
        registry,
        ask,
        caller,
        method.as_str(),
        &segs,
        query,
        body,
    ) {
        return r;
    }
    // record 55, ruling 35 (c): the key store and a handover's password
    if let Some(r) = crate::keys_doors::route(registry, caller, method.as_str(), &segs, body) {
        return r;
    }
    // record 26: the linkage doors, under the table's grants like the rest
    if let Some(r) = crate::linkage_doors::route(
        &doors.home,
        registry,
        caller,
        method.as_str(),
        &segs,
        query,
        body,
    ) {
        return r;
    }
    let id_at = |i: usize| -> Result<i64, Reply> {
        segs.get(i)
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or_else(|| Reply::error(404, format!("{path} names no id")))
    };
    let limit = query
        .get("limit")
        .and_then(|l| l.parse::<usize>().ok())
        .unwrap_or(50);
    match segs.as_slice() {
        ["api", "capabilities"] if get => Ok(Reply::ok(capabilities(doors, registry, caller, ask))),
        ["api", "status"] if get => Ok(Reply::ok(crate::status_doc(&doors.home, registry)?)),
        ["api", "summary"] if get => {
            // Wave 5 §12.1: counts only, never a row of a person
            let since = query.get("since").map(|s| {
                // a bare date is the start of that day
                if s.len() == 10 {
                    format!("{s}T00:00:00Z")
                } else {
                    s.clone()
                }
            });
            if let Some(s) = &since
                && nils_registry::time::secs_of(s).is_none()
            {
                return Err(Reply::error(400, format!("since={s} is not an ISO date")));
            }
            registry
                .refresh_meta()
                .map_err(|e| Reply::error(500, e.to_string()))?;
            Ok(Reply::ok(
                crate::summary::document(registry, since.as_deref())
                    .map_err(|e| Reply::error(500, e.to_string()))?,
            ))
        }
        ["api", "packs"] if get => {
            let dir = doors
                .pack_dir
                .clone()
                .ok_or_else(|| Reply::error(404, "no pack directory"))?;
            Ok(Reply::ok(crate::packs_doc(&dir)?))
        }
        ["api", "packs", name] if get => {
            let dir = doors
                .pack_dir
                .clone()
                .ok_or_else(|| Reply::error(404, "no pack directory"))?;
            // Record 26: the site's adopted overlays give the terms per list.
            let overlays = nils_registry::overlay::list(registry.store())?;
            match crate::pack_doc(&dir, name, &overlays)? {
                Some(doc) => Ok(Reply::ok(doc)),
                None => Err(Reply::error(404, format!("no pack named {name}"))),
            }
        }
        // record 55 H3 (2026-10-09): what the pack cannot rank, for whoever
        // tunes it, by rule pair; never a review item
        ["api", "packs", name, "disagreements"] if get => {
            let reads_sealed = crate::sealed::reads(&caller.access);
            Ok(Reply::ok(crate::disagreements::document(
                registry.store(),
                name,
                reads_sealed,
            )?))
        }
        // record 56 §5.4, §5.5 (2026-10-09): what a rule change does to the
        // sorting, before anyone decides; nothing is written
        ["api", "packs", name, "rehearse"] if post => {
            let doc = json_body(body)?;
            let dir = doors
                .pack_dir
                .as_ref()
                .map(|d| d.join(name))
                .filter(|d| d.join("pack.yml").is_file())
                .ok_or_else(|| Reply::error(404, format!("no pack named {name}")))?;
            let patch = crate::rehearse::patch_of("the body", Some(name), &doc)
                .map_err(|e| Reply::error(400, e))?;
            if patch.pack != *name {
                return Err(Reply::error(
                    400,
                    format!(
                        "the operations amend {}, and this door is {name}'s",
                        patch.pack
                    ),
                ));
            }
            let scope = match doc.get("scope").filter(|v| !v.is_null()) {
                None => None,
                Some(v) => Some(nils_pack::patch::Scope::of(v).map_err(|e| Reply::error(400, e))?),
            };
            let examples = doc["examples"]
                .as_u64()
                .map(|n| (n as usize).clamp(1, 50))
                .unwrap_or(5);
            // #451: a rehearsal over more than a few thousand stacks is a
            // job, as the other heavy doors' work is, and over the cap it is
            // refused; a small one is answered at once
            let base = nils_pack::load(&dir, None)
                .map_err(|e| Reply::error(500, format!("the pack {name}: {e}")))?;
            // the scope read once: counted here, and replayed from it below
            let scoped = match nils_classify::effect::scope(
                registry.store(),
                &base,
                &patch,
                scope.clone(),
            ) {
                Ok(s) => s,
                Err(nils_classify::effect::Error::Refused(m)) => return Err(Reply::error(400, m)),
                Err(e) => return Err(Reply::error(500, e.to_string())),
            };
            let stacks = scoped.stacks();
            if stacks > crate::rehearse::cap() {
                let mut r = Reply::error(
                    422,
                    nils_classify::effect::over_cap(stacks, crate::rehearse::cap()),
                );
                r.body["stacks"] = serde_json::json!(stacks);
                r.body["cap"] = serde_json::json!(crate::rehearse::cap());
                return Err(r);
            }
            if stacks > crate::rehearse::at_once() {
                let mut whole = doc.clone();
                if whole.get("pack").is_none() {
                    whole["pack"] = serde_json::json!(name);
                }
                if let Some(o) = whole.as_object_mut() {
                    o.remove("scope");
                    o.remove("examples");
                }
                let mut command = vec![
                    "pack".to_string(),
                    "rehearse".to_string(),
                    "--patch-json".to_string(),
                    whole.to_string(),
                    "--examples".to_string(),
                    examples.to_string(),
                    "--cap".to_string(),
                    crate::rehearse::cap().to_string(),
                    "--json".to_string(),
                ];
                if let Some(s) = &scope {
                    command.extend(["--scope".to_string(), s.text()]);
                }
                if let Some(d) = &doors.pack_dir {
                    command.extend(["--pack-dir".to_string(), d.display().to_string()]);
                }
                let id = nils_registry::job::enqueue_with(
                    registry.store(),
                    &command,
                    Some(&format!("rehearse {name}")),
                    Some(&caller.principal),
                    queued_by(caller),
                )
                .map_err(job_err)?;
                return Ok(Reply::accepted(serde_json::json!({
                    "job": id, "state": "queued", "stacks": stacks,
                    "message": format!(
                        "{stacks} stacks are rehearsed as job {id}; its result is the report"
                    ),
                })));
            }
            // the replay shares the machine with the doors that serve: half
            // its threads at most
            let workers = std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).max(1));
            let settings = nils_classify::effect::Settings {
                scope,
                examples,
                workers,
                cap: Some(crate::rehearse::at_once()),
                progress: None,
                all_breaks: false,
            };
            match crate::rehearse::report_scoped(registry, &dir, &patch, &settings, scoped) {
                Ok(mut answer) => {
                    // record 55 K7: a station name is quasi-identifying, and
                    // below detail quasi a scanner is answered as its shape
                    if caller.access.detail < crate::grants::Detail::Quasi {
                        crate::rehearse::shape_scanners(&mut answer);
                    }
                    Ok(Reply::ok(answer))
                }
                Err(nils_classify::effect::Error::Refused(m)) => Err(Reply::error(400, m)),
                Err(e) => Err(Reply::error(500, e.to_string())),
            }
        }
        ["api", "batches"] if get => {
            let limit = query
                .get("limit")
                .and_then(|l| l.parse::<usize>().ok())
                .unwrap_or(50);
            Ok(Reply::ok(crate::batches_doc(registry, limit)?))
        }
        ["api", "batches", _] if get => {
            let id = id_at(2)?;
            match crate::batch_doc(registry, id)? {
                Some(doc) => Ok(Reply::ok(doc)),
                None => Err(Reply::error(404, format!("no batch {id}"))),
            }
        }
        ["api", "quarantine"] if get => {
            let batch = query.get("batch").and_then(|b| b.parse::<i64>().ok());
            // record 26 §10: a quarantined file is about no subject, so a
            // cohort narrows to the batches that fed it
            let batches = match query.get("cohort") {
                Some(name) => Some(
                    nils_registry::cohort::batches_feeding(registry.store(), name)?
                        .ok_or_else(|| Reply::error(404, format!("no cohort named {name}")))?,
                ),
                None => None,
            };
            Ok(Reply::ok(crate::quarantine_doc(
                registry,
                batch,
                query.get("class").map(String::as_str),
                batches.as_deref(),
            )?))
        }
        // record 26 §9: the cohort doors, Data work
        // 2026-11-12: the list is answered at once from the kept one, the
        // cohorts' own rows as they are now, and gathered again apart
        ["api", "cohorts"] if get => {
            let mut list = crate::cohorts::list(registry)?;
            // 2026-12-06: each cohort's people as the catalog counts them,
            // each once: how its members joined, their tiers, and the
            // members it shares with each other cohort
            if let Some(people) = ask.cohort_people(doors, registry)
                && let Some(docs) = list.as_array_mut()
            {
                for doc in docs {
                    let Some(p) = doc["id"].as_i64().and_then(|id| people.get(&id)) else {
                        continue;
                    };
                    for key in ["joined", "tiers", "shared"] {
                        doc[key] = p[key].clone();
                    }
                }
            }
            Ok(Reply::ok(list))
        }
        ["api", "cohorts", name] if get => {
            match nils_registry::cohort::show(registry.store(), name)? {
                Some(mut doc) => {
                    // Wave 7a, the Data page: its members' scans sorted, and
                    // body part and post-contrast over them (record 56)
                    if let (Some(id), Some(named)) = (doc["id"].as_i64(), doc["name"].as_str()) {
                        let named = named.to_string();
                        doc["steps"] = serde_json::Value::Array(crate::operations::of_cohort(
                            registry,
                            id,
                            &named,
                            !crate::sealed::reads(&caller.access),
                        )?);
                    }
                    Ok(Reply::ok(doc))
                }
                None => Err(Reply::error(404, format!("no cohort named {name}"))),
            }
        }
        ["api", "cohorts"] if post => {
            let doc = json_body(body)?;
            let name = doc["name"]
                .as_str()
                .ok_or_else(|| Reply::error(400, "name is required"))?;
            let owner = doc["owner"].as_str().unwrap_or(principal);
            let made = nils_registry::cohort::create(
                registry,
                name,
                owner,
                doc["description"].as_str(),
                principal,
            )
            .map_err(cohort_err)?;
            let shown = nils_registry::cohort::show(registry.store(), &made.name)?
                .unwrap_or_else(|| serde_json::json!({"name": made.name}));
            Ok(Reply::created(shown))
        }
        ["api", "cohorts", name] if put => {
            let doc = json_body(body)?;
            for key in ["name", "owner", "description"] {
                if !(doc[key].is_null() || doc[key].is_string()) {
                    return Err(Reply::error(400, format!("{key} is a string")));
                }
            }
            if !(doc["retired"].is_null() || doc["retired"].is_boolean()) {
                return Err(Reply::error(400, "retired is true or false"));
            }
            let change = nils_registry::cohort::Change {
                name: doc["name"].as_str(),
                owner: doc["owner"].as_str(),
                description: doc.get("description").map(|d| d.as_str()),
                retired: doc["retired"].as_bool(),
            };
            let set = nils_registry::cohort::set(registry, name, &change, principal)
                .map_err(cohort_err)?;
            let shown = nils_registry::cohort::show(registry.store(), &set.name)?
                .unwrap_or_else(|| serde_json::json!({"name": set.name}));
            Ok(Reply::ok(shown))
        }
        ["api", "cohorts", name, "members"] if post => {
            let doc = json_body(body)?;
            let codes = |key: &str| -> Result<Vec<String>, Reply> {
                match doc.get(key) {
                    None | Some(serde_json::Value::Null) => Ok(Vec::new()),
                    Some(serde_json::Value::Array(a)) => a
                        .iter()
                        .map(|v| {
                            v.as_str()
                                .map(str::to_string)
                                .ok_or_else(|| Reply::error(400, format!("{key}: a list of codes")))
                        })
                        .collect(),
                    Some(_) => Err(Reply::error(400, format!("{key}: a list of codes"))),
                }
            };
            let add = codes("add")?;
            let remove = codes("remove")?;
            if add.is_empty() && remove.is_empty() {
                return Err(Reply::error(
                    400,
                    "add or remove: the codes to add or remove",
                ));
            }
            let done = nils_registry::cohort::members(
                registry,
                name,
                &add,
                &remove,
                doc["why"].as_str(),
                principal,
            )
            .map_err(cohort_err)?;
            registry
                .refresh_meta()
                .map_err(|e| Reply::error(500, e.to_string()))?;
            // the kept list says the cohort's new counts in its next answer;
            // the members are in, so a failure of its upkeep is no failure
            // of the door: it is said, and the list is gathered again
            if let Err(e) = crate::cohorts::member_change(registry, name) {
                eprintln!("nils serve: the kept list of cohorts could not be updated: {e}");
                crate::cohorts::forget();
            }
            let mut out = serde_json::json!({
                "cohort": name,
                "added": done.added,
                "already": done.already,
                "removed": done.removed,
                "not_members": done.not_members,
                "epoch": registry.meta().epoch,
            });
            // record 55, decision 6: a cohort with rules of its own gets its
            // picks for the members it gained, by a run of its rules
            let changed = |v: &serde_json::Value| {
                v.as_array().is_some_and(|a| !a.is_empty()) || v.as_i64().is_some_and(|n| n > 0)
            };
            if (changed(&out["added"]) || changed(&out["removed"]))
                && let Some(scope) =
                    nils_registry::pick_rules::Scope::cohort(registry.store(), name)?
                && nils_registry::pick_rules::latest(registry.store(), &scope)?.is_some()
            {
                let command = vec![
                    "pick".to_string(),
                    "run".to_string(),
                    "--cohort".to_string(),
                    scope.name.clone(),
                    "--own-rules".to_string(),
                    "--pack".to_string(),
                    doors.ask_pack.clone(),
                ];
                let command = located(doors, registry.store(), command)?;
                let id = nils_registry::job::enqueue_with(
                    registry.store(),
                    &command,
                    Some(&scope.label()),
                    Some(principal),
                    queued_by(caller),
                )
                .map_err(job_err)?;
                out["pick_run"] = serde_json::Value::from(id);
            }
            Ok(Reply::ok(out))
        }
        // record 26 §11: why one stack was judged so, as `nils explain` says it
        ["api", "explain", _] if get => {
            let stack = id_at(2)?;
            // record 48, D1 of the move: a stack of a sample sealed now says
            // nothing a system said, to every caller but the certificate's
            if crate::campaigns::blind_to(registry.store(), caller, stack)? {
                return Ok(Reply::ok(serde_json::json!({
                    "stack": stack, "blind": true, "sealed": true, "axes": [], "review": [],
                })));
            }
            match crate::explain::document(registry.store(), stack, doors.pack_dir.as_deref())? {
                Some(mut doc) => {
                    // the words a rule matched are text a stack carried
                    if caller.access.detail < Detail::Quasi {
                        // record 49 R4b: a pipeline's items are read as totals
                        // on the review list, never one a unit
                        if let Some(list) = doc["review"].as_array_mut() {
                            list.retain(|r| r["kind"] != nils_registry::review::PIPELINE_QC_KIND);
                        }
                        for a in doc["axes"].as_array_mut().into_iter().flatten() {
                            for e in a["evidence"].as_array_mut().into_iter().flatten() {
                                if let Some(m) = e.as_object_mut() {
                                    m.remove("matched");
                                }
                            }
                        }
                        // record 55 H3: and in what the sort noted
                        if let Some(notes) = doc["notes"].as_object_mut() {
                            let overrides =
                                notes.get_mut("overrides").and_then(|o| o.as_array_mut());
                            for o in overrides.into_iter().flatten() {
                                for side in ["by", "over"] {
                                    if let Some(m) = o.get_mut(side).and_then(|v| v.as_object_mut())
                                    {
                                        m.remove("matched");
                                    }
                                }
                            }
                            let equal = notes.get_mut("equal_rank").and_then(|o| o.as_array_mut());
                            for e in equal.into_iter().flatten() {
                                let sides = e.get_mut("sides").and_then(|v| v.as_array_mut());
                                for side in sides.into_iter().flatten() {
                                    if let Some(m) = side.as_object_mut() {
                                        m.remove("matched");
                                    }
                                }
                            }
                        }
                    }
                    Ok(Reply::ok(doc))
                }
                None => Err(Reply::error(
                    404,
                    format!("stack {stack} has not been classified"),
                )),
            }
        }
        // Wave 4c §6.6: the knob engine.
        ["api", "classify", "signals"] if get => {
            let scope = query.get("scope").map(String::as_str).ok_or_else(|| {
                Reply::error(400, "scope: batch:<id>, origin:<name> or pack:<version>")
            })?;
            let scope =
                nils_classify::scope::Scope::parse(scope).map_err(|e| Reply::error(400, e))?;
            let spellings = registry.spellings();
            let mut doc = nils_classify::signals::signals(registry.store(), &spellings, &scope)?;
            // kineuro/nils#94: the text each axis was matched against, under
            // the pack the engine serves, over one bounded sample: per axis
            // for the stacks it left unresolved, and per axis and value for
            // the stacks the rules resolved it on
            let name = query
                .get("pack")
                .cloned()
                .unwrap_or_else(|| doors.ask_pack.clone());
            let found = doors.pack_dir.as_ref().and_then(|dir| {
                crate::packs_in(dir)
                    .ok()?
                    .into_iter()
                    .find(|p| p.file_name().is_some_and(|f| *f == *name))
            });
            let (unresolved, resolved) = match found {
                Some(dir) => {
                    let pack = nils_pack::load(&dir, None)
                        .map_err(|e| Reply::error(500, format!("the pack {name}: {e}")))?;
                    let sample = nils_classify::rehearse::sample_of(
                        query.get("sample").and_then(|s| s.parse().ok()),
                    );
                    let texts =
                        nils_classify::signals::texts(registry.store(), &pack, &scope, sample)?;
                    (texts.unresolved, texts.resolved)
                }
                None => (serde_json::Value::Null, serde_json::Value::Null),
            };
            doc["unresolved_texts"] = unresolved;
            doc["resolved_texts"] = resolved;
            Ok(Reply::ok(doc))
        }
        ["api", "classify", "try"] if post => {
            let doc = json_body(body)?;
            let scope = scope_of(&doc)?;
            let sample = nils_classify::rehearse::sample_of(doc["sample"].as_i64());
            let (_, tried) = rehearsed(doors, registry, &doc["overlay"], &scope, sample)?;
            Ok(Reply::ok(tried))
        }
        // Wave 5 §12.7: the gated instance door, shaped by the viewer study.
        ["api", "instances", stack, rest @ ..] if get => {
            let stack: i64 = stack
                .parse()
                .map_err(|_| Reply::error(404, "a stack is named by its id"))?;
            // record 48: without query:see, the pictures open through a
            // campaign the caller rates in, for its stacks alone, before
            // anything of the stack is looked up
            let through = if caller.access.holds("query:see") {
                None
            } else {
                Some(
                    crate::campaigns::pictures_through(registry.store(), caller, stack)?
                        .ok_or_else(|| {
                            Reply::error(
                                403,
                                format!(
                                    "the pictures of stack {stack} open with query:see, or to a rater of an open campaign that asks it; {principal} rates in none"
                                ),
                            )
                        })?,
                )
            };
            // record 55 H2: the preview made after a sort, beside the pyramid
            if rest.first() == Some(&"preview") {
                return crate::preview::door(
                    registry,
                    caller,
                    &doors.home,
                    stack,
                    through,
                    rest,
                    query,
                );
            }
            crate::pyramid::door(registry, caller, stack, through, rest, query)
        }
        ["api", "backups"] if get => {
            // Wave 5 §10.3: the archives in the backup directory, each with
            // what it holds, how long it took and its last check, beside the
            // schedule, read in the registry's timezone.
            registry
                .refresh_meta()
                .map_err(|e| Reply::error(500, e.to_string()))?;
            let schedule = crate::schedule::document(registry, jiff::Timestamp::now());
            let Some(dir) = doors.backup_dir.as_ref() else {
                return Ok(Reply::ok(serde_json::json!({
                    "dir": null,
                    "place": null,
                    "count": 0,
                    "archives": [],
                    "schedule": schedule,
                })));
            };
            let place = nils_registry::place::holding(
                registry.store(),
                nils_registry::place::Role::Backup,
                dir,
            )?
            .map(|p| serde_json::json!({"id": p.id, "name": p.name, "guarantees": p.guarantees}));
            let archives = crate::backup::archives(dir, &registry.meta().registry_id);
            Ok(Reply::ok(serde_json::json!({
                "dir": dir.display().to_string(),
                "place": place,
                "count": archives.len(),
                "archives": archives,
                "schedule": schedule,
            })))
        }
        ["api", "backups", "schedule"] if put => {
            let doc = json_body(body)?;
            let schedule = crate::schedule::Schedule::parse(
                doc["every"].as_str().unwrap_or(""),
                doc["at"].as_str(),
                doc["day"].as_str(),
                doc["keep"].as_i64(),
            )
            .map_err(|m| Reply::error(400, m))?;
            if schedule.every != crate::schedule::Every::Off && doors.backup_dir.is_none() {
                return Err(Reply::error(
                    409,
                    "no backup directory: start nils serve with --backup-dir",
                ));
            }
            registry
                .refresh_meta()
                .map_err(|e| Reply::error(500, e.to_string()))?;
            let now = jiff::Timestamp::now();
            crate::schedule::set(registry, &schedule, principal, now)
                .map_err(|m| Reply::error(500, m))?;
            Ok(Reply::ok(crate::schedule::document(registry, now)))
        }
        ["api", "settings"] if get => {
            registry
                .refresh_meta()
                .map_err(|e| Reply::error(500, e.to_string()))?;
            let mut doc = crate::schedule::calendar(registry);
            // record 55 D6: the share of review questions read blind first
            doc["review"] = crate::review_rule::settings_doc(registry)?;
            Ok(Reply::ok(doc))
        }
        ["api", "settings"] if put => {
            // Wave 5 §10.3: the registry's calendar, which every dated
            // answer is read under; a change moves the epoch.
            let doc = json_body(body)?;
            registry
                .refresh_meta()
                .map_err(|e| Reply::error(500, e.to_string()))?;
            let meta = registry.meta();
            let locale = nils_ask::hash::Locale {
                timezone: doc["timezone"]
                    .as_str()
                    .map_or_else(|| meta.timezone.clone(), str::to_string),
                week_start: doc["week_start"]
                    .as_str()
                    .map_or_else(|| meta.week_start.clone(), str::to_lowercase),
            };
            crate::schedule::set_calendar(registry, &locale, principal)
                .map_err(|(code, m)| Reply::error(code, m))?;
            // record 55 D6: a site's share of blind-first review questions
            if let Some(share) = doc["review"].get("blind_share").filter(|v| !v.is_null()) {
                let share = share.as_f64().ok_or_else(|| {
                    Reply::error(400, "review.blind_share is a share from 0 to 1")
                })?;
                crate::review_rule::set_share(registry, share, principal)?;
            }
            let mut out = crate::schedule::calendar(registry);
            out["review"] = crate::review_rule::settings_doc(registry)?;
            Ok(Reply::ok(out))
        }
        // Record 28: the pseudonymiser's own tag policy, the constants of
        // this binary and nothing of the registry, so any grant opens it.
        ["api", "pseudonymize", "tags"] if get => {
            Ok(Reply::ok(nils_pseudonymize::policy::document()))
        }
        ["api", "sources"] if get => {
            // the Data page: each source place, its dataset, its digests and
            // totals; `?probe=1` counts the trees again first, since a page
            // reads the counts the last probe kept and never walks a tree
            let recent = query
                .get("recent")
                .and_then(|l| l.parse::<usize>().ok())
                .unwrap_or(crate::sources::RECENT)
                .clamp(1, 100);
            let probe = query.get("probe").is_some_and(|p| p == "1" || p == "true");
            if probe {
                use nils_registry::place;
                for p in place::active(registry.store())? {
                    if p.role == place::Role::Source {
                        let probed = crate::dataset::probe_place(&p);
                        place::set(registry.store(), p.id, None, None, Some(&probed))?;
                    }
                }
            }
            // 2026-11-12: answered at once, the places' rows as they are
            // and each dataset's counts as kept, counted again apart where
            // they moved; `?at_once=1` does not wait for a first count
            // either, as the summary's door; a probe asked for is answered
            // with what it found, counted now
            let at_once = query
                .get("at_once")
                .is_some_and(|a| a == "1" || a == "true");
            Ok(Reply::ok(
                crate::sources::answer(registry, recent, at_once, probe)
                    .map_err(|e| Reply::error(500, e.to_string()))?,
            ))
        }
        ["api", "datasets", _, "scans"] if get => {
            // Wave 7a (record 55 H2): a dataset's scans a page at a time,
            // read from the registry, never through a cohort; quasi
            // identifying fields shaped below detail quasi (K7)
            let scope = crate::viewer::Scope::dataset(registry, &decoded(segs[2]))?;
            scans_door(doors, registry, caller, &scope, query)
        }
        // the dataset viewer (2026-10-09): a cohort's scans, every stack of
        // a current member from any dataset, as a dataset's are paged
        ["api", "cohorts", _, "scans"] if get => {
            let scope = crate::viewer::Scope::cohort(registry, &decoded(segs[2]))?;
            scans_door(doors, registry, caller, &scope, query)
        }
        // the dataset viewer (2026-10-09): the subjects of a dataset or a
        // cohort as the Grid's folders, and one subject's visits
        ["api", kind @ ("datasets" | "cohorts"), _, "subjects"] if get => {
            let scope = viewer_scope(registry, kind, segs[2])?;
            Ok(Reply::ok(crate::viewer::subjects(
                registry, caller, &scope, query,
            )?))
        }
        [
            "api",
            kind @ ("datasets" | "cohorts"),
            _,
            "subjects",
            subject,
            "visits",
        ] if get => {
            let scope = viewer_scope(registry, kind, segs[2])?;
            let subject = subject
                .parse::<i64>()
                .map_err(|_| Reply::error(400, "a subject is named by its id"))?;
            let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
            Ok(Reply::ok(crate::viewer::visits(
                registry,
                caller,
                pack.as_deref(),
                &scope,
                subject,
                query,
            )?))
        }
        // record 55 H3: each member's sessions and roles, picked, doubted
        // or missing, for the cohort's heatmap
        ["api", "cohorts", _, "picks"] if get => {
            let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
            Ok(Reply::ok(crate::cohort_picks::door(
                registry,
                caller,
                pack.as_deref(),
                &decoded(segs[2]),
                query,
            )?))
        }
        // record 55 H3, Browse: the whole registry's subjects, one
        // subject's sessions and one session's stacks, as the dataset
        // viewer's doors answer a dataset's
        ["api", "subjects"] if get => {
            let scope = crate::viewer::Scope::registry(registry)?;
            Ok(Reply::ok(crate::viewer::subjects(
                registry, caller, &scope, query,
            )?))
        }
        ["api", "subjects", subject, "sessions"] if get => {
            let scope = crate::viewer::Scope::registry(registry)?;
            let subject = subject
                .parse::<i64>()
                .map_err(|_| Reply::error(400, "a subject is named by its id"))?;
            let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
            Ok(Reply::ok(crate::viewer::visits(
                registry,
                caller,
                pack.as_deref(),
                &scope,
                subject,
                query,
            )?))
        }
        // a visit the cache holds under no session is `none`, named by its
        // studies as the sessions door gave them
        ["api", "sessions", session, "stacks"] if get => {
            let scope = crate::viewer::Scope::registry(registry)?;
            let mut query = query.clone();
            if *session == "none" {
                if !query.contains_key("studies") {
                    return Err(Reply::error(
                        400,
                        "studies: the visit's studies, as the sessions door gave them",
                    ));
                }
                query.remove("session");
            } else {
                let session = session.parse::<i64>().map_err(|_| {
                    Reply::error(
                        400,
                        "a session is named by its id, as the sessions door gave it, or none with studies",
                    )
                })?;
                query.remove("studies");
                query.insert("session".into(), session.to_string());
            }
            scans_door(doors, registry, caller, &scope, &query)
        }
        // and every scan of the registry a page at a time, as a dataset's
        ["api", "scans"] if get => {
            let scope = crate::viewer::Scope::registry(registry)?;
            scans_door(doors, registry, caller, &scope, query)
        }
        ["api", "datasets", _, "summary"] if get => {
            // Wave 7a, the Data page (2026-10-09): what a dataset holds and
            // where it is, step by step, in counts
            let dataset = crate::scans::dataset_named(registry, &decoded(segs[2]))?;
            // 2026-11-05: `?at_once=1` never waits for a first count
            let at_once = query
                .get("at_once")
                .is_some_and(|v| v == "1" || v == "true");
            Ok(Reply::ok(crate::dataset_summary::document(
                registry,
                &caller.access,
                &dataset,
                at_once,
            )?))
        }
        // 2026-10-10: the body-part or post-contrast step of a dataset or a
        // cohort run from its rail: its scans frozen into a handle and the
        // step's pipeline queued over them for it (crate::operations); since
        // 2026-11-06 a saved selection's scans too, without a cohort
        [
            "api",
            kind @ ("datasets" | "cohorts" | "selections"),
            _,
            "steps",
            step,
            "run",
        ] if post => crate::operations::run_door(
            doors,
            registry,
            caller,
            kind,
            &decoded(segs[2]),
            &decoded(step),
            body,
        ),
        // 2026-11-06: what each step's run over a saved selection would go
        // over, before it starts (crate::operations)
        ["api", "selections", name, "steps"] if get => {
            crate::operations::selection_steps_door(doors, registry, caller, &decoded(name))
        }
        ["api", "places"] if get => {
            // Wave 5 §12.5: every place with its role, guarantees, probe and
            // the deployment's paths bound under it. `?probe=1` measures
            // every active place again first.
            use nils_registry::place;
            let refresh = query.get("probe").is_some_and(|p| p == "1" || p == "true");
            // Wave 7a: exploring the sources writes (it renames dcm-raw and
            // makes dcm-anon), so it is no longer a read's word: the review
            // of the merge (2026-10-10) moved it to POST /api/places/explore
            if query
                .get("explore")
                .is_some_and(|p| p == "1" || p == "true")
            {
                return Err(Reply::error(
                    400,
                    "exploring the sources writes; it is POST /api/places/explore, which needs places:work and data:work",
                ));
            }
            let mut rows = place::list(registry.store())?;
            if refresh {
                crate::dataset::forget_layouts();
                let mut fresh = Vec::with_capacity(rows.len());
                for p in rows {
                    if p.retired_at.is_some() {
                        fresh.push(p);
                        continue;
                    }
                    let probed = crate::dataset::probe_place(&p);
                    fresh.push(place::set(
                        registry.store(),
                        p.id,
                        None,
                        None,
                        Some(&probed),
                    )?);
                }
                rows = fresh;
            }
            let configured: Vec<(&str, &std::path::Path)> = doors
                .ingest_roots
                .values()
                .map(|p| ("serve --ingest-root", p.as_path()))
                .chain(
                    doors
                        .backup_dir
                        .iter()
                        .map(|p| ("serve --backup-dir", p.as_path())),
                )
                .chain(std::iter::once(("registry", doors.home.dir())))
                .collect();
            let scheme = registry.meta().pseudonym_scheme;
            // #458: each dataset's layout from its kept copy, read again only
            // where its folder changed, and the looks into loose entries
            // bounded by one budget for the whole request
            let mut budget = crate::dataset::Budget::per_request();
            let places: Vec<serde_json::Value> = rows
                .iter()
                .map(|p| {
                    let mut doc = p.as_json();
                    // Wave 7a §5.3: what a dataset's folder holds and what a
                    // declaration would move, read from its own listing
                    if p.role == place::Role::Source && p.retired_at.is_none() {
                        let folder = std::path::Path::new(&p.path);
                        if p.dataset["kind"] == "root" {
                            // a root's datasets, by name, each its own row
                            let under: Vec<&str> = rows
                                .iter()
                                .filter(|c| {
                                    c.retired_at.is_none()
                                        && c.dataset["root"].as_str() == Some(p.name.as_str())
                                })
                                .map(|c| c.name.as_str())
                                .collect();
                            doc["layout"] = serde_json::json!({
                                "root": true,
                                "datasets": under.len(),
                            });
                            doc["datasets"] = serde_json::json!(under);
                        } else if p.dataset["kind"] == "legacy" {
                            doc["layout"] = serde_json::json!({
                                "legacy": true, "state": "anonymised", "reads": ".", "question": false,
                            });
                        } else {
                            doc["layout"] = crate::dataset::layout_doc_listed(
                                folder,
                                &crate::dataset::layout_kept(p, &mut budget),
                            );
                        }
                        // what keeps it from being read, in words; null when
                        // it is read
                        doc["not_read"] = serde_json::json!(nils_registry::place::incomplete_on(
                            &p.dataset,
                            scheme
                        ));
                    }
                    doc["bound"] = serde_json::json!(crate::places::bound_paths(p, &configured));
                    doc["holds"] = serde_json::json!(p.role.holds());
                    doc["must"] = serde_json::json!(p.role.must());
                    // a folder's loose entries named only for Data work at
                    // detail sensitive, shaped for anyone else (2026-10-10)
                    crate::dataset::entries_for(doc, &caller.access)
                })
                .collect();
            Ok(Reply::ok(serde_json::json!({
                "count": places.len(),
                "enforced": rows.iter().any(|p| p.retired_at.is_none()),
                "places": places,
                "bindings": crate::places::bindings_doc(),
            })))
        }
        ["api", "places", _, "folders"] if get => {
            // Wave 7a (Nima, 2026-10-08): a root's folders a page at a
            // time, found by name; one read of the root's listing, never a
            // look inside a folder
            // a name in the address is percent-encoded by whoever wrote it
            // (2026-10-10: a folder named with a space or å, ä, ö was 404)
            let root = crate::dataset::root_named(registry.store(), &decoded(segs[2]))
                .map_err(|r| declare_refused(r, &caller.access))?;
            let limit = match query.get("limit") {
                Some(l) => l
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=crate::dataset::FOLDERS_MOST).contains(n))
                    .ok_or_else(|| {
                        Reply::error(
                            400,
                            format!("limit is 1 to {}", crate::dataset::FOLDERS_MOST),
                        )
                    })?,
                None => crate::dataset::FOLDERS_PAGE,
            };
            let (folders, matching, next) = crate::dataset::folders(
                registry.store(),
                &root,
                query.get("q").map(String::as_str),
                limit,
                query.get("after").map(String::as_str),
            )
            .map_err(|r| declare_refused(r, &caller.access))?;
            Ok(Reply::ok(serde_json::json!({
                "root": root.name,
                "root_id": root.id,
                "path": root.path,
                "q": query.get("q"),
                "matching": matching,
                "count": folders.len(),
                "folders": folders,
                "next": next,
            })))
        }
        ["api", "places", _, "folders", _] if get => {
            // Wave 7a: one folder looked at before it is added, nothing
            // changed: what a bounded look finds and the structure it has
            let root = crate::dataset::root_named(registry.store(), &decoded(segs[2]))
                .map_err(|r| declare_refused(r, &caller.access))?;
            let look = crate::dataset::folder_look(registry.store(), &root, &decoded(segs[4]))
                .map_err(|r| declare_refused(r, &caller.access))?;
            Ok(Reply::ok(crate::dataset::entries_for(look, &caller.access)))
        }
        ["api", "places", _, "originals"] if get => {
            // record 26 §1: what a vault or a purge would do, without doing
            // it. Every original is checked against the pseudonymised tree
            // exactly as a purge checks it, so this answer costs what a
            // purge costs and is never read off the rows alone.
            let id = id_at(2)?;
            let dataset = crate::originals::dataset_at(registry.store(), id)
                .map_err(|r| Reply::error(r.status, r.message))?;
            let surveyed = crate::originals::survey(registry, &dataset)
                .map_err(|e| Reply::error(500, e.to_string()))?;
            Ok(Reply::ok(surveyed.as_json()))
        }
        ["api", "places", _, "originals"] if post => {
            // record 26 §1: the act itself, as an `originals` job. What can
            // be known without reading every file is refused here in words;
            // the job asks again when it runs and refuses in the same words.
            let id = id_at(2)?;
            let dataset = crate::originals::dataset_at(registry.store(), id)
                .map_err(|r| Reply::error(r.status, r.message))?;
            let doc = json_body(body)?;
            let asked = doc["do"].as_str().unwrap_or_default();
            let act = crate::originals::Act::parse(asked)
                .ok_or_else(|| Reply::error(400, format!("do is vault or purge, not {asked:?}")))?;
            let why = doc["why"]
                .as_str()
                .map(str::trim)
                .filter(|w| !w.is_empty())
                .ok_or_else(|| {
                    Reply::error(400, "why: a sentence saying why, which the audit row keeps")
                })?;
            let into = doc["into"]
                .as_str()
                .map(str::trim)
                .filter(|i| !i.is_empty());
            crate::originals::check(registry, &dataset, act, into)
                .map_err(|r| Reply::error(r.status, r.message))?;
            let mut command = vec![
                "place".to_string(),
                "originals".to_string(),
                dataset.name.clone(),
                format!("--{}", act.name()),
            ];
            if let Some(into) = into {
                command.extend(["--into".to_string(), into.to_string()]);
            }
            command.extend(["--why".to_string(), why.to_string()]);
            let job = nils_registry::job::enqueue_with(
                registry.store(),
                &command,
                Some(&dataset.name),
                Some(principal),
                queued_by(caller),
            )
            .map_err(job_err)?;
            Ok(Reply::accepted(serde_json::json!({
                "job": job,
                "state": "queued",
                "do": act.name(),
                "place": dataset.name,
                "into": into,
                "command": command,
            })))
        }
        ["api", "places", "explore"] if post => {
            // Wave 7a: each source place's folder made what it is again, a
            // root's datasets found and settled, a dataset settled, the moves
            // aside, which are a person's word. It writes (dcm-raw renamed,
            // dcm-anon made, the places' rows), so it is Places and Data
            // work, audited, and it says what it could not do (the review of
            // the merge, 2026-10-10). Each row is read again just before it
            // is written, so a person's change since the list was read stands.
            use nils_registry::place;
            let tops: Vec<i64> = place::active(registry.store())?
                .into_iter()
                .filter(|p| p.role == place::Role::Source && p.dataset["root"].is_null())
                .map(|p| p.id)
                .collect();
            let mut explored = Vec::new();
            // what could not be done, in words that may name a folder or its
            // entries: shaped for a caller who may not read the names, and
            // always for the audit row (2026-10-10)
            let sees = crate::dataset::sees_entry_names(&caller.access);
            let mut errors = Vec::new();
            let mut audited = Vec::new();
            let mut failed = |id: i64,
                              name: &str,
                              folder: &str,
                              message: &str,
                              layout: Option<&serde_json::Value>| {
                let shaped =
                    crate::dataset::shaped_words(message, std::path::Path::new(folder), layout);
                errors.push(serde_json::json!({
                    "place": id, "name": name, "error": if sees { message.to_string() } else { shaped.clone() },
                }));
                audited.push(serde_json::json!({"place": id, "name": name, "error": shaped}));
            };
            for id in tops {
                let Some(p) = place::show(registry.store(), id)? else {
                    continue;
                };
                if p.retired_at.is_some() {
                    continue;
                }
                let path = std::path::PathBuf::from(&p.path);
                match crate::dataset::shape_place(
                    registry.store(),
                    &p.name,
                    &path,
                    &serde_json::json!({}),
                    Some(&p),
                    &p.guarantees,
                    crate::dataset::Asks::Again,
                ) {
                    Ok((d, _)) => {
                        place::set(registry.store(), p.id, None, None, Some(&d.probed))?;
                        place::set_dataset(registry.store(), p.id, &d.dataset)?;
                        explored.push(serde_json::json!({"place": p.id, "name": p.name}));
                    }
                    Err(r) => failed(p.id, &p.name, &p.path, &r.message, r.layout.as_ref()),
                }
            }
            // every dataset's state read again; nothing is added
            let found = crate::dataset::refresh(registry.store(), None)
                .map_err(|r| Reply::error(r.status, r.message))?;
            let mut datasets = Vec::new();
            for f in &found {
                match f.layout["error"].as_str() {
                    Some(e) => failed(f.place.id, &f.place.name, &f.place.path, e, None),
                    None => datasets.push(serde_json::json!({
                        "place": f.place.id,
                        "name": f.place.name,
                        "state": f.place.dataset["state"],
                    })),
                }
            }
            nils_registry::audit::record(
                registry,
                &nils_registry::audit::Entry {
                    principal,
                    action: nils_registry::audit::Action::PlaceSet,
                    scope: serde_json::json!({"explore": true}),
                    policy: None,
                    job_id: None,
                    details: Some(serde_json::json!({
                        "roots": explored,
                        "datasets": datasets,
                        "errors": audited,
                    })),
                },
            )?;
            Ok(Reply::ok(serde_json::json!({
                "roots": explored,
                "datasets": datasets,
                "errors": errors,
            })))
        }
        ["api", "places"] if post => {
            use nils_registry::place::{self, Role as PlaceRole};
            let doc = json_body(body)?;
            // lab 26c, finding 4: what became of the originals is an act's
            // to write, never a declaration's
            if let Some(refused) = crate::dataset::engine_written_refused(&doc) {
                return Err(Reply::error(refused.status, refused.message));
            }
            // Wave 7a (Nima, 2026-10-08): a folder under a root becomes a
            // dataset by a person's act, named by the root and the folder,
            // or by a path under a root; only then is its structure read
            if doc["role"].as_str() == Some("source")
                && let Some((root, folder)) = dataset_under_root(registry, &doc)?
            {
                caller.allowed(
                    "POST /api/places with a root's folder",
                    Need::One("data:work"),
                    Detail::Plain,
                )?;
                let asked = dataset_asked(&doc);
                // an ID type the registry lacks is refused here, when it is declared,
                // never at the dataset's first run (2026-10-10)
                if let Some(why) = crate::dataset::id_types_refused(registry, &asked)
                    .map_err(|e| Reply::error(500, e))?
                {
                    return Err(Reply::error(400, why));
                }
                let f = crate::dataset::add_dataset(
                    registry.store(),
                    &root,
                    &folder,
                    doc["name"].as_str().filter(|n| !n.trim().is_empty()),
                    &asked,
                )
                .map_err(|r| declare_refused(r, &caller.access))?;
                nils_registry::audit::record(
                    registry,
                    &nils_registry::audit::Entry {
                        principal,
                        action: nils_registry::audit::Action::PlaceAdd,
                        scope: serde_json::json!({"place": f.place.id, "name": f.place.name, "role": "source", "root": root.name}),
                        policy: None,
                        job_id: None,
                        details: Some(serde_json::json!({
                            "layout": crate::dataset::entries_for_audit(&f.layout)
                        })),
                    },
                )?;
                let mut answer = f.place.as_json();
                answer["layout"] = crate::dataset::entries_for(f.layout, &caller.access);
                answer["not_read"] = serde_json::json!(place::incomplete_on(
                    &f.place.dataset,
                    registry.meta().pseudonym_scheme
                ));
                return Ok(Reply::created(answer));
            }
            let name = doc["name"]
                .as_str()
                .filter(|n| !n.trim().is_empty())
                .ok_or_else(|| Reply::error(400, "name: one word the place is called"))?;
            let role_text = doc["role"].as_str().unwrap_or("");
            let role = PlaceRole::parse(role_text).ok_or_else(|| {
                Reply::error(
                    400,
                    format!(
                        "role is one of {}, not {role_text}",
                        PlaceRole::ALL
                            .iter()
                            .map(|r| r.name())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                )
            })?;
            let path_text = doc["path"]
                .as_str()
                .filter(|p| !p.trim().is_empty())
                .ok_or_else(|| Reply::error(400, "path: the directory"))?;
            let path = std::path::PathBuf::from(path_text);
            if !path.is_absolute() {
                return Err(Reply::error(
                    400,
                    format!("{path_text} is not an absolute path"),
                ));
            }
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            let guarantees = if doc["guarantees"].is_object() {
                doc["guarantees"].clone()
            } else {
                serde_json::json!({"backup": null, "snapshots": false, "protected": false, "fast": false})
            };
            // record 26: a source place is a dataset. Its fields need
            // data:work beside places:work, and the folder is looked at
            // whichever were given, so a v0 folder is recognised and the
            // trees are set before anything reads it.
            let asked = dataset_asked(&doc);
            // an ID type the registry lacks is refused here, when it is declared,
            // never at the dataset's first run (2026-10-10)
            if let Some(why) = crate::dataset::id_types_refused(registry, &asked)
                .map_err(|e| Reply::error(500, e))?
            {
                return Err(Reply::error(400, why));
            }
            if crate::dataset::fields_given(&asked) {
                if role != PlaceRole::Source {
                    return Err(Reply::error(
                        400,
                        format!(
                            "a dataset is a source place; {name} is declared as {} place",
                            nils_registry::a_or_an(role.name())
                        ),
                    ));
                }
                caller.allowed(
                    "POST /api/places with dataset fields",
                    Need::One("data:work"),
                    Detail::Plain,
                )?;
            }
            let (probed, dataset, layout) = if role == PlaceRole::Source {
                if place::by_name(registry.store(), name)?.is_some() {
                    return Err(Reply::error(
                        409,
                        format!("a place is already named {name}"),
                    ));
                }
                // Wave 7a: a root explored, its datasets settled; a dataset
                // settled; each by its folder
                let (d, _) = crate::dataset::shape_place(
                    registry.store(),
                    name,
                    &path,
                    &asked,
                    None,
                    &guarantees,
                    crate::dataset::Asks::Person,
                )
                .map_err(|r| declare_refused(r, &caller.access))?;
                (d.probed, d.dataset, d.layout)
            } else {
                (
                    crate::places::probe(&path),
                    serde_json::Value::Null,
                    serde_json::Value::Null,
                )
            };
            let id = place::add(
                registry.store(),
                &place::New {
                    name,
                    role,
                    path: &path.display().to_string(),
                    guarantees,
                    probed,
                    handling: doc["handling"].clone(),
                    dataset,
                },
            )
            .map_err(|e| match e {
                nils_registry::store::Error::Message(m) => Reply::error(409, m),
                other => Reply::error(500, other.to_string()),
            })?;
            nils_registry::audit::record(
                registry,
                &nils_registry::audit::Entry {
                    principal,
                    action: nils_registry::audit::Action::PlaceAdd,
                    scope: serde_json::json!({"place": id, "name": name, "role": role.name()}),
                    policy: None,
                    job_id: None,
                    details: layout.is_object().then(|| {
                        serde_json::json!({"layout": crate::dataset::entries_for_audit(&layout)})
                    }),
                },
            )?;
            let p = place::show(registry.store(), id)?
                .ok_or_else(|| Reply::error(500, format!("place {id} was not written")))?;
            let mut answer = p.as_json();
            answer["layout"] = crate::dataset::entries_for(layout, &caller.access);
            Ok(Reply::created(answer))
        }
        ["api", "places", _] if put => {
            use nils_registry::place;
            let id = id_at(2)?;
            let doc = json_body(body)?;
            // lab 26c, finding 4: the same at the door that changes a
            // dataset, which is the one the desk's Change form sends to
            if let Some(refused) = crate::dataset::engine_written_refused(&doc) {
                return Err(Reply::error(refused.status, refused.message));
            }
            let current = place::show(registry.store(), id)?
                .ok_or_else(|| Reply::error(404, format!("no place {id}")))?;
            if doc["retired"].as_bool() == Some(true) {
                let p = place::retire(registry.store(), id)?;
                nils_registry::audit::record(
                    registry,
                    &nils_registry::audit::Entry {
                        principal,
                        action: nils_registry::audit::Action::PlaceRetire,
                        scope: serde_json::json!({"place": id, "name": current.name}),
                        policy: None,
                        job_id: None,
                        details: None,
                    },
                )?;
                return Ok(Reply::ok(p.as_json()));
            }
            let path = match doc["path"].as_str() {
                Some(text) => {
                    let path = std::path::PathBuf::from(text);
                    if !path.is_absolute() {
                        return Err(Reply::error(400, format!("{text} is not an absolute path")));
                    }
                    Some(std::fs::canonicalize(&path).unwrap_or(path))
                }
                None => None,
            };
            let guarantees = doc["guarantees"]
                .is_object()
                .then(|| doc["guarantees"].clone());
            // how what comes in through the place is handled: checked here,
            // so a value that is not a handling is refused before anything is written
            let handling = match doc.get("handling") {
                None | Some(serde_json::Value::Null) => None,
                Some(h) => Some(place::handling_of(h).map_err(|m| Reply::error(400, m))?),
            };
            // record 26: the dataset fields need data:work beside
            // places:work; a source place whose dataset, path or arrival
            // changes has its folder looked at again
            let asked = dataset_asked(&doc);
            // an ID type the registry lacks is refused here, when it is declared,
            // never at the dataset's first run (2026-10-10)
            if let Some(why) = crate::dataset::id_types_refused(registry, &asked)
                .map_err(|e| Reply::error(500, e))?
            {
                return Err(Reply::error(400, why));
            }
            let dataset_given = crate::dataset::fields_given(&asked);
            if dataset_given {
                if current.role != place::Role::Source {
                    return Err(Reply::error(
                        400,
                        format!(
                            "a dataset is a source place; {} is {} place",
                            current.name,
                            nils_registry::a_or_an(current.role.name())
                        ),
                    ));
                }
                caller.allowed(
                    "PUT /api/places/{id} with dataset fields",
                    Need::One("data:work"),
                    Detail::Plain,
                )?;
            }
            let looked = current.role == place::Role::Source && (dataset_given || path.is_some());
            let (probed, declared) = if looked {
                let folder = path
                    .clone()
                    .unwrap_or_else(|| std::path::PathBuf::from(&current.path));
                let (d, _) = crate::dataset::shape_place(
                    registry.store(),
                    &current.name,
                    &folder,
                    &asked,
                    Some(&current),
                    &current.guarantees,
                    crate::dataset::Asks::Person,
                )
                .map_err(|r| declare_refused(r, &caller.access))?;
                (Some(d.probed.clone()), Some(d))
            } else {
                (path.as_deref().map(crate::places::probe), None)
            };
            let mut p = place::set(
                registry.store(),
                id,
                path.as_deref().map(|p| p.display().to_string()).as_deref(),
                guarantees.as_ref(),
                probed.as_ref(),
            )
            .map_err(|e| match e {
                nils_registry::store::Error::Message(m) => Reply::error(409, m),
                other => Reply::error(500, other.to_string()),
            })?;
            if let Some(h) = &handling {
                p = place::set_handling(registry.store(), id, h).map_err(|e| match e {
                    nils_registry::store::Error::Message(m) => Reply::error(409, m),
                    other => Reply::error(500, other.to_string()),
                })?;
            }
            if let Some(d) = &declared {
                p = place::set_dataset(registry.store(), id, &d.dataset).map_err(|e| match e {
                    nils_registry::store::Error::Message(m) => Reply::error(409, m),
                    other => Reply::error(500, other.to_string()),
                })?;
            }
            let before = current.as_json();
            let mut details = serde_json::Map::new();
            if let Some(h) = &handling {
                details.insert(
                    "handling".into(),
                    serde_json::json!({"before": before["handling"], "after": h}),
                );
            }
            if let Some(d) = &declared {
                details.insert(
                    "dataset".into(),
                    serde_json::json!({
                        "before": before["dataset"],
                        "after": d.dataset,
                        "layout": crate::dataset::entries_for_audit(&d.layout),
                    }),
                );
            }
            nils_registry::audit::record(
                registry,
                &nils_registry::audit::Entry {
                    principal,
                    action: nils_registry::audit::Action::PlaceSet,
                    scope: serde_json::json!({"place": id, "name": current.name}),
                    policy: None,
                    job_id: None,
                    details: (!details.is_empty()).then(|| serde_json::Value::Object(details)),
                },
            )?;
            let mut answer = p.as_json();
            answer["layout"] = declared
                .map(|d| crate::dataset::entries_for(d.layout, &caller.access))
                .unwrap_or(serde_json::Value::Null);
            Ok(Reply::ok(answer))
        }
        ["api", "overlays"] if get => {
            let rows = nils_registry::overlay::list(registry.store())?;
            Ok(Reply::ok(serde_json::json!({
                "overlays": rows.iter().map(|o| o.as_json(false)).collect::<Vec<_>>(),
            })))
        }
        ["api", "overlays"] if post => {
            let doc = json_body(body)?;
            let name = doc["name"]
                .as_str()
                .filter(|n| !n.trim().is_empty())
                .ok_or_else(|| Reply::error(400, "name: what the proposal is called"))?;
            let scope = scope_of(&doc)?;
            let sample = nils_classify::rehearse::sample_of(doc["sample"].as_i64());
            let (overlay, tried) = rehearsed(doors, registry, &doc["overlay"], &scope, sample)?;
            let (kind, _) = author_of(caller);
            let proposal = nils_registry::overlay::Proposal {
                name,
                version: overlay.id.rsplit('@').next().unwrap_or("0"),
                pack: &overlay.pack,
                author: principal,
                author_kind: kind,
                actor: caller.actor.clone(),
                scope: serde_json::json!({
                    "over": scope.text(),
                    "keyed": overlay.scope,
                }),
                document: doc["overlay"].clone(),
                tried: tried.clone(),
                why: doc["why"].as_str(),
            };
            let (id, item) = nils_registry::overlay::propose(registry.store(), &proposal)?;
            nils_registry::audit::record(
                registry,
                &nils_registry::audit::Entry {
                    principal,
                    action: nils_registry::audit::Action::OverlayPropose,
                    scope: serde_json::json!({"overlay": id, "scope": scope.text()}),
                    policy: None,
                    job_id: None,
                    details: Some(
                        serde_json::json!({"name": name, "pack": overlay.pack, "review_item": item, "tried": tried["review_items"]}),
                    ),
                },
            )?;
            let row = nils_registry::overlay::show(registry.store(), id)?;
            // the proposal the overlay is adopted through, rehearsed now
            // over the overlay's own origin
            let proposal = match &row {
                Some(o) => crate::rule_changes::propose_overlay(doors, registry, o)?,
                None => None,
            };
            Ok(Reply::created(serde_json::json!({
                "overlay": row.map(|o| o.as_json(true)),
                "proposal": proposal,
                "review_item": item,
                "status": nils_registry::overlay::PROPOSED,
            })))
        }
        ["api", "overlays", _] if get => {
            let id = id_at(2)?;
            match nils_registry::overlay::show(registry.store(), id)? {
                Some(o) => Ok(Reply::ok(o.as_json(true))),
                None => Err(Reply::error(404, format!("no overlay {id}"))),
            }
        }
        ["api", "overlays", _, "adopt"] if post => {
            let id = id_at(2)?;
            // Nima, 2026-10-15: an overlay is adopted through the proposal
            // it is, by the rule change's own decide path (the same stale
            // check, transaction and card), never around it.
            let Some(o) = nils_registry::overlay::show(registry.store(), id)? else {
                return Err(Reply::error(404, format!("no overlay {id}")));
            };
            if o.status != nils_registry::overlay::PROPOSED {
                return Err(Reply::error(
                    409,
                    format!(
                        "overlay {id} is {}, and only a proposed one is adopted",
                        o.status
                    ),
                ));
            }
            let had = nils_registry::rule_proposal::of_overlay(registry.store(), &o)?.is_some();
            let Some(proposal) = crate::rule_changes::propose_overlay(doors, registry, &o)? else {
                return Err(Reply::error(409, format!("overlay {id} changes no word")));
            };
            if !had {
                // an overlay proposed before its card was kept: rehearsed
                // now, and adopted once its card has been read
                return Err(Reply::error(
                    409,
                    format!(
                        "overlay {id} had no rehearsed proposal; it is rehearsed now as proposal {proposal} of {}, so read its card and adopt again",
                        o.pack
                    ),
                ));
            }
            // The existing ranking: a lower author than the one who
            // proposed does not adopt over them.
            let (kind, _) = author_of(caller);
            if nils_registry::review::rank(kind) < nils_registry::review::rank(&o.author_kind) {
                return Err(Reply::error(
                    409,
                    format!(
                        "overlay {id} was proposed by {}, and {} does not adopt over them",
                        nils_registry::a_or_an(&o.author_kind),
                        nils_registry::a_or_an(kind)
                    ),
                ));
            }
            let decided = crate::rule_changes::decide_door(
                doors,
                registry,
                caller,
                &o.pack,
                proposal,
                &serde_json::json!({"decision": "adopt"}).to_string(),
            )?;
            let mut out = decided.body.clone();
            let kept = nils_registry::rule_proposal::get(registry.store(), proposal)?;
            let retired = kept
                .as_ref()
                .map(|p| p.applied["supersedes"].clone())
                .filter(|v| !v.is_null())
                .unwrap_or_else(|| serde_json::json!([]));
            out["overlay"] = serde_json::json!(id);
            out["proposal"] = serde_json::json!(proposal);
            out["retired"] = retired;
            out["status"] = serde_json::json!(nils_registry::overlay::ADOPTED);
            Ok(Reply::accepted(out))
        }
        // The desk's picker: the folders inside a folder of an ingest root, a
        // page at a time, and what a few of them hold, each named as
        // @root/relative and never outside the roots.
        ["api", "ingest", "folders"] if post => {
            let doc = json_body(body)?;
            crate::browse::folders_door(&doors.ingest_roots, registry.store(), &doc)
        }
        ["api", "ingest", "look"] if post => {
            let doc = json_body(body)?;
            crate::browse::look_door(&doors.ingest_roots, registry.store(), &doc)
        }
        ["api", "ingest", "probe"] if post => {
            let doc = json_body(body)?;
            // Wave 7a: a dataset by name, whose originals the probe reads,
            // or a pre-registered location, never a path; one of the two.
            let dataset = doc["dataset"]
                .as_str()
                .map(|d| d.trim().trim_start_matches('@'));
            let location = doc["location"].as_str();
            let where_to = match (dataset, location) {
                (Some(_), Some(_)) => {
                    return Err(Reply::error(
                        400,
                        "dataset or location: a probe reads one of the two, not both",
                    ));
                }
                (Some(name), None) => probe_dataset(registry, caller, path, name)?,
                // the locations the engine was started with, and every
                // source place by its own name, as `@name` names them now
                (None, Some(location)) => {
                    let known = doors.ingest_roots_now(registry.store());
                    probe_location(&known, location)?
                }
                (None, None) => {
                    return Err(Reply::error(
                        400,
                        "dataset or location: a dataset by name, whose originals are read, or a registered ingest location, as name or name/relative",
                    ));
                }
            };
            let rules = doc["rules"]
                .as_array()
                .filter(|r| !r.is_empty())
                .ok_or_else(|| {
                    Reply::error(
                        400,
                        "rules: one or more candidate identity rules, as objects",
                    )
                })?;
            let mut command = vec!["ingest".to_string(), "probe".into()];
            command.extend(where_to);
            command.push("--sample".into());
            command.push(nils_digest::probe::sample_of(doc["sample"].as_i64()).to_string());
            for (i, r) in rules.iter().enumerate() {
                if !r.is_object() {
                    return Err(Reply::error(400, format!("rules[{i}]: an object")));
                }
                let text = serde_json::json!({"identity": r}).to_string();
                nils_digest::Rule::parse(&text)
                    .map_err(|e| Reply::error(400, format!("rules[{i}]: {e}")))?;
                command.push("--rule-json".into());
                command.push(r.to_string());
            }
            let job = nils_registry::job::enqueue_with(
                registry.store(),
                &command,
                doc["name"].as_str().or(Some("identity probe")),
                Some(principal),
                queued_by(caller),
            )
            .map_err(job_err)?;
            Ok(Reply::accepted(
                serde_json::json!({ "job": job, "state": "queued" }),
            ))
        }
        ["api", "custody"] if get => Ok(Reply::ok(crate::custody_doc(&doors.home, registry)?)),
        ["api", "audit"] if get => {
            let rows = nils_registry::audit::list(
                registry.store(),
                &nils_registry::audit::Filter {
                    principal: query.get("principal").cloned(),
                    action: query.get("action").cloned(),
                    since: query.get("since").cloned(),
                    limit,
                },
            )?;
            Ok(Reply::ok(serde_json::json!({
                "count": rows.len(),
                "rows": rows.iter().map(|r| r.as_json()).collect::<Vec<_>>(),
            })))
        }
        ["api", "jobs"] if get => {
            let all = query.get("all").is_some_and(|a| a == "1" || a == "true");
            // Wave 7a, the Data page (2026-10-09): a dataset's jobs alone,
            // the ones its steps ran as (crate::dataset_summary)
            let dataset = match query.get("dataset").filter(|d| !d.is_empty()) {
                Some(name) => Some(crate::scans::dataset_named(
                    registry,
                    name.trim_start_matches('@'),
                )?),
                None => None,
            };
            // the queue's worker is a row of its own kind, and not a job a
            // person queued or would cancel: listed with ?all only
            let jobs: Vec<_> = match dataset {
                Some(place) => {
                    let mut mine = Vec::new();
                    for id in crate::dataset_summary::job_ids(registry.store(), &place)? {
                        if mine.len() >= limit {
                            break;
                        }
                        if let Some(j) =
                            nils_registry::job::show(registry.store(), id).map_err(job_err)?
                            && (all || !j.state.is_over())
                        {
                            mine.push(j);
                        }
                    }
                    mine
                }
                None => nils_registry::job::list(registry.store(), all, limit)
                    .map_err(job_err)?
                    .into_iter()
                    .filter(|j| all || !nils_registry::job::is_worker(&j.kind))
                    .collect(),
            };
            let mut docs: Vec<_> = jobs.iter().map(crate::failures::job_doc).collect();
            // 2026-10-12: what a run's job made, and the job that took its run
            // up again where a later one did
            crate::made::jobs(registry.store(), &mut docs);
            // record 48, D1 of the move: no unit's QC of a sealed stack
            for doc in &mut docs {
                crate::pipelines::job_shown_unsealed(registry, caller, "GET /api/jobs", doc)?;
            }
            // record 49 R4: a run's result below detail quasi is its totals
            if !quasi {
                docs.iter_mut().for_each(crate::pipelines::job_totals_only);
            }
            Ok(Reply::ok(serde_json::json!({
                "count": jobs.len(),
                "jobs": docs,
            })))
        }
        ["api", "jobs"] if post => {
            // A command line for a worker: the one way anything heavy runs
            // through the door, answered 202 with the job's id.
            let doc = json_body(body)?;
            let mut command: Vec<String> = doc["command"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            if command.is_empty() {
                return Err(Reply::error(
                    400,
                    "command: a nils command line, as a list, without the leading nils",
                ));
            }
            if !QUEUEABLE.contains(&command[0].as_str()) {
                return Err(Reply::error(
                    400,
                    format!(
                        "{} is not a verb the door queues; those are {}",
                        command[0],
                        QUEUEABLE.join(", ")
                    ),
                ));
            }
            // record 57 P9: a run the person accepted from the assistant's
            // proposal says which, beside the command
            crate::proposed_by::onto_command(&doc, &mut command)
                .map_err(|e| Reply::error(400, e))?;
            // Wave 4c §6.5 and record 26 §6: of the linkage verbs `import`
            // and `merge` are jobs the door queues; purge and the rest stay
            // on the command line.
            if command[0] == "linkage"
                && !matches!(command.get(1).map(String::as_str), Some("import" | "merge"))
            {
                return Err(Reply::error(
                    400,
                    "linkage import and linkage merge are the linkage verbs the door queues",
                ));
            }
            // Record 55, ruling 35 (c): of the handover verbs `run` and
            // `verify` are jobs; a password is read only at its own door,
            // and a typed one is given only at the handover door, which
            // holds it to the grant or the release's maker
            if command[0] == "handover" {
                if !matches!(command.get(1).map(String::as_str), Some("run" | "verify")) {
                    return Err(Reply::error(
                        400,
                        "handover run and handover verify are the handover verbs the door queues",
                    ));
                }
                if command.iter().any(|w| {
                    w.starts_with("--sealed-password") || w.starts_with("--password-stdin")
                }) {
                    return Err(Reply::error(
                        400,
                        "a typed handover password is given at POST /api/handovers, not here",
                    ));
                }
            }
            // Record 55 H3: of the derivative verbs a result's parts and its
            // layer are jobs; add reads a file of the host and is not.
            if command[0] == "derivative"
                && !matches!(command.get(1).map(String::as_str), Some("parts" | "layer"))
            {
                return Err(Reply::error(
                    400,
                    "derivative parts and derivative layer are the derivative verbs the door queues",
                ));
            }
            // Record 26 §1: of the place verbs only the acts on a dataset's
            // originals are jobs; the rest declare a place and are not.
            if command[0] == "place" && command.get(1).map(String::as_str) != Some("originals") {
                return Err(Reply::error(
                    400,
                    "place originals is the place verb the door queues",
                ));
            }
            // Record 26 §7: the chain, `then: [command, ...]`, each a
            // command line queued when the one before ends done; and
            // `bring-in @dataset`, which stands for the thread of a
            // dataset with its own steps in front of whatever follows.
            let mut then = crate::chain::parse_then(&doc).map_err(|e| Reply::error(400, e))?;
            let mut digest_first: Option<u64> = None;
            if command[0] == "bring-in" {
                let asked =
                    crate::chain::BringIn::parse(&command).map_err(|e| Reply::error(400, e))?;
                let place = nils_registry::place::by_name(registry.store(), &asked.dataset)?
                    .filter(|p| {
                        p.role == nils_registry::place::Role::Source && p.retired_at.is_none()
                    })
                    .ok_or_else(|| {
                        Reply::error(
                            400,
                            format!(
                                "@{} is not a dataset; bring-in names a source place",
                                asked.dataset
                            ),
                        )
                    })?;
                if let Some(why) =
                    crate::dataset::undeclared_refusal(&place, registry.meta().pseudonym_scheme)
                {
                    return Err(Reply::error(409, why));
                }
                // a tree holding files no digest has read is digested
                // first, so the pseudonymiser knows what the tree holds
                let unread = crate::chain::unread_in_tree(registry.store(), &place);
                // record 55 H2: a pick run ends the thread where the
                // dataset feeds a cohort and the pack declares picks
                let picks = crate::chain::pack_has_picks(
                    doors.pack_dir.as_deref(),
                    asked.pack.as_deref().unwrap_or("mri"),
                );
                let (first, mut rest) = crate::chain::bring_in(
                    &place,
                    asked.name.as_deref(),
                    asked.pack.as_deref(),
                    doors.pack_dir.as_deref(),
                    unread.is_some(),
                    picks,
                );
                command = first;
                rest.append(&mut then);
                then = rest;
                if let Some(n) = unread {
                    digest_first = Some(n);
                }
            }
            // Wave 4c §6.5: a tree is named by a registered location, as
            // @name/relative, never by a path a caller composes; backup and
            // verify go to the deployment's backup directory.
            // The suite contract, version 2: each verb needs its own grant,
            // and a linkage import the sensitive detail it reads; the job
            // records the caller's detail, which the verb runs under.
            let Some((grant, detail)) = verb_needs(&command) else {
                return Err(Reply::error(
                    400,
                    "ask run and ask promote are the ask verbs the door queues",
                ));
            };
            let words = if matches!(command[0].as_str(), "ask" | "linkage" | "derivative") {
                2
            } else {
                1
            };
            let verb = command[..words.min(command.len())].join(" ");
            caller.allowed(&format!("{path} {verb}"), Need::One(grant), detail)?;
            let command = located(doors, registry.store(), command)?;
            // 2026-10-12: a run is checked for what it needs of this machine
            // before it is queued, and refused by its kind where it lacks it;
            // a run taken up again as well, and a run that could run none of
            // its units
            crate::requirements::at_the_door(
                &doors.home,
                doors.pack_dir.as_deref(),
                registry,
                &command,
                true,
            )?;
            // each step of the chain a verb the door queues, its tree
            // located now; its grant is checked when its turn comes, and a
            // refusal then ends the chain (record 26 §7)
            let mut steps = Vec::with_capacity(then.len());
            for step in then {
                let verb = step[0].as_str();
                if verb == "bring-in" || !QUEUEABLE.contains(&verb) || verb_needs(&step).is_none() {
                    return Err(Reply::error(
                        400,
                        format!("then: {verb} is not a verb the chain queues"),
                    ));
                }
                steps.push(located(doors, registry.store(), step)?);
            }
            let mut extra = queued_by(caller);
            if !steps.is_empty() {
                extra["then"] = serde_json::json!(steps);
            }
            if let Some(n) = digest_first {
                extra["digest_first"] = serde_json::json!({
                    "files": n,
                    "why": "the pseudonymised tree holds files no digest has read",
                });
            }
            let id = nils_registry::job::enqueue_with(
                registry.store(),
                &command,
                doc["name"].as_str(),
                Some(principal),
                extra,
            )
            .map_err(job_err)?;
            // the command as located, so a caller sees which tree @name was,
            // and why a digest goes first when one does
            Ok(Reply::accepted(serde_json::json!({
                "job": id, "state": "queued", "command": command, "then": steps,
                "digest_first": digest_first.map(|n| serde_json::json!({
                    "files": n,
                    "why": "the pseudonymised tree holds files no digest has read",
                })),
            })))
        }
        ["api", "jobs", _] if get => {
            let id = id_at(2)?;
            match nils_registry::job::show(registry.store(), id).map_err(job_err)? {
                Some(j) => {
                    let mut doc = crate::failures::job_doc(&j);
                    crate::made::jobs(registry.store(), std::slice::from_mut(&mut doc));
                    crate::pipelines::job_shown_unsealed(
                        registry,
                        caller,
                        "GET /api/jobs/{id}",
                        &mut doc,
                    )?;
                    if !quasi {
                        crate::pipelines::job_totals_only(&mut doc);
                    }
                    Ok(Reply::ok(doc))
                }
                None => Err(Reply::error(404, format!("no job {id}"))),
            }
        }
        ["api", "jobs", _, "log"] if get => {
            // record 55 H2, round 5 (A23): what a job printed, read by
            // whoever may run its verb, at the verb's detail and never
            // below quasi, since a verb prints what it reads
            let id = id_at(2)?;
            let Some(job) = nils_registry::job::show(registry.store(), id).map_err(job_err)? else {
                return Err(Reply::error(404, format!("no job {id}")));
            };
            let (grant, detail) = job
                .queued()
                .as_deref()
                .and_then(verb_needs)
                .unwrap_or((cancel_needs(&job), Detail::Plain));
            caller.allowed(path, Need::One(grant), detail.max(Detail::Quasi))?;
            let (from, limit) = crate::logs::asked(query).map_err(|e| Reply::error(400, e))?;
            match crate::logs::read(&crate::logs::job_path(doors.home.dir(), id), from, limit) {
                Ok(mut doc) => {
                    doc["job"] = serde_json::json!(id);
                    doc["state"] = serde_json::json!(job.state.name());
                    doc["over"] = serde_json::json!(job.state.is_over());
                    Ok(Reply::ok(doc))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    Err(Reply::error(404, job_log_missing(&job)))
                }
                Err(e) => Err(Reply::error(
                    500,
                    format!("job {id}'s log could not be read: {e}"),
                )),
            }
        }
        ["api", "jobs", _, "cancel"] if post => {
            let id = id_at(2)?;
            // a cancel needs the grant of the job's verb
            let Some(job) = nils_registry::job::show(registry.store(), id).map_err(job_err)? else {
                return Err(Reply::error(404, format!("no job {id}")));
            };
            caller.allowed(path, Need::One(cancel_needs(&job)), Detail::Plain)?;
            match nils_registry::job::request_cancel(registry.store(), id).map_err(job_err)? {
                Some(state) => Ok(Reply::ok(
                    serde_json::json!({ "job": id, "state": state.name() }),
                )),
                None => Err(Reply::error(404, format!("no job {id}"))),
            }
        }
        ["api", "jobs", _, "resume"] if post => {
            // UX round 3 (2026-11-08): `nils jobs resume`'s twin. The job
            // goes back on the queue from the command line it recorded (a
            // pipeline run that can go on as `run --resume <run>`), under
            // the caller who asks, who needs the grant and detail of the
            // job's verb as queuing it does
            let id = id_at(2)?;
            let Some(job) = nils_registry::job::show(registry.store(), id).map_err(job_err)? else {
                return Err(Reply::error(404, format!("no job {id}")));
            };
            let (grant, detail) = job
                .queued()
                .as_deref()
                .and_then(verb_needs)
                .unwrap_or((cancel_needs(&job), Detail::Plain));
            caller.allowed(path, Need::One(grant), detail)?;
            let reach = queued_by(caller);
            let principal = caller.principal.clone();
            let queued = crate::job_again::requeue(
                registry.store(),
                id,
                |_, mut extra| {
                    // the caller's reach and name, never more than theirs
                    for key in ["detail", "roles", "grants", "actor", "may_project_raw"] {
                        if let Some(map) = extra.as_object_mut() {
                            map.remove(key);
                        }
                    }
                    if let (Some(map), Some(mine)) = (extra.as_object_mut(), reach.as_object()) {
                        for (k, v) in mine {
                            map.insert(k.clone(), v.clone());
                        }
                    }
                    extra["principal"] = serde_json::json!(principal);
                    extra
                },
                &caller.principal,
            )
            .map_err(|r| Reply::error(r.status(), r.words()))?;
            Ok(Reply::accepted(serde_json::json!({
                "job": queued.job,
                "state": "queued",
                "again_of": id,
                "command": queued.words,
                "worker": queued.worker,
            })))
        }
        ["api", "releases"] if get => {
            // record 43: a run's input releases only when asked for
            let runs = query.get("runs").is_some_and(|v| v == "true" || v == "1");
            Ok(Reply::ok(crate::releases_doc(registry, limit, None, runs)?))
        }
        ["api", "releases"] if post => {
            // Heavy: a queued `nils release`, 202.
            let doc = json_body(body)?;
            let command = release_command(doors, registry, caller, &doc, false)?;
            let name = doc["name"].as_str().unwrap_or_default();
            // The names are rehearsed here, before anything queues: a
            // subject that needs a choice, or a name two would share, is
            // answered with the plan and not found by the job.
            if let Some((plan, values)) = release_names(doors, registry, caller, &doc, &command)?
                && let Some(why) = plan.refusal()
            {
                let mut refused = Reply::gated(409, why);
                refused.body["names"] = plan.doc(values);
                return Err(refused);
            }
            let id = nils_registry::job::enqueue_with(
                registry.store(),
                &command,
                Some(name),
                Some(principal),
                queued_by(caller),
            )
            .map_err(job_err)?;
            Ok(Reply::accepted(
                serde_json::json!({ "job": id, "state": "queued", "command": command }),
            ))
        }
        ["api", "releases", "names"] if post => {
            // The rehearsal of a release's names: the body of the release,
            // the plan answered, nothing written and nothing queued.
            let doc = json_body(body)?;
            let command = release_command(doors, registry, caller, &doc, true)?;
            let names = release_names(doors, registry, caller, &doc, &command)?
                .map(|(plan, values)| plan.doc(values));
            Ok(Reply::ok(serde_json::json!({ "names": names })))
        }
        // record 55, ruling 35 (c): a handover's own password, made or
        // typed, or none for a reason; and the handovers listed
        ["api", "handovers"] if post => crate::handover_doors::queue(registry, caller, body),
        ["api", "handovers"] if get => crate::handover_doors::list(registry, caller, query),
        ["api", "handovers", id, "password"] if post => {
            crate::handover_doors::password(registry, caller, id)
        }
        ["api", "select"] if post => {
            // The bounded synchronous path: what a selection reaches,
            // without releasing it.
            let doc = json_body(body)?;
            let items = nils_release::select::Item::parse_all(&doc.to_string())
                .map_err(|e| Reply::error(400, e))?;
            let pack = doors.pack_dir.as_ref().and_then(|dir| {
                let name = doc["pack"].as_str().unwrap_or("mri");
                crate::packs_in(dir)
                    .ok()
                    .and_then(|found| {
                        found
                            .into_iter()
                            .find(|p| p.file_name().is_some_and(|f| f == name))
                    })
                    .and_then(|found| nils_pack::load(&found, None).ok())
            });
            let resolved = nils_release::select::resolve(registry, &items, pack.as_ref())
                .map_err(|e| Reply::error(400, e.to_string()))?;
            let preview = nils_release::run::preview(registry.store(), &resolved.selection)
                .map_err(|e| Reply::error(500, e.to_string()))?;
            let mut out = resolved.as_json();
            out["reaches"] = serde_json::json!({
                "subjects": preview.subjects, "studies": preview.studies,
                "stacks": preview.stacks, "files": preview.files, "bytes": preview.bytes,
            });
            Ok(Reply::ok(out))
        }
        ["api", "review"] if get => {
            let status = query.get("status").map(String::as_str);
            // record 26 §10: a cohort keeps the items whose subject, through
            // the item's stack, series or subject, holds an open membership
            let keep = match query.get("cohort") {
                Some(name) => {
                    let members =
                        nils_registry::cohort::open_members_of(registry.store(), name)?
                            .ok_or_else(|| Reply::error(404, format!("no cohort named {name}")))?;
                    let about = nils_registry::cohort::items_about(registry.store(), status)?;
                    Some(
                        about
                            .iter()
                            .filter(|it| it.subjects.iter().any(|s| members.contains(s)))
                            .map(|it| it.id)
                            .collect::<std::collections::HashSet<i64>>(),
                    )
                }
                None => None,
            };
            // record 55 H2 (round 4): a dataset keeps the items about its
            // stacks, its series, its batches or its subjects, which is
            // what the Data card's Review button opens
            let keep = match query.get("dataset").filter(|d| !d.is_empty()) {
                Some(name) => {
                    let place = crate::scans::dataset_named(registry, name)?;
                    let of = crate::certainty::items_of(registry.store(), &place, status)?;
                    Some(match keep {
                        Some(k) => k.intersection(&of).copied().collect(),
                        None => of,
                    })
                }
                None => keep,
            };
            let mut rows = review_list(
                registry.store(),
                status,
                query.get("kind").map(String::as_str),
                if keep.is_some() {
                    i64::MAX as usize
                } else {
                    limit
                },
            )?;
            if let Some(keep) = keep {
                rows.retain(|r| r["id"].as_i64().is_some_and(|id| keep.contains(&id)));
                rows.truncate(limit.max(1));
            }
            // record 48, D1 of the move: an item about a stack of a sample
            // sealed now is not listed, as if it were not there
            crate::sealed::withhold_review(
                registry.store(),
                &mut rows,
                crate::sealed::reads(&caller.access),
            )?;
            // record 49 R4 and R4b: below detail quasi a pipeline's items
            // are one entry a run and a check or reason, with a count held
            // to 5 scans, never one a unit
            if !quasi {
                rows = crate::pipelines::qc_items_grouped(rows);
            }
            // record 55 D6: each question's mode, and a blind-first one
            // read without NILS's answers until the caller answers it
            crate::review_rule::blind_rows(registry, caller, &mut rows)?;
            Ok(Reply::ok(
                serde_json::json!({ "count": rows.len(), "items": rows }),
            ))
        }
        ["api", "review", "summary"] if get => {
            let cohort = query.get("cohort").map(String::as_str);
            if let Some(name) = cohort
                && nils_registry::cohort::by_name(registry.store(), name)?.is_none()
            {
                return Err(Reply::error(404, format!("no cohort named {name}")));
            }
            let mut doc = nils_registry::cohort::review_summary(registry.store(), cohort)?;
            // record 55 H2 (round 4): with a dataset, `by_kind` counts the
            // open items about it (of the cohort too, when one is named)
            if let Some(name) = query.get("dataset").filter(|d| !d.is_empty()) {
                let place = crate::scans::dataset_named(registry, name)?;
                let of = crate::certainty::items_of(registry.store(), &place, Some("open"))?;
                let members = match cohort {
                    Some(c) => nils_registry::cohort::open_members_of(registry.store(), c)?,
                    None => None,
                };
                let mut by_kind: std::collections::BTreeMap<String, i64> =
                    std::collections::BTreeMap::new();
                for it in nils_registry::cohort::open_items(registry.store())? {
                    if !of.contains(&it.id) {
                        continue;
                    }
                    if let Some(m) = &members
                        && !it.subjects.iter().any(|s| m.contains(s))
                    {
                        continue;
                    }
                    *by_kind.entry(it.kind).or_insert(0) += 1;
                }
                doc["by_kind"] = serde_json::json!(by_kind);
                doc["dataset"] = serde_json::json!(place.name);
            }
            // record 49 R4b: the open pipeline items are units; 1 to 4 held
            if !quasi {
                crate::pipelines::hold_count(
                    &mut doc["by_kind"],
                    nils_registry::review::PIPELINE_QC_KIND,
                );
            }
            // UX round 5 (2026-11-08): the distinct scans the questions door
            // asks per axis, from its own gathering, so the desk's axis cards
            // count what their Answer opens; and the classifier kinds it
            // does not ask, which the desk folds away
            let (questions, not_questions) = crate::review_questions::summary_counts(
                registry,
                &caller.access,
                // an empty ?dataset= is no dataset, as `by_kind` above reads it
                query
                    .get("dataset")
                    .map(String::as_str)
                    .filter(|d| !d.is_empty()),
                // a cohort scope reads the cohort's open memberships as the
                // questions door does; a dataset and a cohort at once is the
                // dataset's, as `by_kind` above is
                if query.get("dataset").is_some_and(|d| !d.is_empty()) {
                    None
                } else {
                    cohort
                },
            )?;
            doc["questions"] = questions;
            doc["not_questions"] = not_questions;
            Ok(Reply::ok(doc))
        }
        ["api", "review", _] if get => {
            let id = id_at(2)?;
            unsealed_item(registry, caller, id)?;
            let Some(item) =
                nils_registry::review::item(registry.store(), id).map_err(review_err)?
            else {
                return Err(Reply::error(404, format!("no review item {id}")));
            };
            let members = if item.scope == "group" {
                nils_registry::review::members(registry.store(), id)
                    .map_err(review_err)?
                    .iter()
                    .map(|m| serde_json::json!({ "stack_id": m.stack_id, "evidence": m.evidence, "decided_at": m.decided_at }))
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let doc = serde_json::json!({
                "id": item.id, "kind": item.kind, "scope": item.scope, "status": item.status,
                "ref": item.reference, "evidence": item.evidence, "members": item.members,
                "member_stacks": members,
            });
            let mut one = vec![doc];
            crate::sealed::withhold_review(
                registry.store(),
                &mut one,
                crate::sealed::reads(&caller.access),
            )?;
            // record 49 R4b: below detail quasi a pipeline's item is not read
            // one by one, and answers as an item that is not there
            if !quasi && item.kind == nils_registry::review::PIPELINE_QC_KIND {
                return Err(Reply::error(404, format!("no review item {id}")));
            }
            // record 55 D6: the first time a person opens a question is when
            // the time their answer takes starts; a blind-first question is
            // read without NILS's answers until they answer it
            nils_registry::blind::read(registry.store(), id, principal)?;
            crate::review_rule::blind_rows(registry, caller, &mut one)?;
            let doc = one
                .pop()
                .ok_or_else(|| Reply::error(404, format!("no review item {id}")))?;
            Ok(Reply::ok(doc))
        }
        ["api", "review", _, "apply"] if post && json_body(body)?["values"].is_object() => {
            // Record 45 R5: an item that asks several axes (System 1's
            // classify.asked, a campaign's axes item) answered whole, one
            // decision per axis in one transaction, held to the served
            // pack's legal combinations
            let id = id_at(2)?;
            let doc = json_body(body)?;
            unsealed_item(registry, caller, id)?;
            let item = nils_registry::review::item(registry.store(), id)
                .map_err(review_err)?
                .ok_or_else(|| Reply::error(404, format!("no review item {id}")))?;
            not_held(registry, id)?;
            let axes: Vec<String> = item.evidence["axes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str().map(str::to_string))
                .collect();
            if axes.is_empty() {
                return Err(Reply::error(
                    400,
                    format!("review item {id} asks about one axis; answer it with value"),
                ));
            }
            let pack = doors
                .pack_dir
                .as_ref()
                .and_then(|dir| nils_pack::load(&dir.join(&doors.ask_pack), None).ok())
                .ok_or_else(|| {
                    Reply::error(
                        409,
                        "an answer to several axes is held to the pack's legal combinations, and no pack is served here",
                    )
                })?;
            let constraints =
                nils_pack::legal::constraints(&pack, &axes, &std::collections::BTreeMap::new())
                    .map_err(|e| Reply::error(400, e))?;
            let joint =
                nils_registry::campaign::joint_of(&axes, &constraints, &doc["values"].to_string())
                    .map_err(|e| Reply::error(400, e.to_string()))?;
            nils_registry::campaign::legal(&constraints, &joint)
                .map_err(|e| Reply::error(400, e))?;
            let values: Vec<(String, Option<String>)> = joint
                .iter()
                .map(|(a, v)| (a.clone(), (!v.is_empty()).then(|| v.join(","))))
                .collect();
            let (kind, version, model) = author_at_apply(registry, caller, &doc)?;
            let applied = nils_registry::review::apply_values(
                registry,
                &nils_registry::review::Apply {
                    item: id,
                    member: None,
                    scope: "stack",
                    value: None,
                    author: nils_registry::review::Author {
                        who: principal,
                        kind,
                        version,
                        model,
                    },
                    stage: doc["stage"].as_bool().unwrap_or(false),
                    why: doc["why"].as_str(),
                    campaign: None,
                },
                &values,
            )
            .map_err(review_err)?;
            let ids: Vec<i64> = applied.iter().map(|a| a.decision).collect();
            let marked =
                crate::review_rule::mark_applied(registry, caller, id, &item.kind, &doc, &ids)?;
            Ok(Reply::ok(serde_json::json!({
                "decisions": applied.iter().map(|a| serde_json::json!({
                    "decision": a.decision, "axis": a.axis, "scope": a.scope,
                    "ref": a.reference, "closed": a.closed, "staged": a.staged,
                })).collect::<Vec<_>>(),
                "staged": applied.iter().any(|a| a.staged),
                "answer": marked,
            })))
        }
        ["api", "review", _, "apply"] if post => {
            let id = id_at(2)?;
            let doc = json_body(body)?;
            let nothing = doc["nothing"].as_bool().unwrap_or(false);
            let value = doc["value"].as_str();
            if value.is_none() && !nothing {
                return Err(Reply::error(400, "value, or nothing: true"));
            }
            unsealed_item(registry, caller, id)?;
            not_held(registry, id)?;
            let asked = nils_registry::review::item(registry.store(), id).map_err(review_err)?;
            let asked_kind = asked.as_ref().map(|i| i.kind.clone()).unwrap_or_default();
            // record 56 section 5.2: the rules' answer the question showed,
            // read before the decision is written: the stored
            // classification's value, as the last sort wrote it with its
            // overlay and scoped changes, and for a question about a
            // decision, the rules' value it names
            let rules_shown = match &asked {
                Some(i) => {
                    let member = doc["member"].as_i64();
                    let stack = member.or_else(|| i.reference["stack_id"].as_i64());
                    let axis = i.kind.split_once(':').map(|(a, _)| a.to_string());
                    let mut named = i.evidence["rule"].as_str().map(str::to_string);
                    if let Some(m) = member {
                        let own = nils_registry::review::members(registry.store(), id)
                            .map_err(review_err)?
                            .into_iter()
                            .find(|x| x.stack_id == m)
                            .and_then(|x| x.evidence["rule"].as_str().map(str::to_string));
                        named = own.or(named);
                    }
                    match (stack, axis) {
                        (Some(s), Some(a)) => crate::review_questions::rules_seen(
                            registry.store(),
                            s,
                            &a,
                            named.as_deref(),
                        )?
                        .map(|v| (s, a, v)),
                        _ => None,
                    }
                }
                None => None,
            };
            let (kind, version, model) = author_at_apply(registry, caller, &doc)?;
            let applied = nils_registry::review::apply(
                registry,
                &nils_registry::review::Apply {
                    item: id,
                    member: doc["member"].as_i64(),
                    scope: doc["scope"].as_str().unwrap_or("stack"),
                    value,
                    author: nils_registry::review::Author {
                        who: principal,
                        kind,
                        version,
                        model,
                    },
                    stage: doc["stage"].as_bool().unwrap_or(false),
                    why: doc["why"].as_str(),
                    campaign: None,
                },
            )
            .map_err(review_err)?;
            // record 55 F5: a person's read of post-contrast is a T1 anchor
            let label = if applied.axis == "post_contrast" {
                let pack = doors
                    .pack_dir
                    .as_ref()
                    .and_then(|dir| nils_pack::load(&dir.join(&doors.ask_pack), None).ok());
                crate::contrast::after_decisions(
                    registry.store(),
                    pack.as_ref(),
                    &[applied.decision],
                )
            } else {
                None
            };
            let marked = crate::review_rule::mark_applied(
                registry,
                caller,
                id,
                &asked_kind,
                &doc,
                &[applied.decision],
            )?;
            // record 56 §5.2: a decision on one scan made with the rules'
            // answer in view keeps that answer, so a sort does not ask
            // about it again until the rules move from it
            let shown = marked["mode"] != "blind_first"
                || nils_registry::blind::was_revealed(registry.store(), id, principal)?;
            if shown
                && applied.scope == "stack"
                && let Ok(stack) = applied.reference.parse::<i64>()
                && let Some((_, _, rules)) = rules_shown
                    .as_ref()
                    .filter(|(s, a, _)| *s == stack && *a == applied.axis)
            {
                nils_registry::review::note_rules_in_view(
                    registry.store(),
                    applied.decision,
                    rules,
                )?;
            }
            Ok(Reply::ok(serde_json::json!({
                "decision": applied.decision, "axis": applied.axis, "scope": applied.scope,
                "ref": applied.reference, "closed": applied.closed, "members": applied.members,
                "staged": applied.staged,
                "model": applied.model.as_ref().map(nils_registry::model::Model::named),
                "contrast_label": label,
                "answer": marked,
            })))
        }
        ["api", "review", _, "accept"] if post => {
            let id = id_at(2)?;
            let doc = json_body(body)?;
            unsealed_item(registry, caller, id)?;
            // record 51 R3: an item a campaign holds is not accepted here
            not_held(registry, id)?;
            // record 51 R1: `pick_id` names the run's pick the caller read,
            // and null that it read a border where the run picked nothing
            let seen = match doc.get("pick_id") {
                None => None,
                Some(serde_json::Value::Null) => Some(None),
                Some(v) => Some(Some(v.as_i64().ok_or_else(|| {
                    Reply::error(400, "pick_id is the id of a pick, or null")
                })?)),
            };
            let done = crate::review_accept_as(
                registry,
                id,
                doc["why"].as_str().map(String::from),
                principal,
                author_of(caller).0,
                seen,
            )
            .map_err(|e| match e {
                crate::AcceptError::Missing(m) => Reply::error(404, m),
                crate::AcceptError::Refused(m) => Reply::error(409, m),
                crate::AcceptError::Forbidden(m) => Reply::error(403, m),
                crate::AcceptError::Failed(m) => Reply::error(500, m),
            })?;
            Ok(Reply::ok(done.to_json()))
        }
        // record 55, the duplicate policy's defaults (2026-10-10): a scan
        // held under another study or series of its subject is let go by a
        // person, kept as another location of its instance or left out of
        // the read; a scan held under another subject is a merge's
        ["api", "review", _, "let-go"] if post => {
            let id = id_at(2)?;
            let doc = json_body(body)?;
            unsealed_item(registry, caller, id)?;
            not_held(registry, id)?;
            let keep = doc["keep"].as_bool().ok_or_else(|| {
                Reply::error(
                    400,
                    "keep: true keeps the files as another location of their scan, false leaves them out of the read",
                )
            })?;
            let why = doc["why"]
                .as_str()
                .map(str::trim)
                .filter(|w| !w.is_empty())
                .ok_or_else(|| Reply::error(400, "why: what shows this, in a few words"))?;
            let now = nils_registry::time::now_iso();
            let done = nils_registry::review::let_go(registry.store(), id, keep, principal, &now)
                .map_err(|e| match e {
                nils_registry::review::LetGoError::Missing(m) => Reply::error(404, m),
                nils_registry::review::LetGoError::Refused(m) => Reply::error(409, m),
                nils_registry::review::LetGoError::Store(e) => Reply::error(500, e.to_string()),
            })?;
            nils_registry::audit::record(
                registry,
                &nils_registry::audit::Entry {
                    principal,
                    action: nils_registry::audit::Action::ReviewLetGo,
                    scope: serde_json::json!({
                        "review_item": id, "keep": keep, "files": done.files,
                    }),
                    policy: None,
                    job_id: None,
                    details: Some(serde_json::json!({ "why": why })),
                },
            )?;
            Ok(Reply::ok(serde_json::json!({
                "item": id, "keep": keep, "files": done.files,
            })))
        }
        ["api", "decisions", _, "commit"] if post => {
            let id = id_at(2)?;
            let doc = json_body(body)?;
            let done = nils_registry::review::commit_as(
                registry,
                Some(id),
                doc["anyway"].as_bool().unwrap_or(false),
                principal,
                author_of(caller).0,
            )
            .map_err(review_err)?;
            // 2026-11-05: in force means every page reads it, so the scans
            // the decision reaches are re-sorted; UX round 5: as a queued
            // job, so the door answers at once and the page follows it
            let resort = crate::resort_job::queue_resort_committed(
                registry,
                doors.pack_dir.as_deref(),
                principal,
                &done.decisions,
            );
            Ok(Reply::ok(serde_json::json!({
                "committed": done.decisions, "items": done.items,
                "left_out_sealed": done.left_out_sealed, "left_held": done.left_held,
                "resort": resort,
            })))
        }
        ["api", "decisions", _, "withdraw"] if post => {
            let id = id_at(2)?;
            let reopened =
                nils_registry::review::withdraw_as(registry, id, principal, author_of(caller).0)
                    .map_err(review_err)?;
            Ok(Reply::ok(
                serde_json::json!({ "withdrawn": id, "reopened": reopened }),
            ))
        }
        // Record 42 S2: the model registry.
        ["api", "models"] if get => {
            let filter = nils_registry::model::Filter {
                task: query.get("task").map(String::as_str),
                slot: query.get("slot").map(String::as_str),
                state: query.get("state").map(String::as_str),
            };
            let models = nils_registry::model::list(registry.store(), &filter)?;
            // record 55 D4: which of them answers its task and slot now;
            // ruling 22 (b): and the certificate that names each
            let chosen = nils_registry::model::chosen_ids(registry.store())?;
            let certified = nils_registry::model::certified(registry.store())?;
            Ok(Reply::ok(serde_json::json!({
                "count": models.len(),
                "models": models
                    .iter()
                    .map(|m| nils_registry::model::to_json_full(m, &chosen, &certified))
                    .collect::<Vec<_>>(),
            })))
        }
        // Record 55 D4: each task and slot, its models and the one chosen.
        ["api", "models", "tasks"] if get => Ok(Reply::ok(nils_registry::model::tasks_json(
            registry.store(),
            query.get("task").map(String::as_str),
        )?)),
        ["api", "models", "choose"] if post => {
            let doc = json_body(body)?;
            let why = doc["why"].as_str().filter(|w| !w.trim().is_empty());
            let (task, slot) = match &doc["model"] {
                serde_json::Value::Null => {
                    let task = doc["task"].as_str().ok_or_else(|| {
                        Reply::error(
                            400,
                            "model: the model to choose, or null with task (and slot) to send a task back to its default",
                        )
                    })?;
                    let slot = doc["slot"].as_str().unwrap_or("site");
                    nils_registry::model::unchoose(registry, task, slot, principal, why)
                        .map_err(model_err)?;
                    (task.to_string(), slot.to_string())
                }
                reference => {
                    let reference = reference
                        .as_i64()
                        .map(|i| i.to_string())
                        .or_else(|| reference.as_str().map(str::to_string))
                        .ok_or_else(|| {
                            Reply::error(400, "model: an id, a digest or name@version")
                        })?;
                    let Some(m) = nils_registry::model::resolve(registry.store(), &reference)?
                    else {
                        return Err(Reply::error(404, format!("no model {reference}")));
                    };
                    let done = nils_registry::model::choose(registry, m.id, principal, why)
                        .map_err(model_err)?;
                    (done.model.task, done.model.slot)
                }
            };
            let doc = nils_registry::model::tasks_json(registry.store(), Some(&task))?;
            let entry = doc["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|t| t["slot"] == slot.as_str())
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            Ok(Reply::ok(entry))
        }
        ["api", "models"] if post => {
            let doc = json_body(body)?;
            let m = nils_registry::model::register(registry, &doc, principal).map_err(model_err)?;
            Ok(Reply::ok(m.to_json()))
        }
        ["api", "models", _] if get => {
            let id = id_at(2)?;
            let Some(m) = nils_registry::model::get(registry.store(), id)? else {
                return Err(Reply::error(404, format!("no model {id}")));
            };
            let mut doc = m.to_json();
            let events = nils_registry::model::events(registry.store(), id)?;
            // record 55 ruling 31 (a): what the card gained since
            doc["additions"] = serde_json::Value::from(nils_registry::model::additions(&events));
            doc["events"] = serde_json::Value::from(events);
            // record 55 ruling 22 (b): the certificate that names it
            let certified = nils_registry::model::certified(registry.store())?;
            doc["certificate"] = nils_registry::model::certificate_json(&m, &certified);
            Ok(Reply::ok(doc))
        }
        ["api", "models", _, "admit"] if post => {
            let id = id_at(2)?;
            let doc = json_body(body)?;
            let m =
                nils_registry::model::admit(registry, id, &doc, principal).map_err(model_err)?;
            Ok(Reply::ok(m.to_json()))
        }
        ["api", "models", _, "promote"] if post => {
            let id = id_at(2)?;
            let doc = json_body(body)?;
            let done = nils_registry::model::promote(
                registry,
                id,
                principal,
                doc["review_item"].as_i64(),
                doc["why"].as_str(),
            )
            .map_err(model_err)?;
            // record 55 D4: a promotion retires none; the two members stay
            // for a reader of version 7, always empty
            Ok(Reply::ok(serde_json::json!({
                "model": done.model.to_json(),
                "retired": null,
                "retired_models": [],
            })))
        }
        ["api", "models", _, "retire"] if post => {
            let id = id_at(2)?;
            let doc = json_body(body)?;
            let m = nils_registry::model::retire(registry, id, principal, doc["why"].as_str())
                .map_err(model_err)?;
            Ok(Reply::ok(m.to_json()))
        }
        // Record 55 ruling 31 (a): a registered card gains the claims it
        // lacks, additions only, each audited under the caller's name.
        ["api", "models", _, "claims"] if post => {
            let id = id_at(2)?;
            let doc = json_body(body)?;
            let Some(claims) = doc.get("claims") else {
                return Err(Reply::error(
                    400,
                    "claims: the claims to add, in the card's own shape (trained_on, tested, speed)",
                ));
            };
            let done = nils_registry::model::add_claims(
                registry,
                id,
                claims,
                principal,
                doc["why"].as_str(),
                doc["digest"].as_str(),
            )
            .map_err(model_err)?;
            let mut out = done.model.to_json();
            out["added"] = serde_json::json!({"fields": done.fields, "claims": done.added});
            Ok(Reply::ok(out))
        }
        // Record 42 S3: a person's pick, which a pick run leaves standing,
        // and its withdrawal. A pick a person writes is a person's: an
        // agent or a model acting for the principal is refused here, since
        // its answer is evidence for a person and not a pick.
        ["api", "picks"] if post => {
            let (kind, _) = author_of(caller);
            if kind != "person" {
                return Err(Reply::error(
                    403,
                    format!(
                        "a pick is written by a person; X-Nils-Actor names {} acting for {principal}",
                        nils_registry::a_or_an(kind)
                    ),
                ));
            }
            let doc = json_body(body)?;
            let role = doc["role"]
                .as_str()
                .ok_or_else(|| Reply::error(400, "role names the role the pick stands for"))?;
            let stacks: Vec<i64> = doc["stacks"]
                .as_array()
                .map(|a| a.iter().filter_map(serde_json::Value::as_i64).collect())
                .unwrap_or_default();
            let why = doc["why"].as_str().unwrap_or_default();
            let name = doc["pack"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| doors.ask_pack.clone());
            let found = doors.pack_dir.as_ref().and_then(|dir| {
                crate::packs_in(dir)
                    .ok()?
                    .into_iter()
                    .find(|p| p.file_name().is_some_and(|f| *f == *name))
            });
            let Some(found) = found else {
                return Err(Reply::error(
                    409,
                    format!("no pack named {name} is served, and a pick is the pack's"),
                ));
            };
            let pack = nils_pack::load(&found, None)
                .map_err(|e| Reply::error(500, format!("the pack {name}: {e}")))?;
            let scheme = match doc["scheme"].as_str() {
                None | Some("default" | "day") => nils_registry::session::Scheme::default(),
                Some(n) => crate::scheme_named(registry, n)?,
            };
            // record 55, decision 6: a pick made for a dataset or a cohort
            // belongs to the scope whose picks it reads; one of no stack
            // names its occasion
            let named = crate::main_scans::named_scope(registry, query, Some(&doc))?;
            let (owner, made_in) = crate::main_scans::person_scope(registry, named.as_ref())?;
            let occasion = crate::main_scans::occasion_of(registry, &scheme, named.as_ref(), &doc)?;
            let picked = nils_classify::picking::set_person(
                registry,
                &pack,
                &scheme,
                &nils_classify::picking::PersonPick {
                    role,
                    stacks: &stacks,
                    model: doc["pick"].as_str(),
                    why,
                    actor: principal,
                    campaign: None,
                    occasion: occasion.as_ref().map(|(s, d)| (*s, d.as_str())),
                    scope: owner.as_ref(),
                    made_in: made_in.as_deref(),
                },
            )
            .map_err(pick_err)?;
            let mut doc = serde_json::to_value(picked).unwrap_or(serde_json::Value::Null);
            // no date leaves the picks doors (the main-scans study, section
            // 5); the visit is the one the caller named
            if let Some(o) = doc.as_object_mut() {
                o.remove("session_day");
            }
            // the scope whose picks it is, {kind, id, name}, or null for the
            // pack's
            doc["scope"] = owner.as_ref().map_or(
                serde_json::Value::Null,
                nils_registry::pick_rules::Scope::to_json,
            );
            Ok(Reply::created(doc))
        }
        // Record 55, decision 6: a dataset's or a cohort's own main-scan
        // rules, read, as text and saved; saving queues the scope's run
        ["api", "picks", "rules"] if get => crate::main_scans::rules(doors, registry, query),
        // record 55, decision 6: a layer's step alone, which a page asks
        // while it waits or runs, instead of the whole map
        ["api", "picks", "layer-step"] if get => {
            crate::main_scans::layer_step_door(registry, caller, query)
        }
        ["api", "picks", "rules", "text"] if get => crate::main_scans::text(doors, registry, query),
        ["api", "picks", "rules"] if post => {
            crate::main_scans::sized(body)?;
            let doc = json_body(body)?;
            let (version, scope, pack) =
                crate::main_scans::save(doors, registry, query, &doc, principal)?;
            let command = vec![
                "pick".to_string(),
                "run".to_string(),
                format!("--{}", scope.kind.name()),
                scope.name.clone(),
                "--own-rules".to_string(),
                "--pack".to_string(),
                pack,
            ];
            // a version whose run cannot be queued is taken back at once
            let queued = located(doors, registry.store(), command).and_then(|command| {
                nils_registry::job::enqueue_with(
                    registry.store(),
                    &command,
                    Some(&scope.label()),
                    Some(principal),
                    queued_by(caller),
                )
                .map_err(job_err)
            });
            let id = match queued {
                Ok(id) => id,
                Err(e) => {
                    let _ = nils_registry::pick_rules::unsave(registry.store(), &scope, version);
                    return Err(e);
                }
            };
            // the first version takes in the persons' picks made for the
            // scope while it read the pack's
            let carried = if version == 2 {
                nils_registry::pick_rules::carry_person_picks(registry.store(), &scope)?
            } else {
                0
            };
            Ok(Reply::created(serde_json::json!({
                "version": version, "job": id, "scope": scope.to_json(), "carried": carried,
            })))
        }
        // and the map of what the rules, saved or drafted, take for a role
        ["api", "picks", "map"] if post => crate::main_scans::map(
            doors,
            registry,
            caller,
            &crate::main_scans::sized(body).and_then(|_| json_body(body))?,
            crate::main_scans::Door::Map,
        ),
        ["api", "picks", "map", "subjects"] if post => crate::main_scans::map(
            doors,
            registry,
            caller,
            &crate::main_scans::sized(body).and_then(|_| json_body(body))?,
            crate::main_scans::Door::Subjects,
        ),
        ["api", "picks", "map", "strips"] if post => crate::main_scans::map(
            doors,
            registry,
            caller,
            &crate::main_scans::sized(body).and_then(|_| json_body(body))?,
            crate::main_scans::Door::Strips,
        ),
        // Record 55 H2 (round 4): what picking main scans found for a
        // dataset's subjects, per role, and the last run with its report
        ["api", "picks", "summary"] if get => {
            let scheme = query
                .get("scheme")
                .map(String::as_str)
                .filter(|s| !s.is_empty());
            // Wave 7a, the Data page (2026-10-09): a cohort's open members,
            // in place of a dataset's subjects
            if let Some(cohort) = query.get("cohort").filter(|c| !c.is_empty()) {
                return match crate::pick_after::cohort_summary(registry.store(), cohort, scheme)? {
                    Some(doc) => Ok(Reply::ok(doc)),
                    None => Err(Reply::error(404, format!("no cohort named {cohort}"))),
                };
            }
            let name = query
                .get("dataset")
                .filter(|d| !d.is_empty())
                .ok_or_else(|| {
                    Reply::error(
                        400,
                        "dataset names the dataset, by name or id, or cohort the cohort",
                    )
                })?;
            let place = crate::scans::dataset_named(registry, name.trim_start_matches('@'))?;
            Ok(Reply::ok(crate::pick_after::summary(
                registry.store(),
                &place,
                scheme,
            )?))
        }
        // Record 55 H2: a pick run started from the desk, for a cohort's
        // members or a dataset's subjects (or the whole registry), queued
        // as a job; the button a cohort's or a dataset's page carries
        ["api", "picks", "run"] if post => {
            let doc = json_body(body)?;
            let text = |key: &str| -> Result<Option<String>, Reply> {
                match doc.get(key) {
                    None | Some(serde_json::Value::Null) => Ok(None),
                    Some(v) => v
                        .as_str()
                        .map(|t| Some(t.trim().trim_start_matches('@').to_string()))
                        .filter(|t| t.as_ref().is_some_and(|t| !t.is_empty()))
                        .ok_or_else(|| Reply::error(400, format!("{key}: a name"))),
                }
            };
            let (cohort, dataset) = (text("cohort")?, text("dataset")?);
            let pack = text("pack")?.unwrap_or_else(|| "mri".to_string());
            let scheme = text("scheme")?;
            let mut command = vec!["pick".to_string(), "run".to_string()];
            let target = match (&cohort, &dataset) {
                (Some(_), Some(_)) => {
                    return Err(Reply::error(
                        400,
                        "a pick run is for a cohort or a dataset, not both",
                    ));
                }
                (Some(c), None) => {
                    if nils_registry::cohort::by_name(registry.store(), c)?.is_none() {
                        return Err(Reply::error(404, format!("no cohort named {c}")));
                    }
                    command.extend(["--cohort".to_string(), c.clone()]);
                    format!("cohort:{c}")
                }
                (None, Some(d)) => {
                    let is_dataset = nils_registry::place::by_name(registry.store(), d)?
                        .is_some_and(|p| {
                            p.role == nils_registry::place::Role::Source && p.retired_at.is_none()
                        });
                    if !is_dataset {
                        return Err(Reply::error(404, format!("no dataset named {d}")));
                    }
                    command.extend(["--dataset".to_string(), d.clone()]);
                    format!("dataset:{d}")
                }
                (None, None) => "registry".to_string(),
            };
            if !crate::chain::pack_has_picks(doors.pack_dir.as_deref(), &pack) {
                return Err(Reply::error(
                    409,
                    format!(
                        "no pack named {pack} that declares picks is served, so there is nothing to pick"
                    ),
                ));
            }
            command.extend(["--pack".to_string(), pack]);
            if let Some(n) = scheme
                && n != "default"
                && n != "day"
            {
                crate::scheme_named(registry, &n)?;
                command.extend(["--scheme-name".to_string(), n]);
            }
            let command = located(doors, registry.store(), command)?;
            let id = nils_registry::job::enqueue_with(
                registry.store(),
                &command,
                Some(&target),
                Some(principal),
                queued_by(caller),
            )
            .map_err(job_err)?;
            Ok(Reply::accepted(serde_json::json!({
                "job": id, "state": "queued", "for": target, "command": command,
            })))
        }
        ["api", "picks", _, "withdraw"] if post => {
            // a person's pick is a person's to withdraw, as it is theirs to
            // write
            let (kind, _) = author_of(caller);
            if kind != "person" {
                return Err(Reply::error(
                    403,
                    format!(
                        "a pick is withdrawn by a person; X-Nils-Actor names {} acting for {principal}",
                        nils_registry::a_or_an(kind)
                    ),
                ));
            }
            let id = id_at(2)?;
            let doc = json_body(body)?;
            // record 55, decision 6: named, the pick must be of the scope
            // the person is looking at
            let named = crate::main_scans::named_scope(registry, query, Some(&doc))?;
            let (owner, _) = crate::main_scans::person_scope(registry, named.as_ref())?;
            let done = nils_classify::picking::withdraw_person(
                registry,
                id,
                principal,
                doc["why"].as_str(),
                named.as_ref().map(|_| owner.as_ref()),
            )
            .map_err(pick_err)?;
            Ok(Reply::ok(
                serde_json::to_value(done).unwrap_or(serde_json::Value::Null),
            ))
        }
        // Wave 5 section 12.2: every event on one object, in order.
        ["api", "depends", kind, id] if get => {
            match crate::depends::of(doors, registry, kind, id)? {
                crate::depends::Outcome::Closure(c) => Ok(Reply::ok(
                    serde_json::to_value(c).unwrap_or(serde_json::Value::Null),
                )),
                crate::depends::Outcome::NoKind => Err(Reply::error(
                    404,
                    format!(
                        "{kind} is not a kind the dependency door serves; the kinds are {}",
                        crate::depends::KINDS.join(", ")
                    ),
                )),
                crate::depends::Outcome::NoObject => {
                    Err(Reply::error(404, format!("no {kind} {id}")))
                }
            }
        }
        ["api", "timeline", kind, _] if get => {
            let id = id_at(3)?;
            // record 48, D1 of the move: a review item about a stack of a
            // sample sealed now has no timeline to show, and a sealed stack's
            // own keeps its arrival and loses what any system said of it
            if *kind == "review" {
                unsealed_item(registry, caller, id)?;
            }
            let sealed_stack =
                *kind == "stack" && crate::campaigns::blind_to(registry.store(), caller, id)?;
            match crate::timeline::of(registry, kind, id).map_err(|e| Reply::error(500, e))? {
                crate::timeline::Outcome::Events(mut events) if sealed_stack => {
                    events.retain(|e| matches!(e.kind.as_str(), "landed" | "classified"));
                    for e in events.iter_mut().filter(|e| e.kind == "classified") {
                        e.summary = "classified; what the classifier said is withheld while the stack is sealed (record 48)".into();
                    }
                    Ok(Reply::ok(serde_json::json!({
                        "kind": kind, "id": id, "count": events.len(), "events": events, "sealed": true,
                    })))
                }
                crate::timeline::Outcome::Events(events) => Ok(Reply::ok(serde_json::json!({
                    "kind": kind, "id": id, "count": events.len(), "events": events,
                }))),
                crate::timeline::Outcome::NoKind => Err(Reply::error(
                    404,
                    format!(
                        "{kind} is not a kind the timeline serves; the kinds are {}",
                        crate::timeline::KINDS.join(", ")
                    ),
                )),
                crate::timeline::Outcome::NoObject => {
                    Err(Reply::error(404, format!("no {kind} {id}")))
                }
            }
        }
        _ => Err(Reply::error(
            404,
            format!("{method} {path} is not a door; GET /api/capabilities lists them"),
        )),
    }
}

/// The verbs a queued command line may start with: what the door runs
/// through a worker, and nothing that reads a file the caller names.
const QUEUEABLE: &[&str] = &[
    // Wave 5 §12.7: the viewing pyramid of a stack, into a working place.
    "pyramid",
    // Wave 4c §6.5: an archive as a job, and its check; never a restore.
    "backup",
    "verify",
    "digest",
    // Record 26 §3 and §7: the pseudonymise step of a dataset, and the
    // whole thread of one as a chain.
    "pseudonymize",
    "bring-in",
    // Record 55 E5: scoring at arrival, a bring-in's last step.
    "score",
    // Record 26 §1: `place originals`, the acts on a dataset's originals;
    // no other place verb is a job.
    "place",
    "fingerprint",
    "classify",
    "pick",
    "release",
    "handover",
    // Wave 4c §6.5: `linkage import` over a pre-registered location; the
    // CSV is named as @root/relative and never as a path of the host.
    "linkage",
    // Wave 4b §7: `session rebuild`, the cache built under the worker's
    // principal, never by a read door.
    "session",
    // Wave 4b §12.2: `ask run` and `ask promote`, the unbounded path and
    // the promotion, both jobs.
    "ask",
    // Record 43 S2: a pipeline over a frozen selection, a `pipeline` job.
    "run",
    // Record 55 H3: a result's parts and its layer on a scan.
    "derivative",
];

/// The grants of the verbs the door queues: `POST /api/jobs` needs any of
/// them, and each verb its own (`verb_needs`).
const JOB_GRANTS: &[&str] = &[
    "data:work",
    "database:work",
    "pipelines:work",
    "query:work",
    "release:work",
];

/// The scope a viewer door names: a dataset by its name or id, or a
/// cohort by its name, the segment decoded once.
fn viewer_scope(
    registry: &mut Registry,
    kind: &str,
    name: &str,
) -> Result<crate::viewer::Scope, Reply> {
    let name = decoded(name);
    match kind {
        "cohorts" => crate::viewer::Scope::cohort(registry, &name),
        _ => crate::viewer::Scope::dataset(registry, &name),
    }
}

/// A page of a scope's scans (record 55 H2, and the dataset viewer since
/// 2026-10-09): `limit`, `after` and `pictures` as they were, and at most
/// one of `session` (a session the cache holds) and `studies` (the studies
/// of a visit it does not hold), which narrow the page to one visit. Each
/// scan has its names, datatype and axes, the viewer's facts and its open
/// questions; with `pictures`, its picture.
fn scans_door(
    doors: &Doors,
    registry: &mut Registry,
    caller: &Caller,
    scope: &crate::viewer::Scope,
    query: &HashMap<String, String>,
) -> Result<Reply, Reply> {
    let limit = match query.get("limit") {
        Some(l) => l
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=crate::scans::SCANS_MOST).contains(n))
            .ok_or_else(|| {
                Reply::error(400, format!("limit is 1 to {}", crate::scans::SCANS_MOST))
            })?,
        None => crate::scans::SCANS_PAGE,
    };
    let after = match query.get("after").filter(|a| !a.is_empty()) {
        Some(a) => Some(
            a.parse::<i64>()
                .map_err(|_| Reply::error(400, "after is a scan's stack id, as `next` gave it"))?,
        ),
        None => None,
    };
    let pictures = query
        .get("pictures")
        .is_some_and(|p| matches!(p.as_str(), "1" | "true"));
    let session = query.get("session").filter(|s| !s.is_empty());
    let studies = query.get("studies").filter(|s| !s.is_empty());
    let visit = match (session, studies) {
        (Some(_), Some(_)) => {
            return Err(Reply::error(
                400,
                "session or studies: one visit, named one way",
            ));
        }
        (Some(s), None) => Some(crate::scans::Visit::Session(s.parse::<i64>().map_err(
            |_| Reply::error(400, "session is a session's id, as the visits door gave it"),
        )?)),
        (None, Some(list)) => {
            let ids = list
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.parse::<i64>())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| {
                    Reply::error(
                        400,
                        "studies is a comma list of study ids, as the visits door gave them",
                    )
                })?;
            if ids.is_empty() || ids.len() > crate::viewer::VISIT_STUDIES_MOST {
                return Err(Reply::error(
                    400,
                    format!(
                        "studies names 1 to {} studies",
                        crate::viewer::VISIT_STUDIES_MOST
                    ),
                ));
            }
            Some(crate::scans::Visit::Studies(ids))
        }
        (None, None) => None,
    };
    let mut doc = crate::scans::page(
        registry,
        &caller.access,
        scope,
        visit.as_ref(),
        limit,
        after,
    )?;
    // the dataset view: each scan's names, datatype and axes
    let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
    crate::scans::with_names(registry, pack.as_deref(), &mut doc)?;
    // the dataset viewer: its family, its physics and its main roles
    crate::viewer::with_facts(registry, pack.as_deref(), &mut doc, scope)?;
    // record 55 H2: each scan's picture inline and its open questions, so
    // a page of the grid is one request
    if pictures {
        // with `links=1` each picture is the address of the preview door's
        // middle plane rather than its bytes (the Data page's speed)
        let links = query
            .get("links")
            .is_some_and(|p| matches!(p.as_str(), "1" | "true"));
        crate::scans::with_pictures(registry, caller, &doors.home, &mut doc, links)?;
    }
    Ok(Reply::ok(doc))
}

/// What a door needs (the suite contract, version 2): a grant, any of two,
/// or two at once, and the lowest detail. A door not named here needs a
/// grant, any grant: the capabilities, the status, the summary, the
/// calendar and the event stream. Every door reads this table, the ask
/// doors and the MCP door's tools included, and the policy rows are read
/// from it.
pub(crate) fn door(method: &str, segs: &[&str]) -> (Need, Detail) {
    use Detail::{Plain, Quasi};
    // record 55 D3, D6, D7: the review rule's doors, before the table's
    // wider patterns
    if let Some(n) = crate::review_rule::door(method, segs) {
        return n;
    }
    // site participation (2026-11-01): an administrator's doors
    if let Some(n) = crate::participate::door(method, segs) {
        return n;
    }
    // record 56 §6.4, §6.5: the Rules page's doors
    if let Some(n) = crate::rule_changes::door(method, segs) {
        return n;
    }
    // gate T31, step 22.8: the clinical vocabulary and importer
    if let Some(n) = crate::clinical_doors::door(method, segs) {
        return n;
    }
    // record 56 §6.3: Review round 1's questions, before the table's
    // pattern for one item
    if let Some(n) = crate::review_questions::door(method, segs) {
        return n;
    }
    // UX round 1: what models proposed, per model and axis, before the
    // table's pattern for one item
    if let Some(n) = crate::proposal_doors::door(method, segs) {
        return n;
    }
    // UX round 5: the batch accept grid of a model's proposals
    if let Some(n) = crate::proposal_grid::door(method, segs) {
        return n;
    }
    // UX round 2: where a scan's labels came from, and its re-sort
    if let Some(n) = crate::origins::door(method, segs) {
        return n;
    }
    match (method, segs) {
        // the Query page: reading and running questions
        (
            "GET",
            [
                "api",
                "ask",
                "schema" | "catalog" | "guide" | "documents" | "handles" | "selections",
            ],
        )
        | ("GET", ["api", "ask", "catalog", _])
        | ("GET", ["api", "ask", "catalog", _, _, "values"])
        | ("GET", ["api", "ask", "documents" | "selections" | "handles", _])
        | ("GET", ["api", "ask", "handles", _, "rows"])
        | (
            "POST",
            [
                "api",
                "ask",
                "draft" | "diff" | "validate" | "run" | "explain" | "options" | "apply"
                | "diagnose" | "preview" | "profile" | "describe" | "start",
            ],
        ) => (Need::One("query:see"), Plain),
        // Wave 5 §12.7: the viewer's pixels are quasi-identifying; record
        // 48: a rater without query:see reads the pictures of the stacks of
        // their own open campaigns, checked at the door itself
        ("GET", ["api", "instances", _, ..]) => {
            (Need::AnyOf(&["query:see", "campaigns:work"]), Quasi)
        }
        ("GET", ["api", "depends" | "timeline", _, _]) => {
            (Need::AnyOf(&["data:see", "query:see"]), Plain)
        }
        // saving what a question is; Wave 5 §12.1: a saved selection and an
        // identifier list are quasi-identifying territory
        ("POST", ["api", "ask", "documents" | "jobs"]) => (Need::One("query:work"), Plain),
        // record 55 K6: keeping a card is saving it, so it needs the same
        ("PUT" | "DELETE", ["api", "ask", "documents", _, "kept"]) => {
            (Need::One("query:work"), Plain)
        }
        ("PUT", ["api", "ask", "selections", _]) | ("POST", ["api", "ask", "values"]) => {
            (Need::One("query:work"), Quasi)
        }
        // the Data page
        ("GET", ["api", "sources" | "packs" | "batches"])
        | ("GET", ["api", "packs" | "batches", _]) => (Need::One("data:see"), Plain),
        ("GET", ["api", "places"]) => (Need::AnyOf(&["data:see", "places:see"]), Plain),
        // Wave 7a: a dataset's scans, read as its card is, and what it
        // holds and where it is (2026-10-09)
        ("GET", ["api", "datasets", _, "scans" | "summary"]) => (Need::One("data:see"), Plain),
        // the dataset viewer (2026-10-09): a dataset's or a cohort's
        // subjects, one subject's visits and a cohort's scans, read as a
        // dataset's scans are, quasi-identifying fields shaped below quasi
        ("GET", ["api", "datasets" | "cohorts", _, "subjects"])
        | ("GET", ["api", "datasets" | "cohorts", _, "subjects", _, "visits"])
        | ("GET", ["api", "cohorts", _, "scans"])
        // record 55 H3, Browse: the whole registry's, read as a dataset's
        | ("GET", ["api", "subjects"])
        | ("GET", ["api", "subjects", _, "sessions"])
        | ("GET", ["api", "sessions", _, "stacks"])
        | ("GET", ["api", "scans"]) => (Need::One("data:see"), Plain),
        // record 55 H3: a cohort's picks for its heatmap, read on the
        // cohort's page and in Review
        ("GET", ["api", "cohorts", _, "picks"]) => (Need::AnyOf(&["data:see", "review:see"]), Plain),
        // record 26 §1: what becomes of a dataset's originals. What an act
        // would do is Data reading; the acts themselves move and delete
        // identified files, so they are Data work at detail sensitive.
        ("GET", ["api", "places", _, "originals"]) => (Need::One("data:see"), Plain),
        // Wave 7a: a root's folders, read, nothing changed
        ("GET", ["api", "places", _, "folders"]) | ("GET", ["api", "places", _, "folders", _]) => {
            (Need::AnyOf(&["data:see", "places:see"]), Plain)
        }
        ("POST", ["api", "places", _, "originals"]) => (Need::One("data:work"), Detail::Sensitive),
        ("POST", ["api", "ingest", "folders" | "look" | "probe"]) => {
            (Need::One("data:work"), Plain)
        }
        // record 26 §9: the cohorts are Data work, a promotion among them
        ("GET", ["api", "cohorts"]) | ("GET", ["api", "cohorts", _]) => {
            (Need::One("data:see"), Plain)
        }
        ("POST", ["api", "cohorts"])
        | ("PUT", ["api", "cohorts", _])
        | ("POST", ["api", "cohorts", _, "members"])
        | ("POST", ["api", "ask", "handles", _, "promote"]) => (Need::One("data:work"), Plain),
        // record 26 §15: the identifier types and the held list are counts
        // and shapes; the map applied, the held reveal and the merge read
        // identifiers. The imports door answers a dry run at plain and
        // checks sensitive itself for the apply.
        ("GET", ["api", "linkage", "types" | "held"])
        | ("GET", ["api", "linkage", "held", "ids"]) => (Need::One("data:see"), Plain),
        ("POST", ["api", "linkage", "types" | "imports"])
        | ("POST", ["api", "linkage", "held", "code"]) => (Need::One("data:work"), Plain),
        ("POST", ["api", "linkage", "held", "reveal"]) | ("POST", ["api", "linkage", "merge"]) => {
            (Need::One("data:work"), Detail::Sensitive)
        }
        // record 55, ruling 35 (c): what `nils linkage show`, `link`,
        // `unlink` and `purge` do at the keyboard is an admin's at the door:
        // Data work with the install's work, which no ladder step below
        // admin holds, at detail sensitive
        ("POST", ["api", "linkage", "show" | "links" | "purge"])
        | ("POST", ["api", "linkage", "links", _, "unlink"]) => {
            (Need::Both("data:work", "install:work"), Detail::Sensitive)
        }
        // record 55, ruling 35 (c): the key store is read on the Backups
        // page; a key added or taken away is an admin's, at detail
        // sensitive, and the password of a handover is the work of whoever
        // hands a release over, at detail sensitive
        ("GET", ["api", "keys"]) => (Need::One("database:see"), Plain),
        ("POST", ["api", "keys"]) | ("POST", ["api", "keys", _, "remove"]) => {
            (Need::Both("database:work", "install:work"), Detail::Sensitive)
        }
        // record 55, ruling 35 (c): the handovers are read on the Release
        // page, and by whoever may show a handover's password; showing one is
        // that grant's, or the release's maker's, checked at the door
        ("GET", ["api", "handovers"]) => {
            (Need::AnyOf(&["release:see", "handover-password:see"]), Plain)
        }
        ("POST", ["api", "handovers", _, "password"]) => {
            (Need::AnyOf(&["handover-password:see", "release:see"]), Plain)
        }
        // record 55, ruling 24: one ID a caller gives, turned into its
        // subject code, for anyone who may use the data that subject is in;
        // a subject code is quasi-identifying. An ID that identifies a person
        // anywhere needs data:work at detail sensitive, checked at the door
        // itself since the type is in the body
        ("POST", ["api", "linkage", "resolve"]) => {
            (Need::AnyOf(&["data:see", "query:see"]), Quasi)
        }
        // record 55 H2: a pick run is the pick verb queued, which is
        // Pipelines work as at the jobs door
        ("POST", ["api", "picks", "run"]) => (Need::One("pipelines:work"), Plain),
        // record 55, decision 6: a scope's main-scan rules and their map are
        // read as the picks summary is; saving them queues a pick run
        ("GET", ["api", "picks", "rules"])
        | ("GET", ["api", "picks", "rules", "text"])
        | ("POST", ["api", "picks", "map"])
        | ("POST", ["api", "picks", "map", "subjects" | "strips"]) => {
            (Need::AnyOf(&["data:see", "pipelines:see"]), Plain)
        }
        ("POST", ["api", "picks", "rules"]) => (Need::One("pipelines:work"), Plain),
        // a layer's step over a scope: read by whoever reads the map or a
        // cohort's heatmap
        ("GET", ["api", "picks", "layer-step"]) => {
            (Need::AnyOf(&["data:see", "pipelines:see", "review:see"]), Plain)
        }
        // 2026-10-10: a step's run is a pipeline run queued, which reads
        // pixels: Pipelines work at detail quasi, as `run` at the jobs door
        ("POST", ["api", "datasets" | "cohorts" | "selections", _, "steps", _, "run"]) => {
            (Need::One("pipelines:work"), Quasi)
        }
        // 2026-11-06: what a step's run over a saved selection would go over,
        // counted as the funnel counts a selection: no row leaves it
        ("GET", ["api", "selections", _, "steps"]) => {
            (Need::AnyOf(&["pipelines:see", "query:see"]), Plain)
        }
        // record 55 H2 (round 4): counts of a dataset's picks, for its card
        ("GET", ["api", "picks", "summary"]) => {
            (Need::AnyOf(&["data:see", "pipelines:see"]), Plain)
        }
        // the Review page, and the knob engine of Wave 4c §6.6; record 26
        // §11: why a stack was judged so is a review reading
        ("GET", ["api", "review" | "overlays" | "quarantine"])
        | ("GET", ["api", "review" | "overlays" | "explain", _])
        | ("GET", ["api", "classify", "signals"])
        | ("GET", ["api", "packs", _, "disagreements"]) => (Need::One("review:see"), Plain),
        // record 56 §5.4: rehearsing a rule change writes nothing; it is the
        // work of whoever proposes one, a pipeline's operator or the
        // reviewer an overlay is proposed by
        ("POST", ["api", "packs", _, "rehearse"]) => {
            (Need::AnyOf(&["pipelines:work", "review:work"]), Plain)
        }
        ("POST", ["api", "review", _, "apply" | "accept" | "let-go"])
        | ("POST", ["api", "decisions", _, "commit" | "withdraw"])
        | ("POST", ["api", "picks"])
        | ("POST", ["api", "picks", _, "withdraw"])
        | ("POST", ["api", "classify", "try"])
        | ("POST", ["api", "overlays"]) => (Need::One("review:work"), Plain),
        // adopting a rule changes how data is sorted: work on both pages
        ("POST", ["api", "overlays", _, "adopt"]) => {
            (Need::Both("review:work", "data:work"), Plain)
        }
        // the Release page
        ("GET", ["api", "releases"]) | ("POST", ["api", "select"]) => {
            (Need::One("release:see"), Plain)
        }
        ("POST", ["api", "releases" | "handovers"]) => (Need::One("release:work"), Plain),
        // the rehearsal of a release's names is the work of whoever cuts it;
        // the values in its answer are for a caller who reads identifiers,
        // which the door itself decides
        ("POST", ["api", "releases", "names"]) => (Need::One("release:work"), Plain),
        // the Pipelines page; a queued verb needs its own grant and a cancel
        // the grant of the job's verb, both checked at the door itself
        ("GET", ["api", "jobs"]) | ("GET", ["api", "jobs", _]) => {
            (Need::One("pipelines:see"), Plain)
        }
        // record 55 H2, round 5: a job's log, read by whoever may run its
        // verb, at that verb's detail and never below quasi (the door's own
        // check names the verb)
        ("GET", ["api", "jobs", _, "log"]) => (Need::AnyOf(JOB_GRANTS), Quasi),
        // a pipeline run's logs: its units' words, at quasi as its units are
        ("GET", ["api", "pipeline-runs", _, "log"])
        | ("GET", ["api", "pipeline-runs", _, "units", _, "log"]) => {
            (Need::One("pipelines:see"), Quasi)
        }
        ("POST", ["api", "sessions", "rebuild"]) => (Need::One("pipelines:work"), Plain),
        // record 42 S4: what pipelines make; the bytes are drawn from the
        // pixels, so they open at detail quasi like the viewer's
        ("GET", ["api", "derivatives"]) | ("GET", ["api", "derivatives", _]) => {
            (Need::One("pipelines:see"), Plain)
        }
        ("GET", ["api", "derivatives", _, "content"]) => (Need::One("pipelines:see"), Quasi),
        // record 55 H3, job type 3: a result's parts are numbers and
        // positions, its layer on a scan follows anatomy as the pixels do;
        // without pipelines:see a rater reads them through an open campaign
        // that holds the result, checked at the door itself
        ("GET", ["api", "derivatives", _, "parts"]) => (
            Need::AnyOf(&["pipelines:see", "campaigns:see", "campaigns:work"]),
            Plain,
        ),
        ("GET", ["api", "derivatives", _, "layers", ..]) => (
            Need::AnyOf(&["pipelines:see", "campaigns:see", "campaigns:work"]),
            Quasi,
        ),
        // record 55 H3, section 8.5: one result checked by a person, and its
        // check withdrawn, as a reviewer decides
        ("POST", ["api", "derivatives", _, "check"])
        | ("POST", ["api", "derivatives", _, "check", "withdraw"]) => {
            (Need::One("review:work"), Plain)
        }
        // record 55 H2: the lane and the secrets are read on the Pipelines
        // page; adding a pipeline, setting the lane or a secret brings an
        // image or a site's file into what runs, an admin's
        ("GET", ["api", "pipelines", "lane" | "secrets"]) => (Need::One("pipelines:see"), Plain),
        // gate T31, step 15.8: the runtime and the starter catalog are read
        // on the Pipelines page; choosing a runtime or seeding the catalog
        // changes what runs and where, an admin's
        ("GET", ["api", "pipelines", "runtime" | "starters"]) => {
            (Need::One("pipelines:see"), Plain)
        }
        ("PUT", ["api", "pipelines", "runtime" | "starters"])
        | ("POST", ["api", "pipelines", "starters", "seed"]) => {
            (Need::One(nils_pipeline::failure::INSTALL_GRANT), Plain)
        }
        // a run's seeds name stacks and the values suggested for them
        ("GET", ["api", "pipeline-runs", _, "seeds"]) => (Need::One("pipelines:see"), Plain),
        ("POST", ["api", "pipelines"])
        | ("PUT", ["api", "pipelines", "lane"])
        | ("PUT" | "DELETE", ["api", "pipelines", "secrets", _]) => {
            (Need::One(nils_pipeline::failure::INSTALL_GRANT), Plain)
        }
        // record 55 H2: the kept session schemes, read and kept from the
        // release form
        ("GET", ["api", "session-schemes"]) => (Need::One("release:see"), Plain),
        ("POST", ["api", "session-schemes"]) => (Need::One("release:work"), Plain),
        // record 43: the catalog and the runs are the Pipelines page's
        ("GET", ["api", "pipelines" | "pipeline-runs"])
        | ("GET", ["api", "pipelines" | "pipeline-runs", _]) => (Need::One("pipelines:see"), Plain),
        // record 57 P1 and P10: a catalog version's pack and its replay over
        // the registry read the Pipelines page's data and write nothing
        ("GET", ["api", "pipelines", _, "pack" | "replay"]) => (Need::One("pipelines:see"), Plain),
        ("GET", ["api", "pipeline-runs", _, "numbers"]) => (Need::One("pipelines:see"), Plain),
        // record 49 A3: the pre-flight reads and starts nothing
        ("POST", ["api", "pipelines", _, "preflight"]) => (Need::One("pipelines:see"), Plain),
        // Wave 7b A7: the workflow catalog and its plan read the Pipelines
        // page's data; adding a workflow and starting a run change what runs
        ("GET", ["api", "workflows" | "workflow-runs"])
        | ("GET", ["api", "workflows" | "workflow-runs", _])
        | ("POST", ["api", "workflows", _, "plan"]) => (Need::One("pipelines:see"), Plain),
        ("POST", ["api", "workflows"]) => (Need::One(nils_pipeline::failure::INSTALL_GRANT), Plain),
        ("POST", ["api", "workflows", _, "run"]) => (Need::One("pipelines:work"), Plain),
        // record 58 P5: provenance names a result's inputs and its steps
        ("GET", ["api", "provenance", _, _]) => {
            (Need::AnyOf(&["pipelines:see", "data:see"]), Plain)
        }
        // record 58 P4: the funnel counts a selection through a pipeline, as
        // the pre-flight reads it, and writes nothing but the handles
        ("GET", ["api", "funnel"]) => (Need::One("pipelines:see"), Plain),
        // 2026-10-12: what the engine runs beside itself is read on the
        // Pipelines page and the Parts page; installing it is an admin's
        ("GET", ["api", "tools"]) => (Need::AnyOf(&["install:see", "pipelines:see"]), Plain),
        // record 57 P5: the software place is read on the Settings > Software
        // page and the Pipelines page; every act in it is an admin's
        ("GET", ["api", "software"]) => (Need::AnyOf(&["install:see", "pipelines:see"]), Plain),
        ("POST", ["api", "software", "install" | "register"])
        | ("POST", ["api", "software", _, _, "verify" | "accept" | "forget"])
        | ("DELETE", ["api", "software", _, _]) => {
            (Need::One(nils_pipeline::failure::INSTALL_GRANT), Plain)
        }
        // gate T31, step 15.7: the install from a file is the same act
        ("POST", ["api", "tools", _, "install" | "install-file"]) => {
            (Need::One(nils_pipeline::failure::INSTALL_GRANT), Plain)
        }
        ("POST", ["api", "derivatives"]) => (Need::One("pipelines:work"), Plain),
        ("POST", ["api", "jobs"]) | ("POST", ["api", "jobs", _, "cancel" | "resume"]) => {
            (Need::AnyOf(JOB_GRANTS), Plain)
        }
        // the settings pages
        ("POST", ["api", "places"]) | ("PUT", ["api", "places", _]) => {
            (Need::One("places:work"), Plain)
        }
        // exploring writes the sources' folders and rows (2026-10-10)
        ("POST", ["api", "places", "explore"]) => (Need::Both("places:work", "data:work"), Plain),
        ("GET", ["api", "backups"]) => (Need::One("database:see"), Plain),
        ("PUT", ["api", "backups", "schedule"]) | ("PUT", ["api", "settings"]) => {
            (Need::One("database:work"), Plain)
        }
        ("GET", ["api", "audit" | "custody"]) => (Need::One("audit:see"), Plain),
        // record 42 R7: the model registry has grants of its own
        ("GET", ["api", "models"]) | ("GET", ["api", "models", _]) => {
            (Need::One("models:see"), Plain)
        }
        ("POST", ["api", "models"])
        | ("POST", ["api", "models", "choose"])
        | ("POST", ["api", "models", _, _]) => (Need::One("models:work"), Plain),
        // record 42: the campaigns, the label sets and the commit by filter
        (m, s) if crate::campaigns::door(m, s).is_some() => {
            crate::campaigns::door(m, s).unwrap_or((Need::Any, Plain))
        }
        _ => (Need::Any, Plain),
    }
}

/// What a queued command needs by its verb: the grant, and the lowest
/// detail; none for an ask verb the door does not queue.
pub(crate) fn verb_needs(command: &[String]) -> Option<(&'static str, Detail)> {
    let verb = command.first().map(String::as_str).unwrap_or_default();
    Some(match (verb, command.get(1).map(String::as_str)) {
        ("digest", _) => ("data:work", Detail::Plain),
        // record 26 §3: the pseudonymiser reads the identifiers it replaces;
        // bring-in is checked by its first step at the door, and this is
        // what a cancel of it needs
        ("pseudonymize", _) => ("data:work", Detail::Sensitive),
        ("bring-in", _) => ("data:work", Detail::Plain),
        // record 26 §1: vaulting or purging a dataset's originals moves and
        // deletes the identified files themselves
        ("place", Some("originals")) => ("data:work", Detail::Sensitive),
        // a linkage import reads the identifiers it links
        ("linkage", _) => ("data:work", Detail::Sensitive),
        ("release" | "handover", _) => ("release:work", Detail::Plain),
        // record 26 §9: a promotion is a cohort act, which is Data work
        ("ask", Some("promote")) => ("data:work", Detail::Plain),
        ("ask", Some("run")) => ("query:work", Detail::Plain),
        // UX round 6: a band of a model's proposals accepted as a job is
        // review work, and so is its cancel
        ("review", Some("proposals-accept-band")) => ("review:work", Detail::Plain),
        // record 41: the vote matrix is a read that writes a file where it
        // is told, which no door queues
        ("classify", Some("votes")) => return None,
        ("fingerprint" | "classify" | "pick" | "session" | "pyramid", _) => {
            ("pipelines:work", Detail::Plain)
        }
        // record 55 E5: scoring at arrival queues runs, each held to what a
        // run needs when it is queued
        ("score", _) => ("pipelines:work", Detail::Plain),
        // record 55 H3: a result's parts and its layer on a scan
        ("derivative", Some("parts" | "layer")) => ("pipelines:work", Detail::Plain),
        // record 43 S2: a pipeline reads pixels, which open at quasi
        ("run", _) => ("pipelines:work", Detail::Quasi),
        ("backup" | "verify", _) => ("database:work", Detail::Plain),
        _ => return None,
    })
}

/// Why a job has no log to read, in plain words: it has not started, it
/// ran on another machine whose disk keeps it, or it ran before the engine
/// kept jobs' logs or from a command line whose output went to its terminal.
fn job_log_missing(job: &nils_registry::job::Job) -> String {
    let id = job.id;
    if job.state == nils_registry::job::State::Queued {
        return format!("job {id} has not started; its log begins when a worker takes it");
    }
    match job.host.as_deref() {
        Some(h) if h != nils_registry::job::hostname() => {
            format!("job {id} ran on another machine, {h}, whose disk keeps its log")
        }
        _ => format!(
            "job {id} kept no log: it ran before the engine kept jobs' logs, or from a command line whose output went to its terminal"
        ),
    }
}

/// The grant a cancel needs: the grant of the job's verb. A job a door
/// queued names its command line; one the command line claimed names its
/// verb as its kind, and a kind no door queues is a pipeline's.
fn cancel_needs(job: &nils_registry::job::Job) -> &'static str {
    if let Some((grant, _)) = job.queued().as_deref().and_then(verb_needs) {
        return grant;
    }
    match job.kind.as_str() {
        "digest" | "ingest" | "pseudonymize" | "bring-in" | "linkage" | "linkage-purge"
        | "clinical-import" | "originals" | "place" => "data:work",
        "release" | "handover" => "release:work",
        "backup" | "verify" => "database:work",
        "ask" if job.args["cohort"].is_string() => "data:work",
        "ask" => "query:work",
        _ => "pipelines:work",
    }
}

/// The release door's expert options, as the capabilities name them.
pub(crate) const RELEASE_EXPERT: [&str; 10] = [
    "localizers",
    "synthetic",
    "dicom",
    "converter",
    "compress",
    "authors",
    "categories",
    "uid_root",
    "picked",
    "roles",
];

/// The release door's expert options (gate T31, step 13.8), as the flags of
/// `nils release`: where localizers and a vendor's synthetic contrasts go
/// and which stacks are also written as DICOM in a BIDS tree, the
/// converter, uncompressed NIfTI, the authors, the categories of element
/// removed, the UID root, only the picked stacks, and only stacks of some
/// roles. Each is checked here with the parser the command uses, so a bad
/// one is refused before a job is queued. The converter is the word
/// dcm2niix, the engine's own, for anyone; a path only from an admin, and
/// only to a file it would trust ([`converter_path`]): the job runs it.
pub(crate) fn release_expert_flags(
    doc: &serde_json::Value,
    may_install: bool,
) -> Result<Vec<String>, Reply> {
    use nils_release::bids::place::{Dicom, Localizers, Synthetic};
    let mut out: Vec<String> = Vec::new();
    let word = |key: &str| -> Result<Option<&str>, Reply> {
        match &doc[key] {
            serde_json::Value::Null => Ok(None),
            serde_json::Value::String(s) => Ok(Some(s.trim()).filter(|s| !s.is_empty())),
            _ => Err(Reply::error(400, format!("{key} is a word"))),
        }
    };
    let words = |key: &str| -> Result<Vec<String>, Reply> {
        match &doc[key] {
            serde_json::Value::Null => Ok(Vec::new()),
            serde_json::Value::Array(a) => a
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| Reply::error(400, format!("{key} is a list of words")))
                })
                .collect(),
            serde_json::Value::String(s) => Ok(s
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()),
            _ => Err(Reply::error(400, format!("{key} is a list of words"))),
        }
    };
    if let Some(v) = word("localizers")? {
        Localizers::parse(v).ok_or_else(|| {
            Reply::error(
                400,
                format!("localizers is sourcedata, datatype, anat or drop, not {v}"),
            )
        })?;
        out.extend(["--localizers".into(), v.into()]);
    }
    if let Some(v) = word("synthetic")? {
        Synthetic::parse(v).ok_or_else(|| {
            Reply::error(
                400,
                format!("synthetic is folder, anat or derivatives, not {v}"),
            )
        })?;
        out.extend(["--synthetic".into(), v.into()]);
    }
    if let Some(v) = word("dicom")? {
        Dicom::parse(v)
            .ok_or_else(|| Reply::error(400, format!("dicom is all, folders or none, not {v}")))?;
        out.extend(["--dicom".into(), v.into()]);
    }
    if let Some(v) = word("converter")? {
        // the word is the engine's own dcm2niix, found as `nils tools` finds
        // it, which is the command's default and needs no flag
        if v != "dcm2niix" {
            converter_path(v, may_install)?;
            out.extend(["--dcm2niix".into(), v.into()]);
        }
    }
    match &doc["compress"] {
        serde_json::Value::Null | serde_json::Value::Bool(true) => {}
        serde_json::Value::Bool(false) => out.push("--no-compress".into()),
        _ => return Err(Reply::error(400, "compress is true or false")),
    }
    for author in words("authors")? {
        out.extend(["--author".into(), author]);
    }
    let categories = words("categories")?;
    if !doc["categories"].is_null() {
        if categories.is_empty() {
            return Err(Reply::error(
                400,
                "categories names at least one of patient, trial, provider, institution, times, ids",
            ));
        }
        for c in &categories {
            nils_release::tags::Category::parse(c).ok_or_else(|| {
                Reply::error(
                    400,
                    format!(
                        "{c} is not a category: patient, trial, provider, institution, times, ids"
                    ),
                )
            })?;
        }
        out.extend(["--categories".into(), categories.join(",")]);
    }
    if let Some(v) = word("uid_root")? {
        nils_release::uid::Root::new(v).map_err(|e| Reply::error(400, format!("uid_root: {e}")))?;
        out.extend(["--uid-root".into(), v.into()]);
    }
    match &doc["picked"] {
        serde_json::Value::Null | serde_json::Value::Bool(false) => {}
        serde_json::Value::Bool(true) => out.push("--picked".into()),
        _ => return Err(Reply::error(400, "picked is true or false")),
    }
    for role in words("roles")? {
        out.extend(["--role".into(), role]);
    }
    Ok(out)
}

/// A converter named by its path at the release door (gate T31, step
/// 13.8, as reviewed): the job runs it as the engine, so a path is taken
/// only from a caller holding install:work, and only where it names a
/// regular file called dcm2niix, not a link, owned by root or by the
/// account the engine runs as, and not writable by anyone else. Anyone else
/// names the engine's own, `dcm2niix`.
fn converter_path(v: &str, may_install: bool) -> Result<(), Reply> {
    let path = std::path::Path::new(v);
    let named = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "dcm2niix" || n == "dcm2niix.exe");
    if !named || !path.is_absolute() || v.split('/').any(|s| s == "..") {
        return Err(Reply::error(
            400,
            "converter is dcm2niix, the engine's own, or the absolute path of a file named dcm2niix",
        ));
    }
    if !may_install {
        return Err(Reply::error(
            403,
            "converter: a path names a program the job runs, which is an admin's (install:work); name dcm2niix for the engine's own",
        ));
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| Reply::error(400, format!("converter {v} cannot be read: {e}")))?;
    if !meta.file_type().is_file() {
        return Err(Reply::error(
            400,
            format!("converter {v} is not a regular file; a link is not taken"),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != 0 && meta.uid() != crate::pipelines::engine_uid() {
            return Err(Reply::error(
                400,
                format!(
                    "converter {v} is owned by neither root nor the account the engine runs as"
                ),
            ));
        }
        if meta.mode() & 0o002 != 0 {
            return Err(Reply::error(
                400,
                format!("converter {v} may be written by anyone"),
            ));
        }
    }
    Ok(())
}

/// The probe door's `location` (Wave 4c §6.6): a location `@name` names
/// now ([`Doors::ingest_roots_now`]: one the engine was started with, or a
/// source place by its own name) as `name` or `name/relative`, never a
/// path, as the worker's `@name/relative` argument.
fn probe_location(
    roots: &std::collections::BTreeMap<String, std::path::PathBuf>,
    location: &str,
) -> Result<Vec<String>, Reply> {
    let location = location.trim().trim_start_matches('@');
    let (name, rel) = location.split_once('/').unwrap_or((location, ""));
    if !roots.contains_key(name) {
        return Err(Reply::error(
            400,
            format!(
                "location {name} is not registered; this deployment names {}",
                if roots.is_empty() {
                    "none".to_string()
                } else {
                    roots.keys().cloned().collect::<Vec<_>>().join(", ")
                }
            ),
        ));
    }
    if rel.split('/').any(|s| s == "..") || rel.starts_with('/') {
        return Err(Reply::error(
            400,
            "location: the relative part stays inside the location",
        ));
    }
    Ok(vec![format!(
        "@{name}{}",
        if rel.is_empty() {
            String::new()
        } else {
            format!("/{rel}")
        }
    )])
}

/// The probe door's `dataset` (Wave 7a; record 55 K9): a dataset by name,
/// whose originals the probe reads, shapes only, as the worker's
/// `--dataset name`. Its originals are identified files, and the answer
/// names the subjects whose birth date and sex agree and whose visits
/// overlap by their codes, which a caller below detail quasi never sees:
/// the door needs `data:work` at detail quasi. A name that is no dataset (a
/// root is none, each folder under it a dataset), and a dataset whose
/// structure says it holds no originals to read, are refused before
/// anything is queued.
fn probe_dataset(
    registry: &mut Registry,
    caller: &Caller,
    path: &str,
    name: &str,
) -> Result<Vec<String>, Reply> {
    use nils_registry::place::{self, Role};
    caller.allowed(path, Need::One("data:work"), Detail::Quasi)?;
    if name.is_empty() || name.contains('/') {
        return Err(Reply::error(
            400,
            "dataset: one name, as the sources door lists it, never a path",
        ));
    }
    let found = place::by_name(registry.store(), name)
        .map_err(|e| Reply::error(500, e.to_string()))?
        .filter(|p| p.role == Role::Source && p.retired_at.is_none());
    let Some(dataset) = found.as_ref().filter(|p| !place::is_root(&p.dataset)) else {
        let names: Vec<String> = place::active(registry.store())
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.role == Role::Source && !place::is_root(&p.dataset))
            .map(|p| p.name)
            .collect();
        return Err(Reply::error(
            404,
            format!(
                "{}; the datasets are {}",
                if found.is_some() {
                    format!(
                        "{name} is a root, not a dataset: each folder under it is a dataset, probed by its own name"
                    )
                } else {
                    format!("no dataset named {name}")
                },
                if names.is_empty() {
                    "none".to_string()
                } else {
                    names.join(", ")
                }
            ),
        ));
    };
    // what the dataset's structure says it holds (Wave 7a): identified, or
    // both, has originals to read
    crate::dataset::originals_to_probe(dataset).map_err(|r| Reply::error(r.status, r.message))?;
    Ok(vec!["--dataset".into(), dataset.name.clone()])
}

/// What a queued job records of its caller beside the principal: the detail
/// the verb runs under, never the worker's own, and who acted.
pub(crate) fn queued_by(caller: &Caller) -> serde_json::Value {
    // record 26 §7: the grants too, which a chain's later steps are
    // checked against when their turn comes
    let grants: Vec<&str> = caller.access.grants.iter().copied().collect();
    serde_json::json!({
        "detail": caller.access.detail.name(),
        "actor": caller.actor,
        "grants": grants,
    })
}

/// The root and the folder a `POST /api/places` names for a dataset (Wave
/// 7a): `root` (its name or id) with `folder` (a name or a path under it),
/// or a `path` under an active root. None for any other place.
fn dataset_under_root(
    registry: &mut Registry,
    doc: &serde_json::Value,
) -> Result<Option<(nils_registry::place::Place, String)>, Reply> {
    if let Some(root) = doc["root"].as_str().filter(|r| !r.trim().is_empty()) {
        let root = crate::dataset::root_named(registry.store(), root)
            .map_err(|r| declare_refused(r, &crate::grants::Access::default()))?;
        let folder = doc["folder"]
            .as_str()
            .or_else(|| doc["path"].as_str())
            .filter(|f| !f.trim().is_empty())
            .ok_or_else(|| Reply::error(400, "folder: the folder under the root, by its name"))?;
        return Ok(Some((root, folder.to_string())));
    }
    let Some(path) = doc["path"].as_str().filter(|p| p.starts_with('/')) else {
        return Ok(None);
    };
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| std::path::PathBuf::from(path));
    let root = nils_registry::place::active(registry.store())?
        .into_iter()
        .find(|p| {
            p.role == nils_registry::place::Role::Source && p.dataset["kind"] == "root" && {
                let mine = std::fs::canonicalize(&p.path)
                    .unwrap_or_else(|_| std::path::PathBuf::from(&p.path));
                path != mine && path.starts_with(&mine)
            }
        });
    Ok(root.map(|r| (r, path.display().to_string())))
}

/// A declaration refused, as a door answers it: with the layout when the
/// refusal is the question of Wave 7a §5.3, so a desk can name the entries
/// and the tree and ask for the confirmation.
fn declare_refused(r: crate::dataset::Refused, access: &crate::grants::Access) -> Reply {
    let mut reply = Reply::error(r.status, r.message);
    if let Some(layout) = r.layout {
        // the loose entries named only for Data work at detail sensitive
        // (2026-10-10): a raw export's folders may be named after a person
        reply.body["layout"] = crate::dataset::entries_for(layout, access);
        reply.body["confirm"] = serde_json::json!("confirm_move");
    }
    reply
}

fn dataset_asked(doc: &serde_json::Value) -> serde_json::Value {
    let mut asked = serde_json::Map::new();
    for key in crate::dataset::FIELDS {
        if let Some(v) = doc.get(key) {
            asked.insert(key.to_string(), v.clone());
        }
    }
    serde_json::Value::Object(asked)
}

/// Wave 4c §6.6: the scope a body names.
fn scope_of(doc: &serde_json::Value) -> Result<nils_classify::scope::Scope, Reply> {
    let text = doc["scope"]
        .as_str()
        .ok_or_else(|| Reply::error(400, "scope: batch:<id>, origin:<name> or pack:<version>"))?;
    nils_classify::scope::Scope::parse(text).map_err(|e| Reply::error(400, e))
}

/// The author kind the caller acts as: the actor's kind when one was
/// declared, else a person at a keyboard. With the model version beside it.
pub(crate) fn author_of(caller: &Caller) -> (&str, Option<&str>) {
    // Anything else, `absent` included, is a person at a keyboard.
    let kind = match caller.actor["kind"].as_str() {
        Some("agent") => "agent",
        Some("model") => "model",
        _ => "person",
    };
    (kind, caller.actor["version"].as_str())
}

/// Record 42 S1: the author of a decision is the verified actor, never the
/// body. The kind (and a model's version) come from `X-Nils-Actor` as the
/// token allows it (`narrow`), a person at a keyboard when there is none. A
/// body from an older client may still say `author_kind`, `model_version`
/// and `model_id`; where it agrees with the actor it is taken, where it
/// says something else the call is refused rather than recorded under a
/// name the caller did not prove. Record 42 S2: a model acting names the
/// registered model in the header's `model`, by id, digest or
/// `name@version`, and one that no registered model answers to is refused.
pub(crate) fn author_at_apply<'a>(
    registry: &mut Registry,
    caller: &'a Caller,
    doc: &'a serde_json::Value,
) -> Result<(&'a str, Option<&'a str>, Option<i64>), Reply> {
    let (kind, version) = author_of(caller);
    if let Some(said) = doc.get("author_kind").filter(|v| !v.is_null())
        && said.as_str() != Some(kind)
    {
        return Err(Reply::error(
            403,
            format!(
                "this call acts as {}, as X-Nils-Actor and the token say; a body that says author_kind {said} is refused, because the author is the verified actor and never the body",
                with_article(kind)
            ),
        ));
    }
    let model = acting_model(registry, caller)?;
    if let Some(said) = doc.get("model_id").filter(|v| !v.is_null())
        && (said.as_i64() != model.as_ref().map(|m| m.id))
    {
        return Err(Reply::error(
            403,
            format!(
                "model_id {said} is not the model X-Nils-Actor names; the model is the actor's, never the body's"
            ),
        ));
    }
    if let Some(said) = doc.get("model_version").filter(|v| !v.is_null()) {
        let held = model.as_ref().map(|m| m.version.as_str()).or(version);
        if kind != "model" || said.as_str() != held {
            return Err(Reply::error(
                403,
                format!(
                    "model_version {said} is not the acting model's ({}); a model's version is the actor's, never the body's",
                    held.unwrap_or("none")
                ),
            ));
        }
    }
    Ok((kind, version, model.map(|m| m.id)))
}

/// Record 42 S2: the registered model a model acting names in
/// `X-Nils-Actor` (by id, digest or `name@version`); none when a person or
/// an agent acts. A model that names none, or one nothing registered
/// answers to, is refused.
pub(crate) fn acting_model(
    registry: &mut Registry,
    caller: &Caller,
) -> Result<Option<nils_registry::model::Model>, Reply> {
    if author_of(caller).0 != "model" {
        return Ok(None);
    }
    let reference = match &caller.actor["model"] {
        serde_json::Value::String(s) if !s.trim().is_empty() => s.trim().to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => {
            return Err(Reply::error(
                400,
                "a model acting names the registered model in X-Nils-Actor: {\"kind\": \"model\", \"model\": <id, sha256 digest or name@version>}",
            ));
        }
    };
    let Some(m) = nils_registry::model::resolve(registry.store(), &reference)? else {
        return Err(Reply::error(
            404,
            format!("no registered model answers to {reference}; nils model list"),
        ));
    };
    Ok(Some(m))
}

/// An author kind as a sentence names it.
fn with_article(kind: &str) -> String {
    match kind {
        "agent" => "an agent".to_string(),
        "absent" | "" => "nobody in particular".to_string(),
        other => format!("a {other}"),
    }
}

/// Wave 4c §6.6: an overlay from a body, rehearsed over a scope. The pack
/// it amends is loaded bare and amended; the overlay's own cases are judged
/// and their failure is part of the answer, not a refusal.
fn rehearsed(
    doors: &Doors,
    registry: &mut Registry,
    overlay: &serde_json::Value,
    scope: &nils_classify::scope::Scope,
    sample: usize,
) -> Result<(nils_pack::Overlay, serde_json::Value), Reply> {
    if !overlay.is_object() {
        return Err(Reply::error(
            400,
            "overlay: the overlay document, as an object",
        ));
    }
    let o = nils_pack::Overlay::parse("overlay", &overlay.to_string())
        .map_err(|e| Reply::error(400, e.to_string()))?;
    let dir = doors
        .pack_dir
        .as_ref()
        .map(|d| d.join(&o.pack))
        .filter(|d| d.join("pack.yml").is_file())
        .ok_or_else(|| {
            Reply::error(
                400,
                format!(
                    "the overlay amends {}, which this engine does not serve",
                    o.pack
                ),
            )
        })?;
    let (before, _) =
        nils_pack::load_judged(&dir, None).map_err(|e| Reply::error(500, e.to_string()))?;
    let (after, failure) =
        nils_pack::load_judged(&dir, Some(&o)).map_err(|e| Reply::error(400, e.to_string()))?;
    let assertions: usize = o
        .cases
        .iter()
        .map(|(_, c)| c.flags.len() + c.axes.len())
        .sum();
    let tried = nils_classify::rehearse::run(
        registry.store(),
        &before,
        &after,
        scope,
        sample,
        None,
        (assertions, failure.map(|e| e.to_string())),
    )?;
    Ok((o, tried))
}

pub(crate) fn job_err(e: nils_registry::job::Error) -> Reply {
    match e {
        nils_registry::job::Error::Busy { .. } => Reply::error(409, e.to_string()),
        other => Reply::error(500, other.to_string()),
    }
}

/// A cohort refusal: a name that is taken is 409, a code the registry does
/// not hold is 400 with the codes beside the text, and no cohort is 404.
fn cohort_err(e: nils_registry::cohort::Error) -> Reply {
    use nils_registry::cohort::Error;
    match &e {
        Error::NotFound(n) => Reply::error(404, format!("no cohort named {n}")),
        Error::Taken(_) => Reply::error(409, e.to_string()),
        Error::Unknown(codes) => {
            let mut r = Reply::error(400, e.to_string());
            r.body["unknown"] = serde_json::json!(codes);
            r
        }
        Error::Message(m) => Reply::error(400, m.clone()),
        Error::Store(e) => Reply::error(500, e.to_string()),
    }
}

fn model_err(e: nils_registry::model::Error) -> Reply {
    use nils_registry::model::Error;
    match e {
        Error::Invalid(m) => Reply::error(400, m),
        Error::Unknown(m) => Reply::error(404, m),
        Error::Refused(m) => Reply::error(409, m),
        Error::Store(e) => Reply::error(500, e.to_string()),
    }
}

fn pick_err(e: nils_classify::picking::PersonError) -> Reply {
    match e {
        nils_classify::picking::PersonError::Refused(m) => Reply::error(409, m),
        nils_classify::picking::PersonError::Store(e) => Reply::error(500, e.to_string()),
    }
}

/// The `nils release` a body of the release door asks for, as the job runs
/// it. A rehearsal reads the same body and writes nowhere, so it needs
/// neither a name nor a place.
fn release_command(
    doors: &Doors,
    registry: &mut Registry,
    caller: &Caller,
    doc: &serde_json::Value,
    rehearsal: bool,
) -> Result<Vec<String>, Reply> {
    let mut command = vec!["release".to_string()];
    if rehearsal {
        // A rehearsal writes nowhere, so it needs no place; with the
        // release's name it reads the choices that release keeps.
        if let Some(name) = doc["name"].as_str() {
            command.extend(["--name".into(), name.into()]);
        }
    } else {
        let name = doc["name"]
            .as_str()
            .ok_or_else(|| Reply::error(400, "name is required"))?;
        let out = doc["out"]
            .as_str()
            .ok_or_else(|| Reply::error(400, "out is required"))?;
        // Wave 5 §10.2: a release writes only to an export place,
        // refused at the door and not discovered on disk.
        crate::places::require(
            registry.store(),
            nils_registry::place::Role::Export,
            std::path::Path::new(out),
        )
        .map_err(|r| Reply::error(409, r.message))?;
        command.extend(["--name".into(), name.into(), "--out".into(), out.into()]);
    }
    // Record 38 S3: the date is the date. `keep`, which a desk from
    // before may send, is passed on; anything else is refused here
    // rather than by the job after it has queued.
    match &doc["dates"] {
        serde_json::Value::Null => {}
        serde_json::Value::String(d) if d == "keep" => {}
        other => {
            return Err(Reply::error(
                400,
                format!("dates {other}: {}", nils_registry::place::DATES_ARE_KEPT),
            ));
        }
    }
    for (flag, key) in [
        ("--layout", "layout"),
        ("--naming", "naming"),
        ("--dates", "dates"),
        ("--uids", "uids"),
        ("--on-unknown", "on_unknown"),
        ("--pack", "pack"),
        ("--scheme-name", "scheme_name"),
    ] {
        if let Some(v) = doc[key].as_str() {
            command.extend([flag.to_string(), v.to_string()]);
        }
    }
    // gate T31, step 13.8: the release form's expert options
    command.extend(release_expert_flags(
        doc,
        caller.access.holds(nils_pipeline::failure::INSTALL_GRANT),
    )?);
    command.extend(release_name_flags(doc)?);
    if let Some(dir) = &doors.pack_dir {
        command.extend(["--pack-dir".into(), dir.display().to_string()]);
    }
    for (flag, key) in [
        ("--subject", "subjects"),
        ("--session", "sessions"),
        ("--cohort", "cohorts"),
        // record 26 §13: a dataset as a selection
        ("--dataset", "datasets"),
        ("--axis", "axes"),
        ("--observation", "observations"),
    ] {
        for v in doc[key].as_array().into_iter().flatten() {
            if let Some(v) = v.as_str() {
                command.extend([flag.to_string(), v.to_string()]);
            }
        }
    }
    for v in doc["stacks"].as_array().into_iter().flatten() {
        if let Some(n) = v.as_i64() {
            command.extend(["--stack".into(), n.to_string()]);
        }
    }
    // Wave 5 §6.6: a handle as the source of a release is refused at
    // the server when it is stale; a stack handle's keys become the
    // stacks released.
    if let Some(hid) = doc["handle"].as_i64() {
        let h = nils_ask::handle::get(registry.store(), hid)?
            .ok_or_else(|| Reply::error(404, format!("no handle {hid}")))?;
        if let Some(why) = crate::ask_doors::not_reproducible(registry, &h, "released")? {
            return Err(Reply::error(409, why));
        }
        if h.grain != nils_ask::ast::Grain::Stack {
            return Err(Reply::error(
                400,
                format!(
                    "handle {hid} is at {} grain; a release from a handle takes a stack handle",
                    h.grain.name()
                ),
            ));
        }
        for (key, _) in nils_ask::handle::keys(registry.store(), hid)? {
            command.extend(["--stack".into(), key.to_string()]);
        }
    }
    Ok(command)
}

/// The flags of a release's names: the ID types it names its subjects by,
/// in order, and the choices given with them. Each goes as one word with
/// its flag, so a value that starts with a dash is still a value.
fn release_name_flags(doc: &serde_json::Value) -> Result<Vec<String>, Reply> {
    let by = release_name_by(doc)?;
    let mut out: Vec<String> = by.iter().map(|t| format!("--name-by={t}")).collect();
    let choices = match &doc["name_choices"] {
        serde_json::Value::Null => &[][..],
        serde_json::Value::Array(a) => a.as_slice(),
        _ => return Err(Reply::error(400, NAME_CHOICES_ARE)),
    };
    if !choices.is_empty() && by.is_empty() {
        return Err(Reply::error(
            400,
            "name_choices says which value names a subject, and the release names by no ID \
             type: give name_by, or leave name_choices out. Nothing was written.",
        ));
    }
    for c in choices {
        let (Some(subject), Some(value)) = (c["subject"].as_str(), c["value"].as_str()) else {
            return Err(Reply::error(400, NAME_CHOICES_ARE));
        };
        let (subject, value) = (subject.trim(), value.trim());
        if subject.is_empty() || subject.contains('=') || value.is_empty() {
            return Err(Reply::error(400, NAME_CHOICES_ARE));
        }
        out.push(format!("--name-choice={subject}={value}"));
    }
    Ok(out)
}

const NAME_CHOICES_ARE: &str = "name_choices is a list of {subject, value}: a subject code and the \
                                value that names that subject. Nothing was written.";

/// The ID types a body names its subjects by, in order: a list of names,
/// or one word with commas between them.
fn release_name_by(doc: &serde_json::Value) -> Result<Vec<String>, Reply> {
    let are = || {
        Reply::error(
            400,
            "name_by is a list of ID type names, in the order they are tried",
        )
    };
    let words: Vec<String> = match &doc["name_by"] {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::Array(a) => a
            .iter()
            .map(|v| v.as_str().map(str::to_string).ok_or_else(are))
            .collect::<Result<_, _>>()?,
        serde_json::Value::String(s) => s.split(',').map(str::to_string).collect(),
        _ => return Err(are()),
    };
    let words: Vec<String> = words
        .into_iter()
        .map(|w| w.trim().to_string())
        .filter(|w| !w.is_empty())
        .collect();
    // a comma would split one name into two on the command line
    if words.iter().any(|w| w.contains(',')) {
        return Err(are());
    }
    Ok(words)
}

/// How the release a body asks for would name its subjects, and whether
/// this caller may see the values in the answer; none where it names by no
/// ID type. The types are checked first, so a list that cannot name (a type
/// whose IDs identify a person among them, whoever the caller is) is refused
/// in words that carry no subject.
fn release_names(
    doors: &Doors,
    registry: &mut Registry,
    caller: &Caller,
    doc: &serde_json::Value,
    command: &[String],
) -> Result<Option<(nils_release::name_by::Plan, bool)>, Reply> {
    let by = release_name_by(doc)?;
    if by.is_empty() {
        return Ok(None);
    }
    let refused = |e: nils_release::run::Error| match e {
        nils_release::run::Error::Refused(m) => Reply::error(400, m),
        other => Reply::error(500, other.to_string()),
    };
    {
        let mut link = registry
            .open_linkage()
            .map_err(|e| Reply::error(500, e.to_string()))?;
        nils_release::name_by::types_of(&mut link, &by).map_err(refused)?;
    }
    let packs = crate::pack_dir(&doors.home, doors.pack_dir.clone())?;
    // What is refused from here on names a subject (a selection that does
    // not resolve, a choice that does not fit), so it is gated.
    let plan = crate::release_name_plan_of_command(registry, &packs, command, &caller.principal)
        .map_err(|e| {
            if e.code == crate::USAGE {
                Reply::gated(400, e.message)
            } else {
                Reply::error(500, e.message)
            }
        })?;
    Ok(plan.map(|p| (p, crate::viewer::reads_identifiers(&caller.access))))
}

/// A review refusal quotes what it refuses: a reference, a header value, a
/// name, the person who decided; every one is gated.
fn review_err(e: nils_registry::review::Error) -> Reply {
    match e {
        nils_registry::review::Error::Refused(m) => Reply::gated(409, m),
        nils_registry::review::Error::Forbidden(m) => Reply::error(403, m),
        other => Reply::error(500, other.to_string()),
    }
}

/// Every door the engine serves, as the capabilities list them; a door
/// routed and not listed here is hidden from the desk (the test below reads
/// the routes).
pub(crate) fn doors_list() -> Vec<String> {
    [
        "GET /api/capabilities",
        "GET /api/status",
        "GET /api/summary",
        "GET /api/custody",
        "GET /api/audit",
        "GET /api/jobs",
        "POST /api/jobs",
        "GET /api/jobs/{id}",
        "GET /api/jobs/{id}/log",
        "POST /api/jobs/{id}/cancel",
        "POST /api/jobs/{id}/resume",
        "GET /api/releases",
        "POST /api/releases",
        "POST /api/releases/names",
        "POST /api/handovers",
        "POST /api/select",
        "GET /api/review",
        "GET /api/review/{id}",
        "POST /api/review/{id}/apply",
        "POST /api/review/{id}/accept",
        "POST /api/review/{id}/let-go",
        "POST /api/decisions/{id}/commit",
        "POST /api/decisions/{id}/withdraw",
        "GET /api/models",
        "POST /api/models",
        "GET /api/models/tasks",
        "POST /api/models/choose",
        "GET /api/models/{id}",
        "POST /api/models/{id}/admit",
        "POST /api/models/{id}/promote",
        "POST /api/models/{id}/retire",
        "POST /api/models/{id}/claims",
        "POST /api/picks",
        "POST /api/picks/run",
        "GET /api/picks/summary",
        "POST /api/picks/{id}/withdraw",
        "GET /api/timeline/{kind}/{id}",
        "GET /api/depends/{kind}/{id}",
        "GET /api/events",
        "GET /api/packs",
        "GET /api/packs/{name}",
        "GET /api/packs/{name}/disagreements",
        "POST /api/packs/{name}/rehearse",
        "GET /api/batches",
        "GET /api/batches/{id}",
        "GET /api/quarantine",
        "GET /api/cohorts",
        "GET /api/cohorts/{name}",
        "POST /api/cohorts",
        "PUT /api/cohorts/{name}",
        "POST /api/cohorts/{name}/members",
        "GET /api/review/summary",
        "GET /api/explain/{stack}",
        "GET /api/classify/signals",
        "POST /api/classify/try",
        "GET /api/overlays",
        "POST /api/overlays",
        "GET /api/overlays/{id}",
        "POST /api/overlays/{id}/adopt",
        "POST /api/ingest/probe",
        "POST /api/ingest/folders",
        "POST /api/ingest/look",
        "GET /api/sources",
        "GET /api/datasets/{name}/scans",
        "GET /api/datasets/{name}/subjects",
        "GET /api/datasets/{name}/subjects/{subject}/visits",
        "GET /api/cohorts/{name}/scans",
        "GET /api/cohorts/{name}/subjects",
        "GET /api/cohorts/{name}/subjects/{subject}/visits",
        "GET /api/subjects",
        "GET /api/subjects/{id}/sessions",
        "GET /api/sessions/{id}/stacks",
        "GET /api/scans",
        "GET /api/cohorts/{name}/picks",
        "GET /api/datasets/{name}/summary",
        "POST /api/datasets/{name}/steps/{step}/run",
        "POST /api/cohorts/{name}/steps/{step}/run",
        "POST /api/selections/{name}/steps/{step}/run",
        "GET /api/selections/{name}/steps",
        "GET /api/pseudonymize/tags",
        "GET /api/places",
        "POST /api/places",
        "POST /api/places/explore",
        "PUT /api/places/{id}",
        "GET /api/places/{id}/folders",
        "GET /api/places/{id}/folders/{name}",
        "GET /api/places/{id}/originals",
        "POST /api/places/{id}/originals",
        "GET /api/backups",
        "PUT /api/backups/schedule",
        "GET /api/settings",
        "PUT /api/settings",
        "GET /api/instances/{stack}/manifest",
        "GET /api/instances/{stack}/tiles/{level}/{z}",
        "GET /api/instances/{stack}/slab/{level}/{z0}-{z1}",
        "GET /api/instances/{stack}/render/{level}/{z}",
        "GET /api/instances/{stack}/thumb",
        "GET /api/instances/{stack}/preview",
        "GET /api/instances/{stack}/preview/planes",
    ]
    .iter()
    .chain(crate::derivatives::DOORS.iter())
    .chain(crate::pipelines::DOORS.iter())
    .chain(std::iter::once(&crate::preflight::DOOR))
    .chain(crate::workflows::DOORS.iter())
    .chain(std::iter::once(&crate::provenance::DOOR))
    .chain(std::iter::once(&crate::funnel::DOOR))
    .chain(crate::tools::DOORS.iter())
    .chain(crate::software::DOORS.iter())
    .chain(crate::pipelines::SETUP_DOORS.iter())
    .chain(crate::pipelines::RUNTIME_DOORS.iter())
    .chain(crate::clinical_doors::DOORS.iter())
    .chain(crate::session_schemes::DOORS.iter())
    .chain(crate::linkage_doors::DOORS.iter())
    .chain(crate::keys_doors::DOORS.iter())
    .chain(crate::handover_doors::DOORS.iter())
    .chain(crate::campaigns::DOORS.iter())
    .chain(crate::ask_doors::DOORS.iter())
    .chain(crate::main_scans::DOORS.iter())
    .chain(crate::review_rule::DOORS.iter())
    .chain(crate::participate::DOORS.iter())
    .chain(crate::rule_changes::DOORS.iter())
    .chain(crate::review_questions::DOORS.iter())
    .chain(crate::proposal_doors::DOORS.iter())
    .chain(crate::proposal_grid::DOORS.iter())
    .chain(crate::origins::DOORS.iter())
    .map(|d| (*d).to_string())
    .collect()
}

fn capabilities(
    doors: &Doors,
    registry: &mut Registry,
    caller: &Caller,
    ask: &mut crate::ask_doors::AskState,
) -> serde_json::Value {
    // a worker keeps its registry open with the meta it read at its opening,
    // and a desk follows the epoch said here to know that something was
    // written: read now, so that a worker that did not take the write does
    // not say the epoch from before it. One that cannot be read says the one
    // it holds.
    registry.refresh_meta().ok();
    let meta = registry.meta().clone();
    let packs: Vec<serde_json::Value> = doors
        .pack_dir
        .as_ref()
        .and_then(|dir| crate::packs_in(dir).ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| nils_pack::load(&p, None).ok())
        .map(|p| {
            // record 55 (rulings of 2026-10-12, item 6): the roles a run over
            // a dataset's or a cohort's main scans takes
            let roles: Vec<&String> = p.picks.iter().flat_map(|m| m.roles.iter()).collect();
            serde_json::json!({ "name": p.name, "version": p.version.to_string(), "contract": p.contract, "main_roles": roles })
        })
        .collect();
    let doors_list = doors_list();
    serde_json::json!({
        "engine": { "name": "nils", "version": env!("CARGO_PKG_VERSION") },
        "contracts": {
            "openapi": OPENAPI_VERSION.trim(),
            "review_item": REVIEW_ITEM_VERSION.trim(),
            "suite": SUITE_VERSION.trim(),
            "mcp": MCP_VERSION.trim(),
            "pack": PACK_CONTRACT_VERSION.trim(),
            "model": MODEL_CONTRACT_VERSION.trim(),
        },
        "packs": packs,
        "registry": { "id": meta.registry_id, "epoch": meta.epoch, "schema_version": meta.schema_version, "synthetic": meta.synthetic },
        "auth": doors.auth.name(),
        "principal": caller.principal,
        "grants": caller.access.list(),
        "detail": caller.access.detail.name(),
        // for one release: the ladder steps up to the caller's detail
        "roles": caller.access.steps(),
        "display": caller.display,
        "email": caller.email,
        "ceiling": caller.ceiling.map(Step::name),
        "actor": caller.actor,
        "node": doors.node,
        "uptime_seconds": doors.started.elapsed().as_secs(),
        "ask": crate::ask_doors::capabilities(doors, registry, ask),
        "mcp": {
            "path": crate::mcp::PATH,
            "protocol": crate::mcp::PROTOCOL,
            "metadata": "/.well-known/oauth-protected-resource",
            "tools": ask.model(doors, registry).map(|m| m.tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>()).unwrap_or_default(),
            "content_version": ask.model(doors, registry).map(|m| m.version).unwrap_or_default(),
        },
        "doors": doors_list,
        "assist": doors.assist.as_ref().map(|u| serde_json::json!({ "url": u })),
        "supervisor": doors.supervisor.as_ref().map(|u| serde_json::json!({ "url": u })),
        "event_streams": doors.event_streams,
        "ingest_roots": doors.ingest_roots.keys().collect::<Vec<_>>(),
        "backup_dir": doors.backup_dir.is_some(),
        "places": crate::places::capabilities(registry.store()),
        "derivatives": crate::derivatives::capability(registry.store()),
        // record 55 H3: the questions a campaign asks and a check's limits
        "campaigns": crate::checks::capability(),
        "pipelines": crate::pipelines::capability(registry),
        // 2026-10-12: whether dcm2niix is here, where and which build, and
        // the install the engine offers an admin
        "tools": crate::tools::capability(doors.home.dir()),
        // gate T31, step 13.8: the release door's expert options, so a desk
        // offers only what this engine reads rather than sending a field an
        // older engine would pass over in silence
        "releases": {"expert": RELEASE_EXPERT},
        "policy": policy(),
        "idempotency": {
            "header": "Idempotency-Key",
            "doors": crate::ask_doors::IDEMPOTENT_DOORS,
            "hours": nils_registry::idempotency::KEEP_HOURS,
        },
    })
}

/// Record 48, D1 of the move: a review item about a stack of a sample
/// sealed now is answered as one that is not there, to every caller but a
/// holder of the certificate's grant.
fn unsealed_item(registry: &mut Registry, caller: &Caller, id: i64) -> Result<(), Reply> {
    if crate::sealed::reads(&caller.access) {
        return Ok(());
    }
    let Some(item) = nils_registry::review::item(registry.store(), id).map_err(review_err)? else {
        return Ok(());
    };
    let mut one =
        vec![serde_json::json!({"id": item.id, "scope": item.scope, "ref": item.reference})];
    if crate::sealed::withhold_review(registry.store(), &mut one, false)? > 0 {
        return Err(Reply::error(404, format!("no review item {id}")));
    }
    Ok(())
}

fn review_list(
    store: &mut Store,
    status: Option<&str>,
    kind: Option<&str>,
    limit: usize,
) -> Result<Vec<serde_json::Value>, Reply> {
    use nils_registry::schema::Type;
    let d = store.dialect();
    let t = nils_registry::schema::table("review_item");
    let text = |c: &str| d.text_of(t.column(c).expect("review_item column"));
    let mut sql = format!(
        "SELECT id, kind, scope, status, actor, {}, {}, {}, {}, {}, members, group_key, accepted_by FROM {} WHERE 1 = 1",
        text("created_at"),
        text("decided_at"),
        text("ref"),
        text("evidence"),
        text("decision"),
        store.qualified("review_item")
    );
    let mut params = Vec::new();
    if let Some(st) = status {
        params.push(nils_registry::Param::from(st));
        sql.push_str(&format!(
            " AND status = {}",
            d.param(params.len(), Type::Text)
        ));
    }
    if let Some(k) = kind {
        params.push(nils_registry::Param::from(k));
        sql.push_str(&format!(
            " AND kind = {}",
            d.param(params.len(), Type::Text)
        ));
    }
    sql.push_str(&format!(" ORDER BY id DESC LIMIT {}", limit.max(1)));
    let json = |s: Option<&str>| {
        s.and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
            .unwrap_or(serde_json::Value::Null)
    };
    store
        .query(&sql, &params)?
        .iter()
        .map(|r| {
            Ok(serde_json::json!({
                "id": r.int(0)?, "kind": r.text(1)?, "scope": r.text(2)?, "status": r.text(3)?,
                "actor": r.opt_text(4)?, "created_at": r.opt_text(5)?, "decided_at": r.opt_text(6)?,
                "ref": json(r.opt_text(7)?), "evidence": json(r.opt_text(8)?), "decision": json(r.opt_text(9)?),
                "members": r.opt_int(10)?, "group_key": r.opt_text(11)?, "accepted_by": r.opt_text(12)?,
            }))
        })
        .collect::<Result<Vec<_>, nils_registry::Error>>()
        .map_err(Reply::from)
}

/// `GET /api/events`: server-sent events with the open jobs, every second,
/// until the client goes away. Display plumbing only. The queue's worker is
/// left out unless `?all` asks for it, as `GET /api/jobs` leaves it out.
fn events(doors: &Doors, registry: &mut Registry, request: Request, all: bool) {
    let caller = match doors.auth.caller(&request) {
        Ok(c) => c,
        Err(reply) => {
            let _ = respond(request, reply);
            return;
        }
    };
    // Wave 4c §6.1: a door like any other, so it needs a grant; and capped
    // well below the worker count, because an open stream pins a worker for
    // its life and four tabs must not wedge every door.
    if let Err(refused) = caller.allowed("/api/events", Need::Any, Detail::Plain) {
        let _ = respond(request, refused);
        return;
    }
    if doors.streams_open.fetch_add(1, Ordering::SeqCst) >= doors.event_streams {
        doors.streams_open.fetch_sub(1, Ordering::SeqCst);
        let _ = respond(
            request,
            Reply::error(
                503,
                format!(
                    "event_streams_full: {} event streams are open, which is the cap; poll GET /api/jobs instead",
                    doors.event_streams
                ),
            ),
        );
        return;
    }
    struct Open<'a>(&'a AtomicUsize);
    impl Drop for Open<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let _open = Open(&doors.streams_open);
    let mut writer = request.into_writer();
    let _ = writer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n");
    let _ = writer.write_all(b"event: hello\ndata: {}\n\n");
    let once = std::env::var("NILS_EVENTS_ONCE").is_ok();
    loop {
        let jobs: Vec<_> = nils_registry::job::list(registry.store(), false, 50)
            .unwrap_or_default()
            .into_iter()
            .filter(|j| all || !nils_registry::job::is_worker(&j.kind))
            .collect();
        // 2026-10-12: each job with its failure, as the jobs doors answer it,
        // and what a run's job made
        let mut docs: Vec<_> = jobs.iter().map(crate::failures::job_doc).collect();
        crate::made::jobs(registry.store(), &mut docs);
        // record 48, D1 of the move: no unit's QC of a sealed stack, and a
        // job's result is withheld whole where its run's could not be read
        if !crate::sealed::reads(&caller.access) {
            for doc in &mut docs {
                if crate::pipelines::job_unsealed(registry.store(), doc).is_err() {
                    doc["result"] = serde_json::Value::Null;
                }
            }
        }
        if caller.access.detail < Detail::Quasi {
            docs.iter_mut().for_each(crate::pipelines::job_totals_only);
        }
        let data = serde_json::json!({
            "epoch": registry.meta().epoch,
            "jobs": docs,
        });
        if writer
            .write_all(format!("event: jobs\ndata: {data}\n\n").as_bytes())
            .and_then(|_| writer.flush())
            .is_err()
            || once
        {
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Wave 4c §6.5: the paths a queued command may name. `@name/relative`
/// resolves against a registered ingest root and may not escape it; an
/// absolute path, or one with a parent step, is refused. `backup` takes
/// the deployment's directory; `verify NAME` checks one archive in it.
fn located(doors: &Doors, store: &mut Store, command: Vec<String>) -> Result<Vec<String>, Reply> {
    let verb = command[0].as_str();
    // record 56 §6.5: the re-sort after an adopted rule change writes on its
    // proposal, and only the decide door queues it
    if verb == "classify"
        && command
            .iter()
            .any(|w| w == "--proposal" || w.starts_with("--proposal="))
    {
        return Err(Reply::error(
            400,
            "--proposal is the decide door's word: a rule change is adopted at POST /api/packs/{name}/proposals/{id}/decide",
        ));
    }
    match verb {
        "backup" => {
            let dir = doors.backup_dir.as_ref().ok_or_else(|| {
                Reply::error(
                    409,
                    "no backup directory: start nils serve with --backup-dir",
                )
            })?;
            // Wave 5 §10.3: how many archives to keep, and a rehearsal; nothing
            // else a caller composes
            let mut out = vec![
                "backup".to_string(),
                "--dir".to_string(),
                dir.display().to_string(),
            ];
            let mut rest = command.iter().skip(1);
            while let Some(arg) = rest.next() {
                match arg.as_str() {
                    "--rehearse" => out.push(arg.clone()),
                    "--keep" => {
                        let keep = rest
                            .next()
                            .and_then(|n| n.parse::<usize>().ok())
                            .filter(|n| (1..=1000).contains(n))
                            .ok_or_else(|| {
                                Reply::error(
                                    400,
                                    "backup --keep N: how many archives to keep, 1 to 1000",
                                )
                            })?;
                        out.extend(["--keep".to_string(), keep.to_string()]);
                    }
                    other => {
                        return Err(Reply::error(
                            400,
                            format!("backup takes --keep N and --rehearse, not {other}"),
                        ));
                    }
                }
            }
            return Ok(out);
        }
        "verify" => {
            let dir = doors.backup_dir.as_ref().ok_or_else(|| {
                Reply::error(
                    409,
                    "no backup directory: start nils serve with --backup-dir",
                )
            })?;
            let name = command.get(1).ok_or_else(|| {
                Reply::error(400, "verify NAME: an archive in the backup directory")
            })?;
            if name.contains('/') || name.contains("..") || name.is_empty() {
                return Err(Reply::error(400, "verify NAME: a name, not a path"));
            }
            let mut out = vec!["verify".to_string(), dir.join(name).display().to_string()];
            for arg in command.iter().skip(2) {
                if arg != "--rehearse" {
                    return Err(Reply::error(
                        400,
                        format!("verify NAME takes --rehearse, not {arg}"),
                    ));
                }
                out.push(arg.clone());
            }
            return Ok(out);
        }
        // record 43 S2: a run names a pipeline and a frozen selection, and
        // the deployment's packs; never a path
        "run" => return crate::pipelines::located(doors.pack_dir.as_deref(), command),
        // Wave 7b A7: a workflow run names a workflow and a handle
        "workflow" if command.get(1).is_some_and(|w| w == "run") => {
            return crate::workflow_run::located(command);
        }
        // record 45 E1: a pyramid names a stack, a selection or a handle, and
        // the deployment's packs where a selection is frozen; never a path
        "pyramid" => return crate::pyramid::located(doors.pack_dir.as_deref(), command),
        // record 55 E5: a score names its dataset as @name, and the
        // deployment's packs
        "score" => return score_located(doors.pack_dir.as_deref(), command),
        // record 55 H2: a pick run reads the deployment's packs and names a
        // cohort or a dataset by name; never a path a caller composes
        "pick" if command.get(1).is_some_and(|w| w == "run") => {
            return pick_run_located(doors.pack_dir.as_deref(), command);
        }
        _ => {}
    }
    // the T33 pipe test: a sort reads the deployment's packs too, the
    // worker knowing no pack directory of its own; a bring-in's chain names
    // them already, a chain or a job the desk queues does not
    let sorts = verb == "classify"
        && command.get(1).is_none_or(|w| w.starts_with('-'))
        && !command.iter().any(|w| w == "--pack-dir");
    let takes_a_tree =
        verb == "digest" || (verb == "linkage" && command.get(1).is_some_and(|c| c == "import"));
    // record 26: `@name` is the dataset's pseudonymised tree, and its
    // originals, `@name/originals`, are the pseudonymiser's alone
    let given = doors.ingest_roots_now(store);
    let roots = crate::dataset::roots(store, &given);
    let digests = verb == "digest";
    // record 26 §3 and §1: the pseudonymiser reads a dataset by its name,
    // both trees at once, and an act on a dataset's originals names it the
    // same way, so `@name` stays a name for them
    let pseudonymises = verb == "pseudonymize";
    let by_name =
        pseudonymises || (verb == "place" && command.get(1).is_some_and(|c| c == "originals"));
    let named = match command.get(1) {
        Some(second) if verb == "place" => format!("{verb} {second}"),
        _ => verb.to_string(),
    };
    let mut out = Vec::with_capacity(command.len());
    for arg in command {
        if let Some(rest) = arg.strip_prefix('@') {
            let (name, rel) = rest.split_once('/').unwrap_or((rest, ""));
            let root = roots.get(name).ok_or_else(|| {
                Reply::error(
                    400,
                    format!(
                        "@{name} is not a registered ingest location; those are {}",
                        roots.keys().cloned().collect::<Vec<_>>().join(", ")
                    ),
                )
            })?;
            if by_name {
                if root.place.is_none() || !rel.is_empty() {
                    return Err(Reply::error(
                        400,
                        format!("{named} takes a dataset as @name; @{name} is not one"),
                    ));
                }
                // 2026-11-11: a dataset with no identity rule is refused
                // here, before a job is queued, in the words the
                // pseudonymiser itself refuses it with
                if pseudonymises
                    && let Some(p) = root
                        .place
                        .as_deref()
                        .and_then(|n| nils_registry::place::by_name(store, n).ok().flatten())
                    && let Some(why) = nils_registry::place::no_identity_rule(&p)
                {
                    return Err(Reply::error(409, why));
                }
                out.push(arg);
                continue;
            }
            if rel.split('/').any(|seg| seg == "..") || rel.starts_with('/') {
                return Err(Reply::error(
                    400,
                    format!("@{name}/{rel} steps outside its location"),
                ));
            }
            let path = root.resolve(rel);
            if digests && let Some(p) = crate::dataset::originals_holding(store, &path) {
                return Err(Reply::error(
                    409,
                    format!(
                        "@{name}/{rel} is in the originals of the dataset {}, which the pseudonymiser alone reads; a digest reads @{name} (record 26)",
                        p.name
                    ),
                ));
            }
            // Wave 7a §5.3: never read without the layout
            if digests && let Some(why) = crate::dataset::not_read(store, &path) {
                return Err(Reply::error(409, why));
            }
            out.push(path.display().to_string());
        } else if takes_a_tree
            && !arg.starts_with('-')
            && (arg.starts_with('/') || arg.contains(".."))
        {
            return Err(Reply::error(
                400,
                format!(
                    "{arg}: a path a caller composes is refused; name a registered ingest location as @name/relative"
                ),
            ));
        } else {
            out.push(arg);
        }
    }
    if sorts && let Some(dir) = &doors.pack_dir {
        out.extend(["--pack-dir".to_string(), dir.display().to_string()]);
    }
    Ok(out)
}

/// A score as the jobs door queues it (record 55 E5): the dataset as
/// `@name`, the batch and the steps, and the deployment's packs; a path a
/// caller composes is refused.
fn score_located(
    pack_dir: Option<&std::path::Path>,
    command: Vec<String>,
) -> Result<Vec<String>, Reply> {
    let mut out = vec!["score".to_string()];
    let mut it = command.into_iter().skip(1);
    let mut dataset = false;
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--name" | "--step" => {
                let value = it
                    .next()
                    .ok_or_else(|| Reply::error(400, format!("score {arg} takes a value")))?;
                out.push(arg);
                out.push(value);
            }
            // the deployment's own packs are named below, never a caller's
            "--pack-dir" => {
                it.next();
            }
            a if a.starts_with('@') && !dataset && !a.contains('/') => {
                dataset = true;
                out.push(arg);
            }
            other => {
                return Err(Reply::error(
                    400,
                    format!("score takes @dataset, --name and --step, not {other}"),
                ));
            }
        }
    }
    if !dataset {
        return Err(Reply::error(400, "score names a dataset as @name"));
    }
    if let Some(d) = pack_dir {
        out.push("--pack-dir".into());
        out.push(d.display().to_string());
    }
    Ok(out)
}

/// A pick run as the jobs door queues it (record 55 H2): the flags that
/// name no path, and the deployment's packs.
fn pick_run_located(
    pack_dir: Option<&std::path::Path>,
    command: Vec<String>,
) -> Result<Vec<String>, Reply> {
    const TAKES: &[&str] = &[
        "--pack",
        "--scheme-name",
        "--subject",
        "--cohort",
        "--dataset",
    ];
    let mut out = vec!["pick".to_string(), "run".to_string()];
    let mut it = command.into_iter().skip(2);
    while let Some(arg) = it.next() {
        if arg == "--json" || arg == "--own-rules" {
            out.push(arg);
            continue;
        }
        if !TAKES.contains(&arg.as_str()) {
            return Err(Reply::error(
                400,
                format!("pick run takes {}, not {arg}", TAKES.join(", ")),
            ));
        }
        let value = it
            .next()
            .ok_or_else(|| Reply::error(400, format!("pick run {arg} takes a value")))?;
        out.push(arg);
        out.push(value.trim_start_matches('@').to_string());
    }
    if let Some(d) = pack_dir {
        out.push("--pack-dir".into());
        out.push(d.display().to_string());
    }
    Ok(out)
}

/// Wave 4c §6.5: one row per door: the grant it needs, whether it writes,
/// whether it takes an idempotency key, its cost class, its result cap and
/// a human label in the present and the past tense. The desk's controls,
/// the MCP door's gating and the audit line derive from this table. The
/// grant and the detail are read from the door table itself, so the policy
/// and the doors cannot disagree on a door.
pub(crate) fn policy() -> Vec<serde_json::Value> {
    let row =
        |name: &str, writes: bool, idem: bool, cost: &str, cap: &str, now: &str, then: &str| {
            let (method, path) = name.split_once(' ').unwrap_or(("GET", name));
            let (need, detail) = door(method, &segments(path));
            let mut r = serde_json::json!({
                "door": name, "grant": need.grant(), "writes": writes, "idempotent": idem,
                "cost": cost, "result_cap": cap, "label": {"present": now, "past": then},
            });
            if let Some(also) = need.also() {
                r["also"] = serde_json::Value::from(also);
            }
            if detail > Detail::Plain {
                r["detail"] = serde_json::Value::from(detail.name());
            }
            // record 26: the dataset fields of a place need data:work
            // beside places:work, checked at the door itself
            if matches!(name, "POST /api/places" | "PUT /api/places/{id}") {
                r["dataset"] = serde_json::Value::from("data:work");
            }
            // record 55, ruling 24: the resolve writes nothing a person sees
            // but is audited, every lookup; an ID of a type flagged
            // identifying needs data:work at detail sensitive, checked at
            // the door itself since the type is in the body
            if name == "POST /api/linkage/resolve" {
                r["audited"] = serde_json::Value::Bool(true);
                r["identifying"] = serde_json::json!({"grant": "data:work", "detail": "sensitive"});
            }
            // record 55, ruling 35 (c): the key and identifier acts are a
            // person's, every one audited, and two carry a secret that is
            // never stored, logged or put in the audit
            if matches!(
                name,
                "POST /api/keys"
                    | "POST /api/keys/{name}/remove"
                    | "POST /api/handovers/{id}/password"
                    | "POST /api/linkage/show"
                    | "POST /api/linkage/links"
                    | "POST /api/linkage/links/{id}/unlink"
                    | "POST /api/linkage/purge"
            ) {
                r["audited"] = serde_json::Value::Bool(true);
                r["person_only"] = serde_json::Value::Bool(true);
            }
            if matches!(
                name,
                "POST /api/keys" | "POST /api/handovers" | "POST /api/handovers/{id}/password"
            ) {
                r["secret"] = serde_json::Value::Bool(true);
            }
            r
        };
    vec![
        row(
            "GET /api/capabilities",
            false,
            false,
            "free",
            "one document",
            "Reading what the engine speaks",
            "Read what the engine speaks",
        ),
        row(
            "GET /api/status",
            false,
            false,
            "bounded",
            "one document",
            "Reading the status",
            "Read the status",
        ),
        row(
            "GET /api/custody",
            false,
            false,
            "bounded",
            "one document",
            "Reading custody",
            "Read custody",
        ),
        row(
            "GET /api/audit",
            false,
            false,
            "bounded",
            "limit rows",
            "Reading the audit log",
            "Read the audit log",
        ),
        row(
            "GET /api/jobs",
            false,
            false,
            "bounded",
            "limit rows",
            "Listing jobs",
            "Listed jobs",
        ),
        row(
            "POST /api/jobs",
            true,
            false,
            "job",
            "one id",
            "Queuing a job",
            "Queued a job",
        ),
        row(
            "GET /api/jobs/{id}",
            false,
            false,
            "free",
            "one document",
            "Reading a job",
            "Read a job",
        ),
        // record 55 H2, round 5: what a job printed
        row(
            "GET /api/jobs/{id}/log",
            false,
            false,
            "bounded",
            "1 MiB of text",
            "Reading a job's log",
            "Read a job's log",
        ),
        row(
            "POST /api/jobs/{id}/cancel",
            true,
            true,
            "free",
            "one state",
            "Cancelling a job",
            "Cancelled a job",
        ),
        // UX round 3: a job that is over, queued again
        row(
            "POST /api/jobs/{id}/resume",
            true,
            false,
            "job",
            "one id",
            "Queuing a job again",
            "Queued a job again",
        ),
        row(
            "GET /api/releases",
            false,
            false,
            "bounded",
            "limit rows",
            "Listing releases",
            "Listed releases",
        ),
        row(
            "POST /api/releases",
            true,
            false,
            "job",
            "one id",
            "Cutting a release",
            "Cut a release",
        ),
        row(
            "POST /api/releases/names",
            false,
            false,
            "bounded",
            "one plan",
            "Rehearsing a release's names",
            "Rehearsed a release's names",
        ),
        row(
            "POST /api/handovers",
            true,
            false,
            "job",
            "one id",
            "Handing over",
            "Handed over",
        ),
        row(
            "POST /api/select",
            false,
            false,
            "bounded",
            "sync_max_rows",
            "Previewing a selection",
            "Previewed a selection",
        ),
        row(
            "GET /api/review",
            false,
            false,
            "bounded",
            "limit rows",
            "Listing the review queue",
            "Listed the review queue",
        ),
        row(
            "GET /api/review/{id}",
            false,
            false,
            "free",
            "one item",
            "Reading a review item",
            "Read a review item",
        ),
        row(
            "POST /api/review/{id}/apply",
            true,
            false,
            "free",
            "one decision",
            "Deciding",
            "Decided",
        ),
        row(
            "POST /api/review/{id}/accept",
            true,
            true,
            "free",
            "one item",
            "Acknowledging",
            "Acknowledged",
        ),
        row(
            "POST /api/review/{id}/let-go",
            true,
            true,
            "free",
            "one item",
            "Letting go",
            "Let go",
        ),
        row(
            "POST /api/decisions/{id}/commit",
            true,
            true,
            "free",
            "one decision",
            "Committing a decision",
            "Committed a decision",
        ),
        row(
            "POST /api/decisions/{id}/withdraw",
            true,
            true,
            "free",
            "one decision",
            "Withdrawing a decision",
            "Withdrew a decision",
        ),
        row(
            "GET /api/models",
            false,
            false,
            "bounded",
            "every model",
            "Listing the models",
            "Listed the models",
        ),
        row(
            "POST /api/models",
            true,
            false,
            "free",
            "one model",
            "Registering a model",
            "Registered a model",
        ),
        row(
            "GET /api/models/tasks",
            false,
            false,
            "bounded",
            "every model",
            "Reading each task's models",
            "Read each task's models",
        ),
        row(
            "POST /api/models/choose",
            true,
            false,
            "free",
            "one task",
            "Choosing a task's model",
            "Chose a task's model",
        ),
        row(
            "GET /api/models/{id}",
            false,
            false,
            "free",
            "one model",
            "Reading a model's card",
            "Read a model's card",
        ),
        row(
            "POST /api/models/{id}/admit",
            true,
            false,
            "free",
            "one model",
            "Recording a check on a model",
            "Recorded a check on a model",
        ),
        row(
            "POST /api/models/{id}/promote",
            true,
            false,
            "free",
            "one model",
            "Promoting a model",
            "Promoted a model",
        ),
        row(
            "POST /api/models/{id}/retire",
            true,
            false,
            "free",
            "one model",
            "Retiring a model",
            "Retired a model",
        ),
        row(
            "POST /api/models/{id}/claims",
            true,
            false,
            "free",
            "one model",
            "Adding the claims a model's card lacks",
            "Added the claims a model's card lacked",
        ),
        row(
            "POST /api/picks",
            true,
            false,
            "free",
            "one pick",
            "Picking a stack",
            "Picked a stack",
        ),
        row(
            "POST /api/picks/run",
            true,
            false,
            "job",
            "one id",
            "Starting a pick run",
            "Started a pick run",
        ),
        row(
            "GET /api/picks/summary",
            false,
            false,
            "bounded",
            "one document",
            "Reading a dataset's picks",
            "Read a dataset's picks",
        ),
        row(
            "POST /api/picks/{id}/withdraw",
            true,
            false,
            "free",
            "one pick",
            "Withdrawing a pick",
            "Withdrew a pick",
        ),
        row(
            "GET /api/derivatives",
            false,
            false,
            "bounded",
            "limit rows",
            "Listing derivatives",
            "Listed derivatives",
        ),
        row(
            "POST /api/derivatives",
            true,
            false,
            "bounded",
            "one derivative",
            "Registering a derivative",
            "Registered a derivative",
        ),
        row(
            "GET /api/derivatives/{id}",
            false,
            false,
            "free",
            "one derivative",
            "Reading a derivative",
            "Read a derivative",
        ),
        row(
            "GET /api/derivatives/{id}/content",
            false,
            false,
            "bounded",
            "one file",
            "Downloading a derivative",
            "Downloaded a derivative",
        ),
        // record 55 H3, job type 3
        row(
            "GET /api/derivatives/{id}/parts",
            false,
            false,
            "bounded",
            "500 parts",
            "Reading a result's parts",
            "Read a result's parts",
        ),
        row(
            "POST /api/derivatives/{id}/check",
            true,
            false,
            "bounded",
            "one result and its parts",
            "Checking a result",
            "Checked a result",
        ),
        row(
            "POST /api/derivatives/{id}/check/withdraw",
            true,
            false,
            "bounded",
            "one result's check",
            "Withdrawing a result's check",
            "Withdrew a result's check",
        ),
        row(
            "GET /api/derivatives/{id}/layers/{stack}/{set}/manifest",
            false,
            false,
            "bounded",
            "one document",
            "Opening a result's layer",
            "Opened a result's layer",
        ),
        row(
            "GET /api/derivatives/{id}/layers/{stack}/{set}/tiles/{level}/{z}",
            false,
            false,
            "bounded",
            "one plane",
            "Reading a result's layer",
            "Read a result's layer",
        ),
        row(
            "GET /api/derivatives/{id}/layers/{stack}/{set}/slab/{level}/{z0}-{z1}",
            false,
            false,
            "bounded",
            "32 planes",
            "Reading a result's layer",
            "Read a result's layer",
        ),
        // record 43: the pipeline catalog and its runs
        row(
            "GET /api/pipelines",
            false,
            false,
            "bounded",
            "the catalog",
            "Listing pipelines",
            "Listed pipelines",
        ),
        row(
            "GET /api/pipelines/{id}",
            false,
            false,
            "free",
            "one pipeline",
            "Reading a pipeline",
            "Read a pipeline",
        ),
        row(
            "GET /api/pipelines/family/{name}",
            false,
            false,
            "free",
            "one family",
            "Reading a family",
            "Read a family",
        ),
        row(
            "GET /api/pipelines/{id}/pack",
            false,
            false,
            "free",
            "one pack",
            "Reading a pack",
            "Read a pack",
        ),
        row(
            "GET /api/pipelines/{id}/replay",
            false,
            false,
            "bounded",
            "the registry's picks",
            "Replaying a pack",
            "Replayed a pack",
        ),
        row(
            "GET /api/pipeline-runs/{id}/numbers",
            false,
            false,
            "bounded",
            "one run",
            "Reading a run's numbers",
            "Read a run's numbers",
        ),
        row(
            "GET /api/pipeline-runs",
            false,
            false,
            "bounded",
            "limit rows",
            "Listing pipeline runs",
            "Listed pipeline runs",
        ),
        row(
            "GET /api/pipeline-runs/{id}",
            false,
            false,
            "free",
            "one run",
            "Reading a pipeline run",
            "Read a pipeline run",
        ),
        // record 55 H2, round 5: what a run's containers printed
        row(
            "GET /api/pipeline-runs/{id}/log",
            false,
            false,
            "bounded",
            "1 MiB of text",
            "Reading a pipeline run's log",
            "Read a pipeline run's log",
        ),
        row(
            "GET /api/pipeline-runs/{id}/units/{unit}/log",
            false,
            false,
            "bounded",
            "1 MiB of text",
            "Reading a unit's log",
            "Read a unit's log",
        ),
        // record 55 H2: a pipeline added, the lane and the secrets
        row(
            "POST /api/pipelines",
            true,
            true,
            "free",
            "one descriptor",
            "Adding a pipeline",
            "Added a pipeline",
        ),
        row(
            "GET /api/pipelines/lane",
            false,
            false,
            "free",
            "one document",
            "Reading the pipeline lane",
            "Read the pipeline lane",
        ),
        row(
            "PUT /api/pipelines/lane",
            true,
            true,
            "free",
            "one document",
            "Setting the pipeline lane",
            "Set the pipeline lane",
        ),
        row(
            "GET /api/pipelines/secrets",
            false,
            false,
            "free",
            "the secrets",
            "Reading the pipelines' secrets",
            "Read the pipelines' secrets",
        ),
        row(
            "PUT /api/pipelines/secrets/{id}",
            true,
            true,
            "free",
            "one secret",
            "Setting a secret",
            "Set a secret",
        ),
        row(
            "DELETE /api/pipelines/secrets/{id}",
            true,
            true,
            "free",
            "one secret",
            "Forgetting a secret",
            "Forgot a secret",
        ),
        // record 55 H2: the kept session schemes
        row(
            "GET /api/session-schemes",
            false,
            false,
            "free",
            "the schemes",
            "Listing session schemes",
            "Listed session schemes",
        ),
        row(
            "POST /api/session-schemes",
            true,
            false,
            "free",
            "one scheme",
            "Keeping a session scheme",
            "Kept a session scheme",
        ),
        // 2026-10-12: the tools the engine runs beside itself
        row(
            "GET /api/tools",
            false,
            false,
            "free",
            "the tools",
            "Reading the engine's tools",
            "Read the engine's tools",
        ),
        row(
            "POST /api/tools/dcm2niix/install",
            true,
            true,
            "bounded",
            "one tool",
            "Installing dcm2niix",
            "Installed dcm2niix",
        ),
        // gate T31, step 15.7: the same install from an archive given whole
        row(
            crate::tools::FILE_DOOR,
            true,
            true,
            "bounded",
            "one tool",
            "Installing dcm2niix from a file",
            "Installed dcm2niix from a file",
        ),
        // record 57 P5: the software place
        row(
            "GET /api/software",
            false,
            false,
            "free",
            "the packages",
            "Reading the software place",
            "Read the software place",
        ),
        row(
            "POST /api/software/install",
            true,
            true,
            "bounded",
            "one package",
            "Installing a tool",
            "Installed a tool",
        ),
        row(
            "POST /api/software/register",
            true,
            true,
            "bounded",
            "one package",
            "Registering an install",
            "Registered an install",
        ),
        row(
            "POST /api/software/{app}/{version}/verify",
            true,
            true,
            "bounded",
            "one package",
            "Verifying an install",
            "Verified an install",
        ),
        row(
            "POST /api/software/{app}/{version}/accept",
            true,
            true,
            "bounded",
            "one package",
            "Accepting a tool's terms",
            "Accepted a tool's terms",
        ),
        row(
            "POST /api/software/{app}/{version}/forget",
            true,
            true,
            "bounded",
            "one package",
            "Taking a registration back",
            "Took a registration back",
        ),
        row(
            "DELETE /api/software/{app}/{version}",
            true,
            true,
            "bounded",
            "one package",
            "Removing an install",
            "Removed an install",
        ),
        row(
            "GET /api/events",
            false,
            false,
            "stream",
            "event_streams",
            "Watching jobs",
            "Watched jobs",
        ),
        row(
            "GET /api/packs",
            false,
            false,
            "free",
            "one list",
            "Listing packs",
            "Listed packs",
        ),
        row(
            "GET /api/packs/{name}",
            false,
            false,
            "free",
            "one document",
            "Reading a pack",
            "Read a pack",
        ),
        row(
            "GET /api/packs/{name}/disagreements",
            false,
            false,
            "bounded",
            "one document",
            "Reading what a pack cannot rank",
            "Read what a pack cannot rank",
        ),
        row(
            "POST /api/packs/{name}/rehearse",
            false,
            false,
            "bounded",
            "one report",
            "Rehearsing a rule change",
            "Rehearsed a rule change",
        ),
        row(
            "GET /api/batches",
            false,
            false,
            "bounded",
            "limit rows",
            "Listing batches",
            "Listed batches",
        ),
        row(
            "GET /api/batches/{id}",
            false,
            false,
            "free",
            "one report",
            "Reading a batch",
            "Read a batch",
        ),
        row(
            "GET /api/quarantine",
            false,
            false,
            "bounded",
            "every file",
            "Listing quarantine",
            "Listed quarantine",
        ),
        row(
            "GET /api/cohorts",
            false,
            false,
            "bounded",
            "every cohort",
            "Listing cohorts",
            "Listed cohorts",
        ),
        row(
            "GET /api/cohorts/{name}",
            false,
            false,
            "bounded",
            "one cohort",
            "Reading a cohort",
            "Read a cohort",
        ),
        row(
            "POST /api/cohorts",
            true,
            false,
            "free",
            "one cohort",
            "Making a cohort",
            "Made a cohort",
        ),
        row(
            "PUT /api/cohorts/{name}",
            true,
            false,
            "free",
            "one cohort",
            "Changing a cohort",
            "Changed a cohort",
        ),
        row(
            "POST /api/cohorts/{name}/members",
            true,
            false,
            "bounded",
            "the counts",
            "Changing a cohort's members",
            "Changed a cohort's members",
        ),
        row(
            "GET /api/review/summary",
            false,
            false,
            "bounded",
            "one document",
            "Reading the review summary",
            "Read the review summary",
        ),
        row(
            "GET /api/explain/{stack}",
            false,
            false,
            "free",
            "one document",
            "Reading why a stack was judged so",
            "Read why a stack was judged so",
        ),
        row(
            "GET /api/classify/signals",
            false,
            false,
            "bounded",
            "one document",
            "Reading the classifier's signals",
            "Read the classifier's signals",
        ),
        row(
            "POST /api/classify/try",
            false,
            false,
            "bounded",
            "one manifest",
            "Rehearsing an overlay",
            "Rehearsed an overlay",
        ),
        row(
            "GET /api/instances/{stack}/manifest",
            false,
            false,
            "free",
            "one document",
            "Reading a stack's pyramid manifest",
            "Read a stack's pyramid manifest",
        ),
        row(
            "GET /api/instances/{stack}/tiles/{level}/{z}",
            false,
            false,
            "bounded",
            "one plane of tiles",
            "Reading a plane of a stack",
            "Read a plane of a stack",
        ),
        row(
            "GET /api/instances/{stack}/slab/{level}/{z0}-{z1}",
            false,
            false,
            "bounded",
            "thirty-two planes of tiles",
            "Reading a slab of a stack",
            "Read a slab of a stack",
        ),
        row(
            "GET /api/instances/{stack}/render/{level}/{z}",
            false,
            false,
            "bounded",
            "one image",
            "Rendering a plane of a stack",
            "Rendered a plane of a stack",
        ),
        row(
            "GET /api/instances/{stack}/thumb",
            false,
            false,
            "bounded",
            "one small image",
            "Drawing a stack small",
            "Drew a stack small",
        ),
        row(
            "GET /api/instances/{stack}/preview",
            false,
            false,
            "bounded",
            "three small images",
            "Reading a stack's preview",
            "Read a stack's preview",
        ),
        row(
            "GET /api/instances/{stack}/preview/planes",
            false,
            false,
            "bounded",
            "every plane of one stack, small",
            "Reading a stack's planes",
            "Read a stack's planes",
        ),
        row(
            "GET /api/places",
            false,
            false,
            "bounded",
            "every place",
            "Reading the places",
            "Read the places",
        ),
        row(
            "GET /api/sources",
            false,
            false,
            "bounded",
            "one document",
            "Reading the sources",
            "Read the sources",
        ),
        row(
            "GET /api/datasets/{name}/scans",
            false,
            false,
            "bounded",
            "a page of at most 200 scans",
            "Reading a dataset's scans",
            "Read a dataset's scans",
        ),
        row(
            "GET /api/datasets/{name}/subjects",
            false,
            false,
            "bounded",
            "a page of at most 200 subjects",
            "Reading a dataset's subjects",
            "Read a dataset's subjects",
        ),
        row(
            "GET /api/datasets/{name}/subjects/{subject}/visits",
            false,
            false,
            "bounded",
            "one subject's visits",
            "Reading a subject's visits",
            "Read a subject's visits",
        ),
        row(
            "GET /api/cohorts/{name}/scans",
            false,
            false,
            "bounded",
            "a page of at most 200 scans",
            "Reading a cohort's scans",
            "Read a cohort's scans",
        ),
        row(
            "GET /api/cohorts/{name}/subjects",
            false,
            false,
            "bounded",
            "a page of at most 200 subjects",
            "Reading a cohort's subjects",
            "Read a cohort's subjects",
        ),
        row(
            "GET /api/cohorts/{name}/subjects/{subject}/visits",
            false,
            false,
            "bounded",
            "one subject's visits",
            "Reading a member's visits",
            "Read a member's visits",
        ),
        row(
            "GET /api/subjects",
            false,
            false,
            "bounded",
            "a page of at most 200 subjects",
            "Reading the registry's subjects",
            "Read the registry's subjects",
        ),
        row(
            "GET /api/subjects/{id}/sessions",
            false,
            false,
            "bounded",
            "one subject's sessions",
            "Reading a subject's sessions",
            "Read a subject's sessions",
        ),
        row(
            "GET /api/sessions/{id}/stacks",
            false,
            false,
            "bounded",
            "a page of at most 200 stacks",
            "Reading a session's stacks",
            "Read a session's stacks",
        ),
        row(
            "GET /api/scans",
            false,
            false,
            "bounded",
            "a page of at most 200 scans",
            "Reading the registry's scans",
            "Read the registry's scans",
        ),
        row(
            "GET /api/cohorts/{name}/picks",
            false,
            false,
            "bounded",
            "a page of at most 200 members",
            "Reading a cohort's picks",
            "Read a cohort's picks",
        ),
        row(
            "GET /api/datasets/{name}/summary",
            false,
            false,
            "bounded",
            "one document",
            "Reading what a dataset holds",
            "Read what a dataset holds",
        ),
        row(
            "POST /api/datasets/{name}/steps/{step}/run",
            true,
            false,
            "job",
            "one id",
            "Running a dataset's step",
            "Ran a dataset's step",
        ),
        row(
            "POST /api/cohorts/{name}/steps/{step}/run",
            true,
            false,
            "job",
            "one id",
            "Running a cohort's step",
            "Ran a cohort's step",
        ),
        row(
            "POST /api/selections/{name}/steps/{step}/run",
            true,
            false,
            "job",
            "one id",
            "Running a step over a selection",
            "Ran a step over a selection",
        ),
        row(
            "GET /api/selections/{name}/steps",
            false,
            false,
            "bounded",
            "one document",
            "Reading what a step over a selection would run over",
            "Read what a step over a selection would run over",
        ),
        row(
            "POST /api/places",
            true,
            false,
            "bounded",
            "one place",
            "Declaring a place",
            "Declared a place",
        ),
        row(
            "POST /api/places/explore",
            true,
            true,
            "bounded",
            "every source place",
            "Exploring the sources",
            "Explored the sources",
        ),
        row(
            "PUT /api/places/{id}",
            true,
            true,
            "bounded",
            "one place",
            "Changing a place",
            "Changed a place",
        ),
        // Wave 7a: a root's folders, read a page at a time, and one folder
        row(
            "GET /api/places/{id}/folders",
            false,
            false,
            "bounded",
            "limit rows",
            "Listing a root's folders",
            "Listed a root's folders",
        ),
        row(
            "GET /api/places/{id}/folders/{name}",
            false,
            false,
            "bounded",
            "one document",
            "Looking at a folder",
            "Looked at a folder",
        ),
        row(
            "GET /api/places/{id}/originals",
            false,
            false,
            "bounded",
            "one document",
            "Reading what an act on the originals would do",
            "Read what an act on the originals would do",
        ),
        row(
            "POST /api/places/{id}/originals",
            true,
            false,
            "job",
            "one job",
            "Acting on a dataset's originals",
            "Acted on a dataset's originals",
        ),
        row(
            "GET /api/linkage/types",
            false,
            false,
            "bounded",
            "every type",
            "Reading the identifier types",
            "Read the identifier types",
        ),
        row(
            "POST /api/linkage/types",
            true,
            true,
            "bounded",
            "one type",
            "Adding an identifier type",
            "Added an identifier type",
        ),
        row(
            "POST /api/linkage/imports",
            true,
            false,
            "job",
            "one report",
            "Providing an identifier map",
            "Provided an identifier map",
        ),
        row(
            "GET /api/linkage/held",
            false,
            false,
            "bounded",
            "one dataset's shapes",
            "Reading the held files",
            "Read the held files",
        ),
        row(
            "GET /api/linkage/held/ids",
            false,
            false,
            "bounded",
            "one dataset's identifiers, by shape",
            "Reading the held identifiers",
            "Read the held identifiers",
        ),
        row(
            "POST /api/linkage/held/code",
            true,
            true,
            "bounded",
            "one count",
            "Coding the held files anyway",
            "Coded the held files anyway",
        ),
        row(
            "POST /api/linkage/held/reveal",
            true,
            false,
            "bounded",
            "one dataset's identifiers",
            "Revealing the held identifiers",
            "Revealed the held identifiers",
        ),
        row(
            "POST /api/linkage/merge",
            true,
            false,
            "job",
            "one id",
            "Merging two subjects",
            "Merged two subjects",
        ),
        row(
            "POST /api/linkage/resolve",
            false,
            false,
            "bounded",
            "one subject code",
            "Finding a subject by an ID",
            "Found a subject by an ID",
        ),
        row(
            "POST /api/linkage/show",
            false,
            false,
            "bounded",
            "one subject's identifiers",
            "Showing a subject's identifiers",
            "Showed a subject's identifiers",
        ),
        row(
            "POST /api/linkage/links",
            true,
            false,
            "job",
            "one linkage and one job",
            "Linking two subjects as one person",
            "Linked two subjects as one person",
        ),
        row(
            "POST /api/linkage/links/{id}/unlink",
            true,
            false,
            "bounded",
            "one linkage",
            "Reversing a linkage",
            "Reversed a linkage",
        ),
        row(
            "POST /api/linkage/purge",
            true,
            false,
            "bounded",
            "one count",
            "Purging identifiers",
            "Purged identifiers",
        ),
        row(
            "GET /api/keys",
            false,
            false,
            "free",
            "every key, by name",
            "Reading the key store",
            "Read the key store",
        ),
        row(
            "POST /api/keys",
            true,
            false,
            "free",
            "one key, by name",
            "Adding a key",
            "Added a key",
        ),
        row(
            "POST /api/keys/{name}/remove",
            true,
            false,
            "free",
            "one key, by name",
            "Removing a key",
            "Removed a key",
        ),
        row(
            "GET /api/handovers",
            false,
            false,
            "bounded",
            "every handover, or one release's",
            "Listing the handovers",
            "Listed the handovers",
        ),
        row(
            "POST /api/handovers/{id}/password",
            false,
            false,
            "free",
            "one password",
            "Reading a handover's password",
            "Read a handover's password",
        ),
        row(
            "GET /api/backups",
            false,
            false,
            "bounded",
            "every archive in the backup directory",
            "Reading the backups",
            "Read the backups",
        ),
        row(
            "PUT /api/backups/schedule",
            true,
            true,
            "free",
            "one schedule",
            "Setting the backup schedule",
            "Set the backup schedule",
        ),
        row(
            "GET /api/settings",
            false,
            false,
            "free",
            "one document",
            "Reading the registry's calendar",
            "Read the registry's calendar",
        ),
        row(
            "PUT /api/settings",
            true,
            true,
            "free",
            "one document",
            "Changing the registry's calendar",
            "Changed the registry's calendar",
        ),
        row(
            "GET /api/overlays",
            false,
            false,
            "free",
            "every overlay",
            "Listing overlays",
            "Listed overlays",
        ),
        row(
            "POST /api/overlays",
            true,
            false,
            "bounded",
            "one overlay",
            "Proposing an overlay",
            "Proposed an overlay",
        ),
        row(
            "GET /api/overlays/{id}",
            false,
            false,
            "free",
            "one overlay",
            "Reading an overlay",
            "Read an overlay",
        ),
        row(
            "POST /api/overlays/{id}/adopt",
            true,
            false,
            "job",
            "one job",
            "Adopting an overlay",
            "Adopted an overlay",
        ),
        row(
            "POST /api/ingest/probe",
            false,
            false,
            "job",
            "one job",
            "Probing identity rules",
            "Probed identity rules",
        ),
        row(
            "POST /api/ingest/folders",
            false,
            false,
            "bounded",
            "a page of at most 1,000 folders, read for at most five seconds",
            "Listing the folders of an ingest location",
            "Listed the folders of an ingest location",
        ),
        row(
            "POST /api/ingest/look",
            false,
            false,
            "bounded",
            "sixteen files sniffed a folder, for at most 64 folders within the budget",
            "Looking inside folders",
            "Looked inside folders",
        ),
        row(
            "GET /api/ask/schema",
            false,
            false,
            "free",
            "one schema",
            "Reading the schema",
            "Read the schema",
        ),
        row(
            "GET /api/ask/catalog",
            false,
            false,
            "bounded",
            "catalog_page_bytes",
            "Reading the catalog",
            "Read the catalog",
        ),
        row(
            "GET /api/ask/catalog/{level}",
            false,
            false,
            "bounded",
            "catalog_page_bytes",
            "Reading a level",
            "Read a level",
        ),
        row(
            "GET /api/ask/catalog/{level}/{field}/values",
            false,
            false,
            "bounded",
            "options_values",
            "Sampling a field",
            "Sampled a field",
        ),
        row(
            "GET /api/ask/guide",
            false,
            false,
            "free",
            "one document",
            "Reading the guide",
            "Read the guide",
        ),
        row(
            "POST /api/ask/draft",
            true,
            false,
            "bounded",
            "one document",
            "Drafting",
            "Drafted",
        ),
        row(
            "POST /api/ask/diff",
            false,
            false,
            "free",
            "one diff",
            "Comparing",
            "Compared",
        ),
        row(
            "POST /api/ask/validate",
            false,
            false,
            "free",
            "issues",
            "Validating",
            "Validated",
        ),
        row(
            "POST /api/ask/run",
            true,
            true,
            "bounded",
            "sync_max_rows",
            "Running a question",
            "Ran a question",
        ),
        row(
            "POST /api/ask/jobs",
            true,
            true,
            "job",
            "one id",
            "Queuing a question",
            "Queued a question",
        ),
        row(
            "POST /api/ask/explain",
            false,
            false,
            "free",
            "two texts",
            "Explaining",
            "Explained",
        ),
        row(
            "POST /api/ask/options",
            false,
            false,
            "free",
            "move_kinds",
            "Offering moves",
            "Offered moves",
        ),
        row(
            "POST /api/ask/apply",
            true,
            true,
            "free",
            "one document",
            "Applying moves",
            "Applied moves",
        ),
        row(
            "POST /api/ask/diagnose",
            false,
            false,
            "bounded",
            "diagnose_variants",
            "Diagnosing",
            "Diagnosed",
        ),
        row(
            "POST /api/ask/preview",
            false,
            false,
            "bounded",
            "preview_rows",
            "Previewing",
            "Previewed",
        ),
        row(
            "POST /api/ask/profile",
            false,
            false,
            "bounded",
            "a preview per part",
            "Profiling",
            "Profiled",
        ),
        row(
            "POST /api/ask/describe",
            false,
            false,
            "free",
            "one description",
            "Describing",
            "Described",
        ),
        row(
            "GET /api/summary",
            false,
            false,
            "bounded",
            "one document",
            "Reading what the registry holds",
            "Read what the registry holds",
        ),
        row(
            "POST /api/ask/start",
            false,
            false,
            "bounded",
            "one document",
            "Resolving a starting point",
            "Resolved a starting point",
        ),
        row(
            "GET /api/ask/documents",
            false,
            false,
            "bounded",
            "page_rows_max lineages",
            "Listing the documents",
            "Listed the documents",
        ),
        row(
            "POST /api/ask/documents",
            true,
            false,
            "free",
            "one handle",
            "Storing a document",
            "Stored a document",
        ),
        row(
            "GET /api/ask/documents/{id}",
            false,
            false,
            "free",
            "one document",
            "Reading a document",
            "Read a document",
        ),
        row(
            "PUT /api/ask/documents/{id}/kept",
            true,
            false,
            "free",
            "one card",
            "Keeping a card",
            "Kept a card",
        ),
        row(
            "DELETE /api/ask/documents/{id}/kept",
            true,
            false,
            "free",
            "one card",
            "Putting a card back among the drafts",
            "Put a card back among the drafts",
        ),
        row(
            "GET /api/ask/selections",
            false,
            false,
            "bounded",
            "limit rows",
            "Listing selections",
            "Listed selections",
        ),
        row(
            "PUT /api/ask/selections/{name}",
            true,
            false,
            "free",
            "one version",
            "Saving a selection",
            "Saved a selection",
        ),
        row(
            "GET /api/ask/selections/{name}",
            false,
            false,
            "free",
            "one version",
            "Reading a selection",
            "Read a selection",
        ),
        row(
            "GET /api/ask/handles",
            false,
            false,
            "free",
            "page_rows_max handles",
            "Listing results",
            "Listed results",
        ),
        row(
            "GET /api/ask/handles/{id}",
            false,
            false,
            "free",
            "one handle",
            "Reading a handle",
            "Read a handle",
        ),
        row(
            "GET /api/timeline/{kind}/{id}",
            false,
            false,
            "bounded",
            "one object's events",
            "Reading a timeline",
            "Read a timeline",
        ),
        row(
            "GET /api/depends/{kind}/{id}",
            false,
            false,
            "bounded",
            "one closure: counts, fifty stacks, the handles and releases",
            "Reading what a change would move",
            "Read what a change would move",
        ),
        row(
            "GET /api/ask/handles/{id}/rows",
            false,
            false,
            "bounded",
            "page_rows",
            "Paging a result",
            "Paged a result",
        ),
        row(
            "POST /api/ask/handles/{id}/promote",
            true,
            true,
            "job",
            "one id",
            "Promoting to a cohort",
            "Promoted to a cohort",
        ),
        row(
            "POST /api/ask/values",
            true,
            false,
            "bounded",
            "values_inline_rows",
            "Uploading a list",
            "Uploaded a list",
        ),
        row(
            "POST /api/sessions/rebuild",
            true,
            false,
            "job",
            "one id",
            "Rebuilding sessions",
            "Rebuilt sessions",
        ),
        // record 28: the constants of the binary, which say nothing of the
        // registry and cost nothing to read
        row(
            "GET /api/pseudonymize/tags",
            false,
            false,
            "free",
            "one document",
            "Reading what the pseudonymiser removes",
            "Read what the pseudonymiser removes",
        ),
    ]
    .into_iter()
    .chain(
        crate::campaigns::POLICY
            .iter()
            .chain(crate::main_scans::POLICY.iter())
            .chain(crate::review_rule::POLICY.iter())
            .chain(crate::pipelines::RUNTIME_POLICY.iter())
            .chain(crate::workflows::POLICY.iter())
            .chain(std::iter::once(&crate::provenance::POLICY))
            .chain(std::iter::once(&crate::funnel::POLICY))
            .chain(crate::clinical_doors::POLICY.iter())
            .chain(crate::rule_changes::POLICY.iter())
            .chain(crate::review_questions::POLICY.iter())
            .chain(crate::proposal_doors::POLICY.iter())
            .chain(crate::proposal_grid::POLICY.iter())
            .chain(crate::origins::POLICY.iter())
            .chain(crate::participate::POLICY.iter())
            .map(|(door, writes, idem, cost, cap, now, then)| {
                row(door, *writes, *idem, cost, cap, now, then)
            }),
    )
    .collect()
}

/// Record 45: a review item an open campaign holds is answered in the
/// campaign, held to the constraints it froze, and closed by its close;
/// Review's apply doors refuse it and name the campaign.
fn not_held(registry: &mut Registry, id: i64) -> Result<(), Reply> {
    match nils_registry::campaign::holder(registry.store(), id) {
        Ok(Some((campaign, name))) => {
            Err(Reply::error(409, crate::held_words(id, campaign, &name)))
        }
        Ok(None) => Ok(()),
        Err(e) => Err(Reply::error(500, e.to_string())),
    }
}

#[cfg(test)]
mod door_list_tests {
    use super::{doors_list, policy};

    /// The routes of the door match above, read from this file: each arm
    /// `["api", ...] if get|post|put|delete`, a name or `_` read as any
    /// segment and `name @ ("a" | "b")` as each of its words. An arm that
    /// takes the rest of the path (`rest @ ..`) is left out: its doors are
    /// listed one by one.
    fn routes() -> Vec<(String, Vec<Option<String>>)> {
        let mut out = Vec::new();
        for line in include_str!("serve.rs").lines() {
            let t = line.trim_start();
            let Some(inner) = t.strip_prefix("[\"api\"") else {
                continue;
            };
            let Some((pattern, guard)) = inner.split_once("] if ") else {
                continue;
            };
            let method: String = guard
                .chars()
                .take_while(char::is_ascii_alphabetic)
                .collect();
            if !matches!(method.as_str(), "get" | "post" | "put" | "delete")
                || pattern.contains("..")
            {
                continue;
            }
            let mut paths: Vec<Vec<Option<String>>> = vec![vec![Some("api".into())]];
            for part in pattern.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                let words: Vec<Option<String>> = if let Some(w) = part.strip_prefix('"') {
                    vec![Some(w.trim_end_matches('"').to_string())]
                } else if let Some((_, alts)) = part.split_once('@') {
                    alts.trim()
                        .trim_matches(|c| c == '(' || c == ')')
                        .split('|')
                        .map(|a| Some(a.trim().trim_matches('"').to_string()))
                        .collect()
                } else {
                    vec![None]
                };
                paths = paths
                    .iter()
                    .flat_map(|p| {
                        words.iter().map(move |w| {
                            let mut p = p.clone();
                            p.push(w.clone());
                            p
                        })
                    })
                    .collect();
            }
            for p in paths {
                out.push((method.to_uppercase(), p));
            }
        }
        out
    }

    fn listed(door: &str, method: &str, path: &[Option<String>]) -> bool {
        let Some((m, p)) = door.split_once(' ') else {
            return false;
        };
        let segs: Vec<&str> = p.trim_start_matches('/').split('/').collect();
        m == method
            && segs.len() == path.len()
            && segs.iter().zip(path).all(|(s, w)| match w {
                Some(w) => s == w,
                None => s.starts_with('{') && s.ends_with('}'),
            })
    }

    /// 2026-10-11: the Main scans doors were routed and granted and not
    /// listed, so the desk hid the page on every install. Every door the
    /// match routes is listed, and every listed door has its policy row.
    #[test]
    fn every_routed_door_is_listed_and_has_its_policy_row() {
        let routes = routes();
        assert!(routes.len() > 70, "the routes were not read: {routes:?}");
        let doors = doors_list();
        let missing: Vec<String> = routes
            .iter()
            .filter(|(m, p)| !doors.iter().any(|d| listed(d, m, p)))
            .map(|(m, p)| {
                let p: Vec<&str> = p.iter().map(|w| w.as_deref().unwrap_or("{}")).collect();
                format!("{m} /{}", p.join("/"))
            })
            .collect();
        assert!(missing.is_empty(), "routed and not listed: {missing:?}");
        // listed before this test with no row of the policy table; a door
        // added since has its row
        const UNRULED: [&str; 7] = [
            "POST /api/pipelines/{name}/preflight",
            "GET /api/campaigns/{id}/items/{item}/pair",
            "GET /api/campaigns/{id}/pair",
            "GET /api/campaigns/{id}/pair/values",
            "GET /api/campaigns/{id}/items/{item}/anchored",
            "GET /api/campaigns/{id}/anchored",
            "GET /api/campaigns/{id}/anchored/values",
        ];
        let rows = policy();
        let unruled: Vec<&String> = doors
            .iter()
            .filter(|d| !UNRULED.contains(&d.as_str()))
            .filter(|d| !rows.iter().any(|r| r["door"] == d.as_str()))
            .collect();
        assert!(unruled.is_empty(), "listed with no policy row: {unruled:?}");
        for d in crate::main_scans::DOORS {
            assert!(doors.iter().any(|x| x == d), "{d} is not listed");
        }
        // 2026-11-02: the participation doors were routed from their module
        // and not listed, so the desk hid Settings > Participation
        for d in crate::participate::DOORS {
            assert!(doors.iter().any(|x| x == d), "{d} is not listed");
        }
    }
}

#[cfg(test)]
mod disclosure_tests {
    use super::*;

    #[test]
    fn every_error_carries_its_disclosure() {
        assert_eq!(
            Reply::error(400, "the set x is not declared").body["disclosure"],
            "safe"
        );
        assert_eq!(Reply::error(404, "no handle 7").body["disclosure"], "safe");
        assert_eq!(
            Reply::error(500, "the store: locked").body["disclosure"],
            "internal"
        );
        // a review refusal quotes a reference and who decided: gated
        let r = review_err(nils_registry::review::Error::Refused(
            "manufacturer at subject S-0001 was decided by a person (anna); an agent does not override that".into(),
        ));
        assert_eq!(r.status, 409);
        assert_eq!(r.body["disclosure"], "gated");
    }
}

#[cfg(test)]
mod token_tests {
    use super::token_entries;

    #[test]
    fn nils_tokens_splits_into_the_entries_token_takes() {
        // what worked before reads the same
        assert_eq!(
            token_entries("t1=bo@lab,t2=cy@lab:reader"),
            ["t1=bo@lab", "t2=cy@lab:reader"]
        );
        assert_eq!(
            token_entries(" t1=bo@lab: , ,t2=cy@lab "),
            ["t1=bo@lab:", "t2=cy@lab"]
        );
        // a piece that holds no `=` continues the entry before it
        assert_eq!(
            token_entries("t1=bo@lab:reader,kvasir:see, t2=cy@lab:query:work"),
            ["t1=bo@lab:reader,kvasir:see", "t2=cy@lab:query:work"]
        );
        // a piece before any entry stays on its own, and is refused as before
        assert_eq!(token_entries("reader,t1=bo@lab"), ["reader", "t1=bo@lab"]);
    }
}

#[cfg(test)]
mod verb_tests {
    use super::verb_needs;

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn a_classify_is_queued_and_its_vote_matrix_is_not() {
        // record 41: `classify votes --out FILE` writes where it is told,
        // and a door never names a path of the host
        assert!(verb_needs(&words("classify --pack mri")).is_some());
        assert!(verb_needs(&words("classify")).is_some());
        assert!(verb_needs(&words("classify votes --out x.tsv")).is_none());
    }
}

#[cfg(test)]
mod query_tests {
    use super::decoded;

    #[test]
    fn a_query_key_and_value_are_decoded_once() {
        assert_eq!(decoded("body_part%3Amodel"), "body_part:model");
        assert_eq!(decoded("application%2Fx-nifti"), "application/x-nifti");
        // percent-decoding only: a `+` keeps its meaning, as in a time's
        // offset or a principal, and a space comes as %20
        assert_eq!(decoded("a+b"), "a+b");
        assert_eq!(
            decoded("2026-09-24T10:00:00+02:00"),
            "2026-09-24T10:00:00+02:00"
        );
        assert_eq!(decoded("anna+lab%40node"), "anna+lab@node");
        assert_eq!(decoded("a%20b"), "a b");
        assert_eq!(decoded("a%2Bb"), "a+b");
        assert_eq!(decoded("100%"), "100%");
        assert_eq!(decoded("%zz"), "%zz");
        assert_eq!(decoded("%25zz"), "%zz");
    }
}

#[cfg(test)]
mod forgets {
    use super::{Method, commits_decisions, writes_a_place};

    /// The kept layouts and sources document are forgotten by the doors that
    /// write a place or a dataset, never by a read or another door's write.
    #[test]
    fn only_a_place_s_or_a_dataset_s_write_forgets_what_is_kept() {
        assert!(writes_a_place(&Method::Post, "/api/places"));
        assert!(writes_a_place(&Method::Put, "/api/places/3"));
        assert!(writes_a_place(&Method::Post, "/api/places/explore"));
        assert!(writes_a_place(
            &Method::Post,
            "/api/datasets/ds/steps/body_part/run"
        ));
        assert!(!writes_a_place(&Method::Get, "/api/places"));
        assert!(!writes_a_place(&Method::Get, "/api/sources"));
        assert!(!writes_a_place(&Method::Post, "/api/picks/map"));
        assert!(!writes_a_place(&Method::Post, "/api/ask"));
    }

    /// 2026-11-12: the door that puts staged decisions in force marks the
    /// sources' and the summary's kept counts stale, and no other door of
    /// decisions does.
    #[test]
    fn only_a_commit_of_decisions_marks_the_kept_counts_stale() {
        assert!(commits_decisions(&Method::Post, "/api/decisions/12/commit"));
        assert!(!commits_decisions(&Method::Get, "/api/decisions/12/commit"));
        assert!(!commits_decisions(
            &Method::Post,
            "/api/decisions/12/withdraw"
        ));
        assert!(!commits_decisions(&Method::Post, "/api/picks/map"));
    }
}

#[cfg(test)]
mod turn_cap_tests {
    use super::*;

    fn caller(actor: serde_json::Value) -> Caller {
        Caller {
            principal: "anna@lab".to_string(),
            access: Access::default(),
            display: None,
            name: None,
            email: None,
            actor,
            ceiling: None,
            idempotency_key: None,
        }
    }

    /// Wave 7b §18: the calls of one turn are counted and the one past the
    /// cap is refused with 429; another turn counts afresh, and a call that
    /// names no turn is never counted.
    #[test]
    fn a_turn_past_its_calls_is_refused() {
        let one =
            caller(serde_json::json!({"kind": "agent", "conversation": "c-test", "turn": "t1"}));
        for _ in 0..TURN_CALLS {
            assert!(turn_refused(&one).is_none());
        }
        let refused = turn_refused(&one).expect("the call past the cap");
        assert_eq!(refused.status, 429);
        let other =
            caller(serde_json::json!({"kind": "agent", "conversation": "c-test", "turn": "t2"}));
        assert!(turn_refused(&other).is_none());
        let unnamed = caller(serde_json::json!({"kind": "agent", "conversation": "c-test"}));
        for _ in 0..=TURN_CALLS {
            assert!(turn_refused(&unnamed).is_none());
        }
    }
}

#[cfg(test)]
mod starting_tests {
    use super::*;
    use serde_json::json;

    /// The gap between a migration's end and the doors' opening still
    /// reads as a migration, with a `finished` marker; nothing seen, nothing
    /// answered.
    #[test]
    fn a_finished_migration_is_still_answered_until_the_doors_open() {
        let mut last = None;
        assert!(starting_progress(None, &mut last).is_none());
        let step = json!({"from": 105, "to": 106, "step": 106});
        let live = starting_progress(Some(step.clone()), &mut last).expect("live");
        assert_eq!(live, step);
        assert!(live.get("finished").is_none());
        for _ in 0..3 {
            let after = starting_progress(None, &mut last).expect("kept");
            assert_eq!(after["finished"], json!(true));
            assert_eq!(after["to"], json!(106));
            assert!(starting_body(after)["starting"]["migrating"].is_object());
        }
    }
}
