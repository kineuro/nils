// SPDX-License-Identifier: AGPL-3.0-only

//! The batch accept of a model's proposals (UX round 5, 2026-11-08), driven
//! through the door as the desk drives it, on SQLite and on Postgres: a
//! page of one model's proposals on one axis narrowed by the value and the
//! band, with the counts the filter row and the histogram draw; an accept
//! that writes one decision a scan in the person's name with the model's
//! probability beside it, closes the item whose scans are all decided,
//! leaves the scans set apart as proposals, never overwrites a person's
//! decision, and queues the re-sort as a job the engine's worker runs; a
//! sealed sample's scans withheld; and the keyboard saying the same. UX
//! round 6: the page says the values the axis takes, and an accept corrects
//! the few scans the person gives another value to, in the same move.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use dicom_core::VR;
use dicom_dictionary_std::tags;
use nils_dicom::synth::{self, MetaFields, TempDir};
use serde_json::{Value, json};

const SCHEMA: &str = "nils_proposal_grid";

fn nils() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nils"))
}

fn packs() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs")
}

fn run(home: &TempDir, args: &[&str], stdin: Option<&str>) -> (bool, String, String) {
    let mut cmd = nils();
    cmd.arg("--registry")
        .arg(home.path())
        .args(args)
        .env("USER", "anna")
        .env("HOSTNAME", "ward-3")
        .env_remove("NILS_JOB_ID")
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
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn ok(home: &TempDir, args: &[&str], stdin: Option<&str>) -> String {
    let (good, out, err) = run(home, args, stdin);
    assert!(good, "nils {args:?} failed: {err}");
    out
}

/// A registry of six stacks of three people, classified.
fn registry(dsn: Option<&str>, schema: &str) -> TempDir {
    let home = TempDir::new("pgrid-home");
    let dir = TempDir::new("pgrid-src");
    for (patient, study, sop, description) in [
        ("P1", "1.2.3.A", "1.2.3.A.1.1", "t1 mprage"),
        ("P1", "1.2.3.B", "1.2.3.B.1.1", "t2 flair"),
        ("P2", "1.2.3.C", "1.2.3.C.1.1", "t1 mprage"),
        ("P2", "1.2.3.D", "1.2.3.D.1.1", "t2 spine"),
        ("P3", "1.2.3.E", "1.2.3.E.1.1", "t2 tse"),
        ("P3", "1.2.3.F", "1.2.3.F.1.1", "t1 mprage"),
    ] {
        let mut e = synth::minimal_mr(study, &format!("{study}.1"), sop);
        e.push(synth::text(tags::PATIENT_ID, VR::LO, patient));
        e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, description));
        dir.file(
            &format!("{study}/{sop}"),
            &synth::part10(&MetaFields::mr(sop), &e, true),
        );
    }
    ok(
        &home,
        &["key", "add", "k"],
        Some("a proposal grid test key\n"),
    );
    match dsn {
        Some(dsn) => {
            ok(
                &home,
                &[
                    "init",
                    "--backend",
                    "postgres",
                    "--dsn",
                    dsn,
                    "--schema",
                    schema,
                    "--key",
                    "k",
                ],
                None,
            );
        }
        None => {
            ok(&home, &["init", "--key", "k"], None);
        }
    }
    ok(
        &home,
        &[
            "digest",
            "--name",
            "a",
            "--no-private",
            dir.path().to_str().unwrap(),
        ],
        None,
    );
    ok(&home, &["fingerprint"], None);
    ok(
        &home,
        &["classify", "--pack-dir", packs().to_str().unwrap()],
        None,
    );
    std::mem::forget(dir);
    home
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

const CURATOR: &str = "curator-token-of-length";
const READER: &str = "reader-token-of-length";

impl Server {
    fn start(home: &TempDir) -> Server {
        let tokens = [
            format!("{CURATOR}=cleo@lab:reviewer,campaigns:work,places:work"),
            format!("{READER}=rea@lab:review:see"),
        ]
        .join(",");
        let child = nils()
            .arg("--registry")
            .arg(home.path())
            .args([
                "serve",
                "--bind",
                "127.0.0.1:0",
                "--workers",
                "2",
                "--worker",
                "--auth",
                "token",
            ])
            .args(["--pack-dir", packs().to_str().unwrap()])
            .env("NILS_TOKENS", tokens)
            .env("USER", "anna")
            .env("HOSTNAME", "ward-3")
            .env_remove("NILS_JOB_ID")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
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

fn drop_schema(dsn: &str, schema: &str) {
    let mut store = nils_registry::Store::connect_postgres(dsn, schema).expect("connect");
    store
        .batch(&format!(
            "DROP SCHEMA IF EXISTS {schema} CASCADE; DROP SCHEMA IF EXISTS {schema}_linkage CASCADE"
        ))
        .expect("drop");
}

/// The stack ids in order of the files' series descriptions, so the test
/// names each by what it is.
fn stacks_by_description(home: &TempDir) -> Vec<i64> {
    let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
    let store = reg.store();
    let sql = format!(
        "SELECT st.id, f.text_series_description FROM {} st LEFT JOIN {} f ON f.stack_id = st.id ORDER BY st.id",
        store.qualified("stack"),
        store.qualified("stack_fingerprint")
    );
    store
        .query(&sql, &[])
        .unwrap()
        .iter()
        .map(|r| r.int(0).unwrap())
        .collect()
}

/// A registered, admitted body-part model `bp-head@1` with threshold 0.9,
/// and one run (41) that proposed the given value and probability on each
/// stack. Answers the model's id.
fn model_proposing(home: &TempDir, given: &[(i64, &str, f64)]) -> i64 {
    let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
    let m = bp_head(&mut reg);
    let proposals: Vec<nils_registry::proposals::Proposal> = given
        .iter()
        .map(|(stack, value, p)| proposal(m, *stack, "body_part", value, *p))
        .collect();
    nils_registry::proposals::ingest(
        &mut reg,
        &nils_registry::proposals::Run {
            id: 41,
            job_id: None,
            principal: "runner@lab",
            stacks: None,
            models: None,
        },
        &proposals,
        None,
    )
    .unwrap();
    m
}

/// The model's proposal of a value on a stack, at a probability.
fn proposal(
    model: i64,
    stack: i64,
    axis: &str,
    value: &str,
    p: f64,
) -> nils_registry::proposals::Proposal {
    nils_registry::proposals::Proposal {
        stack_id: stack,
        axis: axis.into(),
        value: value.into(),
        probabilities: [(value.to_string(), p), ("other".to_string(), 1.0 - p)]
            .into_iter()
            .collect(),
        model_id: Some(model),
        model_digest: None,
        note: None,
    }
}

/// `bp-head@1`, registered and admitted, its threshold 0.9; its id.
fn bp_head(reg: &mut nils_registry::Registry) -> i64 {
    let enc = nils_registry::embedding::register_encoder(
        reg,
        &nils_registry::embedding::Encoder {
            name: "biomedclip",
            version: "9f2c1e",
            weights_digest: &format!("sha256:{}", "b".repeat(64)),
            image_digest: None,
        },
        "runner@lab",
    )
    .unwrap();
    let card = json!({"name": "bp-head", "version": "1", "kind": "head",
        "digest": format!("sha256:{}", "1".repeat(64)), "task": "axis:body_part",
        "encoder": {"digest": enc.digest}, "threshold": 0.9});
    let m = nils_registry::model::register(reg, &card, "anna@lab").unwrap();
    let passed =
        json!({"suite": "heldout", "passed": true, "checks": [{"name": "ece", "passed": true}]});
    nils_registry::model::admit(reg, m.id, &passed, "anna@lab")
        .unwrap()
        .id
}

#[test]
fn a_model_s_proposals_are_read_as_a_grid_and_accepted_in_one_move() {
    grid(None);
}

#[test]
fn a_model_s_proposals_are_read_as_a_grid_and_accepted_in_one_move_on_postgres_too() {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
        return;
    };
    drop_schema(&dsn, SCHEMA);
    grid(Some(&dsn));
    drop_schema(&dsn, SCHEMA);
}

fn grid(dsn: Option<&str>) {
    let home = registry(dsn, SCHEMA);
    let ids = stacks_by_description(&home);
    assert_eq!(ids.len(), 6, "{ids:?}");
    let [s1, s2, s3, s4, s5, s6] = ids[..] else {
        unreachable!()
    };
    // a body-part model: two sure of brain, three unsure (two neck, one
    // spine), one sealed before any of it is read
    let model_id = model_proposing(
        &home,
        &[
            (s1, "brain", 0.97),
            (s2, "brain", 0.95),
            (s3, "spine", 0.6),
            (s4, "neck", 0.5),
            (s5, "neck", 0.7),
            (s6, "neck", 0.65),
        ],
    );
    // record 48: the sixth is of a sample sealed after the run proposed on it
    {
        let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
        nils_registry::labels::seal(&mut reg, "cert-2", None, &[s6], "anna@lab").unwrap();
    }
    let server = Server::start(&home);
    let at = |q: &str| format!("/api/review/proposals/scans?model={model_id}&axis=body_part{q}");

    // ------------------------------------------------ the page, whole
    // the two brain scans at or above the threshold are the model's staged
    // decision, the commit's: the grid holds the three below it
    let page = server.ok("GET", &at(""), None, CURATOR);
    assert_eq!(page["label"], "bp-head@1", "{page}");
    assert_eq!(page["threshold"], 0.9, "{page}");
    assert_eq!(page["total"], 3, "{page}");
    assert_eq!(page["withheld_sealed"], 1, "{page}");
    assert_eq!(page["asked"], 0, "{page}");
    assert_eq!(page["pages"], 1, "{page}");
    assert_eq!(page["size"], 500, "{page}");
    assert_eq!(
        page["values"],
        json!([{"value": "neck", "count": 2}, {"value": "spine", "count": 1}]),
        "{page}"
    );
    assert_eq!(page["range"], json!({"low": 0.5, "high": 0.7}), "{page}");
    let bands = page["bands"].as_array().unwrap();
    assert_eq!(bands.len(), 10, "{page}");
    assert_eq!(
        bands
            .iter()
            .map(|b| b["count"].as_u64().unwrap())
            .sum::<u64>(),
        3,
        "{page}"
    );
    assert_eq!(bands[0]["from"], 0.5, "{page}");
    assert_eq!(bands[9]["to"], 0.7, "{page}");
    // the most sure first, each with what the grid draws
    let shown: Vec<i64> = page["scans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["stack"].as_i64().unwrap())
        .collect();
    assert_eq!(shown, vec![s5, s3, s4], "{page}");
    let first = &page["scans"][0];
    assert_eq!(first["proposed"], "neck", "{first}");
    assert_eq!(first["probability"], 0.7, "{first}");
    assert_eq!(first["run"], 41, "{first}");
    assert_eq!(first["decided"], false, "{first}");
    assert!(
        first.get("now").is_some(),
        "the value in force now: {first}"
    );
    assert!(first["series_description"].is_string(), "{first}");
    assert!(first["subject"]["code"].is_string(), "{first}");
    assert!(first["name"].is_string(), "{first}");
    assert!(first.get("picture").is_some(), "{first}");
    assert!(page["pictures"].is_object(), "{page}");
    // the sealed stack and the staged ones are nowhere in it
    assert!(
        !shown.contains(&s6) && !shown.contains(&s1) && !shown.contains(&s2),
        "{page}"
    );

    // ------------------------------------------------ narrowed
    let below = server.ok("GET", &at("&max=0.65"), None, CURATOR);
    assert_eq!(below["total"], 2, "{below}");
    assert_eq!(
        below["values"],
        json!([{"value": "neck", "count": 1}, {"value": "spine", "count": 1}]),
        "{below}"
    );
    // the bands are over the whole range still, for the value asked
    let neck = server.ok("GET", &at("&value=neck&min=0.5&max=0.9"), None, CURATOR);
    assert_eq!(neck["total"], 2, "{neck}");
    assert_eq!(neck["range"], json!({"low": 0.5, "high": 0.7}), "{neck}");
    assert_eq!(
        neck["bands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["count"].as_u64().unwrap())
            .sum::<u64>(),
        2,
        "{neck}"
    );
    let shown: Vec<i64> = neck["scans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["stack"].as_i64().unwrap())
        .collect();
    assert_eq!(shown, vec![s5, s4], "{neck}");
    // paging
    let paged = server.ok("GET", &at("&value=neck&size=1&page=2"), None, CURATOR);
    assert_eq!(paged["pages"], 2, "{paged}");
    assert_eq!(paged["scans"][0]["stack"], s4, "{paged}");
    assert_eq!(paged["scans"].as_array().unwrap().len(), 1, "{paged}");
    // refusals
    for (q, says) in [
        ("&min=0.9&max=0.5", "min is below max"),
        ("&min=2", "probability"),
        ("&page=0", "page is a number"),
    ] {
        let (status, doc) = server.call("GET", &at(q), None, CURATOR);
        assert_eq!(status, 400, "{q}: {doc}");
        assert!(doc.to_string().contains(says), "{q}: {doc}");
    }
    let (status, _) = server.call(
        "GET",
        "/api/review/proposals/scans?axis=body_part",
        None,
        CURATOR,
    );
    assert_eq!(status, 400);
    let (status, _) = server.call(
        "GET",
        "/api/review/proposals/scans?model=no-such@1&axis=body_part",
        None,
        CURATOR,
    );
    assert_eq!(status, 404);
    // a reader reads the grid and may not accept
    let (status, _) = server.call("GET", &at(""), None, READER);
    assert_eq!(status, 200);
    let (status, _) = server.call(
        "POST",
        "/api/review/proposals/accept",
        Some(json!({"model": model_id.to_string(), "axis": "body_part", "value": "neck", "seen": [s4]})),
        READER,
    );
    assert_eq!(status, 403);

    // ------------------------------------------------ the accept
    // a page that moved on is refused: a scan seen proposes another value
    let (status, doc) = server.call(
        "POST",
        "/api/review/proposals/accept",
        Some(json!({"model": model_id.to_string(), "axis": "body_part", "value": "neck", "min": 0.5, "max": 0.9, "seen": [s4, s3]})),
        CURATOR,
    );
    assert_eq!(status, 409, "{doc}");
    assert!(doc.to_string().contains("read the page again"), "{doc}");
    // a scan set apart the page did not show
    let (status, doc) = server.call(
        "POST",
        "/api/review/proposals/accept",
        Some(json!({"model": model_id.to_string(), "axis": "body_part", "value": "neck", "seen": [s4], "except": [s3]})),
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    // a person decided one of the neck scans meanwhile, through another
    // question: the accept keeps that decision
    {
        let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
        let store = reg.store();
        let d = store.dialect();
        let sql = format!(
            "INSERT INTO {} (scope, ref, axis, value, actor, author_kind, decided_at, committed_at, committed_by) VALUES ('stack', {}, 'body_part', 'brain', 'bo@lab', 'person', {}, {}, 'bo@lab')",
            store.qualified("decision"),
            d.param(1, nils_registry::schema::Type::Text),
            d.param(2, nils_registry::schema::Type::Timestamp),
            d.param(3, nils_registry::schema::Type::Timestamp),
        );
        store
            .execute(
                &sql,
                &[
                    nils_registry::store::Param::from(s4.to_string()),
                    nils_registry::store::Param::from("2026-11-08T20:00:00Z"),
                    nils_registry::store::Param::from("2026-11-08T20:00:00Z"),
                ],
            )
            .unwrap();
    }
    let neck = server.ok("GET", &at("&value=neck&max=0.9"), None, CURATOR);
    assert_eq!(neck["scans"][1]["stack"], s4, "{neck}");
    assert_eq!(neck["scans"][1]["decided"], true, "{neck}");
    assert_eq!(neck["scans"][0]["decided"], false, "{neck}");
    // the page accepted with one set apart: one decision, the other stays a
    // proposal, the decided one keeps the person's decision
    let done = server.ok(
        "POST",
        "/api/review/proposals/accept",
        Some(json!({"model": model_id.to_string(), "axis": "body_part", "value": "neck", "min": 0.5, "max": 0.9, "seen": [s5, s4], "except": [], "why": "looked right"})),
        CURATOR,
    );
    assert_eq!(done["decided"], 1, "{done}");
    assert_eq!(done["decisions"][0]["stack"], s5, "{done}");
    assert_eq!(done["kept_decided"], 1, "{done}");
    assert_eq!(done["left_out_sealed"], 0, "{done}");
    assert_eq!(done["set_apart"], 0, "{done}");
    // the neck item held s4, s5 and the sealed s6: s4 and s6 are left in it
    assert_eq!(done["left_in_items"], 2, "{done}");
    assert_eq!(done["closed"].as_array().unwrap().len(), 0, "{done}");
    assert_eq!(done["resort"]["state"], "queued", "{done}");
    assert_eq!(done["resort"]["stacks"], 1, "{done}");
    let job = done["resort"]["job"].as_i64().expect("a job");
    // the decision is the person's, in force, with the model's probability
    // in its words
    let decision = done["decisions"][0]["decision"].as_i64().unwrap();
    {
        let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
        let store = reg.store();
        let d = store.dialect();
        let sql = format!(
            "SELECT actor, author_kind, why, value, CASE WHEN committed_at IS NULL THEN 0 ELSE 1 END FROM {} WHERE id = {}",
            store.qualified("decision"),
            d.param(1, nils_registry::schema::Type::Int)
        );
        let row = store
            .query_opt(&sql, &[nils_registry::store::Param::Int(decision)])
            .unwrap()
            .expect("the decision");
        assert_eq!(row.text(0).unwrap(), "cleo@lab");
        assert_eq!(row.text(1).unwrap(), "person");
        let why = row.opt_text(2).unwrap().unwrap_or("").to_string();
        assert!(
            why.contains("bp-head@1's neck at 0.700 (run 41): looked right"),
            "{why}"
        );
        assert_eq!(row.opt_text(3).unwrap(), Some("neck"));
        assert_eq!(row.int(4).unwrap(), 1, "in force");
    }
    // the re-sort runs as a job the worker takes, and the scan then reads neck
    let mut state = String::new();
    for _ in 0..120 {
        let j = server.ok("GET", &format!("/api/jobs/{job}"), None, CURATOR);
        state = j["state"].as_str().unwrap_or("").to_string();
        if ["done", "failed", "cancelled"].contains(&state.as_str()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    assert_eq!(state, "done", "the re-sort job {job}");
    let sorted = server.ok("GET", &format!("/api/origins?stack={s5}"), None, CURATOR);
    let bp = sorted["stacks"][0]["axes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["axis"] == "body_part")
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(bp["values"], json!(["neck"]), "{sorted}");
    assert_eq!(bp["state"], "current", "{sorted}");
    // the page no longer offers the accepted scan; the set-apart and decided ones wait
    let neck = server.ok("GET", &at("&value=neck&max=0.9"), None, CURATOR);
    assert_eq!(neck["total"], 1, "{neck}");
    assert_eq!(neck["scans"][0]["stack"], s4, "{neck}");
    // every scan set apart: nothing written, no job
    let none = server.ok(
        "POST",
        "/api/review/proposals/accept",
        Some(json!({"model": model_id.to_string(), "axis": "body_part", "value": "spine", "seen": [s3], "except": [s3]})),
        CURATOR,
    );
    assert_eq!(none["decided"], 0, "{none}");
    assert_eq!(none["set_apart"], 1, "{none}");
    assert_eq!(none["resort"]["state"], "done", "{none}");
    assert!(none["resort"]["job"].is_null(), "{none}");
    // what the proposals door counts agrees: the spine scan, the neck a
    // person decided and the sealed one (which the counts do not withhold)
    // still wait below the threshold
    let standing = &server.ok("GET", "/api/review/proposals", None, CURATOR)["proposals"][0];
    assert_eq!(standing["below"]["stacks"], 3, "{standing}");
    drop(server);

    // ------------------------------------------------ the keyboard
    let out = ok(
        &home,
        &[
            "review",
            "proposals-scans",
            "--model",
            &model_id.to_string(),
            "--axis",
            "body_part",
            "--json",
        ],
        None,
    );
    let doc: Value = serde_json::from_str(out.trim()).unwrap();
    // the spine scan and the neck a person decided
    assert_eq!(doc["total"], 2, "{doc}");
    assert_eq!(doc["withheld_sealed"], 1, "{doc}");
    assert_eq!(doc["scans"][1]["decided"], true, "{doc}");
    assert!(
        doc["scans"][0].get("picture").is_none(),
        "no pictures at the keyboard: {doc}"
    );
    // the spine item has one scan: accepting it closes the item, and the
    // keyboard re-sorts at once
    let out = ok(
        &home,
        &[
            "review",
            "proposals-accept",
            "--model",
            "bp-head@1",
            "--axis",
            "body_part",
            "--value",
            "spine",
            "--seen",
            &s3.to_string(),
            "--pack-dir",
            packs().to_str().unwrap(),
            "--json",
        ],
        None,
    );
    let doc: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(doc["decided"], 1, "{doc}");
    assert_eq!(doc["set_apart"], 0, "{doc}");
    assert_eq!(doc["closed"].as_array().unwrap().len(), 1, "{doc}");
    assert_eq!(doc["left_in_items"], 0, "{doc}");
    assert_eq!(doc["resort"]["state"], "done", "{doc}");
    assert_eq!(doc["resort"]["sorted"], 1, "{doc}");
    {
        let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
        let item = doc["closed"][0].as_i64().unwrap();
        let store = reg.store();
        let d = store.dialect();
        let sql = format!(
            "SELECT status FROM {} WHERE id = {}",
            store.qualified("review_item"),
            d.param(1, nils_registry::schema::Type::Int)
        );
        let row = store
            .query_opt(&sql, &[nils_registry::store::Param::Int(item)])
            .unwrap()
            .expect("the item");
        assert_eq!(row.text(0).unwrap(), "accepted");
    }
    // the job's own command, by hand: the scans the decisions reach are
    // sorted again, and a decision none reaches is counted
    let accepted = doc["decisions"][0]["decision"].as_i64().unwrap();
    let out = ok(
        &home,
        &[
            "review",
            "resort",
            "--decisions",
            &format!("{decision},{accepted}"),
            "--who",
            "cleo@lab",
            "--pack-dir",
            packs().to_str().unwrap(),
        ],
        None,
    );
    assert!(out.contains("re-sort: 2 of 2 scan(s) re-sorted"), "{out}");
    let (good, _, err) = run(&home, &["review", "resort"], None);
    assert!(!good && err.contains("--decisions"), "{err}");
}

const SCHEMA_CORRECT: &str = "nils_proposal_grid_correct";

#[test]
fn the_few_scans_set_apart_take_the_person_s_value_in_the_same_accept() {
    corrected(None);
}

#[test]
fn the_few_scans_set_apart_take_the_person_s_value_in_the_same_accept_on_postgres_too() {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
        return;
    };
    drop_schema(&dsn, SCHEMA_CORRECT);
    corrected(Some(&dsn));
    drop_schema(&dsn, SCHEMA_CORRECT);
}

/// The decision's actor, author kind, words, value and whether in force.
fn decision_row(home: &TempDir, decision: i64) -> (String, String, String, Option<String>, i64) {
    let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
    let store = reg.store();
    let d = store.dialect();
    let sql = format!(
        "SELECT actor, author_kind, why, value, CASE WHEN committed_at IS NULL THEN 0 ELSE 1 END FROM {} WHERE id = {}",
        store.qualified("decision"),
        d.param(1, nils_registry::schema::Type::Int)
    );
    let row = store
        .query_opt(&sql, &[nils_registry::store::Param::Int(decision)])
        .unwrap()
        .expect("the decision");
    (
        row.text(0).unwrap().to_string(),
        row.text(1).unwrap().to_string(),
        row.opt_text(2).unwrap().unwrap_or("").to_string(),
        row.opt_text(3).unwrap().map(str::to_string),
        row.int(4).unwrap(),
    )
}

/// UX round 6: a page of five spine proposals; the person corrects two to
/// brain and neck and accepts the rest in one move.
fn corrected(dsn: Option<&str>) {
    let home = registry(dsn, SCHEMA_CORRECT);
    let ids = stacks_by_description(&home);
    let [s1, s2, s3, s4, s5, s6] = ids[..] else {
        unreachable!()
    };
    // five unsure spine proposals and one sure brain (the commit's)
    let model_id = model_proposing(
        &home,
        &[
            (s1, "spine", 0.7),
            (s2, "spine", 0.65),
            (s3, "spine", 0.6),
            (s4, "spine", 0.55),
            (s5, "spine", 0.5),
            (s6, "brain", 0.95),
        ],
    );
    let server = Server::start(&home);
    let at = |q: &str| format!("/api/review/proposals/scans?model={model_id}&axis=body_part{q}");

    // ------------------------------------------------ the page says the axis's values
    let page = server.ok("GET", &at("&value=spine"), None, CURATOR);
    assert_eq!(page["total"], 5, "{page}");
    let legal: Vec<&str> = page["legal"]
        .as_array()
        .expect("legal: the axis's values")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for v in ["brain", "brain-neck", "chest", "neck", "spine", "other"] {
        assert!(legal.contains(&v), "{v} among {legal:?}");
    }
    // the value chips with their counts are still `values`
    assert_eq!(
        page["values"],
        json!([{"value": "spine", "count": 5}]),
        "{page}"
    );
    let body = |corrections: Value, except: Value| {
        json!({"model": model_id.to_string(), "axis": "body_part", "value": "spine",
               "seen": [s1, s2, s3, s4], "except": except, "corrections": corrections, "why": "seen"})
    };

    // ------------------------------------------------ refusals
    // a value the axis does not take, named
    let (status, doc) = server.call(
        "POST",
        "/api/review/proposals/accept",
        Some(body(json!([{"stack": s1, "value": "torso"}]), json!([]))),
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap_or("")
            .contains("torso is not a value of body_part"),
        "{doc}"
    );
    // a correction of a scan the page did not show
    let (status, doc) = server.call(
        "POST",
        "/api/review/proposals/accept",
        Some(body(json!([{"stack": s5, "value": "brain"}]), json!([]))),
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap_or("")
            .contains("corrected, but the page did not show it"),
        "{doc}"
    );
    // a scan both set apart and corrected
    let (status, doc) = server.call(
        "POST",
        "/api/review/proposals/accept",
        Some(body(json!([{"stack": s1, "value": "brain"}]), json!([s1]))),
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap_or("")
            .contains("both set apart and corrected"),
        "{doc}"
    );
    // a malformed correction
    let (status, doc) = server.call(
        "POST",
        "/api/review/proposals/accept",
        Some(body(json!([{"stack": s1}]), json!([]))),
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    // nothing was written by any of it
    let page = server.ok("GET", &at("&value=spine"), None, CURATOR);
    assert_eq!(page["total"], 5, "{page}");

    // ------------------------------------------------ the accept
    // a person decided s4 meanwhile, through another question
    {
        let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
        let store = reg.store();
        let d = store.dialect();
        let sql = format!(
            "INSERT INTO {} (scope, ref, axis, value, actor, author_kind, decided_at, committed_at, committed_by) VALUES ('stack', {}, 'body_part', 'neck', 'bo@lab', 'person', {}, {}, 'bo@lab')",
            store.qualified("decision"),
            d.param(1, nils_registry::schema::Type::Text),
            d.param(2, nils_registry::schema::Type::Timestamp),
            d.param(3, nils_registry::schema::Type::Timestamp),
        );
        store
            .execute(
                &sql,
                &[
                    nils_registry::store::Param::from(s4.to_string()),
                    nils_registry::store::Param::from("2026-11-09T12:00:00Z"),
                    nils_registry::store::Param::from("2026-11-09T12:00:00Z"),
                ],
            )
            .unwrap();
    }
    // s1 to brain, s2 to neck, s4 corrected too but kept as the person
    // decided it; s3 accepted as spine
    let done = server.ok(
        "POST",
        "/api/review/proposals/accept",
        Some(body(
            json!([{"stack": s1, "value": "brain"}, {"stack": s2, "value": "neck"}, {"stack": s4, "value": "chest"}]),
            json!([]),
        )),
        CURATOR,
    );
    assert_eq!(done["decided"], 1, "{done}");
    assert_eq!(done["corrected"], 2, "{done}");
    assert_eq!(done["kept_decided"], 1, "{done}");
    assert_eq!(done["set_apart"], 0, "{done}");
    assert_eq!(done["decisions"].as_array().unwrap().len(), 3, "{done}");
    assert_eq!(done["corrections"].as_array().unwrap().len(), 2, "{done}");
    assert_eq!(done["resort"]["state"], "queued", "{done}");
    assert_eq!(done["resort"]["stacks"], 3, "{done}");
    let job = done["resort"]["job"].as_i64().expect("a job");
    let by_stack = |stack: i64| -> Value {
        done["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["stack"] == stack)
            .cloned()
            .unwrap_or(Value::Null)
    };
    // the corrected ones carry the person's value, in the person's name, in
    // force, with the model's value, probability and run kept in the words
    // and the correction marked
    let one = by_stack(s1);
    assert_eq!(one["value"], "brain", "{one}");
    assert_eq!(one["corrected"], true, "{one}");
    let (actor, kind, why, value, in_force) =
        decision_row(&home, one["decision"].as_i64().unwrap());
    assert_eq!(actor, "cleo@lab");
    assert_eq!(kind, "person");
    assert_eq!(value.as_deref(), Some("brain"));
    assert_eq!(in_force, 1, "in force");
    assert!(
        why.contains("corrected bp-head@1's spine at 0.700 (run 41) to brain: seen"),
        "{why}"
    );
    let two = by_stack(s2);
    let (_, _, why, value, _) = decision_row(&home, two["decision"].as_i64().unwrap());
    assert_eq!(value.as_deref(), Some("neck"));
    assert!(
        why.contains("corrected bp-head@1's spine at 0.650 (run 41) to neck"),
        "{why}"
    );
    // the rest take the model's value, as before
    let three = by_stack(s3);
    assert_eq!(three["value"], "spine", "{three}");
    assert_eq!(three["corrected"], false, "{three}");
    let (_, _, why, value, _) = decision_row(&home, three["decision"].as_i64().unwrap());
    assert_eq!(value.as_deref(), Some("spine"));
    assert!(
        why.contains("accepted bp-head@1's spine at 0.600 (run 41): seen"),
        "{why}"
    );
    // the one decided meanwhile keeps the person's decision
    assert!(by_stack(s4).is_null(), "{done}");
    // the re-sort runs, and the corrected scan then reads brain
    let mut state = String::new();
    for _ in 0..120 {
        let j = server.ok("GET", &format!("/api/jobs/{job}"), None, CURATOR);
        state = j["state"].as_str().unwrap_or("").to_string();
        if ["done", "failed", "cancelled"].contains(&state.as_str()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    assert_eq!(state, "done", "the re-sort job {job}");
    let sorted = server.ok("GET", &format!("/api/origins?stack={s1}"), None, CURATOR);
    let bp = sorted["stacks"][0]["axes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["axis"] == "body_part")
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(bp["values"], json!(["brain"]), "{sorted}");
    assert_eq!(bp["decided"]["kind"], "person", "{sorted}");
    // the page offers the one scan left (and the decided one still waits)
    let page = server.ok("GET", &at("&value=spine"), None, CURATOR);
    assert_eq!(page["total"], 2, "{page}");
    drop(server);

    // ------------------------------------------------ the keyboard
    let out = ok(
        &home,
        &[
            "review",
            "proposals-accept",
            "--model",
            "bp-head@1",
            "--axis",
            "body_part",
            "--value",
            "spine",
            "--seen",
            &s5.to_string(),
            "--correct",
            &format!("{s5}=brain-neck"),
            "--pack-dir",
            packs().to_str().unwrap(),
        ],
        None,
    );
    assert!(
        out.contains(
            "accepted 0 scan(s) as spine of bp-head@1 on body_part, corrected 1 (1 brain-neck)"
        ),
        "{out}"
    );
    // its refusals: a malformed pair, and a value the axis does not take
    let (good, _, err) = run(
        &home,
        &[
            "review",
            "proposals-accept",
            "--model",
            "bp-head@1",
            "--axis",
            "body_part",
            "--value",
            "spine",
            "--seen",
            &s4.to_string(),
            "--correct",
            "brain",
        ],
        None,
    );
    assert!(!good && err.contains("STACK=VALUE"), "{err}");
    let (good, _, err) = run(
        &home,
        &[
            "review",
            "proposals-accept",
            "--model",
            "bp-head@1",
            "--axis",
            "body_part",
            "--value",
            "spine",
            "--seen",
            &s4.to_string(),
            "--correct",
            &format!("{s4}=torso"),
            "--pack-dir",
            packs().to_str().unwrap(),
        ],
        None,
    );
    assert!(
        !good && err.contains("torso is not a value of body_part"),
        "{err}"
    );
}

const SCHEMA_BAND: &str = "nils_proposal_grid_band";

#[test]
fn a_whole_band_is_accepted_in_one_move_as_a_job() {
    band(None);
}

#[test]
fn a_whole_band_is_accepted_in_one_move_as_a_job_on_postgres_too() {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
        return;
    };
    drop_schema(&dsn, SCHEMA_BAND);
    band(Some(&dsn));
    drop_schema(&dsn, SCHEMA_BAND);
}

/// The newest decision on the axis for a stack by `actor`: its author
/// kind, words, value and whether in force.
fn decision_by(
    home: &TempDir,
    stack: i64,
    actor: &str,
) -> Option<(String, String, Option<String>, i64)> {
    let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
    let store = reg.store();
    let d = store.dialect();
    let sql = format!(
        "SELECT author_kind, why, value, CASE WHEN committed_at IS NULL THEN 0 ELSE 1 END FROM {} \
         WHERE scope = 'stack' AND axis = 'body_part' AND ref = {} AND actor = {} ORDER BY id DESC",
        store.qualified("decision"),
        d.param(1, nils_registry::schema::Type::Text),
        d.param(2, nils_registry::schema::Type::Text),
    );
    let rows = store
        .query(
            &sql,
            &[
                nils_registry::store::Param::from(stack.to_string()),
                nils_registry::store::Param::from(actor),
            ],
        )
        .unwrap();
    let row = rows.first()?;
    Some((
        row.text(0).unwrap().to_string(),
        row.opt_text(1).unwrap().unwrap_or("").to_string(),
        row.opt_text(2).unwrap().map(str::to_string),
        row.int(3).unwrap(),
    ))
}

/// A job read through the jobs door until it is over; its document.
fn job_over(server: &Server, job: i64) -> Value {
    let mut doc = Value::Null;
    for _ in 0..240 {
        doc = server.ok("GET", &format!("/api/jobs/{job}"), None, CURATOR);
        let state = doc["state"].as_str().unwrap_or("");
        if ["done", "failed", "cancelled"].contains(&state) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    doc
}

/// UX round 6, item 5: four neck proposals between 0.70 and 0.90, one
/// spine below and one brain above the threshold; the band is accepted as
/// a job with one scan set apart, one corrected and one a person decided
/// meanwhile.
fn band(dsn: Option<&str>) {
    let home = registry(dsn, SCHEMA_BAND);
    let ids = stacks_by_description(&home);
    let [s1, s2, s3, s4, s5, s6] = ids[..] else {
        unreachable!()
    };
    let model_id = model_proposing(
        &home,
        &[
            (s1, "neck", 0.85),
            (s2, "neck", 0.8),
            (s3, "neck", 0.75),
            (s4, "neck", 0.7),
            (s5, "spine", 0.6),
            (s6, "brain", 0.95),
        ],
    );
    let server = Server::start(&home);
    let at = |q: &str| format!("/api/review/proposals/scans?model={model_id}&axis=body_part{q}");
    let door = "/api/review/proposals/accept-band";
    let body = |value: &str, count: Value, except: Value, corrections: Value| {
        json!({"model": model_id.to_string(), "axis": "body_part", "value": value,
               "min": 0.7, "max": 0.9, "count": count, "except": except,
               "corrections": corrections, "why": "band"})
    };

    // ------------------------------------------------ the door is listed
    let caps = server.ok("GET", "/api/capabilities", None, CURATOR);
    assert!(
        caps.to_string()
            .contains("POST /api/review/proposals/accept-band"),
        "{caps}"
    );
    // the band as the page shows it: four neck
    let page = server.ok("GET", &at("&value=neck&min=0.7&max=0.9"), None, CURATOR);
    assert_eq!(page["total"], 4, "{page}");

    // ------------------------------------------------ refusals
    // a reader may not
    let (status, _) = server.call(
        "POST",
        door,
        Some(body("neck", json!(4), json!([]), json!([]))),
        READER,
    );
    assert_eq!(status, 403);
    // the registry moved: the count the page said is not the band's now
    let (status, doc) = server.call(
        "POST",
        door,
        Some(body("neck", json!(3), json!([]), json!([]))),
        CURATOR,
    );
    assert_eq!(status, 409, "{doc}");
    let words = doc["error"].as_str().unwrap_or("");
    assert!(
        words.contains("bp-head@1 proposes neck on 4 scans in this band now, not 3")
            && words.contains("read the page again"),
        "{doc}"
    );
    // no count at all
    let (status, doc) = server.call(
        "POST",
        door,
        Some(json!({"model": model_id.to_string(), "axis": "body_part", "value": "neck"})),
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc["error"].as_str().unwrap_or("").contains("count"),
        "{doc}"
    );
    // a band is accepted per value
    let (status, doc) = server.call(
        "POST",
        door,
        Some(json!({"model": model_id.to_string(), "axis": "body_part", "count": 4})),
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc["error"].as_str().unwrap_or("").contains("value"),
        "{doc}"
    );
    // a scan set apart that the band does not hold, named
    let (status, doc) = server.call(
        "POST",
        door,
        Some(body("neck", json!(4), json!([s5]), json!([]))),
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc["error"].as_str().unwrap_or("").contains(&format!(
            "scan {s5} is set apart, but the band does not hold it"
        )),
        "{doc}"
    );
    // a correction of a scan the band does not hold
    let (status, doc) = server.call(
        "POST",
        door,
        Some(body(
            "neck",
            json!(4),
            json!([]),
            json!([{"stack": s5, "value": "brain"}]),
        )),
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap_or("")
            .contains("corrected, but the band does not hold it"),
        "{doc}"
    );
    // a correction to a value the axis does not take
    let (status, doc) = server.call(
        "POST",
        door,
        Some(body(
            "neck",
            json!(4),
            json!([]),
            json!([{"stack": s1, "value": "torso"}]),
        )),
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap_or("")
            .contains("torso is not a value of body_part"),
        "{doc}"
    );
    // an empty band
    let (status, doc) = server.call(
        "POST",
        door,
        Some(json!({"model": model_id.to_string(), "axis": "body_part", "value": "spine", "min": 0.9, "count": 0})),
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap_or("")
            .contains("spine on no scan at 0.90 or above"),
        "{doc}"
    );
    // nothing was queued or written by any of it
    let jobs = server.ok("GET", "/api/jobs", None, CURATOR);
    assert!(
        !jobs.to_string().contains("accept-band"),
        "no band job yet: {jobs}"
    );
    let page = server.ok("GET", &at("&value=neck&min=0.7&max=0.9"), None, CURATOR);
    assert_eq!(page["total"], 4, "{page}");

    // ------------------------------------------------ the band accepted
    // a person decided s4 meanwhile, through another question: the band's
    // count is unchanged (the member still waits), and the accept keeps
    // that decision
    {
        let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
        let store = reg.store();
        let d = store.dialect();
        let sql = format!(
            "INSERT INTO {} (scope, ref, axis, value, actor, author_kind, decided_at, committed_at, committed_by) VALUES ('stack', {}, 'body_part', 'chest', 'bo@lab', 'person', {}, {}, 'bo@lab')",
            store.qualified("decision"),
            d.param(1, nils_registry::schema::Type::Text),
            d.param(2, nils_registry::schema::Type::Timestamp),
            d.param(3, nils_registry::schema::Type::Timestamp),
        );
        store
            .execute(
                &sql,
                &[
                    nils_registry::store::Param::from(s4.to_string()),
                    nils_registry::store::Param::from("2026-11-10T09:00:00Z"),
                    nils_registry::store::Param::from("2026-11-10T09:00:00Z"),
                ],
            )
            .unwrap();
    }
    // s3 set apart, s2 corrected to brain, the rest accepted as neck
    let (status, queued) = server.call(
        "POST",
        door,
        Some(body(
            "neck",
            json!("4"),
            json!([s3]),
            json!([{"stack": s2, "value": "brain"}]),
        )),
        CURATOR,
    );
    assert_eq!(status, 202, "{queued}");
    let job = queued["job"].as_i64().expect("a job");
    assert_eq!(queued["stacks"], 3, "{queued}");
    assert_eq!(queued["set_apart"], 1, "{queued}");
    assert_eq!(queued["corrections"], 1, "{queued}");
    assert_eq!(queued["label"], "bp-head@1", "{queued}");
    assert_eq!(queued["value"], "neck", "{queued}");
    assert!(
        queued["words"]
            .as_str()
            .unwrap_or("")
            .contains(&format!("queued as job {job}")),
        "{queued}"
    );
    // the worker runs it: its row, its progress and its result
    let j = job_over(&server, job);
    assert_eq!(j["state"], "done", "{j}");
    assert_eq!(j["kind"], "accept-band", "{j}");
    assert_eq!(j["args"]["principal"], "cleo@lab", "{j}");
    assert_eq!(j["progress"]["done"], 3, "{j}");
    assert_eq!(j["progress"]["of"], 3, "{j}");
    assert_eq!(j["progress"]["what"], "accepted", "{j}");
    let result = &j["result"];
    assert_eq!(result["state"], "done", "{result}");
    assert_eq!(result["stacks"], 3, "{result}");
    assert_eq!(result["done"], 3, "{result}");
    assert_eq!(result["decided"], 1, "{result}");
    assert_eq!(result["corrected"], 1, "{result}");
    assert_eq!(result["kept_decided"], 1, "{result}");
    assert_eq!(result["left_out_sealed"], 0, "{result}");
    assert_eq!(result["excepted"], 1, "{result}");
    assert_eq!(result["closed"].as_array().unwrap().len(), 0, "{result}");
    assert_eq!(result["resort"]["state"], "queued", "{result}");
    assert_eq!(result["resort"]["stacks"], 2, "{result}");
    let resort = result["resort"]["job"].as_i64().expect("the re-sort job");
    assert!(
        result["words"]
            .as_str()
            .unwrap_or("")
            .contains("accepted 1 scan(s) as neck of bp-head@1 on body_part, corrected 1 (1 brain), 1 set apart, 1 kept a person's decision"),
        "{result}"
    );
    // the decisions are the person's, in force, with the model's value,
    // probability and run in their words
    let (kind, why, value, in_force) = decision_by(&home, s1, "cleo@lab").expect("s1's decision");
    assert_eq!(kind, "person");
    assert_eq!(value.as_deref(), Some("neck"));
    assert_eq!(in_force, 1);
    // review round, 2026-12-10: a band's decision names the band
    assert!(
        why.contains(
            "accepted bp-head@1's neck at 0.850 (run 41); band at or above 0.700 and below 0.900: band"
        ),
        "{why}"
    );
    let (_, why, value, _) = decision_by(&home, s2, "cleo@lab").expect("s2's decision");
    assert_eq!(value.as_deref(), Some("brain"));
    assert!(
        why.contains(
            "corrected bp-head@1's neck at 0.800 (run 41) to brain; band at or above 0.700 and below 0.900: band"
        ),
        "{why}"
    );
    // the one set apart and the one a person decided took nothing
    assert!(decision_by(&home, s3, "cleo@lab").is_none());
    assert!(decision_by(&home, s4, "cleo@lab").is_none());
    // nothing outside the band's value was touched
    assert!(decision_by(&home, s5, "cleo@lab").is_none());
    assert!(decision_by(&home, s6, "cleo@lab").is_none());
    // the re-sort runs after it, and the corrected scan then reads brain
    let r = job_over(&server, resort);
    assert_eq!(r["state"], "done", "{r}");
    let sorted = server.ok("GET", &format!("/api/origins?stack={s2}"), None, CURATOR);
    let bp = sorted["stacks"][0]["axes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["axis"] == "body_part")
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(bp["values"], json!(["brain"]), "{sorted}");
    // the band holds what is left: the scan set apart and the one a person
    // decided, which still waits in its item
    let page = server.ok("GET", &at("&value=neck&min=0.7&max=0.9"), None, CURATOR);
    assert_eq!(page["total"], 2, "{page}");
    let left: Vec<i64> = page["scans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["stack"].as_i64().unwrap())
        .collect();
    assert_eq!(left, vec![s3, s4], "{page}");
    let spine = server.ok("GET", &at("&value=spine"), None, CURATOR);
    assert_eq!(spine["total"], 1, "{spine}");
    drop(server);

    // ------------------------------------------------ the keyboard
    // the same guard
    let (good, _, err) = run(
        &home,
        &[
            "review",
            "proposals-accept-band",
            "--model",
            "bp-head@1",
            "--axis",
            "body_part",
            "--value",
            "spine",
            "--count",
            "5",
        ],
        None,
    );
    assert!(
        !good && err.contains("proposes spine on 1 scans in this band now, not 5"),
        "{err}"
    );
    // the work, on a row of its own; no worker runs here, so the re-sort
    // it queued waits and the command says so
    let out = ok(
        &home,
        &[
            "review",
            "proposals-accept-band",
            "--model",
            "bp-head@1",
            "--axis",
            "body_part",
            "--value",
            "spine",
            "--count",
            "1",
            "--pack-dir",
            packs().to_str().unwrap(),
            "--json",
        ],
        None,
    );
    let doc: Value = serde_json::from_str(out.lines().next().unwrap_or("").trim()).unwrap();
    assert_eq!(doc["state"], "done", "{doc}");
    assert_eq!(doc["decided"], 1, "{doc}");
    assert_eq!(doc["closed"].as_array().unwrap().len(), 1, "{doc}");
    assert_eq!(doc["resort"]["state"], "queued", "{doc}");
    assert!(
        out.contains("waits for a worker"),
        "the re-sort is left to a worker: {out}"
    );
    {
        let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
        let store = reg.store();
        let sql = format!(
            "SELECT kind, state, name FROM {} WHERE kind = 'accept-band' ORDER BY id DESC",
            store.qualified("job"),
        );
        let rows = store.query(&sql, &[]).unwrap();
        assert_eq!(rows.len(), 2, "the door's and the keyboard's");
        assert_eq!(rows[0].text(1).unwrap(), "done");
        assert!(
            rows[0]
                .text(2)
                .unwrap()
                .starts_with("accept 1 spine of bp-head@1 on body_part for "),
            "{}",
            rows[0].text(2).unwrap()
        );
    }
}

// ----------------------------------------------------------------------
// Review round (2026-12-10): one run, one dataset. Nima: "why dont we get
// them separatly under review?" Every proposals door and the commit by
// filter take `run` and `dataset`; the standing lists every run and every
// dataset whatever it is narrowed to.

/// Two datasets of invented scans, three runs of one pipeline, and the
/// scans by name.
struct Runs {
    home: TempDir,
    _data: Vec<TempDir>,
    model: i64,
    /// The pipeline's runs, oldest first.
    run: [i64; 3],
    /// study-a's scans a1 to a5.
    a: [i64; 5],
    /// study-b's scans b1 to b4.
    b: [i64; 4],
}

/// A dataset `name` of one subject, one series a description, each series
/// one scan, read as a source place reads its tree.
fn dataset(home: &TempDir, name: &str, n: usize, descriptions: &[&str]) -> TempDir {
    let dir = TempDir::new(&format!("pgrid-{name}"));
    let study = format!("1.2.826.0.1.3680043.8.499.{n}1.1");
    for (s, description) in descriptions.iter().enumerate() {
        let series = format!("{study}.{}", s + 1);
        for instance in 1..=2u32 {
            let sop = format!("{series}.{instance}");
            let mut e = synth::minimal_mr(&study, &series, &sop);
            e.push(synth::text(
                tags::PATIENT_ID,
                VR::LO,
                &format!("{name}-one"),
            ));
            e.push(synth::text(tags::STUDY_DATE, VR::DA, "20240131"));
            e.push(synth::text(
                tags::SERIES_NUMBER,
                VR::IS,
                &(s + 1).to_string(),
            ));
            e.push(synth::text(
                tags::INSTANCE_NUMBER,
                VR::IS,
                &instance.to_string(),
            ));
            e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, description));
            e.push(synth::text(
                tags::IMAGE_POSITION_PATIENT,
                VR::DS,
                &format!("0\\0\\{}", instance * 2),
            ));
            e.push(synth::text(
                tags::IMAGE_ORIENTATION_PATIENT,
                VR::DS,
                "1\\0\\0\\0\\1\\0",
            ));
            dir.file(
                &format!("sub-1/s{s}/IM_{instance:04}"),
                &synth::part10(&MetaFields::mr(&sop), &e, true),
            );
        }
    }
    ok(
        home,
        &[
            "place",
            "add",
            name,
            dir.path().to_str().unwrap(),
            "--role",
            "source",
            "--move-into",
            "anon",
            "--confirm-move",
            "--patient-id",
            "id-type:patient-id",
            "--subjects",
            "generated",
        ],
        None,
    );
    ok(home, &["digest", "--name", name, &format!("@{name}")], None);
    dir
}

/// The stacks by their series description.
fn described(home: &TempDir) -> std::collections::BTreeMap<String, i64> {
    let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
    let store = reg.store();
    let sql = format!(
        "SELECT stack_id, text_series_description FROM {}",
        store.qualified("stack_fingerprint")
    );
    store
        .query(&sql, &[])
        .unwrap()
        .iter()
        .map(|r| {
            (
                r.opt_text(1).unwrap().unwrap_or("").to_lowercase(),
                r.int(0).unwrap(),
            )
        })
        .collect()
}

/// study-a (a1 to a5) and study-b (b1 to b4), and three runs of a pipeline
/// `bp-infer@1` with `bp-head@1` (threshold 0.9). The first run proposed on
/// every scan; the second, after it, on a1 and a2 again, which supersedes
/// the first's neck group there (b1 is carried under the first run's key),
/// and on a1's body region, which the model's card does not stage; the
/// third proposed nothing.
fn two_runs(dsn: Option<&str>, schema: &str) -> Runs {
    let home = TempDir::new("pgrid-runs");
    ok(
        &home,
        &["key", "add", "k"],
        Some("a proposal grid test key\n"),
    );
    match dsn {
        Some(dsn) => {
            ok(
                &home,
                &[
                    "init",
                    "--backend",
                    "postgres",
                    "--dsn",
                    dsn,
                    "--schema",
                    schema,
                    "--key",
                    "k",
                ],
                None,
            );
        }
        None => {
            ok(&home, &["init", "--key", "k"], None);
        }
    }
    let data = vec![
        dataset(&home, "study-a", 1, &["a1", "a2", "a3", "a4", "a5"]),
        dataset(&home, "study-b", 2, &["b1", "b2", "b3", "b4"]),
    ];
    ok(&home, &["fingerprint"], None);
    ok(
        &home,
        &["classify", "--pack-dir", packs().to_str().unwrap()],
        None,
    );
    let named = described(&home);
    let of = |d: &str| *named.get(d).unwrap_or_else(|| panic!("no {d}: {named:?}"));
    let a = ["a1", "a2", "a3", "a4", "a5"].map(of);
    let b = ["b1", "b2", "b3", "b4"].map(of);
    let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
    let model = bp_head(&mut reg);
    let descriptor = json!({"name": "bp-infer", "x-nils": {"analysis-level": "session"}});
    let (pipeline, _) = nils_registry::pipeline::add(
        reg.store(),
        &nils_registry::pipeline::New {
            name: "bp-infer",
            tool_version: "1.0",
            descriptor: &descriptor,
            descriptor_digest: "sha256:01",
            image: "example/bp-infer@sha256:00",
            image_digest: "sha256:00",
            layout: "bids",
            level: "session",
            added_by: "ops@lab",
            added_at: "2026-12-01T09:00:00Z",
            pack: None,
            pack_digest: None,
            version_digest: "sha256:01",
        },
    )
    .unwrap();
    let params = json!({});
    let summary = json!({});
    let mut run = [0i64; 3];
    for (i, day) in ["01", "02", "03"].iter().enumerate() {
        let id = nils_registry::pipeline::start(
            reg.store(),
            &nils_registry::pipeline::NewRun {
                pipeline_id: pipeline.id,
                job_id: None,
                handle_id: None,
                selection: None,
                params: &params,
                runtime: "podman",
                runtime_version: "5.0.3",
                host: "ward-3",
                device: "cpu",
                model_ids: &[model],
                label_set_id: None,
                place_id: None,
                scratch_place_id: None,
                principal: "runner@lab",
                actor: None,
                started_at: &format!("2026-12-{day}T10:00:00Z"),
            },
        )
        .unwrap();
        nils_registry::pipeline::finish(
            reg.store(),
            id,
            &nils_registry::pipeline::Finish {
                status: "done",
                finished_at: &format!("2026-12-{day}T10:05:00Z"),
                exit_code: Some(0),
                results_digest: None,
                summary: &summary,
                error: None,
                failure: None,
            },
        )
        .unwrap();
        run[i] = id;
    }
    let ingest = |reg: &mut nils_registry::Registry, id: i64, given: &[(i64, &str, &str, f64)]| {
        ingest_run(reg, model, id, given);
    };
    ingest(
        &mut reg,
        run[0],
        &[
            (a[0], "body_part", "neck", 0.6),
            (a[1], "body_part", "neck", 0.85),
            (a[2], "body_part", "brain", 0.95),
            (a[3], "body_part", "spine", 0.55),
            (a[4], "body_part", "chest", 0.4),
            (b[0], "body_part", "neck", 0.7),
            (b[1], "body_part", "spine", 0.5),
            (b[2], "body_part", "brain", 0.97),
            (b[3], "body_part", "chest", 0.45),
        ],
    );
    ingest(
        &mut reg,
        run[1],
        &[
            (a[0], "body_part", "neck", 0.82),
            (a[1], "body_part", "brain", 0.96),
            (a[0], "body_region", "head", 0.6),
        ],
    );
    Runs {
        home,
        _data: data,
        model,
        run,
        a,
        b,
    }
}

/// A Postgres half: its own schema, dropped before and after.
fn on_postgres(schema: &str, scenario: fn(Option<&str>, &str)) {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
        return;
    };
    drop_schema(&dsn, schema);
    scenario(Some(&dsn), schema);
    drop_schema(&dsn, schema);
}

/// A run's proposals by `model`, each (stack, axis, value, probability).
fn ingest_run(
    reg: &mut nils_registry::Registry,
    model: i64,
    id: i64,
    given: &[(i64, &str, &str, f64)],
) {
    let proposals: Vec<nils_registry::proposals::Proposal> = given
        .iter()
        .map(|(stack, axis, value, p)| proposal(model, *stack, axis, value, *p))
        .collect();
    nils_registry::proposals::ingest(
        reg,
        &nils_registry::proposals::Run {
            id,
            job_id: None,
            principal: "runner@lab",
            stacks: None,
            models: None,
        },
        &proposals,
        None,
    )
    .unwrap();
}

/// The stacks a page lists, in its order.
fn listed(page: &Value) -> Vec<i64> {
    page["scans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["stack"].as_i64().unwrap())
        .collect()
}

/// The stacks a list of ids names, sorted.
fn sorted(mut ids: Vec<i64>) -> Vec<i64> {
    ids.sort_unstable();
    ids
}

const SCHEMA_STANDING: &str = "nils_proposal_grid_standing";

#[test]
fn the_standing_lists_every_run_newest_first_with_its_axes_whatever_the_filter() {
    standing_by_run(None, SCHEMA_STANDING);
}

#[test]
fn the_standing_lists_every_run_newest_first_with_its_axes_whatever_the_filter_on_postgres_too() {
    on_postgres(SCHEMA_STANDING, standing_by_run);
}

fn standing_by_run(dsn: Option<&str>, schema: &str) {
    let r = two_runs(dsn, schema);
    let server = Server::start(&r.home);
    let [run1, run2, run3] = r.run;

    // ------------------------------------------------ whole
    let whole = server.ok("GET", "/api/review/proposals", None, READER);
    assert_eq!(
        whole["filter"],
        json!({"run": null, "dataset": null}),
        "{whole}"
    );
    assert_eq!(whole["count"], 2, "{whole}");
    assert_eq!(whole["proposals"][0]["axis"], "body_part", "{whole}");
    assert_eq!(whole["proposals"][0]["staged"]["stacks"], 3, "{whole}");
    assert_eq!(whole["proposals"][0]["below"]["stacks"], 6, "{whole}");
    assert_eq!(whole["proposals"][1]["axis"], "body_region", "{whole}");
    assert_eq!(whole["proposals"][1]["below"]["stacks"], 1, "{whole}");
    // every run that holds proposals, newest first; the third proposed
    // nothing and holds none
    let by_run = whole["by_run"].as_array().unwrap();
    assert_eq!(
        by_run
            .iter()
            .map(|x| x["run"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        vec![run2, run1],
        "{whole}"
    );
    let second = &by_run[0];
    assert_eq!(second["pipeline"], "bp-infer@1", "{second}");
    assert_eq!(second["model"]["label"], "bp-head@1", "{second}");
    assert_eq!(second["model"]["id"], r.model, "{second}");
    assert!(
        second["started_at"]
            .as_str()
            .unwrap_or("")
            .starts_with("2026-12-02"),
        "{second}"
    );
    assert!(
        second["finished_at"]
            .as_str()
            .unwrap_or("")
            .starts_with("2026-12-02"),
        "{second}"
    );
    // one line per axis; the run's own counts are of distinct scans, so a1,
    // below on both axes, is one scan
    assert_eq!(second["staged"], 1, "{second}");
    assert_eq!(second["below"], 1, "{second}");
    assert_eq!(second["asked"], 0, "{second}");
    assert_eq!(second["scans"], 2, "{second}");
    let axes = second["axes"].as_array().unwrap();
    assert_eq!(axes.len(), 2, "{second}");
    assert_eq!(axes[0]["axis"], "body_part", "{second}");
    assert_eq!(axes[0]["staged"], 1, "{second}");
    assert_eq!(axes[0]["below"], 1, "{second}");
    assert_eq!(axes[0]["threshold"], 0.9, "{second}");
    assert_eq!(axes[0]["model"]["label"], "bp-head@1", "{second}");
    assert_eq!(axes[1]["axis"], "body_region", "{second}");
    assert_eq!(axes[1]["staged"], 0, "{second}");
    assert_eq!(axes[1]["below"], 1, "{second}");
    assert_eq!(second["datasets"], json!(["study-a"]), "{second}");
    // the first run: its brain staged, and below it b1 (carried when the
    // second run proposed on a1 and a2 again), a4, b2, a5 and b4
    let first = &by_run[1];
    assert_eq!(first["staged"], 2, "{first}");
    assert_eq!(first["below"], 5, "{first}");
    assert_eq!(first["scans"], 7, "{first}");
    assert_eq!(first["axes"].as_array().unwrap().len(), 1, "{first}");
    assert_eq!(first["axes"][0]["staged"], 2, "{first}");
    assert_eq!(first["axes"][0]["below"], 5, "{first}");
    assert_eq!(first["datasets"], json!(["study-b", "study-a"]), "{first}");
    // every dataset its proposals wait on, the most first
    assert_eq!(
        whole["by_dataset"],
        json!([
            {"name": "study-a", "staged": 2, "below": 3, "asked": 0, "scans": 5},
            {"name": "study-b", "staged": 1, "below": 3, "asked": 0, "scans": 4},
        ]),
        "{whole}"
    );

    // ------------------------------------------------ narrowed
    // the rows count only what is within; the runs and the datasets stay
    // whole
    let of_run = server.ok(
        "GET",
        &format!("/api/review/proposals?run={run2}"),
        None,
        READER,
    );
    assert_eq!(
        of_run["filter"],
        json!({"run": run2, "dataset": null}),
        "{of_run}"
    );
    assert_eq!(of_run["count"], 2, "{of_run}");
    assert_eq!(of_run["proposals"][0]["staged"]["stacks"], 1, "{of_run}");
    assert_eq!(of_run["proposals"][0]["below"]["stacks"], 1, "{of_run}");
    assert_eq!(of_run["proposals"][0]["runs"], json!([run2]), "{of_run}");
    assert_eq!(of_run["by_run"], whole["by_run"], "{of_run}");
    assert_eq!(of_run["by_dataset"], whole["by_dataset"], "{of_run}");
    // within study-b the body region waits on nothing: its row is left out
    let of_b = server.ok("GET", "/api/review/proposals?dataset=study-b", None, READER);
    assert_eq!(
        of_b["filter"],
        json!({"run": null, "dataset": "study-b"}),
        "{of_b}"
    );
    assert_eq!(of_b["count"], 1, "{of_b}");
    assert_eq!(of_b["proposals"][0]["axis"], "body_part", "{of_b}");
    assert_eq!(of_b["proposals"][0]["staged"]["stacks"], 1, "{of_b}");
    assert_eq!(of_b["proposals"][0]["below"]["stacks"], 3, "{of_b}");
    assert_eq!(of_b["by_run"], whole["by_run"], "{of_b}");
    // both together
    let both = server.ok(
        "GET",
        &format!("/api/review/proposals?run={run1}&dataset=study-a"),
        None,
        READER,
    );
    assert_eq!(both["count"], 1, "{both}");
    assert_eq!(both["proposals"][0]["staged"]["stacks"], 1, "{both}");
    assert_eq!(both["proposals"][0]["below"]["stacks"], 2, "{both}");
    // a run the registry knows that holds no proposals is empty, not an
    // error
    let none = server.ok(
        "GET",
        &format!("/api/review/proposals?run={run3}"),
        None,
        READER,
    );
    assert_eq!(none["count"], 0, "{none}");
    assert_eq!(none["proposals"], json!([]), "{none}");
    assert_eq!(none["by_run"], whole["by_run"], "{none}");
    drop(server);

    // ------------------------------------------------ the keyboard
    let out = ok(
        &r.home,
        &["review", "proposals", "--run", &run2.to_string(), "--json"],
        None,
    );
    let doc: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(doc["filter"]["run"], run2, "{doc}");
    assert_eq!(doc["count"], 2, "{doc}");
    assert_eq!(doc["by_run"].as_array().unwrap().len(), 2, "{doc}");
    let out = ok(
        &r.home,
        &["review", "proposals", "--dataset", "study-b"],
        None,
    );
    assert!(out.contains("bp-head@1 on body_part"), "{out}");
    assert!(!out.contains("on body_region"), "{out}");
    assert!(
        out.contains(&format!(
            "run {run2} (bp-infer@1)   1 staged   1 below   in study-a"
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "run {run1} (bp-infer@1)   2 staged   5 below   in study-b, study-a"
        )),
        "{out}"
    );
}

const SCHEMA_ONCE: &str = "nils_proposal_grid_once";

#[test]
fn a_scan_staged_on_one_axis_and_below_on_another_waits_as_one_scan() {
    once(None, SCHEMA_ONCE);
}

#[test]
fn a_scan_staged_on_one_axis_and_below_on_another_waits_as_one_scan_on_postgres_too() {
    on_postgres(SCHEMA_ONCE, once);
}

/// The review round's dataset choice showed study-fresh 44 for a dataset
/// of 28 scans: every scan's body region staged and 16 of the same scans'
/// body part below, the two counts added. `scans` counts each once.
fn once(dsn: Option<&str>, schema: &str) {
    let r = two_runs(dsn, schema);
    let [_, _, run3] = r.run;
    // a3, staged by the first run on body part, is proposed below the
    // threshold on body region by the third
    {
        let mut reg = nils_registry::home::Home::new(r.home.path())
            .open()
            .unwrap();
        ingest_run(
            &mut reg,
            r.model,
            run3,
            &[(r.a[2], "body_region", "head", 0.6)],
        );
    }
    let server = Server::start(&r.home);
    let whole = server.ok("GET", "/api/review/proposals", None, READER);
    assert_eq!(
        whole["by_dataset"],
        json!([
            {"name": "study-a", "staged": 2, "below": 4, "asked": 0, "scans": 5},
            {"name": "study-b", "staged": 1, "below": 3, "asked": 0, "scans": 4},
        ]),
        "{whole}"
    );
    let by_run = whole["by_run"].as_array().unwrap();
    assert_eq!(by_run[0]["run"], run3, "{whole}");
    assert_eq!(by_run[0]["below"], 1, "{whole}");
    assert_eq!(by_run[0]["scans"], 1, "{whole}");
    assert_eq!(by_run[0]["datasets"], json!(["study-a"]), "{whole}");
    // the first run's own counts stay its own
    assert_eq!(by_run[2]["staged"], 2, "{whole}");
    assert_eq!(by_run[2]["scans"], 7, "{whole}");
    // within study-a, the rows count a3 on each axis, once on each
    let of_a = server.ok("GET", "/api/review/proposals?dataset=study-a", None, READER);
    let rows = of_a["proposals"].as_array().unwrap();
    let region = rows.iter().find(|x| x["axis"] == "body_region").unwrap();
    assert_eq!(region["below"]["stacks"], 2, "{of_a}");
    let part = rows.iter().find(|x| x["axis"] == "body_part").unwrap();
    assert_eq!(part["staged"]["stacks"], 2, "{of_a}");
}

const SCHEMA_UNKNOWN: &str = "nils_proposal_grid_unknown";

#[test]
fn an_unknown_run_or_dataset_is_refused_with_words_on_every_door() {
    unknown(None, SCHEMA_UNKNOWN);
}

#[test]
fn an_unknown_run_or_dataset_is_refused_with_words_on_every_door_on_postgres_too() {
    on_postgres(SCHEMA_UNKNOWN, unknown);
}

fn unknown(dsn: Option<&str>, schema: &str) {
    let r = two_runs(dsn, schema);
    let server = Server::start(&r.home);
    let m = r.model;
    let posts = [
        (
            "/api/review/proposals/accept",
            json!({"model": m, "axis": "body_part", "value": "neck", "seen": [r.b[0]]}),
        ),
        (
            "/api/review/proposals/accept-band",
            json!({"model": m, "axis": "body_part", "min": 0.5, "count": 1}),
        ),
        (
            "/api/review/proposals/campaign",
            json!({"model": m, "axis": "body_part"}),
        ),
        (
            "/api/decisions/commit",
            json!({"model": m, "axis": "body_part"}),
        ),
    ];
    for (filter, words) in [
        (("run", json!(999)), "no pipeline run 999"),
        (("run", json!("999")), "no pipeline run 999"),
        (("dataset", json!("study-x")), "no dataset study-x"),
    ] {
        let q = format!(
            "{}={}",
            filter.0,
            filter
                .1
                .as_str()
                .map_or(filter.1.to_string(), str::to_string)
        );
        for path in [
            format!("/api/review/proposals?{q}"),
            format!("/api/review/proposals/scans?model={m}&axis=body_part&{q}"),
        ] {
            let (status, doc) = server.call("GET", &path, None, CURATOR);
            assert_eq!(status, 404, "{path}: {doc}");
            assert_eq!(doc["error"], words, "{path}: {doc}");
        }
        for (path, body) in &posts {
            let mut body = body.clone();
            body[filter.0] = filter.1.clone();
            let (status, doc) = server.call("POST", path, Some(body), CURATOR);
            assert_eq!(status, 404, "{path}: {doc}");
            assert_eq!(doc["error"], words, "{path}: {doc}");
        }
    }
    // a run that is not a run's id at all
    let (status, doc) = server.call(
        "GET",
        &format!("/api/review/proposals/scans?model={m}&axis=body_part&run=two"),
        None,
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    assert_eq!(
        doc["error"], "run: a pipeline run's id, a whole number",
        "{doc}"
    );
    // nothing was written by any of it
    let whole = server.ok("GET", "/api/review/proposals", None, CURATOR);
    assert_eq!(whole["proposals"][0]["staged"]["stacks"], 3, "{whole}");
    assert_eq!(whole["proposals"][0]["below"]["stacks"], 6, "{whole}");
    drop(server);
    // the keyboard says the same
    for args in [
        vec!["review", "proposals", "--run", "999"],
        vec![
            "review",
            "proposals-scans",
            "--model",
            "bp-head@1",
            "--axis",
            "body_part",
            "--run",
            "999",
        ],
        vec!["review", "commit", "--run", "999"],
    ] {
        let (good, _, err) = run(&r.home, &args, None);
        assert!(
            !good && err.contains("no pipeline run 999"),
            "{args:?}: {err}"
        );
    }
    let (good, _, err) = run(
        &r.home,
        &["review", "proposals", "--dataset", "study-x"],
        None,
    );
    assert!(!good && err.contains("no dataset study-x"), "{err}");
}

const SCHEMA_NARROW: &str = "nils_proposal_grid_narrow";

#[test]
fn each_proposals_door_narrows_by_run_and_by_dataset() {
    narrow(None, SCHEMA_NARROW);
}

#[test]
fn each_proposals_door_narrows_by_run_and_by_dataset_on_postgres_too() {
    on_postgres(SCHEMA_NARROW, narrow);
}

fn narrow(dsn: Option<&str>, schema: &str) {
    let r = two_runs(dsn, schema);
    let server = Server::start(&r.home);
    let [run1, run2, run3] = r.run;
    let [a1, _a2, _a3, a4, a5] = r.a;
    let [b1, b2, _b3, b4] = r.b;
    let m = r.model;
    let at = |q: &str| format!("/api/review/proposals/scans?model={m}&axis=body_part{q}");

    // ------------------------------------------------ the page
    let page = server.ok("GET", &at(&format!("&run={run2}")), None, READER);
    assert_eq!(
        page["filter"],
        json!({"run": run2, "dataset": null}),
        "{page}"
    );
    assert_eq!(listed(&page), vec![a1], "{page}");
    assert_eq!(page["total"], 1, "{page}");
    let page = server.ok("GET", &at(&format!("&run={run1}")), None, READER);
    assert_eq!(
        sorted(listed(&page)),
        sorted(vec![b1, a4, b2, b4, a5]),
        "{page}"
    );
    assert_eq!(
        page["values"],
        json!([{"value": "chest", "count": 2}, {"value": "spine", "count": 2}, {"value": "neck", "count": 1}]),
        "{page}"
    );
    assert_eq!(page["thresholds"], json!([0.9]), "{page}");
    let page = server.ok("GET", &at("&dataset=study-a"), None, READER);
    assert_eq!(
        page["filter"],
        json!({"run": null, "dataset": "study-a"}),
        "{page}"
    );
    assert_eq!(listed(&page), vec![a1, a4, a5], "{page}");
    let page = server.ok("GET", &at("&dataset=study-b"), None, READER);
    assert_eq!(listed(&page), vec![b1, b2, b4], "{page}");
    let page = server.ok(
        "GET",
        &at(&format!("&run={run1}&dataset=study-a")),
        None,
        READER,
    );
    assert_eq!(listed(&page), vec![a4, a5], "{page}");
    // a run that proposed nothing: an empty page, not an error
    let page = server.ok("GET", &at(&format!("&run={run3}")), None, READER);
    assert_eq!(page["total"], 0, "{page}");
    assert_eq!(page["scans"], json!([]), "{page}");

    // ------------------------------------------------ the accept
    // the re-read that holds the page to what it showed reads within the
    // page's filter: b1's neck is the first run's, which the second run's
    // page never held
    let accept = "/api/review/proposals/accept";
    let (status, doc) = server.call(
        "POST",
        accept,
        Some(json!({"model": m, "axis": "body_part", "value": "neck", "run": run2, "seen": [b1]})),
        CURATOR,
    );
    assert_eq!(status, 409, "{doc}");
    assert_eq!(
        doc["error"],
        format!(
            "bp-head@1 no longer proposes neck on scan {b1} in this band from run {run2}; it may have been decided: read the page again"
        ),
        "{doc}"
    );
    let (status, doc) = server.call(
        "POST",
        accept,
        Some(json!({"model": m, "axis": "body_part", "value": "spine", "dataset": "study-a", "seen": [b2]})),
        CURATOR,
    );
    assert_eq!(status, 409, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap_or("")
            .contains("in this band in dataset study-a;"),
        "{doc}"
    );
    assert!(decision_by(&r.home, b1, "cleo@lab").is_none());
    assert!(decision_by(&r.home, b2, "cleo@lab").is_none());
    // within the dataset that holds it, it is accepted
    let done = server.ok(
        "POST",
        accept,
        Some(json!({"model": m, "axis": "body_part", "value": "neck", "dataset": "study-b", "seen": [b1]})),
        CURATOR,
    );
    assert_eq!(done["decided"], 1, "{done}");
    assert_eq!(
        done["filter"],
        json!({"run": null, "dataset": "study-b"}),
        "{done}"
    );
    let done = server.ok(
        "POST",
        accept,
        Some(json!({"model": m, "axis": "body_part", "value": "spine", "run": run1.to_string(), "seen": [a4]})),
        CURATOR,
    );
    assert_eq!(done["decided"], 1, "{done}");
    assert_eq!(
        done["filter"],
        json!({"run": run1, "dataset": null}),
        "{done}"
    );

    // ------------------------------------------------ the campaign
    // of the second run, only its scan
    let campaign = "/api/review/proposals/campaign";
    let made = server.ok(
        "POST",
        campaign,
        Some(json!({"model": m, "axis": "body_part", "name": "second", "run": run2})),
        CURATOR,
    );
    assert_eq!(
        made["filter"],
        json!({"run": run2, "dataset": null}),
        "{made}"
    );
    let asked = |id: i64| -> Vec<i64> {
        let mut reg = nils_registry::home::Home::new(r.home.path())
            .open()
            .unwrap();
        let store = reg.store();
        let sql = format!(
            "SELECT stack_id FROM {} WHERE campaign_id = {id} ORDER BY stack_id",
            store.qualified("campaign_item")
        );
        store
            .query(&sql, &[])
            .unwrap()
            .iter()
            .map(|row| row.int(0).unwrap())
            .collect()
    };
    let second = made["campaign"]["id"].as_i64().unwrap();
    assert_eq!(asked(second), vec![a1], "{made}");
    // of the first run within study-b: b2 and b4, not a5 of the group b4
    // shares with it
    let made = server.ok(
        "POST",
        campaign,
        Some(json!({"model": m, "axis": "body_part", "name": "first-b", "run": run1, "dataset": "study-b"})),
        CURATOR,
    );
    assert_eq!(
        made["filter"],
        json!({"run": run1, "dataset": "study-b"}),
        "{made}"
    );
    let first_b = made["campaign"]["id"].as_i64().unwrap();
    assert_eq!(asked(first_b), sorted(vec![b2, b4]), "{made}");
    assert_eq!(made["suggestions"]["suggestions"], 2, "{made}");
    // and nothing of the first run waits in study-b outside a campaign now
    let (status, doc) = server.call(
        "POST",
        campaign,
        Some(json!({"model": m, "axis": "body_part", "run": run1, "dataset": "study-b"})),
        CURATOR,
    );
    assert_eq!(status, 409, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap_or("")
            .contains(&format!("from run {run1} in dataset study-b")),
        "{doc}"
    );
}

const SCHEMA_BAND_RUN: &str = "nils_proposal_grid_band_run";

#[test]
fn the_band_with_no_value_accepts_each_scan_as_proposed_within_the_filter_only() {
    band_within(None, SCHEMA_BAND_RUN);
}

#[test]
fn the_band_with_no_value_accepts_each_scan_as_proposed_within_the_filter_only_on_postgres_too() {
    on_postgres(SCHEMA_BAND_RUN, band_within);
}

/// The name of the newest job of a kind.
fn newest_job_name(home: &TempDir, kind: &str) -> String {
    let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
    let store = reg.store();
    let sql = format!(
        "SELECT name FROM {} WHERE kind = '{kind}' ORDER BY id DESC",
        store.qualified("job"),
    );
    store.query(&sql, &[]).unwrap()[0]
        .opt_text(0)
        .unwrap()
        .unwrap_or("")
        .to_string()
}

fn band_within(dsn: Option<&str>, schema: &str) {
    let r = two_runs(dsn, schema);
    let server = Server::start(&r.home);
    let [run1, _run2, _run3] = r.run;
    let [a1, _a2, _a3, a4, a5] = r.a;
    let [b1, b2, _b3, b4] = r.b;
    let m = r.model;
    let door = "/api/review/proposals/accept-band";

    // ------------------------------------------------ refusals
    // across every run and dataset a band holds one value
    let (status, doc) = server.call(
        "POST",
        door,
        Some(json!({"model": m, "axis": "body_part", "min": 0.55, "count": 2})),
        CURATOR,
    );
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc["error"].as_str().unwrap_or("").contains(
            "a band is accepted one value at a time, or every value within a run or a dataset"
        ),
        "{doc}"
    );
    // the count the page said is held against every value within the run
    let (status, doc) = server.call(
        "POST",
        door,
        Some(json!({"model": m, "axis": "body_part", "run": run1, "min": 0.55, "count": 3})),
        CURATOR,
    );
    assert_eq!(status, 409, "{doc}");
    assert!(
        doc["error"].as_str().unwrap_or("").contains(&format!(
            "bp-head@1 proposes a value on 2 scans in this band from run {run1} now, not 3: read the page again"
        )),
        "{doc}"
    );

    // ------------------------------------------------ within a run
    // at or above 0.55 the first run holds b1's neck and a4's spine; a1's
    // neck at 0.82 is the second run's
    let queued = server.ok(
        "POST",
        door,
        Some(json!({"model": m, "axis": "body_part", "run": run1, "min": 0.55, "count": 2, "why": "band"})),
        CURATOR,
    );
    let job = queued["job"].as_i64().expect("a job");
    assert_eq!(queued["value"], Value::Null, "{queued}");
    assert_eq!(queued["stacks"], 2, "{queued}");
    assert_eq!(
        queued["values"],
        json!([{"value": "neck", "count": 1}, {"value": "spine", "count": 1}]),
        "{queued}"
    );
    assert_eq!(
        queued["filter"],
        json!({"run": run1, "dataset": null}),
        "{queued}"
    );
    assert_eq!(
        queued["words"],
        format!(
            "accepting 2 scan(s) of bp-head@1 on body_part at or above 0.550 from run {run1}, each as proposed, in cleo@lab's name, queued as job {job}"
        ),
        "{queued}"
    );
    let j = job_over(&server, job);
    assert_eq!(j["state"], "done", "{j}");
    assert_eq!(j["args"]["run"], run1, "{j}");
    assert_eq!(j["args"]["value"], Value::Null, "{j}");
    assert_eq!(
        newest_job_name(&r.home, "accept-band"),
        format!("accept bp-head@1's body_part at or above 0.550 from run {run1} (by cleo@lab)")
    );
    let result = &j["result"];
    assert_eq!(result["decided"], 2, "{result}");
    assert_eq!(
        result["filter"],
        json!({"run": run1, "dataset": null}),
        "{result}"
    );
    assert!(
        result["words"].as_str().unwrap_or("").starts_with(&format!(
            "accepted 2 scan(s) of bp-head@1 on body_part as proposed (1 neck, 1 spine) from run {run1}"
        )),
        "{result}"
    );
    // each scan as its own value, the band and the run in its words
    let (kind, why, value, in_force) = decision_by(&r.home, b1, "cleo@lab").expect("b1's");
    assert_eq!(kind, "person");
    assert_eq!(value.as_deref(), Some("neck"));
    assert_eq!(in_force, 1);
    assert_eq!(
        why,
        format!(
            "accepted bp-head@1's neck at 0.700 (run {run1}); band at or above 0.550 for run {run1}: band"
        )
    );
    let (_, why, value, _) = decision_by(&r.home, a4, "cleo@lab").expect("a4's");
    assert_eq!(value.as_deref(), Some("spine"));
    assert_eq!(
        why,
        format!(
            "accepted bp-head@1's spine at 0.550 (run {run1}); band at or above 0.550 for run {run1}: band"
        )
    );
    // nothing outside the run or below the band was touched
    assert!(decision_by(&r.home, a1, "cleo@lab").is_none());
    assert!(decision_by(&r.home, b2, "cleo@lab").is_none());
    assert!(decision_by(&r.home, a5, "cleo@lab").is_none());

    // ------------------------------------------------ within a dataset
    // at or above 0.8 study-a holds only a1's neck now
    let queued = server.ok(
        "POST",
        door,
        Some(json!({"model": m, "axis": "body_part", "dataset": "study-a", "min": "0.8", "count": "1"})),
        CURATOR,
    );
    let j = job_over(&server, queued["job"].as_i64().unwrap());
    assert_eq!(j["state"], "done", "{j}");
    assert_eq!(
        newest_job_name(&r.home, "accept-band"),
        "accept bp-head@1's body_part at or above 0.800 in dataset study-a (by cleo@lab)"
    );
    let (_, why, value, _) = decision_by(&r.home, a1, "cleo@lab").expect("a1's");
    assert_eq!(value.as_deref(), Some("neck"));
    assert!(
        why.ends_with("; band at or above 0.800 for dataset study-a"),
        "{why}"
    );
    assert!(decision_by(&r.home, b2, "cleo@lab").is_none());
    drop(server);

    // ------------------------------------------------ the keyboard
    // a value is needed only without a run or a dataset
    let (good, _, err) = run(
        &r.home,
        &[
            "review",
            "proposals-accept-band",
            "--model",
            "bp-head@1",
            "--axis",
            "body_part",
            "--count",
            "2",
        ],
        None,
    );
    assert!(!good && err.contains("--value"), "{err}");
    // study-b at or above 0.4: b2's spine and b4's chest, each its own
    let out = ok(
        &r.home,
        &[
            "review",
            "proposals-accept-band",
            "--model",
            "bp-head@1",
            "--axis",
            "body_part",
            "--dataset",
            "study-b",
            "--min",
            "0.4",
            "--count",
            "2",
            "--pack-dir",
            packs().to_str().unwrap(),
            "--json",
        ],
        None,
    );
    let doc: Value = serde_json::from_str(out.lines().next().unwrap_or("").trim()).unwrap();
    assert_eq!(doc["state"], "done", "{doc}");
    assert_eq!(doc["decided"], 2, "{doc}");
    assert_eq!(doc["filter"]["dataset"], "study-b", "{doc}");
    assert_eq!(newest_value(&r.home, b2).as_deref(), Some("spine"));
    assert_eq!(newest_value(&r.home, b4).as_deref(), Some("chest"));
    // a5 is study-a's
    assert_eq!(newest_value(&r.home, a5), None);
}

/// The value of the newest decision on a stack's body part, whoever
/// wrote it.
fn newest_value(home: &TempDir, stack: i64) -> Option<String> {
    let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
    let store = reg.store();
    let sql = format!(
        "SELECT value FROM {} WHERE scope = 'stack' AND ref = '{stack}' AND axis = 'body_part' ORDER BY id DESC",
        store.qualified("decision"),
    );
    store
        .query(&sql, &[])
        .unwrap()
        .first()
        .and_then(|r| r.opt_text(0).unwrap().map(str::to_string))
}

const SCHEMA_COMMIT_RUN: &str = "nils_proposal_grid_commit_run";

#[test]
fn the_commit_by_run_commits_only_that_run_s_staged_items() {
    commit_by_run(None, SCHEMA_COMMIT_RUN);
}

#[test]
fn the_commit_by_run_commits_only_that_run_s_staged_items_on_postgres_too() {
    on_postgres(SCHEMA_COMMIT_RUN, commit_by_run);
}

/// The status of a run's own `body_part` group of a value.
fn group_status(home: &TempDir, run: i64, value: &str) -> String {
    let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
    let store = reg.store();
    let sql = format!(
        "SELECT status FROM {} WHERE group_key LIKE 'run:{run}|body_part:model|{value}|%' ORDER BY id",
        store.qualified("review_item"),
    );
    store.query(&sql, &[]).unwrap()[0]
        .text(0)
        .unwrap()
        .to_string()
}

/// Whether a stack's body part is decided in force on its own.
fn in_force_on(home: &TempDir, stack: i64) -> bool {
    let mut reg = nils_registry::home::Home::new(home.path()).open().unwrap();
    let store = reg.store();
    let sql = format!(
        "SELECT COUNT(*) FROM {} WHERE scope = 'stack' AND ref = '{stack}' AND axis = 'body_part' \
         AND committed_at IS NOT NULL AND withdrawn_at IS NULL",
        store.qualified("decision"),
    );
    store.query(&sql, &[]).unwrap()[0].int(0).unwrap() > 0
}

fn commit_by_run(dsn: Option<&str>, schema: &str) {
    let r = two_runs(dsn, schema);
    let server = Server::start(&r.home);
    let [run1, run2, _run3] = r.run;
    let [_a1, _a2, a3, _a4, _a5] = r.a;
    let [_b1, _b2, b3, _b4] = r.b;
    let m = r.model;
    let commit = "/api/decisions/commit";

    // the second run's brain, a2, and nothing of the first run's
    let done = server.ok(
        "POST",
        commit,
        Some(json!({"model": m, "axis": "body_part", "run": run2})),
        CURATOR,
    );
    assert_eq!(done["committed"].as_array().unwrap().len(), 1, "{done}");
    assert_eq!(done["left"], 1, "{done}");
    assert_eq!(
        done["filter"],
        json!({"run": run2, "dataset": null}),
        "{done}"
    );
    assert_eq!(group_status(&r.home, run2, "brain"), "accepted");
    assert_eq!(group_status(&r.home, run1, "brain"), "staged");
    let standing = server.ok("GET", "/api/review/proposals", None, CURATOR);
    let runs = standing["by_run"].as_array().unwrap();
    assert_eq!(runs[0]["run"], run2, "{standing}");
    assert_eq!(runs[0]["staged"], 0, "{standing}");
    assert_eq!(runs[1]["staged"], 2, "{standing}");
    // the first run's within study-a: a3, split from the group, which stays
    // staged for b3 (the second run's proposals moved the registry on since
    // the first run's were staged, so the commit says it goes on anyway)
    let done = server.ok(
        "POST",
        commit,
        Some(json!({
            "model": m, "axis": "body_part", "run": run1, "dataset": "study-a", "anyway": true
        })),
        CURATOR,
    );
    assert_eq!(done["committed"].as_array().unwrap().len(), 1, "{done}");
    assert_eq!(done["split"].as_array().unwrap().len(), 1, "{done}");
    assert_eq!(
        done["filter"],
        json!({"run": run1, "dataset": "study-a"}),
        "{done}"
    );
    assert!(in_force_on(&r.home, a3));
    assert!(!in_force_on(&r.home, b3));
    assert_eq!(group_status(&r.home, run1, "brain"), "staged");
    drop(server);
    // the keyboard commits the rest of the first run's
    let out = ok(
        &r.home,
        &[
            "review",
            "commit",
            "--run",
            &run1.to_string(),
            "--anyway",
            "--no-wait",
            "--pack-dir",
            packs().to_str().unwrap(),
        ],
        None,
    );
    assert!(out.contains("committed 1 decision(s)"), "{out}");
    assert_eq!(group_status(&r.home, run1, "brain"), "accepted");
}
