// SPDX-License-Identifier: AGPL-3.0-only

//! Who a file is about (§7.4), in one place: the digest's writer resolves
//! every parsed file through this, and so does the pseudonymiser (record 26
//! §3), so that the same registry and key name the same person in a
//! dataset's originals and in its pseudonymised tree.
//!
//! The lookup of a file's identifier names its subject when the linkage
//! store has met it (step 3); otherwise the code is derived and the subject
//! created (step 4), or found by its code and the identity attached, or
//! refused as a collision (step 5). The identity rows are filed after the
//! registry's transaction commits (§9.3). A caller may ask that no subject
//! be made, in which case an identifier no subject holds comes back as
//! unknown, with nothing written: that is how the pseudonymiser holds a
//! file for want of a map (record 26 §4).
//!
//! A hospital's reserve number, which a rule that reads an ID that is the
//! same everywhere reads in a PatientID that is none, is looked up before
//! the study the file falls back to, and is held under its own lookup when
//! no subject holds either; no subject is ever made from it, whoever asks
//! (Nima, 2026-10-16).

use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroUsize;

use lru::LruCache;
use nils_registry::dialect::Conflict;
use nils_registry::linkage::{self, NewIdentity, Subkeys};
use nils_registry::schema::table;
use nils_registry::store::{Insert, Param, Store};
use nils_registry::{HomeError, Registry, Scheme, pseudonym};

use crate::batch::Fields;
use crate::rule::{FALLBACK_ID_TYPE, Ident, RESERVE_ID_TYPE, Rule};

/// Rows the lookup cache holds (§9.1).
pub const CACHE_ROWS: usize = 200_000;

/// The alphabet of a blake2b-32 display code, Crockford's base32 in lower
/// case; a blake2b-8 code's hex is inside it.
const CODE_ALPHABET: &str = "0123456789abcdefghjkmnpqrstvwxyz";

/// An id type the rule files under, with its row in the linkage store.
pub struct IdType {
    pub name: String,
    pub id: i64,
}

/// A collision met in a batch (§7.4 step 5): the review item to open once
/// the batch is rolled back.
#[derive(Debug, Clone)]
pub struct Collision {
    pub code: String,
    pub subject_id: Option<i64>,
    pub id_type: String,
    /// `identity`: the subject holds another identifier of the type;
    /// `display-code`: its digest is another one's (blake2b-32, §7.1);
    /// `batch`: two identifiers of this batch derive the one code.
    pub reason: &'static str,
}

/// Why a batch could not be resolved.
#[derive(Debug)]
pub enum ResolveError {
    Collision(Collision),
    Home(HomeError),
}

impl From<HomeError> for ResolveError {
    fn from(e: HomeError) -> ResolveError {
        ResolveError::Home(e)
    }
}

impl From<nils_registry::Error> for ResolveError {
    fn from(e: nils_registry::Error) -> ResolveError {
        ResolveError::Home(HomeError::Store(e))
    }
}

/// One file to resolve: its identifier as the rule read it, and the
/// subject row it would make, as the catalogue's subject columns in order;
/// nulls from a caller that reads none, which the digest fills later.
pub struct Who<'a> {
    pub ident: &'a Ident,
    pub subject: Vec<Param>,
    /// A keyed lookup to look for the identity under before the rule's
    /// own: the one a map released a held file's row under when it named
    /// the value as another type (record 26 §4). A subject found under it
    /// stands; nothing is made or attached under it.
    pub lookup: Option<Vec<u8>>,
}

/// How a file's subject was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// By its lookup or by its code: the subject stood.
    Known(i64),
    /// Made in this call.
    Created(i64),
    /// No subject holds the identifier, and the call made none.
    Unknown,
}

impl Found {
    pub fn id(self) -> Option<i64> {
        match self {
            Found::Known(id) | Found::Created(id) => Some(id),
            Found::Unknown => None,
        }
    }
}

/// What one call did.
#[derive(Debug, Default)]
pub struct Resolved {
    pub found: Vec<Found>,
    /// Files whose lookup the linkage store held.
    pub matched: u64,
    pub created: u64,
    /// Identities attached to a subject found by its code.
    pub attached: u64,
}

/// Whether a subject may be made for an identifier no subject holds, and
/// how it is marked when it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Make {
    /// Never: an unknown identifier is answered as such.
    Nothing,
    /// A subject, its code made from the identifier. A subject code made
    /// from the ID is final, whether a map, the dataset's `code` or a
    /// person asked for it; no subject is made provisional any more
    /// (2026-10-10), and the `provisional` mark stays only on subjects an
    /// older engine made. Never from a reserve number, which is answered as
    /// unknown when no subject holds it.
    Subject,
}

pub struct Resolver {
    /// The linkage store, on its own connection (§9.3).
    linkage: Store,
    /// The pseudonym key: read from the key store, written nowhere (§7.2).
    key: Vec<u8>,
    /// The subkeys of the linkage store, derived once (§7.2).
    keys: Subkeys,
    scheme: Scheme,
    display_length: usize,
    /// The rule's id type and the fallback's.
    id_type: IdType,
    fallback: IdType,
    /// The type a reserve number is looked up and held under, for a rule
    /// that reads an ID that is the same everywhere in a dataset's originals
    /// ([`Rule::reads_reserve`]).
    reserve: Option<IdType>,
    /// The rule reads the code itself, not an identifier to derive one from.
    verbatim: bool,
    /// The rule files personnummer, whose codes the subject code generator
    /// derives (record 54, D4).
    personnummer: bool,
    /// The tree is this registry's own pseudonymised tree (record 26 §3): a
    /// value read verbatim there is one of this registry's codes, or no
    /// code at all.
    own_codes: bool,
    /// A file whose PatientID held a value the rule could not read is held,
    /// never made a subject under its study UID ([`Rule::holds_unread`]).
    holds_unread: bool,
    batch_id: i64,
    /// Lookup → subject, for the identities met (§7.4 step 3).
    identities: LruCache<Vec<u8>, i64>,
    /// The identity rows of the batch in flight, filed once it commits.
    pending: Vec<NewIdentity>,
    /// The catalogue's subject columns, in order.
    subject_columns: Vec<&'static str>,
}

impl Drop for Resolver {
    fn drop(&mut self) {
        self.key.fill(0);
    }
}

impl Resolver {
    pub fn new(registry: &mut Registry, rule: &Rule, batch_id: i64) -> Result<Resolver, HomeError> {
        // A personnummer's code is the subject code generator's (record 54),
        // so a registry that makes its codes with another scheme makes none
        // from one: it would give the person a code no other registry gives
        // them (the review of Wave 7a's merge, 2026-10-10).
        let scheme = registry.meta().pseudonym_scheme;
        if rule.normalises() && scheme != Scheme::SUBJECT_CODE_GENERATOR {
            return Err(HomeError::Message(format!(
                "an ID that is the same everywhere is coded by the subject code generator, and this registry makes its subject codes with {}; read such IDs into a registry made with the generator's scheme (nils init --scheme subject-code-generator)",
                scheme.name()
            )));
        }
        let key = registry.pseudonym_key()?;
        let keys = Subkeys::derive(&key);
        let mut linkage = registry.open_linkage()?;
        let id_type = id_type_of(&mut linkage, &rule.id_type)?;
        let fallback = id_type_of(&mut linkage, FALLBACK_ID_TYPE)?;
        let reserve = match rule.reads_reserve && rule.normalises() {
            true => Some(id_type_of(&mut linkage, RESERVE_ID_TYPE)?),
            false => None,
        };
        let meta = registry.meta();
        let cap = NonZeroUsize::new(CACHE_ROWS).unwrap_or(NonZeroUsize::MIN);
        Ok(Resolver {
            linkage,
            key,
            keys,
            scheme: meta.pseudonym_scheme,
            display_length: meta.display_length,
            id_type,
            fallback,
            reserve,
            verbatim: rule.verbatim,
            personnummer: rule.normalises(),
            own_codes: rule.own_codes,
            holds_unread: rule.holds_unread,
            batch_id,
            identities: LruCache::new(cap),
            pending: Vec::new(),
            subject_columns: Fields::subject().names,
        })
    }

    pub fn scheme(&self) -> Scheme {
        self.scheme
    }

    pub fn display_length(&self) -> usize {
        self.display_length
    }

    /// Whether a value has the shape of a code this registry makes: sixteen
    /// hex characters under blake2b-8, the display length of the alphabet
    /// under blake2b-32.
    pub fn own_shape(&self, value: &str) -> bool {
        match self.scheme {
            Scheme::Blake2b8 => {
                value.len() == 16
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            }
            Scheme::Blake2b32 => {
                value.len() == self.display_length
                    && value.chars().all(|c| CODE_ALPHABET.contains(c))
            }
        }
    }

    /// Whether a file waits, held, rather than being filed under its study
    /// UID ([`Rule::holds_unread`]): its PatientID held a value the rule
    /// could not read. One with nothing to read falls back as before.
    pub fn holds(&self, ident: &Ident) -> bool {
        self.holds_unread && ident.fell_back && ident.probe.is_some()
    }

    /// Whether the value a file carries stands as its subject's code: the
    /// rule reads codes, the fallback was not taken, and on this registry's
    /// own pseudonymised tree the value has the shape this registry makes.
    /// A code some subject holds already is found before this is asked, so
    /// what this decides is what becomes of a value the registry has never
    /// met: its own code where the shape is this registry's, and otherwise
    /// an identifier a code is derived from (record 26 §3).
    fn takes_verbatim(&self, ident: &Ident) -> bool {
        self.verbatim && !ident.fell_back && (!self.own_codes || self.own_shape(&ident.value))
    }

    /// Whether the subject code generator derives this file's code from its
    /// personnummer, which is then no provisional subject's (record 54, D4):
    /// as [`Rule::derives_by_generator`].
    pub fn derives_by_generator(&self, ident: &Ident) -> bool {
        self.personnummer && !self.verbatim && !ident.fell_back
    }

    /// The value of the id type `name` that each of `subjects` holds, for a
    /// dataset that writes it into PatientID (Wave 7a §5.4); a subject with
    /// none is not in the answer, and a type the store does not know gives
    /// nothing. Every value read is audited with `why`.
    pub fn values_of_type(
        &mut self,
        subjects: &[i64],
        name: &str,
        why: &str,
    ) -> Result<HashMap<i64, String>, HomeError> {
        let Some(type_id) = linkage::id_type_id(&mut self.linkage, name)? else {
            return Ok(HashMap::new());
        };
        Ok(linkage::values_of_type(
            &mut self.linkage,
            &self.keys,
            subjects,
            type_id,
            "pseudonymize",
            why,
        )?)
    }

    /// Which of `subjects` hold a value of the id type `name`, nothing
    /// opened; none where the store does not know the type.
    pub fn subjects_with_type(
        &mut self,
        subjects: &[i64],
        name: &str,
    ) -> Result<std::collections::HashSet<i64>, HomeError> {
        let Some(type_id) = linkage::id_type_id(&mut self.linkage, name)? else {
            return Ok(Default::default());
        };
        Ok(linkage::subjects_with_type(
            &mut self.linkage,
            subjects,
            type_id,
        )?)
    }

    /// The id type a file's identifier is filed under: its reserve
    /// number's where it has one, else the fallback's or the rule's.
    pub fn type_of(&self, ident: &Ident) -> &IdType {
        self.filed(ident).0
    }

    /// The type and the value a file is filed, and held, under.
    fn filed<'s, 'i>(&'s self, ident: &'i Ident) -> (&'s IdType, &'i str) {
        match (&self.reserve, &ident.reserve) {
            (Some(t), Some(number)) => (t, number.as_str()),
            _ if ident.fell_back => (&self.fallback, ident.value.as_str()),
            _ => (&self.id_type, ident.value.as_str()),
        }
    }

    /// The keyed lookup of a file's identifier (§7.4 step 2), which is what
    /// a held file keeps in place of the identifier: a reserve number's
    /// where the file has one.
    pub fn lookup(&self, ident: &Ident) -> Vec<u8> {
        let (t, value) = self.filed(ident);
        self.keys.lookup(&t.name, value)
    }

    /// The lookup of the study a file with a reserve number falls back to,
    /// which a map of the study's UID may have named (as every such file was
    /// held before reserve numbers were read, and is released still); none
    /// for any other file, whose own lookup is the study's where it fell
    /// back.
    fn study_lookup(&self, ident: &Ident) -> Option<Vec<u8>> {
        (self.reserve.is_some() && ident.reserve.is_some())
            .then(|| self.keys.lookup(&self.fallback.name, &ident.value))
    }

    /// Whether no subject is ever made for the file: it is filed under a
    /// reserve number (Nima, 2026-10-16).
    fn never_coded(&self, ident: &Ident) -> bool {
        self.type_of(ident).name == RESERVE_ID_TYPE
    }

    /// A file's identifier sealed under the store's encrypt key, for the one
    /// door that reveals it; none for a type the store never keeps, a
    /// personnummer or a reserve number (Wave 7a): its held row keeps the
    /// keyed lookup and the shape alone.
    pub fn seal(&self, ident: &Ident) -> Option<Vec<u8>> {
        let (t, value) = self.filed(ident);
        let sealed = self.keys.seal_kept(&t.name, value);
        (!sealed.is_empty()).then_some(sealed)
    }

    /// The subject of every file (§7.4): by the lookup of its identifier
    /// when the linkage store has met it (step 3); else by the code, created
    /// (step 4), or found and the identity attached, or a collision (step
    /// 5). A file with a reserve number is found by it, else by its study,
    /// and is otherwise unknown, whatever `make` says. The subject rows go
    /// into the caller's transaction on `store`; the identity rows wait for
    /// [`Resolver::file_identities`].
    pub fn resolve(
        &mut self,
        store: &mut Store,
        who: &[Who<'_>],
        now: &str,
        make: Make,
    ) -> Result<Resolved, ResolveError> {
        let t = table("subject");
        let n = who.len();
        let mut out = Resolved {
            found: vec![Found::Unknown; n],
            ..Resolved::default()
        };
        // the lookups the cache does not hold, with the first file of each:
        // the rule's own, and the one a map released the file under, and a
        // reserve number's study
        let mut misses: HashMap<Vec<u8>, usize> = HashMap::new();
        let mut given: HashMap<Vec<u8>, usize> = HashMap::new();
        let mut lookups: Vec<Vec<u8>> = Vec::with_capacity(n);
        for (i, w) in who.iter().enumerate() {
            let lookup = self.lookup(w.ident);
            match self.hit(w, &lookup) {
                Some(id) => out.found[i] = Found::Known(id),
                None => {
                    misses.entry(lookup.clone()).or_insert(i);
                    for g in w.lookup.iter().cloned().chain(self.study_lookup(w.ident)) {
                        given.entry(g).or_insert(i);
                    }
                }
            }
            lookups.push(lookup);
        }
        if !misses.is_empty() {
            let keys: Vec<Vec<u8>> = misses.keys().chain(given.keys()).cloned().collect();
            for row in linkage::identities_by_lookup(&mut self.linkage, &keys)? {
                self.identities.put(row.lookup.clone(), row.subject_id);
                out.matched += 1;
                misses.remove(&row.lookup);
                if let Some(i) = given.remove(&row.lookup) {
                    misses.remove(&lookups[i]);
                }
            }
            // a file found under the lookup it was released under is not a
            // miss under its own, whichever file first named that lookup
            misses.retain(|_, i| self.hit(&who[*i], &lookups[*i]).is_none());
        }
        // a value read verbatim that is a code some subject holds stands as
        // that subject's, whatever its length and whatever scheme made it:
        // every person keeps the code they had (record 26 §3)
        if self.verbatim && !misses.is_empty() {
            let mut by_value: HashMap<&str, Vec<(Vec<u8>, usize)>> = HashMap::new();
            for (lookup, &i) in &misses {
                let w = &who[i];
                if !w.ident.fell_back {
                    by_value
                        .entry(w.ident.value.as_str())
                        .or_default()
                        .push((lookup.clone(), i));
                }
            }
            if !by_value.is_empty() {
                let t = table("subject");
                let cols = [
                    t.column("id").expect("subject.id"),
                    t.column("code").expect("subject.code"),
                    t.column("merged_into").expect("subject.merged_into"),
                ];
                let values: Vec<String> = by_value.keys().map(|v| (*v).to_string()).collect();
                let found = store.select_by_keys(t, &cols, "code", &values)?;
                for r in &found {
                    if r.opt_int(2)?.is_some() {
                        continue;
                    }
                    let id = r.int(0)?;
                    let Some(members) = by_value.remove(r.text(1)?) else {
                        continue;
                    };
                    for (lookup, i) in members {
                        self.attach(id, who[i].ident, lookup.clone());
                        out.found[i] = Found::Known(id);
                        out.attached += 1;
                        misses.remove(&lookup);
                    }
                }
            }
        }
        if make == Make::Nothing {
            // the rest are identifiers no subject holds, and none is made
            for (i, w) in who.iter().enumerate() {
                if let Some(id) = self.hit(w, &lookups[i]) {
                    out.found[i] = Found::Known(id);
                }
            }
            return Ok(out);
        }
        // the rest are identifiers no subject holds: by code, deduplicated
        // in the batch; two identifiers of one type on one code collide
        struct Group {
            digest: Vec<u8>,
            /// The misses on the code: (lookup, first file).
            members: Vec<(Vec<u8>, usize)>,
        }
        let mut groups: BTreeMap<String, Group> = BTreeMap::new();
        for (lookup, &i) in &misses {
            let w = &who[i];
            if self.never_coded(w.ident) {
                // a reserve number no subject holds waits for a map
                continue;
            }
            let code = if self.takes_verbatim(w.ident) {
                // the value the rule read is the code itself (§7.3)
                pseudonym::verbatim(self.scheme, &self.key, &w.ident.value)
            } else {
                // an identifier a code is derived from, which on this
                // registry's own pseudonymised tree is a value of a shape
                // it does not make and a code it does not hold
                pseudonym::code(self.scheme, &self.key, &w.ident.value, self.display_length)
            };
            let g = groups.entry(code.code).or_insert_with(|| Group {
                digest: code.digest,
                members: Vec::new(),
            });
            g.members.push((lookup.clone(), i));
        }
        for (code, g) in &mut groups {
            g.members.sort_by_key(|(_, i)| *i);
            for (k, (_, i)) in g.members.iter().enumerate() {
                let ty = &self.type_of(who[*i].ident).name;
                if g.members[..k]
                    .iter()
                    .any(|(_, j)| &self.type_of(who[*j].ident).name == ty)
                {
                    return Err(ResolveError::Collision(Collision {
                        code: code.clone(),
                        subject_id: None,
                        id_type: ty.clone(),
                        reason: "batch",
                    }));
                }
            }
        }
        if !groups.is_empty() {
            let mut columns: Vec<&str> = vec!["code", "code_digest"];
            columns.extend(self.subject_columns.iter().copied());
            columns.extend(["first_batch_id", "created_at", "provisional"]);
            let mut rows = Vec::with_capacity(groups.len());
            for (code, g) in &groups {
                let w = &who[g.members[0].1];
                let mut row = vec![Param::from(code.as_str()), Param::Bytes(g.digest.clone())];
                if w.subject.len() == self.subject_columns.len() {
                    row.extend(w.subject.iter().cloned());
                } else {
                    row.extend(std::iter::repeat_n(Param::Null, self.subject_columns.len()));
                }
                row.push(Param::Int(self.batch_id));
                row.push(Param::from(now));
                // a subject code made from the ID is final: no subject is
                // provisional (record 54, D4; 2026-10-10)
                row.push(Param::Null);
                rows.push(row);
            }
            let spec = Insert::new(t, &columns)
                .on_conflict(Conflict::Nothing(&["code"]))
                .returning(&["id", "code"]);
            let returned = store.insert(&spec, &rows)?;
            // code → subject id, for the created and then the found
            let mut by_code: HashMap<String, i64> = HashMap::with_capacity(groups.len());
            for r in &returned {
                let id = r.int(0)?;
                let code = r.text(1)?;
                by_code.insert(code.to_string(), id);
                if let Some(g) = groups.get(code) {
                    for (lookup, i) in &g.members {
                        self.attach(id, who[*i].ident, lookup.clone());
                        out.found[*i] = Found::Created(id);
                    }
                }
            }
            out.created += returned.len() as u64;
            let existing: Vec<String> = groups
                .keys()
                .filter(|c| !by_code.contains_key(*c))
                .cloned()
                .collect();
            if !existing.is_empty() {
                let cols = [
                    t.column("id").expect("subject.id"),
                    t.column("code").expect("subject.code"),
                    t.column("code_digest").expect("subject.code_digest"),
                ];
                let found = store.select_by_keys(t, &cols, "code", &existing)?;
                let mut subject_ids = Vec::with_capacity(found.len());
                let mut digests: HashMap<i64, Option<Vec<u8>>> = HashMap::new();
                for r in &found {
                    let id = r.int(0)?;
                    by_code.insert(r.text(1)?.to_string(), id);
                    digests.insert(id, r.opt_bytes(2)?.map(<[u8]>::to_vec));
                    subject_ids.push(id);
                }
                let held = linkage::identities_of_subjects(&mut self.linkage, &subject_ids)?;
                for code in &existing {
                    let g = &groups[code];
                    let id = *by_code.get(code).ok_or_else(|| missing_row("subject"))?;
                    for (lookup, i) in &g.members {
                        let w = &who[*i];
                        let ty = self.type_of(w.ident);
                        // A code read verbatim is the subject's code by the
                        // rule's own word (§7.3): the digest kept on the row
                        // is the identifier's the code was derived from,
                        // which is not this code's, and that is no collision.
                        // The check is for two identifiers truncating to one
                        // display code, which a verbatim read cannot be.
                        let verbatim = self.takes_verbatim(w.ident);
                        let other_digest = !verbatim
                            && digests
                                .get(&id)
                                .and_then(|d| d.as_ref())
                                .is_some_and(|d| *d != g.digest);
                        let other_identity = held
                            .iter()
                            .any(|h| h.subject_id == id && h.id_type_id == ty.id);
                        if other_digest || other_identity {
                            return Err(ResolveError::Collision(Collision {
                                code: code.clone(),
                                subject_id: Some(id),
                                id_type: ty.name.clone(),
                                reason: if other_digest {
                                    "display-code"
                                } else {
                                    "identity"
                                },
                            }));
                        }
                        self.attach(id, w.ident, lookup.clone());
                        out.found[*i] = Found::Known(id);
                        out.attached += 1;
                    }
                }
            }
        }
        for (i, w) in who.iter().enumerate() {
            if out.found[i] == Found::Unknown
                && let Some(id) = self.hit(w, &lookups[i])
            {
                out.found[i] = Found::Known(id);
            }
        }
        if out
            .found
            .iter()
            .zip(who)
            .any(|(f, w)| *f == Found::Unknown && !self.never_coded(w.ident))
        {
            return Err(missing_row("subject").into());
        }
        Ok(out)
    }

    /// The subject the cache holds for a file: under the lookup it was
    /// released under, if one, else under the rule's own (a reserve
    /// number's, where the file has one), else under its study's, for a file
    /// with a reserve number.
    fn hit(&mut self, w: &Who<'_>, own: &[u8]) -> Option<i64> {
        if let Some(g) = &w.lookup
            && let Some(&id) = self.identities.get(g)
        {
            return Some(id);
        }
        if let Some(&id) = self.identities.get(own) {
            return Some(id);
        }
        let study = self.study_lookup(w.ident)?;
        self.identities.get(&study).copied()
    }

    /// An identity row for the subject, filed after the commit (§9.3), and
    /// the lookup cached.
    fn attach(&mut self, subject_id: i64, ident: &Ident, lookup: Vec<u8>) {
        let (ty, value) = self.filed(ident);
        self.pending.push(NewIdentity {
            subject_id,
            id_type_id: ty.id,
            lookup: lookup.clone(),
            ciphertext: self.keys.seal_kept(&ty.name, value),
            source: "dicom",
            first_batch_id: Some(self.batch_id),
        });
        self.identities.put(lookup, subject_id);
    }

    /// The ID types of the identity rows of the batch in flight, each
    /// subject with each type, written in the registry's own transaction
    /// before it commits (schema 121, `nils_registry::subject_types`): a
    /// question reads them from the registry and never from the linkage
    /// store, whose rows follow the commit. Only the types' names, never a
    /// value.
    pub fn note_types(&self, registry: &mut Store) -> Result<(), HomeError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let known = [
            Some(&self.id_type),
            Some(&self.fallback),
            self.reserve.as_ref(),
        ];
        let name_of = |id: i64| {
            known
                .iter()
                .flatten()
                .find(|t| t.id == id)
                .map(|t| t.name.clone())
        };
        let pairs: Vec<(i64, String)> = self
            .pending
            .iter()
            .filter_map(|r| Some((r.subject_id, name_of(r.id_type_id)?)))
            .collect();
        nils_registry::subject_types::note(registry, &pairs)?;
        Ok(())
    }

    /// The identity rows of the batch just committed (§9.3).
    pub fn file_identities(&mut self) -> Result<(), HomeError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let rows = std::mem::take(&mut self.pending);
        self.linkage.begin()?;
        match linkage::insert_identities(&mut self.linkage, &rows) {
            Ok(_) => {
                self.linkage.commit()?;
                Ok(())
            }
            Err(e) => {
                let _ = self.linkage.rollback();
                Err(e.into())
            }
        }
    }

    /// The batch rolled back: its identity rows are not filed, and the
    /// lookups it cached for subjects that were never made are forgotten.
    pub fn abandon(&mut self) {
        for row in self.pending.drain(..) {
            self.identities.pop(&row.lookup);
        }
    }
}

/// The id type of a name, which the linkage store must hold.
fn id_type_of(linkage: &mut Store, name: &str) -> Result<IdType, HomeError> {
    match linkage::id_type_id(linkage, name)? {
        Some(id) => Ok(IdType {
            name: name.to_string(),
            id,
        }),
        None => Err(HomeError::Message(format!(
            "no id type named {name}; nils linkage id-type list shows them, id-type add creates one"
        ))),
    }
}

pub(crate) fn missing_row(what: &str) -> HomeError {
    HomeError::Message(format!(
        "{} row was neither inserted nor found; the store changed under the writer",
        nils_registry::a_or_an(what)
    ))
}

/// The error a collision ends the job with: the code, the type and the item,
/// never an identifier.
pub fn collision_message(c: &Collision, item: i64) -> String {
    let what = match c.reason {
        "batch" => format!(
            "two identifiers of this batch derive the one code {}",
            c.code
        ),
        "display-code" => format!(
            "code {} is another identifier's (its subject holds a different digest)",
            c.code
        ),
        _ => format!(
            "the subject with code {} already holds another identifier of type {}",
            c.code, c.id_type
        ),
    };
    format!(
        "identity collision under {}: {what}; review item {item} is open. A blake2b-32 registry takes a longer display length (re-create it with --display-length); a blake2b-8 one has two identifiers on one code, which the review decides",
        c.id_type
    )
}
