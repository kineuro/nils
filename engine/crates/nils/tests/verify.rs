// SPDX-License-Identifier: AGPL-3.0-only

//! Record 58 P1 (Wave 7b spec §12), gate E1 through the doors: a verify
//! campaign shows its proposal first on every item, filled in on every
//! asked axis, with a planted value on a seeded share of its items; a
//! measuring or a training campaign shows nothing before the answer and a
//! deciding one shows at once, as before; every verify answer is recorded
//! not blind and its label set never trains; Results report the catch
//! against the bar and name each reader by their account's name; the export
//! for a paper holds counts and digests and no header text, path or
//! subject code.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use dicom_core::{Tag, VR};
use dicom_dictionary_std::tags;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use nils_dicom::synth::{self, MetaFields, TempDir};
use serde_json::{Value, json};

const ISSUER: &str = "https://desk.example/";

/// The series descriptions the files carry: header text that no export
/// for a paper may hold.
const DESCRIPTIONS: [&str; 3] = ["t1 mprage", "t2 flair", "t2 spine"];

fn nils() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nils"))
}

fn packs() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs")
}

fn fixtures() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/oidc")
}

/// A registry of four stacks of two people, classified, made by the
/// command line. Answers the home and the folder the files are in.
fn registry() -> (TempDir, TempDir) {
    registry_of(&[
        ("P1", "1.2.3.A", DESCRIPTIONS[0], &[]),
        ("P1", "1.2.3.B", DESCRIPTIONS[1], &[]),
        ("P2", "1.2.3.C", DESCRIPTIONS[0], &[]),
        ("P2", "1.2.3.D", DESCRIPTIONS[2], &[]),
    ])
}

/// One stack's file: its person, its study, its series description and
/// the other header elements it carries.
type Stack<'a> = (&'a str, &'a str, &'a str, &'a [(Tag, VR, &'a str)]);

/// A registry of the stacks given, one file each, classified, made by the
/// command line. Answers the home and the folder the files are in.
fn registry_of(stacks: &[Stack<'_>]) -> (TempDir, TempDir) {
    let home = TempDir::new("verify-home");
    let dir = TempDir::new("verify-src");
    for (patient, study, description, more) in stacks {
        let sop = format!("{study}.1.1");
        let mut e = synth::minimal_mr(study, &format!("{study}.1"), &sop);
        e.push(synth::text(tags::PATIENT_ID, VR::LO, patient));
        e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, description));
        for (tag, vr, v) in *more {
            e.push(synth::text(*tag, *vr, v));
        }
        dir.file(
            &format!("{study}/{sop}"),
            &synth::part10(&MetaFields::mr(&sop), &e, true),
        );
    }
    let run = |args: &[&str], stdin: Option<&str>| {
        let mut cmd = nils();
        cmd.arg("--registry")
            .arg(home.path())
            .args(args)
            .env("USER", "cleo")
            .env("HOSTNAME", "lab")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        if let Some(text) = stdin {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        } else {
            drop(child.stdin.take());
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["key", "add", "k"], Some("a verify test key\n"));
    run(&["init", "--key", "k"], None);
    run(
        &[
            "digest",
            "--name",
            "a",
            "--no-private",
            dir.path().to_str().unwrap(),
        ],
        None,
    );
    run(&["fingerprint"], None);
    run(&["classify", "--pack-dir", packs().to_str().unwrap()], None);
    (home, dir)
}

struct Server {
    child: Child,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(home: &TempDir) -> Server {
        let trust = format!(
            "issuer={ISSUER},audience=nils,jwks={}",
            fixtures().join("jwks.json").display()
        );
        let child = nils()
            .arg("--registry")
            .arg(home.path())
            .args([
                "serve",
                "--bind",
                "127.0.0.1:0",
                "--workers",
                "2",
                "--auth",
                "oidc",
                "--oidc-trust",
                &trust,
            ])
            .args(["--pack-dir", packs().to_str().unwrap()])
            .env("USER", "cleo")
            .env("HOSTNAME", "lab")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // held from here, so that a panic below kills it too
        let mut held = Server { child, port: 0 };
        let stdout = held.child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let Some(Ok(first)) = lines.next() else {
            panic!("nils serve did not listen");
        };
        let addr = first.split_whitespace().nth(2).unwrap();
        held.port = addr.rsplit(':').next().unwrap().parse().unwrap();
        held
    }

    fn call(&self, method: &str, path: &str, body: Option<Value>, token: &str) -> (u16, Value) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\nAuthorization: Bearer {token}\r\n",
            body.len()
        );
        if !body.is_empty() {
            head.push_str("Content-Type: application/json\r\n");
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (headers, text) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
        let status: u16 = headers
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let json = serde_json::from_str(text).unwrap_or(Value::String(text.to_string()));
        (status, json)
    }

    fn ok(&self, method: &str, path: &str, body: Option<Value>, token: &str) -> Value {
        let (status, doc) = self.call(method, path, body, token);
        assert!(
            (200..300).contains(&status),
            "{method} {path}: {status} {doc}"
        );
        doc
    }
}

/// A token the desk's issuer could have minted: the subject, the account's
/// name, its grants and detail.
fn token(sub: &str, name: &str, grants: &[&str], detail: &str) -> String {
    let key =
        EncodingKey::from_rsa_pem(&std::fs::read(fixtures().join("signing-key.pem")).unwrap())
            .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-2026".to_string());
    encode(
        &header,
        &json!({"iss": ISSUER, "aud": "nils", "sub": sub, "name": name, "preferred_username": sub,
                "grants": grants, "detail": detail, "exp": now + 3600, "iat": now}),
        &key,
    )
    .unwrap()
}

fn every_stack() -> Value {
    json!({"document": {
        "ast_version": 1,
        "sets": {"every": {"grain": "stack"}},
        "out": {"set": "every", "level": "record"},
    }})
}

/// A campaign's items by id, with their stacks.
fn items_of(campaign: &Value) -> Vec<(i64, i64)> {
    campaign["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|it| (it["id"].as_i64().unwrap(), it["stack_id"].as_i64().unwrap()))
        .collect()
}

/// Every string anywhere in a document.
fn strings_in(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| strings_in(x, out)),
        Value::Object(m) => m.values().for_each(|x| strings_in(x, out)),
        _ => {}
    }
}

#[test]
fn a_verify_campaign_shows_the_proposal_first_plants_values_and_exports_counts() {
    let (home, src) = registry();
    let server = Server::start(&home);
    let cleo = token(
        "cleo",
        "Cleo Curator",
        &[
            "query:work",
            "data:see",
            "review:work",
            "campaigns:work",
            "places:work",
        ],
        "quasi",
    );
    let anna = token(
        "anna",
        "Anna Rater",
        &["campaigns:see", "campaigns:work"],
        "quasi",
    );
    let bo = token(
        "bo",
        "Bo Rater",
        &["campaigns:see", "campaigns:work"],
        "quasi",
    );
    let principal = |t: &str| {
        server.ok("GET", "/api/capabilities", None, t)["principal"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (anna_p, bo_p) = (principal(&anna), principal(&bo));
    server.ok(
        "PUT",
        "/api/ask/selections/every-stack",
        Some(every_stack()),
        &cleo,
    );
    let question = json!({"kind": "axes", "axes": ["base", "technique"]});
    let make = |body: Value| server.call("POST", "/api/campaigns", Some(body), &cleo);

    // ------------------------------------------------- what verify takes
    let (status, doc) = make(json!({
        "name": "no-proposal", "purpose": "verify", "question": question,
        "source": {"selection": "every-stack@1"}, "raters": [anna_p],
    }));
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc.to_string().contains("suggest rules or imported"),
        "{doc}"
    );
    let (status, doc) = make(json!({
        "name": "a-form", "purpose": "verify", "suggest": "rules",
        "question": {"kind": "form", "schema": {"properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}},
        "source": {"selection": "every-stack@1"}, "raters": [anna_p],
    }));
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc.to_string().contains("axis or an axes question"),
        "{doc}"
    );
    let (status, doc) = make(json!({
        "name": "decide-planted", "question": question, "suggest": "rules",
        "source": {"selection": "every-stack@1"}, "raters": [anna_p], "planted": {"share": 0.1},
    }));
    assert_eq!(status, 400, "{doc}");
    assert!(doc.to_string().contains("only a verify campaign"), "{doc}");
    let (status, doc) = make(json!({
        "name": "identities", "purpose": "verify", "question": question, "suggest": "rules",
        "source": {"selection": "every-stack@1"}, "raters": [anna_p],
        "planted": {"from": [{"true": "T1w", "wrong": "T2w", "count": 3, "stack": 7}]},
    }));
    assert_eq!(status, 400, "{doc}");
    assert!(doc.to_string().contains("no stack identity"), "{doc}");

    // ------------------------------- the truth: a deciding twin shows the
    // rules' proposal at once, before any answer, as before
    let twin = server.ok(
        "POST",
        "/api/campaigns",
        Some(json!({
            "name": "twin", "question": question, "suggest": "rules",
            "source": {"selection": "every-stack@1"}, "raters": [bo_p],
        })),
        &cleo,
    );
    assert_eq!(twin["purpose"], "decide", "{twin}");
    assert!(twin["planted"].is_null(), "{twin}");
    let twin_id = twin["id"].as_i64().unwrap();
    let mut truth: BTreeMap<i64, Value> = BTreeMap::new();
    for (item, stack) in items_of(&twin) {
        let why = server.ok(
            "GET",
            &format!("/api/campaigns/{twin_id}/items/{item}/why"),
            None,
            &bo,
        );
        assert_eq!(why["blind"], false, "{why}");
        assert_eq!(why["purpose"], "decide", "{why}");
        assert!(why.get("ab").is_none(), "{why}");
        truth.insert(stack, why["suggested"].clone());
    }
    assert!(
        truth.values().any(|v| v.is_object()),
        "the rules propose something for the fixture stacks: {truth:?}"
    );

    // ------------------------------- the verify campaign, every item planted
    // (the 10 % share is proved on 200 items in the registry's own test; here
    // every item is planted so each proposal the rules make is one)
    let made = server.ok(
        "POST",
        "/api/campaigns",
        Some(json!({
            "name": "verify", "purpose": "verify", "question": question, "suggest": "rules",
            "source": {"selection": "every-stack@1"}, "raters": [anna_p],
            "closes_into": "decision",
            "planted": {"share": 1.0, "seed": "paper", "from": [{"true": "T1w", "wrong": "T2w", "count": 4}]},
        })),
        &cleo,
    );
    let id = made["id"].as_i64().unwrap();
    assert_eq!(made["purpose"], "verify", "{made}");
    assert_eq!(
        made["planted"],
        json!({"share": 1.0, "count": 4, "opened": false}),
        "{made}"
    );
    // the reader is told that planted values exist, never where or the seed
    let seen = server.ok("GET", &format!("/api/campaigns/{id}"), None, &anna);
    assert_eq!(
        seen["planted"],
        json!({"share": 1.0, "count": 4, "opened": false}),
        "{seen}"
    );
    assert!(!seen.to_string().contains("paper"), "{seen}");

    // every item shows its proposal first, filled in on every asked axis,
    // before any answer; a planted item differs from the truth on one axis
    let items = items_of(&made);
    let mut shown_of: BTreeMap<i64, Value> = BTreeMap::new();
    let mut planted: BTreeSet<i64> = BTreeSet::new();
    for (item, stack) in &items {
        let why = server.ok(
            "GET",
            &format!("/api/campaigns/{id}/items/{item}/why"),
            None,
            &anna,
        );
        assert_eq!(why["blind"], false, "{why}");
        assert_eq!(why["purpose"], "verify", "{why}");
        assert_eq!(why["suggest"], "rules", "{why}");
        assert!(why.get("ab").is_some(), "{why}");
        assert_eq!(why["suggestions"], json!([]), "{why}");
        assert!(why["worth"].is_null(), "{why}");
        // the file's text is shown, the rules' own values are not
        assert!(why.get("header_door").is_some(), "{why}");
        let shown = why["suggested"].clone();
        let true_one = &truth[stack];
        if true_one.is_object() {
            let s = shown.as_object().unwrap_or_else(|| panic!("{why}"));
            assert!(
                s.contains_key("base") && s.contains_key("technique"),
                "{why}"
            );
            if shown != *true_one {
                let differing = s
                    .iter()
                    .filter(|(k, v)| true_one[k.as_str()] != **v)
                    .count();
                assert_eq!(differing, 1, "{shown} against {true_one}");
                planted.insert(*item);
            }
        }
        shown_of.insert(*item, shown);
    }
    // every item the rules propose for is planted
    let proposed = truth.values().filter(|v| v.is_object()).count();
    assert_eq!(
        planted.len(),
        proposed,
        "planted among the items shown: {planted:?}"
    );
    assert!(planted.len() >= 2, "{truth:?}");

    // one stack per screen: no batch and no gallery
    for door in ["batches", "gallery"] {
        let (status, doc) = server.call("GET", &format!("/api/campaigns/{id}/{door}"), None, &anna);
        assert_eq!(status, 409, "{door}: {doc}");
        assert!(
            doc.to_string().contains("one stack per screen"),
            "{door}: {doc}"
        );
    }

    // --------------------- a measuring and a training campaign show nothing
    // before the answer, and the claim door carries no suggestion anywhere
    for purpose in ["measure", "train"] {
        let c = server.ok(
            "POST",
            "/api/campaigns",
            Some(json!({
                "name": purpose, "purpose": purpose, "question": question, "suggest": "rules",
                "source": {"selection": "every-stack@1"}, "raters": [bo_p],
            })),
            &cleo,
        );
        assert!(c["planted"].is_null(), "{c}");
        let cid = c["id"].as_i64().unwrap();
        let claimed = server.ok(
            "POST",
            &format!("/api/campaigns/{cid}/claim"),
            Some(json!({})),
            &bo,
        );
        assert!(claimed["item"].get("suggested").is_none(), "{claimed}");
        let item = claimed["item"]["id"].as_i64().unwrap();
        let a = claimed["assignment"]["id"].as_i64().unwrap();
        let why = server.ok(
            "GET",
            &format!("/api/campaigns/{cid}/items/{item}/why"),
            None,
            &bo,
        );
        assert_eq!(why["blind"], true, "{purpose}: {why}");
        assert!(why["suggested"].is_null(), "{purpose}: {why}");
        assert_eq!(why["purpose"], purpose, "{why}");
        server.ok(
            "POST",
            &format!("/api/campaigns/{cid}/assignments/{a}/answer"),
            Some(json!({"value": {"base": "T1w", "technique": "MPRAGE"}})),
            &bo,
        );
        let why = server.ok(
            "GET",
            &format!("/api/campaigns/{cid}/items/{item}/why"),
            None,
            &bo,
        );
        assert_eq!(why["blind"], false, "{purpose}: {why}");
        let stack = claimed["item"]["stack_id"].as_i64().unwrap();
        assert_eq!(why["suggested"], truth[&stack], "{purpose}: {why}");
    }
    let claimed = server.ok(
        "POST",
        &format!("/api/campaigns/{twin_id}/claim"),
        Some(json!({})),
        &bo,
    );
    assert!(claimed["item"].get("suggested").is_none(), "{claimed}");

    // ------------------------------------ the reader answers the campaign:
    // she keeps the first planted proposal and catches the rest
    let mut kept_planted = false;
    for _ in 0..items.len() {
        let claimed = server.ok(
            "POST",
            &format!("/api/campaigns/{id}/claim"),
            Some(json!({})),
            &anna,
        );
        let item = claimed["item"]["id"].as_i64().unwrap();
        let stack = claimed["item"]["stack_id"].as_i64().unwrap();
        let a = claimed["assignment"]["id"].as_i64().unwrap();
        assert!(claimed["item"].get("suggested").is_none(), "{claimed}");
        let value = if planted.contains(&item) && !kept_planted {
            kept_planted = true;
            shown_of[&item].clone()
        } else if truth[&stack].is_object() {
            truth[&stack].clone()
        } else {
            json!({"base": "T1w", "technique": "MPRAGE"})
        };
        let done = server.ok(
            "POST",
            &format!("/api/campaigns/{id}/assignments/{a}/answer"),
            Some(json!({"value": value})),
            &anna,
        );
        assert!(done["answer"].is_i64(), "{done}");
    }
    // every verify answer is recorded not blind, with the proposal shown
    let all = server.ok("GET", &format!("/api/campaigns/{id}/answers"), None, &cleo);
    let answers = all["answers"].as_array().unwrap();
    assert_eq!(answers.len(), items.len(), "{all}");
    for a in answers {
        assert_eq!(a["blind"], false, "{a}");
        let item = a["item_id"].as_i64().unwrap();
        if shown_of[&item].is_object() {
            // the answer keeps the proposal as the one text an axes answer is
            let kept: Value = serde_json::from_str(a["suggested"].as_str().unwrap()).unwrap();
            assert_eq!(kept, shown_of[&item], "{a}");
            assert_eq!(a["suggested_by"], "rules", "{a}");
        }
    }
    let changed = answers.iter().filter(|a| a["changed"] == true).count();
    assert_eq!(changed, planted.len() - 1, "{all}");

    // ------------------------------------------------- Results and Pace
    let results = server.ok("GET", &format!("/api/campaigns/{id}/results"), None, &cleo);
    assert_eq!(results["purpose"], "verify", "{results}");
    let catch = &results["catch"];
    assert_eq!(catch["planted"], planted.len(), "{results}");
    assert_eq!(catch["caught"], planted.len() - 1, "{results}");
    assert_eq!(catch["items"], 4, "{results}");
    assert_eq!(catch["shown"], planted.len(), "{results}");
    assert_eq!(catch["unread"], 0, "{results}");
    assert_eq!(catch["bar"], 0.9, "{results}");
    assert_eq!(catch["below_bar"], true, "{results}");
    assert_eq!(results["below_bar"], true, "{results}");
    assert_eq!(
        catch["per_rater"],
        json!([{"rater": anna_p, "name": "Anna Rater", "planted": planted.len(),
                "caught": planted.len() - 1, "rate": (planted.len() - 1) as f64 / planted.len() as f64}]),
        "{results}"
    );
    let raters = results["raters"].as_array().unwrap();
    assert_eq!(raters.len(), 1, "{results}");
    assert_eq!(raters[0]["rater"], anna_p, "{results}");
    assert_eq!(raters[0]["name"], "Anna Rater", "{results}");
    assert!(
        results["items"][0].get("planted").is_none(),
        "the plants are opened by the close, not before: {results}"
    );
    for a in results["items"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|it| it["answers"].as_array().unwrap())
    {
        assert_eq!(a["name"], "Anna Rater", "{a}");
    }
    let pace = server.ok("GET", &format!("/api/campaigns/{id}/stats"), None, &cleo);
    assert_eq!(pace["raters"][0]["principal"], anna_p, "{pace}");
    assert_eq!(pace["raters"][0]["name"], "Anna Rater", "{pace}");
    let mine = server.ok("GET", &format!("/api/campaigns/{id}/stats"), None, &anna);
    assert_eq!(mine["raters"][0]["name"], "Anna Rater", "{mine}");

    // ------------------------------------- the export for a paper, blind
    // until the close to a rater, open to one who reads every answer
    let out = TempDir::new("verify-out");
    server.ok(
        "POST",
        "/api/places",
        Some(json!({"name": "paper-out", "role": "export", "path": out.path().to_str().unwrap()})),
        &cleo,
    );
    let (status, doc) = server.call(
        "POST",
        &format!("/api/campaigns/{id}/export"),
        Some(json!({"of": "counts", "name": "peek"})),
        &anna,
    );
    assert_eq!(status, 403, "{doc}");
    let (status, doc) = server.call(
        "POST",
        &format!("/api/campaigns/{id}/export"),
        Some(json!({"of": "rows"})),
        &cleo,
    );
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc.to_string().contains("outcomes, answers or counts"),
        "{doc}"
    );

    // ------------------------------------------------------- the close
    let closed = server.ok(
        "POST",
        &format!("/api/campaigns/{id}/close"),
        Some(json!({})),
        &cleo,
    );
    assert_eq!(closed["resolved"], items.len(), "{closed}");
    // the one plant she kept leaves its axis out of the decisions: a planted
    // value is known to be wrong and is never written as one (spec 12.4)
    assert_eq!(closed["planted_skipped"], 1, "{closed}");
    assert_eq!(
        closed["decisions"].as_array().unwrap().len(),
        items.len() * 2 - 1,
        "{closed}"
    );
    let after = server.ok("GET", &format!("/api/campaigns/{id}"), None, &anna);
    assert_eq!(after["planted"]["opened"], true, "{after}");
    assert_eq!(after["planted"]["seed"], "paper", "{after}");
    assert_eq!(after["planted"]["count"], 4, "{after}");
    let list = after["planted"]["list"].as_array().unwrap();
    assert_eq!(list.len(), 4, "{after}");
    let fixed: Vec<&Value> = list.iter().filter(|r| !r["wrong"].is_null()).collect();
    assert_eq!(fixed.len(), planted.len(), "{after}");
    for r in &fixed {
        assert!(planted.contains(&r["item"].as_i64().unwrap()), "{r}");
        assert!(r["axis"] == "base" || r["axis"] == "technique", "{r}");
    }
    // once closed, the reader's own results carry the plants per item and
    // her own name
    let results = server.ok("GET", &format!("/api/campaigns/{id}/results"), None, &anna);
    let rows = results["items"].as_array().unwrap();
    // every item was drawn; a plant was shown on those the rules proposed for
    let drawn = rows.iter().filter(|it| it["planted"].is_object()).count();
    assert_eq!(drawn, 4, "{results}");
    let marked = rows
        .iter()
        .filter(|it| it["planted"]["axis"].is_string())
        .count();
    assert_eq!(marked, planted.len(), "{results}");
    assert_eq!(
        results["catch"]["per_rater"][0]["name"], "Anna Rater",
        "{results}"
    );
    // the item whose plant she kept says which axis the close left out, and
    // its decisions are the other axis alone; every other item is whole
    let left_out: Vec<&Value> = rows
        .iter()
        .filter(|it| it["outcome"]["planted_skipped"].is_array())
        .collect();
    assert_eq!(left_out.len(), 1, "{results}");
    assert_eq!(
        left_out[0]["outcome"]["planted_skipped"],
        json!([left_out[0]["planted"]["axis"]]),
        "{results}"
    );
    assert_eq!(
        left_out[0]["outcome"]["decisions"]
            .as_object()
            .unwrap()
            .len(),
        1,
        "{results}"
    );
    for it in rows.iter().filter(|it| it["outcome"].is_object()) {
        if it["id"] != left_out[0]["id"] {
            assert_eq!(
                it["outcome"]["decisions"].as_object().map(|m| m.len()),
                Some(2),
                "{it}"
            );
        }
    }

    // a label set of the campaign never trains
    let set = server.ok(
        "POST",
        &format!("/api/campaigns/{id}/export"),
        Some(json!({"of": "outcomes", "name": "verify-labels"})),
        &cleo,
    );
    let set_id = set["id"].as_i64().unwrap();
    let seen = server.ok("GET", &format!("/api/label-sets/{set_id}"), None, &cleo);
    let training = seen["training"].as_str().unwrap_or_default();
    assert!(
        training.starts_with("refused:")
            && training.contains("verify campaign, whose reads never train"),
        "{seen}"
    );

    // the export for a paper: counts, digests and rates, nothing else
    let exported = server.ok(
        "POST",
        &format!("/api/campaigns/{id}/export"),
        Some(json!({"of": "counts", "name": "paper"})),
        &cleo,
    );
    assert_eq!(exported["of"], "counts", "{exported}");
    assert_eq!(exported["version"], 1, "{exported}");
    let dir = Path::new(exported["path"].as_str().unwrap());
    assert!(dir.starts_with(out.path()), "{exported}");
    let files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(files, ["counts.json"], "{files:?}");
    let text = std::fs::read_to_string(dir.join("counts.json")).unwrap();
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["counts"]["items"], items.len(), "{text}");
    assert_eq!(doc["counts"]["answers"], items.len(), "{text}");
    assert_eq!(doc["counts"]["planted"], 4, "{text}");
    assert_eq!(doc["counts"]["caught"], planted.len() - 1, "{text}");
    assert_eq!(
        doc["counts"]["answers_by_rater"],
        json!([{"rater": "rater 1", "answers": items.len()}]),
        "{text}"
    );
    assert_eq!(doc["catch"]["per_rater"][0]["rater"], "rater 1", "{text}");
    assert_eq!(doc["catch"]["bar"], 0.9, "{text}");
    assert!(doc["catch"]["rate"].is_f64(), "{text}");
    assert!(doc["agreement"].is_object(), "{text}");
    assert_eq!(
        doc["digests"]["frame"]["sha256"].as_str().unwrap().len(),
        64,
        "{text}"
    );
    assert_eq!(
        doc["digests"]["planted"]["sha256"].as_str().unwrap().len(),
        64,
        "{text}"
    );
    assert_eq!(doc["campaign"]["purpose"], "verify", "{text}");
    // the scan: no header text, no path, no subject code, no account
    let lower = text.to_lowercase();
    for word in DESCRIPTIONS {
        assert!(!lower.contains(word), "{word} in the export: {text}");
    }
    for forbidden in [
        "mprage", "flair", "spine", "p1", "p2", "anna", "cleo", "bo@",
    ] {
        assert!(
            !lower.contains(forbidden),
            "{forbidden} in the export: {text}"
        );
    }
    for account in [&anna_p, &bo_p] {
        assert!(
            !text.contains(account.as_str()),
            "an account in the export: {text}"
        );
    }
    for path in [src.path(), home.path(), out.path()] {
        assert!(
            !text.contains(path.to_str().unwrap()),
            "a path in the export: {text}"
        );
    }
    assert!(!text.contains('/'), "a path in the export: {text}");
    let subjects = server.ok("GET", "/api/subjects", None, &cleo);
    let mut codes = Vec::new();
    for s in subjects["subjects"].as_array().unwrap() {
        strings_in(&s["code"], &mut codes);
    }
    assert!(!codes.is_empty(), "{subjects}");
    for code in codes {
        assert!(!text.contains(&code), "subject code in the export: {text}");
    }
    // a second export is the name's next version, beside the first
    let again = server.ok(
        "POST",
        &format!("/api/campaigns/{id}/export"),
        Some(json!({"of": "counts", "name": "paper"})),
        &cleo,
    );
    assert_eq!(again["version"], 2, "{again}");
    assert!(
        Path::new(again["path"].as_str().unwrap())
            .join("counts.json")
            .exists()
    );
}

/// The parts of a reason, in the order every reason has them.
const PARTS: [&str; 8] = [
    "value",
    "facts",
    "words",
    "rule",
    "means",
    "means_whole",
    "said",
    "default",
];

/// The keys of an object, in order.
fn keys(v: &Value) -> Vec<String> {
    v.as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

/// The header fields a reason's facts name, in order.
fn fact_keys(r: &Value) -> Vec<String> {
    r["facts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["key"].as_str().unwrap().to_string())
        .collect()
}

/// Whether a text names a word of its own, in any case; a hyphen joins a
/// word, as in a value's name.
fn names_word(text: &str, word: &str) -> bool {
    let joins = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    let (t, w) = (text.to_lowercase(), word.to_lowercase());
    t.match_indices(w.as_str()).any(|(i, _)| {
        let before = t[..i].chars().next_back();
        let after = t[i + w.len()..].chars().next();
        !before.is_some_and(joins) && !after.is_some_and(joins)
    })
}

/// The MRI pack, as the server serves it.
fn mri() -> nils_pack::Pack {
    nils_pack::load(&packs().join("mri"), None).expect("the MRI pack loads")
}

/// Words a clause matched as an item's reading writes them: each as the
/// text the reading sends (`texts`) writes it, by the pack's folds and for
/// the maker its physics name (`nils_pack::words::as_written`), each once.
fn as_written(pack: &nils_pack::Pack, matched: &[String], why: &Value) -> Vec<String> {
    let texts: Vec<(&str, &str)> = why["texts"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| v.as_str().map(|t| (k.as_str(), t)))
        .collect();
    let maker = why["physics"]["manufacturer"].as_str().unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for m in matched {
        for w in nils_pack::words::as_written(pack, m, &texts, maker) {
            if !out.iter().any(|o| nils_pack::words::same_writing(o, &w)) {
                out.push(w);
            }
        }
    }
    out
}

/// Run the command line on a registry, as the curator.
fn cli(home: &TempDir, args: &[&str]) -> String {
    let out = nils()
        .arg("--registry")
        .arg(home.path())
        .args(args)
        .env("USER", "cleo")
        .env("HOSTNAME", "lab")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// Record 58 P1, amended 2026-12-12 (gate E1): under every asked axis a
/// verify item gives the reason for the value it shows, planted or not, in
/// the same parts, and never a rule's name; A and B each carry their own;
/// the words a clause matched and anyone's own words only at detail quasi;
/// a measuring or a training campaign shows none; a rater's reasons are
/// kept with the answer, or attached to it once, and never change its
/// value.
#[test]
fn a_verify_item_gives_the_reason_for_every_value_it_shows() {
    let (home, _src) = registry_of(&[
        ("P1", "1.2.3.A", "t2 flair tra", FLAIR),
        ("P1", "1.2.3.B", "t1 mprage sag", MPRAGE),
        ("P2", "1.2.3.C", "t2 tse tra", TSE),
        ("P2", "1.2.3.D", "t1 mprage sag", MPRAGE),
    ]);
    // a person decides the base of the T2-weighted stacks, as the rules
    // did, in words of their own
    cli(
        &home,
        &[
            "classify",
            "--review-below",
            "1.0",
            "--pack-dir",
            packs().to_str().unwrap(),
        ],
    );
    let listed: Value = serde_json::from_str(&cli(&home, &["review", "list", "--json"])).unwrap();
    let t2 = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "base:low_confidence" && i["evidence"]["value"] == "T2w")
        .unwrap_or_else(|| panic!("{listed}"))["id"]
        .as_i64()
        .unwrap();
    const PERSON_SAID: &str = "a long echo time, read on the images";
    cli(
        &home,
        &[
            "review",
            "decide",
            &t2.to_string(),
            "--value",
            "T2w",
            "--why",
            PERSON_SAID,
        ],
    );
    // the next run reads the decision in
    cli(
        &home,
        &["classify", "--pack-dir", packs().to_str().unwrap()],
    );

    let server = Server::start(&home);
    let cleo = token(
        "cleo",
        "Cleo Curator",
        &[
            "query:work",
            "data:see",
            "review:work",
            "campaigns:work",
            "places:work",
        ],
        "quasi",
    );
    let anna = token(
        "anna",
        "Anna Rater",
        &["campaigns:see", "campaigns:work"],
        "quasi",
    );
    let pia = token(
        "pia",
        "Pia Plain",
        &["campaigns:see", "campaigns:work"],
        "plain",
    );
    let principal = |t: &str| {
        server.ok("GET", "/api/capabilities", None, t)["principal"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (anna_p, pia_p) = (principal(&anna), principal(&pia));
    server.ok(
        "PUT",
        "/api/ask/selections/every-stack",
        Some(every_stack()),
        &cleo,
    );
    let axes = ["base", "technique"];
    let make = |name: &str, more: Value| {
        let mut body = json!({
            "name": name, "question": {"kind": "axes", "axes": axes}, "suggest": "rules",
            "source": {"selection": "every-stack@1"}, "raters": [anna_p, pia_p],
        });
        for (k, v) in more.as_object().unwrap() {
            body[k] = v.clone();
        }
        server.ok("POST", "/api/campaigns", Some(body), &cleo)
    };
    let why_of = |c: &Value, item: i64, t: &str| {
        let id = c["id"].as_i64().unwrap();
        server.ok(
            "GET",
            &format!("/api/campaigns/{id}/items/{item}/why"),
            None,
            t,
        )
    };

    // ------------------------ the truth, and the rules' names where they
    // are shown: a deciding twin's evidence line
    let twin = make("twin", json!({}));
    let mut truth: BTreeMap<i64, Value> = BTreeMap::new();
    let mut decided: BTreeMap<(i64, String), (Vec<String>, Vec<String>)> = BTreeMap::new();
    let mut sets: BTreeSet<String> = BTreeSet::new();
    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut pack_axes: BTreeSet<String> = BTreeSet::new();
    for (item, stack) in items_of(&twin) {
        let why = why_of(&twin, item, &cleo);
        truth.insert(stack, why["suggested"].clone());
        for e in why["axes"].as_array().unwrap() {
            pack_axes.insert(e["axis"].as_str().unwrap().to_string());
            let d = &e["decided"];
            for r in std::iter::once(d).chain(e["voted"].as_array().into_iter().flatten()) {
                let (set, rule) = (
                    r["rule_set"].as_str().unwrap_or_default(),
                    r["rule"].as_str().unwrap_or_default(),
                );
                if set.is_empty() {
                    continue;
                }
                sets.insert(set.to_string());
                names.insert(format!("{set}/{rule}"));
                // a rule's own id, where it is no value's name
                if rule.contains(':') || rule.contains('_') {
                    names.insert(rule.to_string());
                }
            }
            // a flag a clause fired on is no word of the file
            if d["source"].as_str().is_some_and(|s| s != "text")
                && let Some(m) = d["matched"].as_str().filter(|m| m.contains('_'))
            {
                names.insert(m.to_string());
            }
            let fields = d["header"]
                .as_object()
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            let words = match (&d["source"], d["matched"].as_str()) {
                (Value::String(s), Some(m)) if s == "text" && !m.is_empty() => vec![m.to_string()],
                _ => Vec::new(),
            };
            decided.insert(
                (stack, e["axis"].as_str().unwrap().to_string()),
                (fields, words),
            );
        }
    }
    // a rule set that is no axis is a route, and its name is no word of an item
    for set in &sets {
        if !pack_axes.contains(set) {
            names.insert(set.clone());
        }
    }
    assert!(
        truth.values().all(Value::is_object),
        "the rules propose for every fixture stack: {truth:?}"
    );
    assert!(names.len() >= 6, "{names:?}");
    let no_rule_named = |doc: &Value| {
        let text = doc.to_string();
        for n in &names {
            assert!(!text.contains(n.as_str()), "the rule name {n} in {doc}");
        }
    };
    let t2_stacks: BTreeSet<i64> = truth
        .iter()
        .filter(|(_, v)| v["base"] == "T2w")
        .map(|(s, _)| *s)
        .collect();
    assert_eq!(t2_stacks.len(), 2, "{truth:?}");

    // ------------------------ a verify campaign planting none: each value
    // shown is the stack's own, with its decision's reason
    let pack = mri();
    let clean = make(
        "clean",
        json!({"purpose": "verify", "planted": {"share": 0.0, "seed": "none"},
               "closes_into": "decision"}),
    );
    let mut true_reason: BTreeMap<(i64, String), Value> = BTreeMap::new();
    for (item, stack) in items_of(&clean) {
        let why = why_of(&clean, item, &anna);
        no_rule_named(&why);
        assert!(why["ab"].is_null(), "{why}");
        let reasons = &why["reasons"];
        assert_eq!(keys(reasons), axes, "{why}");
        let plain = why_of(&clean, item, &pia);
        no_rule_named(&plain);
        for axis in axes {
            let list = reasons[axis].as_array().unwrap();
            assert_eq!(list.len(), 1, "{why}");
            let r = &list[0];
            assert_eq!(keys(r), PARTS, "{r}");
            assert_eq!(r["value"], why["suggested"][axis], "{why}");
            assert_eq!(r["value"], truth[&stack][axis], "{why}");
            assert!(r["means"].as_str().is_some_and(|m| !m.is_empty()), "{r}");
            let (fields, words) = &decided[&(stack, axis.to_string())];
            assert_eq!(fact_keys(r), *fields, "{r}");
            // the words the clause matched, as this response's text writes them
            assert_eq!(r["words"], json!(as_written(&pack, words, &why)), "{r}");
            for f in r["facts"].as_array().unwrap() {
                assert_eq!(keys(f), ["key", "name", "value"], "{f}");
                assert!(f["value"].is_string(), "{f}");
            }
            // a person's decision shows the person's own words, never who
            if axis == "base" && t2_stacks.contains(&stack) {
                assert_eq!(r["said"], PERSON_SAID, "{r}");
            } else {
                assert!(r["said"].is_null(), "{r}");
            }
            // at detail plain: the same facts and sentences, no word
            // matched and no one's own words
            let p = &plain["reasons"][axis][0];
            assert_eq!(keys(p), PARTS, "{p}");
            assert_eq!(p["facts"], r["facts"], "{p}");
            assert_eq!(p["rule"], r["rule"], "{p}");
            assert_eq!(p["means"], r["means"], "{p}");
            assert_eq!(p["words"], json!([]), "{p}");
            assert!(p["said"].is_null(), "{p}");
            true_reason.insert((stack, axis.to_string()), r.clone());
        }
    }
    let shown_part = |part: &str| {
        true_reason.values().any(|r| match &r[part] {
            Value::Array(a) => !a.is_empty(),
            v => !v.is_null(),
        })
    };
    for part in ["facts", "words", "rule", "said"] {
        assert!(shown_part(part), "no reason shows {part}: {true_reason:?}");
    }

    // ------------------------ every item planted: a planted value's reason
    // has the parts a true one has, filled the same way, and never shows
    // the value it replaced
    let planted = make(
        "planted",
        json!({"purpose": "verify", "planted": {"share": 1.0, "seed": "reasons"}}),
    );
    let mut plants = 0;
    for (item, stack) in items_of(&planted) {
        let why = why_of(&planted, item, &anna);
        no_rule_named(&why);
        assert!(why["ab"].is_null(), "{why}");
        let reasons = &why["reasons"];
        assert_eq!(keys(reasons), axes, "{why}");
        for axis in axes {
            let list = reasons[axis].as_array().unwrap();
            assert_eq!(list.len(), 1, "{why}");
            let r = &list[0];
            let t = &true_reason[&(stack, axis.to_string())];
            assert_eq!(keys(r), PARTS, "{r}");
            assert_eq!(r["value"], why["suggested"][axis], "{why}");
            assert!(r["means"].as_str().is_some_and(|m| !m.is_empty()), "{r}");
            assert!(r["rule"].is_null() || r["rule"].is_string(), "{r}");
            assert!(
                r["means_whole"].is_null() || r["means_whole"].is_string(),
                "{r}"
            );
            // the axis's own facts and words, planted or not
            assert_eq!(r["facts"], t["facts"], "{r} against {t}");
            assert_eq!(r["words"], t["words"], "{r} against {t}");
            // a sentence only where the stack's own decision has one, so a
            // sentence never tells a plant apart
            assert!(
                r["rule"].is_null() || t["rule"].is_string(),
                "{r} against {t}"
            );
            if r["value"] == t["value"] {
                continue;
            }
            plants += 1;
            assert!(r["said"].is_null(), "{r}");
            assert_ne!(r["means"], t["means"], "{r} against {t}");
            let replaced = t["value"].as_str().unwrap();
            // never the value it replaced: not in its value, its meaning,
            // a rule's sentence or anyone's words on any axis of the item,
            // nor anywhere in the item but the file's own text
            for x in axes {
                let o = &reasons[x][0];
                for part in ["rule", "said"] {
                    if let Some(text) = o[part].as_str() {
                        assert!(!names_word(text, replaced), "{replaced} in {o}");
                    }
                }
            }
            let mut rest = why.clone();
            for k in ["header", "texts", "physics", "private"] {
                rest.as_object_mut().unwrap().remove(k);
            }
            for x in axes {
                for part in ["facts", "words", "means", "means_whole"] {
                    rest["reasons"][x][0][part] = Value::Null;
                }
            }
            let mut all = Vec::new();
            strings_in(&rest, &mut all);
            assert!(
                !all.iter().any(|s| names_word(s, replaced)),
                "{replaced} in {rest}"
            );
        }
    }
    assert!(plants >= 3, "a plant on every stack the rules propose for");

    // ------------------------ a measuring and a training campaign show no
    // reason, before the answer or after it
    for purpose in ["measure", "train"] {
        let c = make(purpose, json!({"purpose": purpose, "raters": [anna_p]}));
        let cid = c["id"].as_i64().unwrap();
        let claimed = server.ok(
            "POST",
            &format!("/api/campaigns/{cid}/claim"),
            Some(json!({})),
            &anna,
        );
        let item = claimed["item"]["id"].as_i64().unwrap();
        let a = claimed["assignment"]["id"].as_i64().unwrap();
        let why = why_of(&c, item, &anna);
        assert_eq!(why["blind"], true, "{purpose}: {why}");
        assert!(why.get("reasons").is_none(), "{purpose}: {why}");
        server.ok(
            "POST",
            &format!("/api/campaigns/{cid}/assignments/{a}/answer"),
            Some(json!({"value": {"base": "T1w", "technique": "MPRAGE"}})),
            &anna,
        );
        let why = why_of(&c, item, &anna);
        assert_eq!(why["blind"], false, "{purpose}: {why}");
        assert!(why.get("reasons").is_none(), "{purpose}: {why}");
    }

    // ------------------------ A and B each carry their own reason: the
    // value the stack holds its decision's, the other its source's words,
    // a side without words its meaning alone
    let imported = make(
        "imported",
        json!({"purpose": "verify", "suggest": "imported",
               "planted": {"share": 0.0, "seed": "none"}}),
    );
    let iid = imported["id"].as_i64().unwrap();
    let mprage: Vec<(i64, i64)> = items_of(&imported)
        .into_iter()
        .filter(|(_, s)| truth[s]["technique"] == "MPRAGE")
        .collect();
    assert_eq!(mprage.len(), 2, "{truth:?}");
    let import = |rows: Value| {
        server.call(
            "POST",
            &format!("/api/campaigns/{iid}/suggestions"),
            Some(json!({"suggestions": rows})),
            &cleo,
        )
    };
    let joint = |technique: &str| json!({"base": "T1w", "technique": technique}).to_string();
    for bad in [
        json!({"modifier": "not asked"}),
        json!("one text"),
        json!({"technique": ["a list"]}),
    ] {
        let (status, doc) = import(json!([{"item": mprage[0].0, "value": joint("MPRAGE"),
                                            "author": "model-a", "reasons": bad}]));
        assert_eq!(status, 400, "{bad}: {doc}");
    }
    const SAID_A: &str = "the name says mprage";
    const SAID_B: &str = "an echo train as an EPI has";
    let (status, doc) = import(json!([
        {"item": mprage[0].0, "value": joint("MPRAGE"), "author": "model-a",
         "reasons": {"technique": SAID_A}},
        {"item": mprage[1].0, "value": joint("MPRAGE"), "author": "model-a",
         "reasons": {"technique": SAID_A}},
    ]));
    assert_eq!(status, 200, "{doc}");
    let (status, doc) = import(json!([
        {"item": mprage[0].0, "value": joint("GRE-EPI"), "author": "model-b",
         "reasons": {"technique": SAID_B}},
        {"item": mprage[1].0, "value": joint("GRE-EPI"), "author": "model-b"},
    ]));
    assert_eq!(status, 200, "{doc}");
    for (n, (item, stack)) in mprage.iter().enumerate() {
        let why = why_of(&imported, *item, &anna);
        no_rule_named(&why);
        let ab = why["ab"].as_array().unwrap_or_else(|| panic!("{why}"));
        let reasons = &why["reasons"];
        assert_eq!(keys(reasons), axes, "{why}");
        // the axis A and B agree on: one reason, the value's own
        let base = reasons["base"].as_array().unwrap();
        assert_eq!(base.len(), 1, "{why}");
        assert_eq!(base[0], true_reason[&(*stack, "base".to_string())], "{why}");
        // the axis they differ on: one reason per side, in their order
        let list = reasons["technique"].as_array().unwrap();
        assert_eq!(list.len(), 2, "{why}");
        let t = &true_reason[&(*stack, "technique".to_string())];
        for (side, r) in ab.iter().zip(list) {
            assert_eq!(keys(r), PARTS, "{r}");
            assert_eq!(r["value"], side["technique"], "{why}");
            assert!(r["means"].as_str().is_some_and(|m| !m.is_empty()), "{r}");
            if r["value"] == "MPRAGE" {
                for part in ["facts", "words", "rule", "means", "means_whole"] {
                    assert_eq!(r[part], t[part], "{part}: {r} against {t}");
                }
                assert_eq!(r["said"], SAID_A, "{r}");
            } else {
                assert_eq!(r["value"], "GRE-EPI", "{r}");
                assert_eq!(r["facts"], json!([]), "{r}");
                assert_eq!(r["words"], json!([]), "{r}");
                assert!(r["rule"].is_null(), "{r}");
                if n == 0 {
                    assert_eq!(r["said"], SAID_B, "{r}");
                } else {
                    assert!(r["said"].is_null(), "the meaning alone: {r}");
                }
            }
        }
        // at detail plain no one's words, from either side
        let plain = why_of(&imported, *item, &pia);
        for r in plain["reasons"]["technique"].as_array().unwrap() {
            assert!(r["said"].is_null(), "{r}");
            assert_eq!(r["words"], json!([]), "{r}");
        }
        assert!(
            !plain.to_string().contains(SAID_A) && !plain.to_string().contains(SAID_B),
            "{plain}"
        );
    }

    // ------------------------ a rater's reasons are kept with the answer,
    // or attached once to an answer given without them; never the value
    let cid = clean["id"].as_i64().unwrap();
    let mut answered: Vec<(i64, i64, Value)> = Vec::new();
    for n in 0..4 {
        let claimed = server.ok(
            "POST",
            &format!("/api/campaigns/{cid}/claim"),
            Some(json!({})),
            &anna,
        );
        let item = claimed["item"]["id"].as_i64().unwrap();
        let a = claimed["assignment"]["id"].as_i64().unwrap();
        let value = truth[&claimed["item"]["stack_id"].as_i64().unwrap()].clone();
        let mut body = json!({"value": value});
        if n == 0 {
            body["reasons"] = json!({"base": "  TR and TE  ", "technique": "the sequence name"});
        }
        if n == 1 {
            let mut bad = body.clone();
            bad["reasons"] = json!({"modifier": "not asked"});
            let (status, doc) = server.call(
                "POST",
                &format!("/api/campaigns/{cid}/assignments/{a}/answer"),
                Some(bad),
                &anna,
            );
            assert_eq!(status, 400, "{doc}");
            // a reason box left empty is no reason, and never refuses
            body["reasons"] = json!({"base": "  ", "technique": null});
        }
        let done = server.ok(
            "POST",
            &format!("/api/campaigns/{cid}/assignments/{a}/answer"),
            Some(body),
            &anna,
        );
        answered.push((done["answer"].as_i64().unwrap(), a, value));
        let _ = item;
    }
    let answers_of = || -> BTreeMap<i64, Value> {
        server.ok("GET", &format!("/api/campaigns/{cid}/answers"), None, &cleo)["answers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| (a["id"].as_i64().unwrap(), a.clone()))
            .collect()
    };
    let before = answers_of();
    let (first, second, third) = (answered[0].0, answered[1].0, answered[2].0);
    assert_eq!(
        before[&first]["reasons"],
        json!({"base": "TR and TE", "technique": "the sequence name"}),
        "{:?}",
        before[&first]
    );
    assert!(
        before[&first]["reasons_at"].is_string(),
        "{:?}",
        before[&first]
    );
    assert!(
        before[&second]["reasons"].is_null(),
        "{:?}",
        before[&second]
    );
    assert!(
        before[&second]["reasons_at"].is_null(),
        "{:?}",
        before[&second]
    );
    // an answer given again on its assignment does not bring reasons in
    let (status, doc) = server.call(
        "POST",
        &format!("/api/campaigns/{cid}/assignments/{}/answer", answered[2].1),
        Some(json!({"value": answered[2].2, "reasons": {"base": "late"}})),
        &anna,
    );
    assert_eq!(status, 409, "{doc}");
    assert!(doc.to_string().contains("/reasons"), "{doc}");
    // the door of its own, once, by who answered, reasons alone
    let attach = |answer: i64, body: Value, t: &str| {
        server.call(
            "POST",
            &format!("/api/campaigns/{cid}/answers/{answer}/reasons"),
            Some(body),
            t,
        )
    };
    let (status, doc) = attach(
        second,
        json!({"reasons": {"base": "x"}, "value": {"base": "PDw", "technique": "TSE"}}),
        &anna,
    );
    assert_eq!(status, 400, "the value never changes here: {doc}");
    let (status, doc) = attach(second, json!({"reasons": {"base": "mine"}}), &pia);
    assert_eq!(status, 403, "another's answer: {doc}");
    let (status, doc) = attach(second, json!({"reasons": {"modifier": "x"}}), &anna);
    assert_eq!(status, 400, "{doc}");
    let (status, doc) = attach(second, json!({"reasons": {}}), &anna);
    assert_eq!(status, 400, "{doc}");
    // a blank reason is none, and attaches nothing
    let (status, doc) = attach(second, json!({"reasons": {"base": "  "}}), &anna);
    assert_eq!(status, 400, "{doc}");
    let (status, doc) = attach(first, json!({"reasons": {"base": "again"}}), &anna);
    assert_eq!(status, 409, "kept with the answer already: {doc}");
    let (status, doc) = attach(
        second,
        json!({"reasons": {"technique": "the inversion"}}),
        &anna,
    );
    assert_eq!(status, 200, "{doc}");
    assert_eq!(
        doc["reasons"],
        json!({"technique": "the inversion"}),
        "{doc}"
    );
    assert!(doc["reasons_at"].is_string(), "{doc}");
    assert_eq!(doc["value"], answers_of()[&second]["value"], "{doc}");
    let (status, doc) = attach(second, json!({"reasons": {"base": "twice"}}), &anna);
    assert_eq!(status, 409, "once: {doc}");
    let after = answers_of();
    assert_eq!(
        after[&second]["reasons"],
        json!({"technique": "the inversion"}),
        "{:?}",
        after[&second]
    );
    assert!(
        after[&second]["reasons_at"].is_string(),
        "{:?}",
        after[&second]
    );
    for (id, a) in &before {
        assert_eq!(after[id]["value"], a["value"], "the value never changes");
        assert_eq!(after[id]["superseded_by"], a["superseded_by"], "{a}");
    }
    assert_eq!(after.len(), before.len(), "no answer is added");
    let third_now = &after[&third];
    assert!(third_now["reasons"].is_null(), "{third_now}");
    // the rater's own rows say when reasons were kept
    let mine = server.ok("GET", &format!("/api/campaigns/{cid}/mine"), None, &anna);
    let rows = mine["answers"]
        .as_array()
        .unwrap_or_else(|| panic!("{mine}"));
    let kept: BTreeSet<i64> = rows
        .iter()
        .filter(|r| r["reasons_at"].is_string())
        .map(|r| r["answer"].as_i64().unwrap())
        .collect();
    assert_eq!(kept, [first, second].into(), "{mine}");

    // ------------------------ a decision a campaign's close wrote keeps the
    // engine's line, which names the campaign and may name who adjudicated:
    // never shown as anyone's words
    server.ok(
        "POST",
        &format!("/api/campaigns/{cid}/close"),
        Some(json!({})),
        &cleo,
    );
    cli(
        &home,
        &["classify", "--pack-dir", packs().to_str().unwrap()],
    );
    let later = make(
        "later",
        json!({"purpose": "verify", "planted": {"share": 0.0, "seed": "none"}}),
    );
    for (item, _) in items_of(&later) {
        let why = why_of(&later, item, &anna);
        no_rule_named(&why);
        for axis in axes {
            let r = &why["reasons"][axis][0];
            assert!(r["said"].is_null(), "{r}");
        }
        let text = why["reasons"].to_string();
        assert!(!text.contains("clean") && !text.contains(&anna_p), "{text}");
    }
}

/// Record 58 P1, amended 2026-12-12: a reason's words as the file's own
/// text writes them. A series description that writes the weighting word
/// `T2`, which the pack folds to `t2w`, shows `T2` on the value the stack
/// holds, and a value planted on the axis shows exactly the same words;
/// detail plain shows no word.
#[test]
fn a_reason_s_words_are_written_as_the_file_writes_them() {
    const WRITES_T2: &str = "Demo T2 TSE cor";
    let (home, _src) = registry_of(&[
        ("P1", "1.2.3.A", WRITES_T2, TSE),
        ("P2", "1.2.3.B", "Demo T1 MPRAGE sag", MPRAGE),
    ]);
    let server = Server::start(&home);
    let cleo = token(
        "cleo",
        "Cleo Curator",
        &[
            "query:work",
            "data:see",
            "review:work",
            "campaigns:work",
            "places:work",
        ],
        "quasi",
    );
    let anna = token(
        "anna",
        "Anna Rater",
        &["campaigns:see", "campaigns:work"],
        "quasi",
    );
    let pia = token(
        "pia",
        "Pia Plain",
        &["campaigns:see", "campaigns:work"],
        "plain",
    );
    let principal = |t: &str| {
        server.ok("GET", "/api/capabilities", None, t)["principal"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let raters = [principal(&anna), principal(&pia)];
    server.ok(
        "PUT",
        "/api/ask/selections/every-stack",
        Some(every_stack()),
        &cleo,
    );
    let make = |name: &str, question: Value, planted: Value| {
        let body = json!({
            "name": name, "question": question, "suggest": "rules",
            "source": {"selection": "every-stack@1"}, "raters": raters,
            "purpose": "verify", "planted": planted,
        });
        server.ok("POST", "/api/campaigns", Some(body), &cleo)
    };
    let why_of = |c: &Value, item: i64, t: &str| {
        let id = c["id"].as_i64().unwrap();
        server.ok(
            "GET",
            &format!("/api/campaigns/{id}/items/{item}/why"),
            None,
            t,
        )
    };

    // ------------------------ planting none: the value the stack holds
    // carries its words as the series description writes them
    let clean = make(
        "clean",
        json!({"kind": "axes", "axes": ["base", "technique"]}),
        json!({"share": 0.0, "seed": "none"}),
    );
    let mut held: BTreeMap<i64, Value> = BTreeMap::new();
    let mut writes_t2 = None;
    for (item, stack) in items_of(&clean) {
        let why = why_of(&clean, item, &anna);
        let r = &why["reasons"]["base"][0];
        assert_eq!(keys(r), PARTS, "{r}");
        if why["texts"]["series_description"] == WRITES_T2 {
            assert_eq!(r["value"], "T2w", "{why}");
            assert_eq!(r["words"], json!(["T2"]), "{r}");
            writes_t2 = Some(stack);
        }
        // at detail plain no word
        let plain = why_of(&clean, item, &pia);
        for axis in ["base", "technique"] {
            let p = &plain["reasons"][axis][0];
            assert_eq!(keys(p), PARTS, "{p}");
            assert_eq!(p["words"], json!([]), "{p}");
        }
        held.insert(stack, r.clone());
    }
    let writes_t2 = writes_t2.expect("the item whose description writes T2");

    // ------------------------ every item planted on its base: a planted
    // value carries exactly the words of the value the stack holds
    let planted = make(
        "planted",
        json!({"kind": "axis", "axis": "base"}),
        json!({"share": 1.0, "seed": "words"}),
    );
    let mut planted_on = BTreeSet::new();
    for (item, stack) in items_of(&planted) {
        let why = why_of(&planted, item, &anna);
        let list = why["reasons"]["base"].as_array().unwrap();
        assert_eq!(list.len(), 1, "{why}");
        let (r, h) = (&list[0], &held[&stack]);
        assert_eq!(keys(r), PARTS, "{r}");
        assert_eq!(r["words"], h["words"], "{r} against {h}");
        assert_eq!(r["facts"], h["facts"], "{r} against {h}");
        if r["value"] != h["value"] {
            planted_on.insert(stack);
        }
    }
    assert!(
        planted_on.contains(&writes_t2),
        "the base of the item that writes T2 is planted: {planted_on:?}"
    );
}

/// Record 58 P1, amended 2026-12-12 (spec §12.3): where no rule decided an
/// axis and the pack's default gave the value a stack holds (provenance,
/// on every stack here), the reason of that value says `default` true and
/// every other entry false; a plant never lands on such an axis, so a
/// planted campaign plants the item's other axes, and one that asks only
/// the default's axis plants nothing.
#[test]
fn the_pack_s_default_is_marked_and_never_planted_on() {
    let (home, _src) = registry_of(&[
        ("P1", "1.2.3.A", "t2 flair tra", FLAIR),
        ("P1", "1.2.3.B", "t1 mprage sag", MPRAGE),
        ("P2", "1.2.3.C", "t2 tse tra", TSE),
        ("P2", "1.2.3.D", "t1 mprage sag", MPRAGE),
    ]);
    let server = Server::start(&home);
    let cleo = token(
        "cleo",
        "Cleo Curator",
        &[
            "query:work",
            "data:see",
            "review:work",
            "campaigns:work",
            "places:work",
        ],
        "quasi",
    );
    let anna = token(
        "anna",
        "Anna Rater",
        &["campaigns:see", "campaigns:work"],
        "quasi",
    );
    let anna_p = server.ok("GET", "/api/capabilities", None, &anna)["principal"]
        .as_str()
        .unwrap()
        .to_string();
    server.ok(
        "PUT",
        "/api/ask/selections/every-stack",
        Some(every_stack()),
        &cleo,
    );
    let axes = ["base", "technique", "provenance"];
    let three = json!({"kind": "axes", "axes": axes});
    let make = |name: &str, question: &Value, more: Value| {
        let mut body = json!({
            "name": name, "question": question, "suggest": "rules",
            "source": {"selection": "every-stack@1"}, "raters": [anna_p],
        });
        for (k, v) in more.as_object().unwrap() {
            body[k] = v.clone();
        }
        server.ok("POST", "/api/campaigns", Some(body), &cleo)
    };
    let why_of = |c: &Value, item: i64, t: &str| {
        let id = c["id"].as_i64().unwrap();
        server.ok(
            "GET",
            &format!("/api/campaigns/{id}/items/{item}/why"),
            None,
            t,
        )
    };
    // the planted list a close opens, by item
    let close_and_open = |c: &Value| -> BTreeMap<i64, Value> {
        let id = c["id"].as_i64().unwrap();
        server.ok(
            "POST",
            &format!("/api/campaigns/{id}/close"),
            Some(json!({})),
            &cleo,
        );
        let after = server.ok("GET", &format!("/api/campaigns/{id}"), None, &cleo);
        assert_eq!(after["planted"]["opened"], true, "{after}");
        after["planted"]["list"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["item"].as_i64().unwrap(), r.clone()))
            .collect()
    };

    // ------------------------ the truth: a deciding twin's evidence line
    // says each stack's values, and on which asked axes no rule decided and
    // the pack's default gave the value
    let twin = make("twin", &three, json!({}));
    let mut truth: BTreeMap<i64, Value> = BTreeMap::new();
    let mut by_default: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();
    for (item, stack) in items_of(&twin) {
        let why = why_of(&twin, item, &cleo);
        truth.insert(stack, why["suggested"].clone());
        let axes_of_default = by_default.entry(stack).or_default();
        for e in why["axes"].as_array().unwrap() {
            let axis = e["axis"].as_str().unwrap();
            if axes.contains(&axis)
                && e["decided"]["source"] == "default"
                && e["set_by"]["kind"] == "rule"
            {
                axes_of_default.insert(axis.to_string());
            }
        }
    }
    assert_eq!(by_default.len(), 4, "{truth:?}");
    // the default gives every stack its provenance, and the rules its base
    // and technique
    for (stack, axes_of_default) in &by_default {
        assert_eq!(
            axes_of_default,
            &BTreeSet::from(["provenance".to_string()]),
            "stack {stack}"
        );
        assert!(truth[stack]["provenance"].is_string(), "{truth:?}");
    }

    // ------------------------ planting none: the value the stack holds is
    // marked where the default gave it, with no rule's facts, words or
    // sentence, and every other entry is not
    let clean = make(
        "clean",
        &three,
        json!({"purpose": "verify", "planted": {"share": 0.0, "seed": "none"}}),
    );
    for (item, stack) in items_of(&clean) {
        let why = why_of(&clean, item, &anna);
        let reasons = &why["reasons"];
        assert_eq!(keys(reasons), axes, "{why}");
        for axis in axes {
            let list = reasons[axis].as_array().unwrap();
            assert_eq!(list.len(), 1, "{why}");
            let r = &list[0];
            assert_eq!(keys(r), PARTS, "{r}");
            assert_eq!(r["value"], truth[&stack][axis], "{why}");
            let defaulted = by_default[&stack].contains(axis);
            assert_eq!(r["default"], defaulted, "{axis}: {r}");
            if defaulted {
                assert_eq!(r["facts"], json!([]), "{r}");
                assert_eq!(r["words"], json!([]), "{r}");
                assert!(r["rule"].is_null(), "{r}");
                assert!(r["means"].as_str().is_some_and(|m| !m.is_empty()), "{r}");
            }
        }
    }

    // ------------------------ every item planted, under several seeds: no
    // plant kept lies on an axis the default decided; the item's other
    // axes are planted, and the planted entry says false
    let (mut items, mut plants) = (0, 0);
    for seed in ["s1", "s2", "s3", "s4", "s5", "s6"] {
        let c = make(
            &format!("planted-{seed}"),
            &three,
            json!({"purpose": "verify", "planted": {"share": 1.0, "seed": seed}}),
        );
        let stack_of: BTreeMap<i64, i64> = items_of(&c).into_iter().collect();
        items += stack_of.len();
        let mut shown_on: BTreeMap<i64, Option<String>> = BTreeMap::new();
        for (&item, &stack) in &stack_of {
            let why = why_of(&c, item, &anna);
            let shown = &why["suggested"];
            let differing: Vec<&str> = axes
                .iter()
                .copied()
                .filter(|a| shown[*a] != truth[&stack][*a])
                .collect();
            assert!(differing.len() <= 1, "{shown} against {}", truth[&stack]);
            let planted = differing.first().copied();
            if let Some(axis) = planted {
                assert!(
                    !by_default[&stack].contains(axis),
                    "{seed}: a plant on the default's {axis}: {why}"
                );
            }
            for axis in axes {
                let r = &why["reasons"][axis][0];
                assert_eq!(keys(r), PARTS, "{r}");
                let held = planted != Some(axis) && by_default[&stack].contains(axis);
                assert_eq!(r["default"], held, "{seed}: {axis}: {r}");
            }
            shown_on.insert(item, planted.map(str::to_string));
        }
        let kept = close_and_open(&c);
        assert_eq!(kept.len(), 4, "{seed}: every item drawn: {kept:?}");
        for (item, row) in &kept {
            let axis = row["axis"].as_str().map(str::to_string);
            assert_eq!(axis, shown_on[item], "{seed}: {row}");
            if let Some(axis) = &axis {
                assert!(
                    !by_default[&stack_of[item]].contains(axis),
                    "{seed}: a plant kept on the default's {axis}: {row}"
                );
                plants += 1;
            }
        }
    }
    // the rules decided base and technique, and every item is planted on
    // one of them
    assert_eq!(plants, items, "every item is planted on a rule's axis");

    // ------------------------ a question of the default's axis alone: no
    // item is planted, and the value each holds is marked
    let only = make(
        "provenance-alone",
        &json!({"kind": "axis", "axis": "provenance"}),
        json!({"purpose": "verify", "planted": {"share": 1.0, "seed": "alone"}}),
    );
    for (item, stack) in items_of(&only) {
        let why = why_of(&only, item, &anna);
        assert_eq!(why["suggested"], truth[&stack]["provenance"], "{why}");
        let list = why["reasons"]["provenance"].as_array().unwrap();
        assert_eq!(list.len(), 1, "{why}");
        assert_eq!(keys(&list[0]), PARTS, "{why}");
        assert_eq!(list[0]["default"], true, "{why}");
    }
    let kept = close_and_open(&only);
    assert_eq!(kept.len(), 4, "every item drawn: {kept:?}");
    for row in kept.values() {
        assert!(row["served_at"].is_string(), "served: {row}");
        assert!(
            row["axis"].is_null() && row["wrong"].is_null(),
            "nothing planted: {row}"
        );
    }
}

const FLAIR: &[(Tag, VR, &str)] = &[
    (tags::SEQUENCE_NAME, VR::SH, "*tir2d1rr99"),
    (tags::IMAGE_TYPE, VR::CS, "ORIGINAL\\PRIMARY\\M\\ND"),
    (tags::SCANNING_SEQUENCE, VR::CS, "SE\\IR"),
    (tags::MR_ACQUISITION_TYPE, VR::CS, "2D"),
    (tags::ECHO_TIME, VR::DS, "100"),
    (tags::REPETITION_TIME, VR::DS, "9000"),
    (tags::INVERSION_TIME, VR::DS, "2500"),
    (tags::MANUFACTURER, VR::LO, "SIEMENS"),
];

const MPRAGE: &[(Tag, VR, &str)] = &[
    (tags::SEQUENCE_NAME, VR::SH, "*tfl3d1_16ns"),
    (tags::IMAGE_TYPE, VR::CS, "ORIGINAL\\PRIMARY\\M\\ND\\NORM"),
    (tags::SCANNING_SEQUENCE, VR::CS, "GR\\IR"),
    (tags::SEQUENCE_VARIANT, VR::CS, "SK\\SP\\MP"),
    (tags::MR_ACQUISITION_TYPE, VR::CS, "3D"),
    (tags::ECHO_TIME, VR::DS, "2.98"),
    (tags::REPETITION_TIME, VR::DS, "2300"),
    (tags::INVERSION_TIME, VR::DS, "900"),
    (tags::FLIP_ANGLE, VR::DS, "9"),
    (tags::MANUFACTURER, VR::LO, "SIEMENS"),
];

const TSE: &[(Tag, VR, &str)] = &[
    (tags::SEQUENCE_NAME, VR::SH, "*tse2d1_15"),
    (tags::IMAGE_TYPE, VR::CS, "ORIGINAL\\PRIMARY\\M\\ND"),
    (tags::SCANNING_SEQUENCE, VR::CS, "SE"),
    (tags::MR_ACQUISITION_TYPE, VR::CS, "2D"),
    (tags::ECHO_TIME, VR::DS, "100"),
    (tags::REPETITION_TIME, VR::DS, "5000"),
    (tags::MANUFACTURER, VR::LO, "SIEMENS"),
];
