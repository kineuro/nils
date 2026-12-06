// SPDX-License-Identifier: AGPL-3.0-only

//! Wave 4b §12.2, slice 9: the ask doors of `nils serve` over a synthetic
//! registry, driven as a second process would drive them: the
//! capabilities carry the caps, the schema digest and the epoch; a run
//! leaves a handle and its first page; a capped run is flagged truncated
//! and has no hash; the affordances answer; a document is addressed by
//! handle; a token with no role gets 403; the job path queues `ask run`
//! and a worker runs it under the queued principal.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use nils_dicom::synth::TempDir;

fn nils() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nils"))
}

fn packs() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs")
}

fn fixtures() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../nils-ask/fixtures")
}

fn run(home: &TempDir, args: &[&str], stdin: Option<&str>) -> String {
    let mut cmd = nils();
    cmd.arg("--registry")
        .arg(home.path())
        .args(args)
        .env("USER", "anna")
        .env("HOSTNAME", "ward-3")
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
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// A synthetic registry with its sessions built: the yardstick's world.
fn synthetic() -> TempDir {
    let home = TempDir::new("ask-serve-home");
    run(&home, &["key", "add", "k"], Some("an ask serve test key\n"));
    run(&home, &["init", "--key", "k"], None);
    run(&home, &["synth", "--seed", "11", "--subjects", "48"], None);
    run(&home, &["session", "rebuild"], None);
    home
}

struct Server {
    child: Child,
    port: u16,
}

/// The server goes when the test is done with it, whether the test
/// passed, failed or never stopped it: `--requests` ends a server only
/// when the count is right, and one nobody stops outlives the run.
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(home: &TempDir, requests: usize, extra: &[&str]) -> Server {
        Server::start_with_workers(home, 2, requests, extra)
    }

    /// [`Server::start`] with this many handler threads. One, where a test
    /// needs the thread that took a request to be the one that takes the
    /// next, with the state it kept.
    fn start_with_workers(
        home: &TempDir,
        workers: usize,
        requests: usize,
        extra: &[&str],
    ) -> Server {
        let mut cmd = nils();
        cmd.arg("--registry")
            .arg(home.path())
            .args(["serve", "--bind", "127.0.0.1:0", "--workers"])
            .arg(workers.to_string())
            .arg("--requests")
            .arg(requests.to_string())
            .args(["--pack-dir", packs().to_str().unwrap()])
            .args(extra)
            .env("USER", "anna")
            .env("HOSTNAME", "ward-3")
            .stdout(Stdio::piped())
            // Never the test's own stderr: a server that outlives a
            // panic would hold the pipe open and hang the whole run.
            .stderr(Stdio::null());
        let child = cmd.spawn().unwrap();
        // held from here, so that a panic below kills it too
        let mut held = Server { child, port: 0 };
        let stdout = held.child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let first = lines.next().unwrap().unwrap();
        let addr = first.split_whitespace().nth(2).unwrap();
        held.port = addr.rsplit(':').next().unwrap().parse().unwrap();
        held
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        token: Option<&str>,
    ) -> (u16, serde_json::Value) {
        self.request_with(method, path, body, token, &[])
    }

    fn request_with(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        token: Option<&str>,
        headers: &[(&str, &str)],
    ) -> (u16, serde_json::Value) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let body = body.unwrap_or("");
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
        if !body.is_empty() {
            head.push_str("Content-Type: application/json\r\n");
        }
        if let Some(t) = token {
            head.push_str(&format!("Authorization: Bearer {t}\r\n"));
        }
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
        let status: u16 = headers
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let json =
            serde_json::from_str(body).unwrap_or(serde_json::Value::String(body.to_string()));
        (status, json)
    }

    /// The server exits on its own once it has served the count the test
    /// started it with; a count that is wrong must fail fast, never hang.
    fn finish(mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            match self.child.try_wait().unwrap() {
                Some(status) => {
                    assert!(status.success(), "nils serve exited {status}");
                    return;
                }
                None if std::time::Instant::now() > deadline => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    panic!(
                        "nils serve still waiting for requests after 20 s: the test's request count is wrong"
                    );
                }
                None => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
    }
}

fn yardstick() -> serde_json::Value {
    let text = std::fs::read_to_string(fixtures().join("yardstick.ask.yml")).unwrap();
    let ask = nils_ask::parse(&text).unwrap();
    serde_json::to_value(ask).unwrap()
}

fn body(v: serde_json::Value) -> String {
    v.to_string()
}

#[test]
fn the_ask_doors_run_a_document_to_a_handle_and_its_affordances_answer() {
    let home = synthetic();
    let server = Server::start(&home, 23, &[]);
    // the capabilities carry the ask block and the contract version
    let (status, caps) = server.request("GET", "/api/capabilities", None, None);
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["contracts"]["openapi"], "7");
    // the synthetic marker: `nils synth` set it, a desk shows a banner on it
    assert_eq!(caps["registry"]["synthetic"], "nils-synth", "{caps}");
    let ask = &caps["ask"];
    assert_eq!(ask["caps"]["sync_max_rows"], 5000, "{ask}");
    assert_eq!(ask["move_kinds_cap"], 30);
    assert!(ask["schema_digest"].is_string(), "{ask}");
    assert!(ask["ask_schema_digest"].is_string());
    let epoch = ask["epoch"].as_i64().unwrap();
    let doors: Vec<&str> = caps["doors"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d.as_str())
        .collect();
    assert!(
        doors.contains(&"POST /api/ask/run") && doors.contains(&"POST /api/sessions/rebuild"),
        "{doors:?}"
    );
    // every door in the contract
    let version = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../contracts/openapi/VERSION"),
    )
    .unwrap();
    let contract = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../../contracts/openapi/v{}/openapi.yaml",
        version.trim()
    )))
    .unwrap();
    for door in &doors {
        let path = door.split_whitespace().nth(1).unwrap();
        assert!(
            contract.contains(&format!("  {path}:")),
            "{door} is not in the contract"
        );
    }
    // the schema and the catalog
    let (status, schema) = server.request("GET", "/api/ask/schema", None, None);
    assert_eq!(status, 200);
    assert_eq!(
        schema["digest"],
        ask["ask_schema_digest"],
        "the schema door answered {} bytes: {}",
        schema.to_string().len(),
        schema.to_string().chars().take(300).collect::<String>()
    );
    let (status, catalog) = server.request("GET", "/api/ask/catalog", None, None);
    assert_eq!(status, 200, "{catalog}");
    assert_eq!(catalog["move_kinds_cap"], 30);
    let (status, page) = server.request("GET", "/api/ask/catalog/stack", None, None);
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["level"], "stack");
    let (status, _) = server.request("GET", "/api/ask/catalog/nowhere", None, None);
    assert_eq!(status, 404);
    // validate: a good document and a bad one
    let doc = yardstick();
    let (status, v) = server.request(
        "POST",
        "/api/ask/validate",
        Some(&body(serde_json::json!({"document": doc}))),
        None,
    );
    assert_eq!(status, 200, "{v}");
    assert!(v["hash"].is_string());
    let (status, bad) = server.request(
        "POST",
        "/api/ask/validate",
        Some(r#"{"document": {"ast_version": 1, "sets": {"a": {"grain": "subject", "from": "nowhere"}}, "out": {"set": "a", "level": "count"}}}"#),
        None,
    );
    assert_eq!(status, 400, "{bad}");
    assert_eq!(bad["issues"][0]["code"], "unknown_set", "{bad}");
    // run: a handle and its first page
    let (status, ran) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(
            serde_json::json!({"document": doc, "name": "converters", "keep": true}),
        )),
        None,
    );
    assert_eq!(status, 200, "{ran}");
    assert_eq!(ran["row_count"], 14, "{ran}");
    assert_eq!(ran["truncated"], false);
    assert!(ran["content_hash"].is_string());
    assert_eq!(ran["rows"].as_array().unwrap().len(), 14);
    assert_eq!(ran["kept"].as_array().unwrap().len(), 3, "{ran}");
    let handle = ran["handle"].as_i64().unwrap();
    let (status, h) = server.request("GET", &format!("/api/ask/handles/{handle}"), None, None);
    assert_eq!(status, 200, "{h}");
    assert_eq!(h["name"], "converters");
    assert_eq!(h["pages"], 1);
    // the name is taken: refused in words, never as the store's constraint
    // (lab 26, defect 18)
    let (status, taken) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(
            serde_json::json!({"document": doc, "name": "converters", "keep": true, "fresh": true}),
        )),
        None,
    );
    assert_eq!(status, 409, "{taken}");
    assert!(
        taken["error"]
            .as_str()
            .unwrap()
            .starts_with("a kept handle named converters exists"),
        "{taken}"
    );
    assert!(!taken.to_string().contains("UNIQUE"), "{taken}");
    // Wave 4c §7.4: the list door names the handle newest first with what
    // the result surface reads, and the policy table carries the door.
    let (status, list) = server.request("GET", "/api/ask/handles?limit=5", None, None);
    assert_eq!(status, 200, "{list}");
    // the run kept three child sets after the answer: newest first
    assert_eq!(list["count"], 4, "{list}");
    let ids: Vec<i64> = list["handles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["id"].as_i64().unwrap())
        .collect();
    assert!(ids.windows(2).all(|w| w[0] > w[1]), "{ids:?}");
    let first = list["handles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == handle)
        .unwrap();
    assert_eq!(first["name"], "converters");
    assert_eq!(first["row_count"], 14);
    assert_eq!(first["kept"], true);
    assert_eq!(first["truncated"], false);
    assert!(first["ask_hash"].is_string(), "{first}");
    assert_eq!(
        first["columns"].as_array().unwrap().len(),
        h["columns"].as_array().unwrap().len()
    );
    let (status, caps) = server.request("GET", "/api/capabilities", None, None);
    assert_eq!(status, 200);
    assert!(
        caps["ask"]["doors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d == "GET /api/ask/handles"),
        "{}",
        caps["ask"]["doors"]
    );
    let (status, rows) = server.request(
        "GET",
        &format!("/api/ask/handles/{handle}/rows?page=0"),
        None,
        None,
    );
    assert_eq!(status, 200, "{rows}");
    assert_eq!(rows["rows"].as_array().unwrap().len(), 14);
    let (status, _) = server.request(
        "GET",
        &format!("/api/ask/handles/{handle}/rows?page=7"),
        None,
        None,
    );
    assert_eq!(status, 404);
    // explain, describe, preview, diagnose
    let (status, ex) = server.request(
        "POST",
        "/api/ask/explain",
        Some(&body(serde_json::json!({"document": doc}))),
        None,
    );
    assert_eq!(status, 200, "{ex}");
    assert!(ex["sqlite"].as_str().unwrap().contains("WITH s_"));
    assert!(ex["postgres"].as_str().unwrap().contains("$1"));
    let (status, d) = server.request(
        "POST",
        "/api/ask/describe",
        Some(&body(serde_json::json!({"document": doc}))),
        None,
    );
    assert_eq!(status, 200, "{d}");
    assert!(d["sets"].as_array().unwrap().len() >= 8);
    let (status, p) = server.request(
        "POST",
        "/api/ask/preview",
        Some(&body(serde_json::json!({"document": doc, "rows": 3}))),
        None,
    );
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["rows"].as_array().unwrap().len(), 3);
    let (status, dg) = server.request(
        "POST",
        "/api/ask/diagnose",
        Some(&body(serde_json::json!({"document": doc}))),
        None,
    );
    assert_eq!(status, 200, "{dg}");
    assert_eq!(dg["valid"], true);
    assert!(dg["funnel"].as_array().unwrap().len() > 10, "{dg}");
    // a document by handle, options and apply
    let (status, posted) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(serde_json::json!({"document": doc}))),
        None,
    );
    assert_eq!(status, 200, "{posted}");
    let document = posted["document"].as_i64().unwrap();
    let (status, fetched) =
        server.request("GET", &format!("/api/ask/documents/{document}"), None, None);
    assert_eq!(status, 200);
    assert_eq!(fetched["ask"]["out"]["set"], "answer");
    let (status, opts) = server.request(
        "POST",
        "/api/ask/options",
        Some(&body(
            serde_json::json!({"document_id": document, "set": "good"}),
        )),
        None,
    );
    assert_eq!(status, 200, "{opts}");
    let window = opts["moves"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["kind"] == "set_window")
        .unwrap();
    let (status, applied) = server.request(
        "POST",
        "/api/ask/apply",
        Some(&body(serde_json::json!({
            "document_id": document, "epoch": epoch, "token": opts["token"], "set": "good",
            "moves": [{"move_id": window["id"], "args": {"relation": "near:edss", "preset": "3 months"}}]
        }))),
        None,
    );
    assert_eq!(status, 200, "{applied}");
    assert_ne!(applied["document"], posted["document"]);
    assert_eq!(applied["changed"][0][0], "good");
    let (status, stale) = server.request(
        "POST",
        "/api/ask/apply",
        Some(&body(serde_json::json!({
            "document_id": applied["document"], "epoch": epoch, "token": opts["token"], "set": "good",
            "moves": [{"move_id": window["id"], "args": {"relation": "near:edss", "preset": "3 months"}}]
        }))),
        None,
    );
    assert_eq!(status, 409, "{stale}");
    assert_eq!(stale["error"], "stale_options");
    server.finish();
}

#[test]
fn a_capped_run_is_truncated_and_a_token_with_no_grant_is_refused() {
    let home = synthetic();
    let server = Server::start(
        &home,
        4,
        &[
            "--ask-caps",
            r#"{"sync_max_rows": 3}"#,
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=lou@lab:reader",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
            "--token",
            "a-roleless-token-of-len=nobody@lab:",
        ],
    );
    let reader = Some("a-reader-token-of-length");
    let (status, caps) = server.request("GET", "/api/capabilities", None, reader);
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["roles"], serde_json::json!(["reader"]));
    assert_eq!(
        caps["grants"],
        serde_json::json!(["data:see", "query:see", "query:work"])
    );
    assert_eq!(caps["detail"], "plain");
    assert_eq!(caps["ask"]["caps"]["sync_max_rows"], 3);
    // the cap: rows cut, flagged, no hash; a capped handle may be paged and read
    let (status, ran) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(serde_json::json!({"document": yardstick()}))),
        reader,
    );
    assert_eq!(status, 200, "{ran}");
    assert_eq!(ran["truncated"], true, "{ran}");
    assert!(ran["content_hash"].is_null(), "{ran}");
    assert_eq!(ran["row_count"], 3);
    // the promotion of a truncated handle is refused before it is queued? No: the
    // job refuses it; the door needs data:work (record 26 section 9)
    let handle = ran["handle"].as_i64().unwrap();
    let (status, doc) = server.request(
        "POST",
        &format!("/api/ask/handles/{handle}/promote"),
        Some(r#"{"cohort": "converters", "create": true}"#),
        reader,
    );
    assert_eq!(status, 403, "{doc}");
    assert!(doc["error"].as_str().unwrap().contains("data:work"));
    // a token with no grant is refused at every door, and says so
    let (status, doc) = server.request(
        "GET",
        "/api/capabilities",
        None,
        Some("a-roleless-token-of-len"),
    );
    assert_eq!(status, 403, "{doc}");
    assert!(doc["error"].as_str().unwrap().contains("no grant"), "{doc}");
    server.finish();
}

#[test]
fn the_job_path_queues_an_ask_run_and_a_worker_runs_it() {
    let home = synthetic();
    let server = Server::start(
        &home,
        3,
        &[
            "--auth",
            "token",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
    );
    let ops = Some("an-operator-token-of-len");
    let (status, queued) = server.request(
        "POST",
        "/api/ask/jobs",
        Some(&body(
            serde_json::json!({"document": yardstick(), "name": "queued-converters"}),
        )),
        ops,
    );
    assert_eq!(status, 202, "{queued}");
    let job = queued["job"].as_i64().unwrap();
    let document = queued["document"].as_i64().unwrap();
    let (status, shown) = server.request("GET", &format!("/api/jobs/{job}"), None, ops);
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["state"], "queued");
    let (status, fetched) =
        server.request("GET", &format!("/api/ask/documents/{document}"), None, ops);
    assert_eq!(status, 200, "{fetched}");
    server.finish();
    // a worker runs it under the queued principal
    let out = run(&home, &["jobs", "work", "--once"], None);
    assert!(out.contains("ask run"), "{out}");
    let listed = run(&home, &["jobs", "list", "--all", "--json"], None);
    assert!(listed.contains("done"), "{listed}");
    // the handle it left is named and complete
    let shown = run(
        &home,
        &[
            "ask",
            "run",
            "--file",
            fixtures().join("gold-c.ask.yml").to_str().unwrap(),
            "--pack-dir",
            packs().to_str().unwrap(),
            "--json",
        ],
        None,
    );
    let v: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(v["truncated"], false, "{v}");
    assert!(v["handle"].as_i64().unwrap() > 0);
}

/// A subject grain document that projects an identifier: what only an
/// operator may run, on either path.
fn identified(name: &str) -> serde_json::Value {
    serde_json::json!({
        "ast_version": 1,
        "name": name,
        "scheme": "default",
        "params": {"cohorts": {"type": "list", "value": ["ms-cohort-a", "ms-cohort-b"]}},
        "sets": {
            "scope": {"grain": "cohort", "where": [["in", {}, ["field", {}, "name"], ["param", {}, "cohorts"]]]},
            "people": {"grain": "subject", "of": "scope"}
        },
        "keep": ["people"],
        "out": {"set": "people", "level": "record", "identifiers": ["patient-id"]}
    })
}

/// The same population at record level with no identifier: a reader may
/// run it, and gets the columns the reader's scope reaches.
fn plain(name: &str) -> serde_json::Value {
    let mut d = identified(name);
    d["out"] = serde_json::json!({"set": "people", "level": "record"});
    d
}

/// Wave 4c §6.1, gate fixture 2: the job path refuses what the synchronous
/// door refuses, the job carries the caller's detail, and the worker runs it
/// under that detail and records what it produced on the row.
#[test]
fn a_queued_job_runs_under_the_detail_the_door_recorded() {
    let home = synthetic();
    let server = Server::start(
        &home,
        4,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
    );
    let reader = Some("a-reader-token-of-length");
    let ops = Some("an-operator-token-of-len");
    // a reader queuing identifiers is refused before anything is queued
    let (status, refused) = server.request(
        "POST",
        "/api/ask/jobs",
        Some(&body(
            serde_json::json!({"document": identified("reader-idents")}),
        )),
        reader,
    );
    assert_eq!(status, 403, "{refused}");
    // a reader queuing a plain document is accepted, and the row records the detail
    let (status, queued) = server.request(
        "POST",
        "/api/ask/jobs",
        Some(&body(
            serde_json::json!({"document": plain("reader-plain"), "name": "reader-plain"}),
        )),
        reader,
    );
    assert_eq!(status, 202, "{queued}");
    let reader_job = queued["job"].as_i64().unwrap();
    let (status, shown) = server.request("GET", &format!("/api/jobs/{reader_job}"), None, ops);
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["args"]["detail"], "plain", "{shown}");
    assert_eq!(shown["args"]["may_project_raw"], false);
    let argv: Vec<String> = serde_json::from_value(shown["args"]["argv"].clone()).unwrap();
    // an operator queuing identifiers is accepted
    let (status, queued) = server.request(
        "POST",
        "/api/ask/jobs",
        Some(&body(
            serde_json::json!({"document": identified("ops-idents"), "name": "ops-idents"}),
        )),
        ops,
    );
    assert_eq!(status, 202, "{queued}");
    let ops_job = queued["job"].as_i64().unwrap();
    server.finish();
    // the worker runs both, each under its own detail
    run(&home, &["jobs", "work", "--once"], None);
    run(&home, &["jobs", "work", "--once"], None);
    let listed = run(&home, &["jobs", "list", "--all", "--json"], None);
    let jobs: serde_json::Value = serde_json::from_str(&listed).unwrap();
    let job = |id: i64| -> serde_json::Value {
        jobs.as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("no job {id} in {listed}"))
    };
    let r = job(reader_job);
    assert_eq!(r["state"], "done", "{r}");
    assert!(r["result"]["handle"].as_i64().unwrap() > 0, "{r}");
    assert_eq!(
        r["args"]["detail"], "plain",
        "the detail survives the claim: {r}"
    );
    let o = job(ops_job);
    assert_eq!(o["state"], "done", "{o}");
    assert!(o["result"]["handle"].as_i64().unwrap() > 0, "{o}");
    // the reader's handle carries no class; the operator's carries both
    let reader_handle = r["result"]["handle"].as_i64().unwrap();
    let ops_handle = o["result"]["handle"].as_i64().unwrap();
    let shown = run(
        &home,
        &[
            "ask",
            "handles",
            "show",
            "--handle",
            &reader_handle.to_string(),
            "--json",
        ],
        None,
    );
    let h: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(h["suppression"]["classes"], serde_json::json!([]), "{h}");
    let shown = run(
        &home,
        &[
            "ask",
            "handles",
            "show",
            "--handle",
            &ops_handle.to_string(),
            "--json",
        ],
        None,
    );
    let h: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(
        h["suppression"]["classes"],
        serde_json::json!(["quasi_identifying", "sensitive"]),
        "{h}"
    );
    // a job that recorded no detail, as a door queued one before grants,
    // runs as plain and never with the worker's own reach; a job queued at
    // the keyboard keeps the keyboard's
    let again = |name: &str| -> Vec<String> {
        let mut out = argv.clone();
        if let Some(i) = out.iter().position(|a| a == "--name") {
            out[i + 1] = name.to_string();
        }
        out
    };
    let mut store = nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap();
    let bare =
        nils_registry::job::enqueue(&mut store, &again("bare"), Some("bare"), Some("ops@lab"))
            .unwrap();
    drop(store);
    run(&home, &["jobs", "work", "--once"], None);
    let local = again("local");
    let mut enqueue = vec!["jobs", "enqueue", "--name", "local", "--"];
    enqueue.extend(local.iter().map(String::as_str));
    run(&home, &enqueue, None);
    run(&home, &["jobs", "work", "--once"], None);
    let listed = run(&home, &["jobs", "list", "--all", "--json"], None);
    let jobs: serde_json::Value = serde_json::from_str(&listed).unwrap();
    let classes = |pick: &dyn Fn(&serde_json::Value) -> bool| -> serde_json::Value {
        let job = jobs
            .as_array()
            .unwrap()
            .iter()
            .find(|j| pick(j))
            .cloned()
            .unwrap_or_else(|| panic!("{listed}"));
        assert_eq!(job["state"], "done", "{job}");
        let handle = job["result"]["handle"].as_i64().unwrap();
        let shown = run(
            &home,
            &[
                "ask",
                "handles",
                "show",
                "--handle",
                &handle.to_string(),
                "--json",
            ],
            None,
        );
        serde_json::from_str::<serde_json::Value>(&shown).unwrap()["suppression"]["classes"].clone()
    };
    assert_eq!(classes(&|j| j["id"] == bare), serde_json::json!([]));
    assert_eq!(
        classes(&|j| j["name"] == "local" && j["args"]["detail"] == "sensitive"),
        serde_json::json!(["quasi_identifying", "sensitive"])
    );
}

/// Wave 4c §6.1, gate fixture 3: a handle is read within the caller's own
/// scope, whoever produced it, and every page read is audited.
#[test]
fn a_handle_is_read_within_the_callers_scope_and_every_page_is_audited() {
    let home = synthetic();
    let server = Server::start(
        &home,
        8,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
    );
    let reader = Some("a-reader-token-of-length");
    let ops = Some("an-operator-token-of-len");
    let (status, ran) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(
            serde_json::json!({"document": plain("ops-rows"), "name": "ops-rows"}),
        )),
        ops,
    );
    assert_eq!(status, 200, "{ran}");
    let ops_handle = ran["handle"].as_i64().unwrap();
    // a reader is refused the operator's handle and its rows
    let (status, refused) = server.request(
        "GET",
        &format!("/api/ask/handles/{ops_handle}"),
        None,
        reader,
    );
    assert_eq!(status, 403, "{refused}");
    let (status, refused) = server.request(
        "GET",
        &format!("/api/ask/handles/{ops_handle}/rows?page=0"),
        None,
        reader,
    );
    assert_eq!(status, 403, "{refused}");
    // the operator pages it, and the page read is audited with its purpose
    let (status, page) = server.request(
        "GET",
        &format!("/api/ask/handles/{ops_handle}/rows?page=0&purpose=a%20look"),
        None,
        ops,
    );
    assert_eq!(status, 200, "{page}");
    let (status, shown) =
        server.request("GET", &format!("/api/ask/handles/{ops_handle}"), None, ops);
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["reads"], 1, "{shown}");
    // a reader's own run leaves a handle a reader may read
    let (status, ran) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(
            serde_json::json!({"document": plain("reader-rows"), "name": "reader-rows"}),
        )),
        reader,
    );
    assert_eq!(status, 200, "{ran}");
    let reader_handle = ran["handle"].as_i64().unwrap();
    let (status, page) = server.request(
        "GET",
        &format!("/api/ask/handles/{reader_handle}/rows?page=0"),
        None,
        reader,
    );
    assert_eq!(status, 200, "{page}");
    let (status, shown) = server.request(
        "GET",
        &format!("/api/ask/handles/{reader_handle}"),
        None,
        reader,
    );
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["reads"], 1, "{shown}");
    server.finish();
    // an export from the command line is a read too
    run(
        &home,
        &[
            "ask",
            "handles",
            "export",
            "--handle",
            &reader_handle.to_string(),
        ],
        None,
    );
    let shown = run(
        &home,
        &[
            "ask",
            "handles",
            "show",
            "--handle",
            &reader_handle.to_string(),
            "--json",
        ],
        None,
    );
    let h: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(h["reads"], 2, "{h}");
}

/// Wave 4c §6.1, gate fixture 6: the event stream needs a grant and is
/// capped, so open streams cannot wedge the other doors.
#[test]
fn event_streams_need_a_grant_and_are_capped() {
    let home = synthetic();
    let server = Server::start(
        &home,
        4,
        &[
            "--event-streams",
            "1",
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "a-roleless-token-of-len=guest@lab:",
        ],
    );
    let reader = Some("a-reader-token-of-length");
    let (status, refused) =
        server.request("GET", "/api/events", None, Some("a-roleless-token-of-len"));
    assert_eq!(status, 403, "{refused}");
    // one stream held open
    let mut held = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    held.write_all(
        b"GET /api/events HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer a-reader-token-of-length\r\n\r\n",
    )
    .unwrap();
    let mut first = [0u8; 64];
    let n = held.read(&mut first).unwrap();
    assert!(n > 0);
    // the second is refused with a typed reason, and the other doors answer
    let (status, refused) = server.request("GET", "/api/events", None, reader);
    assert_eq!(status, 503, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .starts_with("event_streams_full"),
        "{refused}"
    );
    let (status, caps) = server.request("GET", "/api/capabilities", None, reader);
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["event_streams"], 1, "{caps}");
    drop(held);
    server.finish();
}

/// Wave 4c §5.5, gate fixture 7: a ceiling only narrows a caller, and the
/// actor is recorded on what the call touched: the handle, the queued job,
/// the audit row, the handle a worker later writes.
#[test]
fn a_ceiling_only_narrows_and_the_actor_is_recorded_on_what_it_touches() {
    let home = synthetic();
    let server = Server::start(
        &home,
        11,
        &[
            "--auth",
            "token",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
            "--token",
            "an-admin-token-of-length=chief@lab:admin",
        ],
    );
    let ops = Some("an-operator-token-of-len");
    let admin = Some("an-admin-token-of-length");
    let actor = r#"{"kind":"agent","name":"ask-help","model":"qwen-27b","version":"1","conversation":"c1"}"#;
    let acting: &[(&str, &str)] = &[("X-Nils-Ceiling", "reviewer"), ("X-Nils-Actor", actor)];
    // the ceiling narrows the operator and is written into the actor
    let (status, caps) = server.request_with("GET", "/api/capabilities", None, ops, acting);
    assert_eq!(status, 200, "{caps}");
    assert_eq!(
        caps["roles"],
        serde_json::json!(["reader", "reviewer"]),
        "{caps}"
    );
    assert_eq!(
        caps["grants"],
        serde_json::json!([
            "data:see",
            "models:see",
            "pipelines:see",
            "query:see",
            "query:work",
            "review:see",
            "review:work"
        ]),
        "{caps}"
    );
    assert_eq!(caps["detail"], "quasi", "{caps}");
    assert_eq!(caps["actor"]["name"], "ask-help", "{caps}");
    assert_eq!(caps["actor"]["ceiling"], "reviewer", "{caps}");
    // a ceiling that is not a ladder name is refused, not ignored
    let (status, doc) = server.request_with(
        "GET",
        "/api/capabilities",
        None,
        ops,
        &[("X-Nils-Ceiling", "chief")],
    );
    assert_eq!(status, 400, "{doc}");
    // a run under the actor leaves a handle that names it
    let (status, ran) = server.request_with(
        "POST",
        "/api/ask/run",
        Some(&body(
            serde_json::json!({"document": plain("acted"), "name": "acted"}),
        )),
        ops,
        acting,
    );
    assert_eq!(status, 200, "{ran}");
    let acted_handle = ran["handle"].as_i64().unwrap();
    let (status, shown) = server.request(
        "GET",
        &format!("/api/ask/handles/{acted_handle}"),
        None,
        ops,
    );
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["actor"]["name"], "ask-help", "{shown}");
    assert_eq!(shown["actor"]["ceiling"], "reviewer", "{shown}");
    // the ceiling holds at an operator door
    let (status, refused) = server.request_with(
        "POST",
        &format!("/api/ask/handles/{acted_handle}/promote"),
        Some(r#"{"cohort": "ms-cohort-a"}"#),
        ops,
        acting,
    );
    assert_eq!(status, 403, "{refused}");
    // a person alone is recorded as absent, never as nothing
    let (status, ran) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(
            serde_json::json!({"document": plain("alone"), "name": "alone"}),
        )),
        ops,
    );
    assert_eq!(status, 200, "{ran}");
    let alone = ran["handle"].as_i64().unwrap();
    let (status, shown) = server.request("GET", &format!("/api/ask/handles/{alone}"), None, ops);
    assert_eq!(status, 200, "{shown}");
    assert_eq!(
        shown["actor"],
        serde_json::json!({"kind": "absent"}),
        "{shown}"
    );
    // a queued job carries the actor to the worker
    let (status, queued) = server.request_with(
        "POST",
        "/api/ask/jobs",
        Some(&body(
            serde_json::json!({"document": plain("acted-job"), "name": "acted-job"}),
        )),
        ops,
        acting,
    );
    assert_eq!(status, 202, "{queued}");
    let job = queued["job"].as_i64().unwrap();
    let (status, shown) = server.request("GET", &format!("/api/jobs/{job}"), None, ops);
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["args"]["actor"]["name"], "ask-help", "{shown}");
    assert_eq!(shown["args"]["detail"], "quasi", "{shown}");
    // a saved selection writes an audit row that names the actor
    let (status, saved) = server.request_with(
        "PUT",
        "/api/ask/selections/acted-selection",
        Some(&body(
            serde_json::json!({"document": plain("acted-selection"), "note": "by the helper"}),
        )),
        ops,
        acting,
    );
    assert!(status == 200 || status == 201, "{status} {saved}");
    let (status, audit) = server.request("GET", "/api/audit?limit=5", None, admin);
    assert_eq!(status, 200, "{audit}");
    let rows = audit
        .as_array()
        .cloned()
        .unwrap_or_else(|| audit["rows"].as_array().cloned().unwrap_or_default());
    assert!(
        rows.iter()
            .any(|r| r["actor"]["name"] == "ask-help" && r["actor"]["ceiling"] == "reviewer"),
        "{audit}"
    );
    server.finish();
    // the worker runs the queued job under the actor it carried
    run(&home, &["jobs", "work", "--once"], None);
    let listed = run(&home, &["jobs", "list", "--all", "--json"], None);
    let jobs: serde_json::Value = serde_json::from_str(&listed).unwrap();
    let done = jobs
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == job)
        .cloned()
        .unwrap();
    assert_eq!(done["state"], "done", "{done}");
    let handle = done["result"]["handle"].as_i64().unwrap();
    let shown = run(
        &home,
        &[
            "ask",
            "handles",
            "show",
            "--handle",
            &handle.to_string(),
            "--json",
        ],
        None,
    );
    let h: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(h["actor"]["name"], "ask-help", "{h}");
}

/// Wave 4c §6.3, gate fixture 4: two identical calls under one key produce
/// one handle and one answer, the second saying so; the same key with a
/// different body is refused; a job is queued once.
#[test]
fn an_idempotency_key_makes_a_repeat_one_handle_and_one_answer() {
    let home = synthetic();
    let server = Server::start(
        &home,
        6,
        &[
            "--auth",
            "token",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
    );
    let ops = Some("an-operator-token-of-len");
    let keyed: &[(&str, &str)] = &[("Idempotency-Key", "call-0001")];
    let doc = body(serde_json::json!({"document": plain("once"), "name": "once"}));
    let (status, first) = server.request_with("POST", "/api/ask/run", Some(&doc), ops, keyed);
    assert_eq!(status, 200, "{first}");
    assert!(first["deduplicated"].is_null(), "{first}");
    let (status, again) = server.request_with("POST", "/api/ask/run", Some(&doc), ops, keyed);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["deduplicated"], true, "{again}");
    assert_eq!(again["handle"], first["handle"], "{again}");
    // the same key with another body is a refusal, not a second run
    let other = body(serde_json::json!({"document": plain("twice"), "name": "twice"}));
    let (status, refused) = server.request_with("POST", "/api/ask/run", Some(&other), ops, keyed);
    assert_eq!(status, 409, "{refused}");
    // a job is queued once under its key
    let job_key: &[(&str, &str)] = &[("Idempotency-Key", "call-0002")];
    let (status, queued) = server.request_with("POST", "/api/ask/jobs", Some(&doc), ops, job_key);
    assert_eq!(status, 202, "{queued}");
    let (status, again) = server.request_with("POST", "/api/ask/jobs", Some(&doc), ops, job_key);
    assert_eq!(status, 202, "{again}");
    assert_eq!(again["job"], queued["job"], "{again}");
    assert_eq!(again["deduplicated"], true, "{again}");
    // the capabilities say which doors take the key
    let (status, caps) = server.request("GET", "/api/capabilities", None, ops);
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["idempotency"]["hours"], 24, "{caps}");
    server.finish();
    // one handle named once, one job queued
    let listed = run(&home, &["ask", "handles", "list", "--json"], None);
    let handles: serde_json::Value = serde_json::from_str(&listed).unwrap();
    let named: Vec<&serde_json::Value> = handles["handles"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|h| h["name"] == "once")
        .collect();
    assert_eq!(named.len(), 1, "{listed}");
    let jobs = run(&home, &["jobs", "list", "--all", "--json"], None);
    let jobs: serde_json::Value = serde_json::from_str(&jobs).unwrap();
    assert_eq!(
        jobs.as_array()
            .unwrap()
            .iter()
            .filter(|j| j["state"] == "queued")
            .count(),
        1,
        "{jobs}"
    );
}

/// Wave 4c §6.4: the guide, the draft, the declaration on every answer,
/// the node describe, the diff and the value sampler.
#[test]
fn the_ask_additions_answer_the_guide_the_draft_the_declaration_the_diff_and_the_sampler() {
    let home = synthetic();
    let server = Server::start(
        &home,
        9,
        &[
            "--auth",
            "token",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
    );
    let ops = Some("an-operator-token-of-len");
    // the guide
    let (status, guide) = server.request("GET", "/api/ask/guide", None, ops);
    assert_eq!(status, 200, "{guide}");
    assert!(
        guide["grounding"].as_array().is_some_and(|g| !g.is_empty()),
        "{guide}"
    );
    assert!(
        guide["examples"].as_array().is_some_and(|e| !e.is_empty()),
        "{guide}"
    );
    assert!(guide["schema_digest"].is_string(), "{guide}");
    // the draft
    let text = serde_json::to_string(&plain("drafted")).unwrap();
    let (status, drafted) = server.request(
        "POST",
        "/api/ask/draft",
        Some(&body(serde_json::json!({"text": text}))),
        ops,
    );
    assert_eq!(status, 200, "{drafted}");
    assert!(drafted["document"].as_i64().is_some(), "{drafted}");
    assert!(drafted["hash"].is_string(), "{drafted}");
    // the declaration on a run
    let (status, ran) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(
            serde_json::json!({"document": plain("declared"), "name": "declared"}),
        )),
        ops,
    );
    assert_eq!(status, 200, "{ran}");
    let d = &ran["declaration"];
    assert_eq!(d["grain"], "subject", "{ran}");
    assert_eq!(d["session_scheme"]["name"], "default", "{ran}");
    assert!(d["session_scheme"]["digest"].is_string(), "{ran}");
    assert!(
        d["key_namespace"]
            .as_str()
            .unwrap()
            .contains("pseudonymous"),
        "{ran}"
    );
    assert_eq!(d["truncated"], false, "{ran}");
    let handle = ran["handle"].as_i64().unwrap();
    // and on a preview
    let (status, previewed) = server.request(
        "POST",
        "/api/ask/preview",
        Some(&body(serde_json::json!({"document": plain("previewed")}))),
        ops,
    );
    assert_eq!(status, 200, "{previewed}");
    assert_eq!(previewed["declaration"]["grain"], "subject", "{previewed}");
    // one node described
    let (status, node) = server.request(
        "POST",
        "/api/ask/describe",
        Some(&body(serde_json::json!({"document": plain("node"), "node": {"set": "people", "part": "set"}}))),
        ops,
    );
    assert_eq!(status, 200, "{node}");
    assert_eq!(node["display_name"], "people", "{node}");
    assert!(
        node["long_display_name"].as_str().unwrap().len() > 6,
        "{node}"
    );
    // the whole description carries the declaration too
    let (status, described) = server.request(
        "POST",
        "/api/ask/describe",
        Some(&body(serde_json::json!({"document": plain("described")}))),
        ops,
    );
    assert_eq!(status, 200, "{described}");
    assert_eq!(described["declaration"]["grain"], "subject", "{described}");
    // two documents differ set by set
    let mut changed = plain("changed");
    changed["sets"]["scope"]["where"] = serde_json::json!([
        ["in", {}, ["field", {}, "name"], ["param", {}, "cohorts"]],
        ["contains", {}, ["field", {}, "name"], "a"]
    ]);
    let (status, diff) = server.request(
        "POST",
        "/api/ask/diff",
        Some(&body(
            serde_json::json!({"a": {"document": plain("changed")}, "b": {"document": changed}}),
        )),
        ops,
    );
    assert_eq!(status, 200, "{diff}");
    assert_eq!(diff["same"], false, "{diff}");
    let change = &diff["changes"][0];
    assert_eq!(change["set"], "scope", "{diff}");
    assert_eq!(change["part"], "where", "{diff}");
    assert_eq!(change["kind"], "changed", "{diff}");
    assert!(
        diff["canonical_a"].is_string() && diff["canonical_b"].is_string(),
        "{diff}"
    );
    // two handles compare by hash
    let (status, same) = server.request(
        "POST",
        "/api/ask/diff",
        Some(&body(
            serde_json::json!({"a": {"handle": handle}, "b": {"handle": handle}}),
        )),
        ops,
    );
    assert_eq!(status, 200, "{same}");
    assert_eq!(same["same"], true, "{same}");
    // the value sampler lists a declared field's values with counts
    let (status, sample) = server.request("GET", "/api/ask/catalog/cohort/name/values", None, ops);
    assert_eq!(status, 200, "{sample}");
    assert_eq!(sample["kind"], "values", "{sample}");
    assert!(sample["distinct"].as_i64().unwrap() >= 2, "{sample}");
    assert!(
        sample["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i[0] == "ms-cohort-a" && i[1].as_i64().unwrap() > 0),
        "{sample}"
    );
    server.finish();
}

/// Wave 4c (kineuro/nils#93): strict validate, the documents door and the
/// draft door compile what run would, so a document they accept runs.
/// A cohort record that counts a subject set in its columns passes the
/// validator and not the compiler; every door refuses it by name.
#[test]
fn validate_the_documents_door_and_the_draft_door_refuse_what_run_would() {
    let home = synthetic();
    let server = Server::start(&home, 5, &[]);
    let doc = serde_json::json!({
        "ast_version": 1,
        "sets": {"co": {"grain": "cohort"}, "people": {"grain": "subject", "of": "co"}},
        "out": {"set": "co", "level": "record",
                "columns": [["field", {}, "name"], ["field", {}, "owner"], ["count", {"set": "people"}]]}
    });
    let (status, v) = server.request(
        "POST",
        "/api/ask/validate",
        Some(&body(
            serde_json::json!({"document": doc, "mode": "strict"}),
        )),
        None,
    );
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["issues"][0]["code"], "not_compilable", "{v}");
    assert!(
        v["issues"][0]["path"]
            .as_str()
            .unwrap()
            .starts_with("out.columns"),
        "{v}"
    );
    let (status, d) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(serde_json::json!({"document": doc}))),
        None,
    );
    assert_eq!(status, 400, "{d}");
    assert_eq!(d["issues"][0]["code"], "not_compilable", "{d}");
    let (status, drafted) = server.request(
        "POST",
        "/api/ask/draft",
        Some(&body(serde_json::json!({"text": doc.to_string()}))),
        None,
    );
    assert_eq!(status, 200, "{drafted}");
    assert_eq!(drafted["diagnosis"]["valid"], false, "{drafted}");
    assert!(drafted["document"].is_null(), "{drafted}");
    assert!(
        drafted["diagnosis"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "not_compilable"),
        "{drafted}"
    );
    // a document that compiles still validates, stores and drafts
    let good = yardstick();
    let (status, v) = server.request(
        "POST",
        "/api/ask/validate",
        Some(&body(
            serde_json::json!({"document": good, "mode": "strict"}),
        )),
        None,
    );
    assert_eq!(status, 200, "{v}");
    let text = std::fs::read_to_string(fixtures().join("yardstick.ask.yml")).unwrap();
    let (status, drafted) = server.request(
        "POST",
        "/api/ask/draft",
        Some(&body(serde_json::json!({"text": text}))),
        None,
    );
    assert_eq!(status, 200, "{drafted}");
    assert!(drafted["document"].is_number(), "{drafted}");
    server.finish();
}

#[test]
fn the_summary_the_start_from_resolver_and_the_document_list_answer_on_the_synthetic_home() {
    // Wave 5 §12.1 (slice A1)
    let home = synthetic();
    let server = Server::start(
        &home,
        30,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=lou@lab:reader",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
    );
    let reader = Some("a-reader-token-of-length");
    let operator = Some("an-operator-token-of-len");
    // the summary: counts, by cohort, never a row
    let (status, summary) = server.request("GET", "/api/summary", None, reader);
    assert_eq!(status, 200, "{summary}");
    let subjects = summary["subjects"]["total"].as_i64().unwrap();
    let sessions = summary["sessions"]["total"].as_i64().unwrap();
    let stacks = summary["stacks"]["total"].as_i64().unwrap();
    assert_eq!(subjects, 48, "{summary}");
    assert!(sessions > 0 && stacks > 0, "{summary}");
    assert!(summary["epoch"].as_i64().unwrap() >= 1);
    assert!(summary["cohorts"].as_i64().unwrap() >= 1, "{summary}");
    let by_cohort = summary["subjects"]["by_cohort"].as_object().unwrap();
    assert!(!by_cohort.is_empty(), "{summary}");
    let membership: i64 = by_cohort.values().map(|v| v.as_i64().unwrap()).sum();
    assert!(membership >= 1 && by_cohort.values().all(|v| v.as_i64().unwrap() <= subjects));
    assert!(
        summary["stacks"]["by_pack_version"].is_object(),
        "{summary}"
    );
    assert!(
        summary["synthetic"].is_null() || summary["synthetic"] == "nils-synth",
        "{summary}"
    );
    // what arrived since a date: everything, then nothing, then a refusal
    let (status, s) = server.request("GET", "/api/summary?since=2000-01-01", None, reader);
    assert_eq!(status, 200, "{s}");
    assert_eq!(s["since"]["subjects"], subjects, "{s}");
    assert_eq!(s["since"]["stacks"], stacks, "{s}");
    let (status, s) = server.request(
        "GET",
        "/api/summary?since=2999-01-01T00:00:00Z",
        None,
        reader,
    );
    assert_eq!(status, 200, "{s}");
    assert_eq!(s["since"]["subjects"], 0, "{s}");
    assert_eq!(s["since"]["handles"], 0, "{s}");
    let (status, _) = server.request("GET", "/api/summary?since=yesterday", None, reader);
    assert_eq!(status, 400);
    // start from nothing: everyone, with the sessions under them
    let (status, all) = server.request(
        "POST",
        "/api/ask/start",
        Some(&body(serde_json::json!({"from": {}}))),
        reader,
    );
    assert_eq!(status, 200, "{all}");
    assert_eq!(all["grain"], "subject");
    assert_eq!(all["count"], subjects, "{all}");
    assert_eq!(all["sessions"], sessions, "{all}");
    assert_eq!(all["document"]["out"]["set"], "everyone");
    assert!(all["document"]["sets"]["sessions_under"].is_null(), "{all}");
    // start from a cohort: fewer people, the summary's own number
    let (cohort, n) = by_cohort.iter().next().unwrap();
    let (status, one) = server.request(
        "POST",
        "/api/ask/start",
        Some(&body(serde_json::json!({"from": {"cohorts": [cohort]}}))),
        reader,
    );
    assert_eq!(status, 200, "{one}");
    assert_eq!(one["set"], "people");
    assert_eq!(one["count"], n.as_i64().unwrap(), "{one}");
    assert!(one["count"].as_i64().unwrap() < subjects, "{one}");
    assert!(one["sessions"].as_i64().unwrap() <= sessions, "{one}");
    assert_eq!(one["document"]["params"]["cohorts"]["value"][0], *cohort);
    // an uploaded list under a reader is refused before anything resolves
    let (status, refused) = server.request(
        "POST",
        "/api/ask/start",
        Some(&body(serde_json::json!({"from": {"values": "nowhere"}}))),
        reader,
    );
    assert_eq!(status, 403, "{refused}");
    let (status, refused) = server.request(
        "POST",
        "/api/ask/values",
        Some(&body(
            serde_json::json!({"namespace": "x", "values": ["1"]}),
        )),
        reader,
    );
    assert_eq!(status, 403, "{refused}");
    // under an operator the same start reaches the resolver, which has no such upload
    let (status, gone) = server.request(
        "POST",
        "/api/ask/start",
        Some(&body(serde_json::json!({"from": {"values": "nowhere"}}))),
        operator,
    );
    assert_eq!(status, 400, "{gone}");
    // a stored document, run once, is listed with its run
    let (status, stored) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(serde_json::json!({"document": yardstick()}))),
        reader,
    );
    assert_eq!(status, 200, "{stored}");
    let id = stored["document"].as_i64().unwrap();
    let (status, from_doc) = server.request(
        "POST",
        "/api/ask/start",
        Some(&body(serde_json::json!({"from": {"document": id}}))),
        reader,
    );
    assert_eq!(status, 200, "{from_doc}");
    assert_eq!(from_doc["set"], yardstick()["out"]["set"]);
    // a reader's detail is plain, and the yardstick finds its partners by
    // windows of days: its answer's count is held back (record 55 K7, small
    // counts at plain), since its last clause dropped fewer than 5 subjects
    assert!(from_doc["count"].is_null(), "{from_doc}");
    assert!(from_doc["subjects"].is_null(), "{from_doc}");
    let (status, ran) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(
            serde_json::json!({"document_id": id, "name": "listed"}),
        )),
        reader,
    );
    assert_eq!(status, 200, "{ran}");
    let handle = ran["handle"].as_i64().unwrap();
    let (status, from_handle) = server.request(
        "POST",
        "/api/ask/start",
        Some(&body(serde_json::json!({"from": {"handle": handle}}))),
        reader,
    );
    assert_eq!(status, 200, "{from_handle}");
    assert_eq!(from_handle["grain"], ran["grain"]);
    assert_eq!(
        from_handle["document"]["sets"]["start"]["from"],
        format!("handle:{handle}")
    );
    let (status, listed) = server.request("GET", "/api/ask/documents", None, reader);
    assert_eq!(status, 200, "{listed}");
    let row = listed["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["document"] == id)
        .unwrap_or_else(|| panic!("{listed}"));
    assert_eq!(row["versions"], 1);
    assert_eq!(row["author"], "lou@lab");
    assert_eq!(row["grain"], ran["grain"]);
    assert_eq!(row["last_run"]["handle"], handle, "{row}");
    // paging by the latest document id
    let (status, page) = server.request("GET", "/api/ask/documents?limit=1", None, reader);
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["count"], 1);
    if listed["count"].as_i64().unwrap() > 1 {
        assert!(page["next"].is_number(), "{page}");
    }
    // the three doors are in the capabilities and the policy
    let (_, caps) = server.request("GET", "/api/capabilities", None, reader);
    for door in [
        "GET /api/summary",
        "POST /api/ask/start",
        "GET /api/ask/documents",
    ] {
        assert!(
            caps["doors"].as_array().unwrap().iter().any(|d| d == door),
            "{door}"
        );
        assert!(
            caps["policy"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["door"] == door),
            "{door}"
        );
    }
}

/// The codes of the first `n` subjects of a registry, oldest first.
fn subject_codes(home: &TempDir, pg: Option<(&str, &str)>, n: usize) -> Vec<String> {
    let mut store = match pg {
        Some((dsn, schema)) => nils_registry::Store::connect_postgres(dsn, schema).unwrap(),
        None => nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap(),
    };
    let sql = format!(
        "SELECT code FROM {} WHERE merged_into IS NULL ORDER BY id LIMIT {n}",
        store.qualified("subject")
    );
    store
        .query(&sql, &[])
        .unwrap()
        .iter()
        .map(|r| r.text(0).unwrap().to_string())
        .collect()
}

/// A list of IDs uploaded a moment ago is a start the next request can use
/// (T31, 2026-10-16). The ask doors keep a catalog for each handler thread at
/// the registry's epoch, an upload moves no epoch, and a start that named an
/// upload made after the catalog was built answered 400, "upload u-... is not
/// known; uploads live only until resolved", until some other write moved
/// the epoch. One handler thread, so the thread that takes the upload and
/// the start is the one whose catalog was built before them; on each backend.
#[test]
fn a_list_uploaded_just_now_is_a_start_the_next_request_can_use() {
    let schema = "nils_ask_serve_fresh_upload";
    for (backend, home, dsn) in backends(schema) {
        let pg = dsn.as_deref().map(|d| (d, schema));
        // the site's IDs of fourteen subjects, as the site's map files them
        let codes = subject_codes(&home, pg, 14);
        assert_eq!(codes.len(), 14, "{backend}");
        run(&home, &["linkage", "id-type", "add", "site-id"], None);
        let rows: String = codes
            .iter()
            .enumerate()
            .map(|(i, code)| format!("S-{i:03},{code}\n"))
            .collect();
        let csv = home.path().join("site-ids.csv");
        std::fs::write(&csv, format!("identifier,code\n{rows}")).unwrap();
        run(
            &home,
            &[
                "linkage",
                "import",
                csv.to_str().unwrap(),
                "--id-type",
                "site-id",
            ],
            None,
        );
        std::fs::remove_file(&csv).unwrap();
        let ids = |from: usize, to: usize| -> Vec<String> {
            (from..to).map(|i| format!("S-{i:03}")).collect()
        };
        let reviewer = Some("a-reviewer-token-of-leng");
        let server = Server::start_with_workers(
            &home,
            1,
            7,
            &[
                "--auth",
                "token",
                "--token",
                "a-reviewer-token-of-leng=rita@lab:reviewer",
            ],
        );
        let upload = |values: Vec<String>| {
            server.request(
                "POST",
                "/api/ask/values",
                Some(&body(
                    serde_json::json!({"namespace": "site-id", "values": values}),
                )),
                reviewer,
            )
        };
        let start = |upload_id: &str| {
            server.request(
                "POST",
                "/api/ask/start",
                Some(&body(serde_json::json!({"from": {"values": upload_id}}))),
                reviewer,
            )
        };
        // the thread builds its catalog on the first request
        let (status, everyone) = server.request(
            "POST",
            "/api/ask/start",
            Some(&body(serde_json::json!({"from": {}}))),
            reviewer,
        );
        assert_eq!(status, 200, "{backend}: {everyone}");
        assert_eq!(everyone["count"], 48, "{backend}: {everyone}");
        // eight of the nine IDs are known to the site's map
        let mut first = ids(0, 8);
        first.push("S-999".to_string());
        let (status, up) = upload(first);
        assert_eq!(status, 200, "{backend}: {up}");
        assert_eq!(up["n"], 9, "{backend}: {up}");
        assert_eq!(up["subjects"], 8, "{backend}: {up}");
        assert_eq!(up["unresolved"], serde_json::json!([8]), "{backend}: {up}");
        let upload_id = up["upload_id"].as_str().unwrap().to_string();
        // and the start from it, at once, finds it
        let (status, opened) = start(&upload_id);
        assert_eq!(status, 200, "{backend}: {opened}");
        assert_eq!(opened["set"], "people", "{backend}: {opened}");
        assert_eq!(opened["count"], 8, "{backend}: {opened}");
        assert_eq!(opened["subjects"], 8, "{backend}: {opened}");
        assert_eq!(
            opened["document"]["values"]["list"]["upload"], upload_id,
            "{backend}: {opened}"
        );
        // the upload moved no epoch: nobody's handle went stale for it
        assert_eq!(opened["epoch"], everyone["epoch"], "{backend}: {opened}");
        // the opening document runs, as the desk goes on to run it
        let (status, ran) = server.request(
            "POST",
            "/api/ask/run",
            Some(&body(serde_json::json!({"document": opened["document"]}))),
            reviewer,
        );
        assert_eq!(status, 200, "{backend}: {ran}");
        assert_eq!(ran["rows"][0][0], 8, "{backend}: {ran}");
        // a second list uploaded after the first is found in the same way
        let (status, up) = upload(ids(8, 14));
        assert_eq!(status, 200, "{backend}: {up}");
        let (status, opened) = start(up["upload_id"].as_str().unwrap());
        assert_eq!(status, 200, "{backend}: {opened}");
        assert_eq!(opened["count"], 6, "{backend}: {opened}");
        // and an upload nobody made is still refused, as before
        let (status, refused) = start("u-0000000000000000");
        assert_eq!(status, 400, "{backend}: {refused}");
        assert!(
            refused.to_string().contains("is not known"),
            "{backend}: {refused}"
        );
        server.finish();
        if let Some(dsn) = &dsn {
            drop_schema(dsn, schema);
        }
    }
}

/// Wave 5 section 12.2, slice A2: the timeline door orders a document's
/// versions, runs and promotion; a handle's timeline carries its source
/// document and its promotion; a job's carries what it did; the door
/// refuses a kind it does not serve and an id no row has.
#[test]
fn the_timeline_door_orders_a_documents_versions_runs_and_promotion() {
    let home = synthetic();
    let server = Server::start(
        &home,
        15,
        &[
            "--auth",
            "token",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
    );
    let ops = Some("an-operator-token-of-len");
    // a document, then a second version by a move
    let (status, posted) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(serde_json::json!({"document": yardstick()}))),
        ops,
    );
    assert_eq!(status, 200, "{posted}");
    let first = posted["document"].as_i64().unwrap();
    let (status, caps) = server.request("GET", "/api/capabilities", None, ops);
    assert_eq!(status, 200, "{caps}");
    let epoch = caps["ask"]["epoch"].as_i64().unwrap();
    let (status, opts) = server.request(
        "POST",
        "/api/ask/options",
        Some(&body(
            serde_json::json!({"document_id": first, "set": "good"}),
        )),
        ops,
    );
    assert_eq!(status, 200, "{opts}");
    let window = opts["moves"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["kind"] == "set_window")
        .unwrap();
    let (status, applied) = server.request(
        "POST",
        "/api/ask/apply",
        Some(&body(serde_json::json!({
            "document_id": first, "epoch": epoch, "token": opts["token"], "set": "good",
            "moves": [{"move_id": window["id"], "args": {"relation": "near:edss", "preset": "3 months"}}]
        }))),
        ops,
    );
    assert_eq!(status, 200, "{applied}");
    let second = applied["document"].as_i64().unwrap();
    assert_ne!(first, second);
    // a run of the first version, then its promotion through a worker
    let (status, ran) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(
            serde_json::json!({"document": yardstick(), "name": "timed"}),
        )),
        ops,
    );
    assert_eq!(status, 200, "{ran}");
    let handle = ran["handle"].as_i64().unwrap();
    let (status, queued) = server.request(
        "POST",
        &format!("/api/ask/handles/{handle}/promote"),
        Some(r#"{"cohort": "timed", "create": true}"#),
        ops,
    );
    assert_eq!(status, 202, "{queued}");
    let job = queued["job"].as_i64().unwrap();
    let out = run(&home, &["jobs", "work", "--once"], None);
    assert!(out.contains("promote") || out.contains("job"), "{out}");
    // the document's timeline: two versions, the run, the promotion, in order
    let (status, timeline) = server.request(
        "GET",
        &format!("/api/timeline/document/{second}"),
        None,
        ops,
    );
    assert_eq!(status, 200, "{timeline}");
    let kinds: Vec<&str> = timeline["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["kind"].as_str())
        .collect();
    assert_eq!(
        kinds,
        vec!["version", "version", "run", "promotion"],
        "{timeline}"
    );
    let stamps: Vec<&str> = timeline["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["at"].as_str())
        .collect();
    assert!(stamps.windows(2).all(|w| w[0] <= w[1]), "{stamps:?}");
    let events = timeline["events"].as_array().unwrap();
    assert_eq!(events[0]["produced"]["id"], first, "{timeline}");
    assert_eq!(events[1]["produced"]["id"], second, "{timeline}");
    assert_eq!(
        events[2]["produced"],
        serde_json::json!({"kind": "handle", "id": handle})
    );
    assert_eq!(events[3]["produced"]["kind"], "cohort", "{timeline}");
    assert_eq!(events[3]["actor"], "ops@lab", "{timeline}");
    assert_eq!(events[3]["source"], "audit");
    // the first version sees the same chain
    let (status, from_first) =
        server.request("GET", &format!("/api/timeline/document/{first}"), None, ops);
    assert_eq!(status, 200, "{from_first}");
    assert_eq!(from_first["count"], timeline["count"]);
    // the handle's timeline: its source document, its run, its promotion
    let (status, of_handle) =
        server.request("GET", &format!("/api/timeline/handle/{handle}"), None, ops);
    assert_eq!(status, 200, "{of_handle}");
    let kinds: Vec<&str> = of_handle["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["kind"].as_str())
        .collect();
    assert_eq!(kinds, vec!["document", "run", "promotion"], "{of_handle}");
    // the job's: started, what it recorded, finished
    let (status, of_job) = server.request("GET", &format!("/api/timeline/job/{job}"), None, ops);
    assert_eq!(status, 200, "{of_job}");
    let kinds: Vec<&str> = of_job["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["kind"].as_str())
        .collect();
    assert!(
        kinds.contains(&"started") && kinds.contains(&"finished"),
        "{of_job}"
    );
    assert!(kinds.contains(&"promotion"), "{of_job}");
    let finished = of_job["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "finished")
        .unwrap();
    assert_eq!(finished["produced"]["kind"], "cohort", "{of_job}");
    // a subject's, a stack's and a session's: dated events on the synthetic rows
    let (status, of_subject) = server.request("GET", "/api/timeline/subject/1", None, ops);
    assert_eq!(status, 200, "{of_subject}");
    let kinds: Vec<&str> = of_subject["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["kind"].as_str())
        .collect();
    for kind in ["arrived", "study", "joined", "session"] {
        assert!(kinds.contains(&kind), "{kind} missing: {of_subject}");
    }
    // a kind the door does not serve, and an id no row has
    let (status, refused) = server.request("GET", "/api/timeline/nothing/1", None, ops);
    assert_eq!(status, 404, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("document, handle"),
        "{refused}"
    );
    let (status, missing) = server.request("GET", "/api/timeline/document/999999", None, ops);
    assert_eq!(status, 404, "{missing}");
    let (status, of_stack) = server.request("GET", "/api/timeline/stack/1", None, ops);
    assert_eq!(status, 200, "{of_stack}");
    assert_eq!(of_stack["events"][0]["kind"], "landed", "{of_stack}");
    let (status, of_session) = server.request("GET", "/api/timeline/session/1", None, ops);
    assert_eq!(status, 200, "{of_session}");
    // the studies that landed and the build may straddle a second, so the
    // order between them is the clock's; the build is there either way
    assert!(
        of_session["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "built"),
        "{of_session}"
    );
    server.finish();
}

/// Wave 5 §12.8 (slice A5): the content hash as a cache key. A run of a
/// core that ran before, at the same epoch and pack, answers the existing
/// handle with its date; `fresh` makes a new one.
#[test]
fn running_an_identical_core_twice_answers_one_handle_and_fresh_makes_a_new_one() {
    let home = synthetic();
    let server = Server::start(&home, 6, &[]);
    let (status, first) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(serde_json::json!({"document": yardstick()}))),
        None,
    );
    assert_eq!(status, 200, "{first}");
    assert!(first["cached"].is_null(), "{first}");
    let handle = first["handle"].as_i64().unwrap();
    // the same core again: the same handle, flagged, with when it was produced
    let (status, second) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(serde_json::json!({"document": yardstick()}))),
        None,
    );
    assert_eq!(status, 200, "{second}");
    assert_eq!(second["cached"], true, "{second}");
    assert_eq!(second["handle"], handle, "{second}");
    assert_eq!(second["content_hash"], first["content_hash"], "{second}");
    assert_eq!(second["row_count"], first["row_count"], "{second}");
    assert_eq!(second["rows"], first["rows"], "{second}");
    assert!(second["produced_at"].is_string(), "{second}");
    assert!(second["declaration"]["grain"].is_string(), "{second}");
    // a fresh run is a choice
    let (status, fresh) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(
            serde_json::json!({"document": yardstick(), "fresh": true}),
        )),
        None,
    );
    assert_eq!(status, 200, "{fresh}");
    assert!(fresh["cached"].is_null(), "{fresh}");
    assert_ne!(fresh["handle"], handle, "{fresh}");
    assert_eq!(fresh["content_hash"], first["content_hash"], "{fresh}");
    // and the newest kept handle answers next
    let (status, third) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(serde_json::json!({"document": yardstick()}))),
        None,
    );
    assert_eq!(status, 200, "{third}");
    assert_eq!(third["handle"], fresh["handle"], "{third}");
    // a different document is not the same core
    let mut other = yardstick();
    other["name"] = serde_json::json!("another name is not another core");
    let (status, named) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(serde_json::json!({"document": other}))),
        None,
    );
    assert_eq!(status, 200, "{named}");
    // the name is outside the core: it is the same core, cached
    assert_eq!(named["cached"], true, "{named}");
    let (status, capped) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(
            serde_json::json!({"document": yardstick(), "limit": 1}),
        )),
        None,
    );
    assert_eq!(status, 200, "{capped}");
    server.finish();
}

/// Wave 5 slice A3: the funnel keyed by clause group sums to the funnel keyed
/// by set; every error carries its disclosure; the declaration carries the
/// registry's timezone and week start, and they are part of the hash.
#[test]
fn the_clause_funnel_sums_and_errors_disclose_and_the_timezone_is_the_registrys() {
    let home = synthetic();
    let server = Server::start(&home, 7, &[]);
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../gate/fixtures/gold-a.ask.yml"),
    )
    .unwrap();
    let gold = serde_json::to_value(nils_ask::parse(&text).unwrap()).unwrap();
    let (status, by_set) = server.request(
        "POST",
        "/api/ask/diagnose",
        Some(&body(serde_json::json!({"document": gold.clone()}))),
        None,
    );
    assert_eq!(status, 200, "{by_set}");
    assert_eq!(by_set["by"], "set");
    assert!(by_set["groups"].is_null(), "{by_set}");
    let (status, by_clause) = server.request(
        "POST",
        "/api/ask/diagnose",
        Some(&body(serde_json::json!({"document": gold, "by": "clause"}))),
        None,
    );
    assert_eq!(status, 200, "{by_clause}");
    assert_eq!(by_clause["by"], "clause");
    let groups = by_clause["groups"].as_array().unwrap();
    let funnel = by_set["funnel"].as_array().unwrap();
    assert!(!groups.is_empty());
    let order = ["source", "near", "attach", "has", "where", "pick", "out"];
    let mut sets: Vec<String> = groups
        .iter()
        .map(|g| g["set"].as_str().unwrap().to_string())
        .collect();
    sets.dedup();
    for set in &sets {
        let mine: Vec<&serde_json::Value> = groups.iter().filter(|g| g["set"] == *set).collect();
        let source = mine.iter().find(|g| g["group"] == "source").unwrap()["kept"]
            .as_i64()
            .unwrap();
        let lost: i64 = mine.iter().map(|g| g["lost"].as_i64().unwrap()).sum();
        let last = funnel.iter().rfind(|s| s["set"] == *set).unwrap()["rows"]
            .as_i64()
            .unwrap();
        // the set's source less what its groups took is its answer
        assert_eq!(source - lost, last, "{set}: {mine:?}");
        let positions: Vec<usize> = mine
            .iter()
            .map(|g| {
                order
                    .iter()
                    .position(|o| *o == g["group"].as_str().unwrap())
                    .unwrap()
            })
            .collect();
        assert!(
            positions.windows(2).all(|w| w[0] < w[1]),
            "{set}: {positions:?}"
        );
    }
    assert!(groups.iter().any(|g| g["group"] == "has"), "{by_clause}");
    assert!(groups.iter().any(|g| g["group"] == "where"), "{by_clause}");
    assert!(
        groups
            .iter()
            .any(|g| g["group"] == "out" && g["set"] == "both"),
        "{by_clause}"
    );
    // the disclosure: a taxonomy error and a missing id are safe, a bad keying too
    let (status, e) = server.request(
        "POST",
        "/api/ask/validate",
        Some(&body(serde_json::json!({"document": {"ast_version": 1, "sets": {"x": {"grain": "subject", "of": "nowhere"}}, "out": {"set": "x", "level": "count"}}}))),
        None,
    );
    assert_eq!(status, 400, "{e}");
    assert_eq!(e["disclosure"], "safe", "{e}");
    let (status, e) = server.request("GET", "/api/review/999999", None, None);
    assert_eq!(status, 404, "{e}");
    assert_eq!(e["disclosure"], "safe");
    let (status, e) = server.request(
        "POST",
        "/api/ask/diagnose",
        Some(&body(
            serde_json::json!({"document": yardstick(), "by": "rows"}),
        )),
        None,
    );
    assert_eq!(status, 400, "{e}");
    assert_eq!(e["disclosure"], "safe");
    // the declaration carries the defaults, and the hash is the one it always was
    let (status, d) = server.request(
        "POST",
        "/api/ask/describe",
        Some(&body(serde_json::json!({"document": yardstick()}))),
        None,
    );
    assert_eq!(status, 200, "{d}");
    assert_eq!(d["declaration"]["timezone"], "UTC", "{d}");
    assert_eq!(d["declaration"]["week_start"], "monday");
    let (status, stored) = server.request(
        "POST",
        "/api/ask/validate",
        Some(&body(serde_json::json!({"document": yardstick()}))),
        None,
    );
    assert_eq!(status, 200, "{stored}");
    // the gate's canonicals hold this hash unchanged: the default locale is
    // left out of the core
    let utc = stored["hash"].as_str().unwrap().to_string();
    server.finish();
    // the registry moves to Stockholm: the epoch moves, the declaration says
    // so, and the same document is another question
    let out = run(
        &home,
        &["settings", "set", "timezone", "Europe/Stockholm"],
        None,
    );
    assert!(out.contains("Europe/Stockholm"), "{out}");
    let shown = run(&home, &["settings", "show", "--json"], None);
    assert!(
        shown.contains("\"timezone\":\"Europe/Stockholm\""),
        "{shown}"
    );
    let server = Server::start(&home, 2, &[]);
    let (status, d) = server.request(
        "POST",
        "/api/ask/describe",
        Some(&body(serde_json::json!({"document": yardstick()}))),
        None,
    );
    assert_eq!(status, 200, "{d}");
    assert_eq!(d["declaration"]["timezone"], "Europe/Stockholm", "{d}");
    // a stored document keeps the hash it was put with; a fresh preparation
    // reads the registry's locale and is another question
    let (status, stored) = server.request(
        "POST",
        "/api/ask/validate",
        Some(&body(serde_json::json!({"document": yardstick()}))),
        None,
    );
    assert_eq!(status, 200, "{stored}");
    assert_ne!(stored["hash"].as_str().unwrap(), utc);
    server.finish();
}

/// An accepted proposal joins the card's line: a document stored under a
/// parent is that document's next version, a draft stored on its own is
/// adopted once, and a line is never folded into what follows it.
#[test]
fn a_document_stored_under_a_parent_is_its_next_version() {
    let home = synthetic();
    let server = Server::start(
        &home,
        7,
        &[
            "--auth",
            "token",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
    );
    let ops = Some("an-operator-token-of-len");
    // a card, and a draft stored on its own, as the assistant stores what it proposes
    let (status, first) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(serde_json::json!({"document": yardstick()}))),
        ops,
    );
    assert_eq!(status, 200, "{first}");
    let card = first["document"].as_i64().unwrap();
    let mut draft = yardstick();
    draft["name"] = serde_json::json!("a proposed version");
    let (status, alone) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(serde_json::json!({"document": draft}))),
        ops,
    );
    assert_eq!(status, 200, "{alone}");
    assert!(alone["parent"].is_null(), "{alone}");
    // accepted: stored again under the card, the draft becomes its next version
    let (status, adopted) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(
            serde_json::json!({"document": draft, "parent": card}),
        )),
        ops,
    );
    assert_eq!(status, 200, "{adopted}");
    assert_eq!(adopted["document"], alone["document"], "{adopted}");
    assert_eq!(adopted["parent"], card, "{adopted}");
    // the card stored under its own next version would close a loop, so it keeps no parent
    let (status, looped) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(
            serde_json::json!({"document": yardstick(), "parent": alone["document"]}),
        )),
        ops,
    );
    assert_eq!(status, 200, "{looped}");
    assert!(looped["parent"].is_null(), "{looped}");
    // a parent that is no document is refused
    let (status, missing) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(
            serde_json::json!({"document": draft, "parent": 999_999}),
        )),
        ops,
    );
    assert_eq!(status, 404, "{missing}");
    let (status, wrong) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(
            serde_json::json!({"document": draft, "parent": "the card"}),
        )),
        ops,
    );
    assert_eq!(status, 400, "{wrong}");
    // the two are one line of two versions
    let (status, listed) = server.request("GET", "/api/ask/documents", None, ops);
    assert_eq!(status, 200, "{listed}");
    let row = listed["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["root"] == card)
        .unwrap_or_else(|| panic!("{listed}"));
    assert_eq!(row["versions"], 2, "{row}");
    assert_eq!(row["document"], alone["document"], "{row}");
    server.finish();
}

/// The profile of a query for the desk's charts: the subjects, sessions and
/// stacks under a set, its stacks by base, a stack field by value, the kinds
/// of clinical events, and the sex and age of its subjects only for a role
/// that may read them.
#[test]
fn a_profile_counts_what_is_under_a_set_and_withholds_what_the_role_may_not_read() {
    let home = synthetic();
    let server = Server::start(
        &home,
        4,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "a-reviewer-token-of-leng=reviewer@lab:reviewer",
        ],
    );
    let reader = Some("a-reader-token-of-length");
    let reviewer = Some("a-reviewer-token-of-leng");
    let mut doc = plain("profiled");
    doc["sets"]["visits"] = serde_json::json!({"grain": "session", "of": "people"});
    // a reader: the counts, the stack types and the event kinds, no demographics
    let (status, p) = server.request(
        "POST",
        "/api/ask/profile",
        Some(&body(serde_json::json!({"document": doc}))),
        reader,
    );
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["set"], "people", "{p}");
    assert_eq!(p["grain"], "subject", "{p}");
    let subjects = p["counts"]["subjects"].as_i64().unwrap();
    let stacks = p["counts"]["stacks"].as_i64().unwrap();
    assert!(subjects > 0 && stacks > 0, "{p}");
    assert!(p["counts"]["sessions"].as_i64().unwrap() > 0, "{p}");
    let typed: i64 = p["stack_types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            t["count"]
                .as_i64()
                .unwrap_or_else(|| panic!("a type with no count: {t}\n{p}"))
        })
        .sum();
    assert_eq!(typed, stacks, "every stack is under one base or none: {p}");
    assert!(p["demographics"]["withheld"].is_string(), "{p}");
    assert!(p["demographics"].get("sex").is_none(), "{p}");
    assert!(
        !p["clinical"]["kinds"].as_array().unwrap().is_empty(),
        "{p}"
    );
    assert_eq!(p["clinical"]["sensitive_withheld"], true, "{p}");
    assert!(p["field"].is_null(), "{p}");
    // a reviewer: the sex and the age decades as well
    let (status, p) = server.request(
        "POST",
        "/api/ask/profile",
        Some(&body(serde_json::json!({"document": doc}))),
        reviewer,
    );
    assert_eq!(status, 200, "{p}");
    let by_sex: i64 = p["demographics"]["sex"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["count"].as_i64().unwrap())
        .sum();
    assert_eq!(
        by_sex, subjects,
        "every subject is under one sex or none: {p}"
    );
    // a subject in both cohorts is reached twice, and each session is still counted once
    let by_decade: i64 = p["demographics"]["age_decades"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["count"].as_i64().unwrap())
        .sum();
    assert_eq!(
        by_decade,
        p["counts"]["sessions"].as_i64().unwrap(),
        "every session is under one decade or none: {p}"
    );
    // the sessions of the document, with their stacks by manufacturer
    let (status, p) = server.request(
        "POST",
        "/api/ask/profile",
        Some(&body(
            serde_json::json!({"document": doc, "set": "visits", "field": "manufacturer"}),
        )),
        reader,
    );
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["grain"], "session", "{p}");
    assert_eq!(p["field"]["name"], "manufacturer", "{p}");
    assert_eq!(p["field"]["truncated"], false, "{p}");
    let by_maker: i64 = p["field"]["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["count"].as_i64().unwrap())
        .sum();
    assert_eq!(by_maker, p["counts"]["stacks"].as_i64().unwrap(), "{p}");
    // a set the document does not have
    let (status, refused) = server.request(
        "POST",
        "/api/ask/profile",
        Some(&body(serde_json::json!({"document": doc, "set": "nobody"}))),
        reader,
    );
    assert_eq!(status, 404, "{refused}");
}

/// kineuro/nils#99: a share measure without its denominator is refused by
/// strict validation at `out.measures[0]`, as a share clause in a bind is,
/// and a measure that fails at run is a refusal with its path, not a 500.
#[test]
fn a_share_measure_names_its_denominator_and_a_measure_failure_is_a_refusal() {
    let home = synthetic();
    let server = Server::start(&home, 4, &[]);
    let doc = |measure: serde_json::Value| {
        serde_json::json!({
            "ast_version": 1,
            "sets": {
                "people": {"grain": "subject"},
                "by_sex": {"grain": "group",
                           "group": {"of": "people", "by": [["field", {}, "sex"]]},
                           "bind": {"n": ["count", {"set": "people"}]}}
            },
            "out": {"set": "by_sex", "level": "aggregate",
                    "columns": [["field", {}, "sex"], ["field", {}, "n"]],
                    "measures": [measure]}
        })
    };
    let (status, v) = server.request(
        "POST",
        "/api/ask/validate",
        Some(&body(serde_json::json!({
            "document": doc(serde_json::json!({"share": {"of": "n"}})),
            "mode": "strict"
        }))),
        None,
    );
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["issues"][0]["path"], "out.measures[0]", "{v}");
    assert_eq!(v["issues"][0]["code"], "unknown_set", "{v}");
    assert!(
        v["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("denominator"),
        "{v}"
    );
    let (status, v) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(serde_json::json!({
            "document": doc(serde_json::json!({"share": {"of": "n"}}))
        }))),
        None,
    );
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["issues"][0]["path"], "out.measures[0]", "{v}");
    // a measure of a column the answer lacks fails at run: a refusal with
    // the measure's path
    let (status, v) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(serde_json::json!({
            "document": doc(serde_json::json!({"share": {"of": "nothing", "over": "people"}}))
        }))),
        None,
    );
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["issues"][0]["path"], "out.measures[0]", "{v}");
    assert!(
        v["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("nothing"),
        "{v}"
    );
    // with its denominator the measure runs and adds its column
    let (status, v) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(serde_json::json!({
            "document": doc(serde_json::json!({"share": {"of": "n", "over": "people"}}))
        }))),
        None,
    );
    assert_eq!(status, 200, "{v}");
    assert!(
        v["columns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "share.n"),
        "{v}"
    );
    server.finish();
}

/// kineuro/nils#100, section 4.4 rule 15: a sensitive kind is absent from
/// what a caller without the class reads, whether its own step or a
/// ceiling put it there, and refused at validate; a caller holding the
/// class reads it listed and marked sensitive, and may name it. A document
/// written from the catalog read under one ceiling validates under it.
#[test]
fn the_catalog_lists_only_the_kinds_the_callers_detail_opens() {
    let home = synthetic();
    let server = Server::start(
        &home,
        6,
        &[
            "--auth",
            "token",
            "--token",
            "a-reviewer-token-of-len=rev@lab:reviewer",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
    );
    let reviewer = Some("a-reviewer-token-of-len");
    let ops = Some("an-operator-token-of-len");
    let ceiling: &[(&str, &str)] = &[("X-Nils-Ceiling", "reviewer")];
    let kinds = |doc: &serde_json::Value| -> Vec<(String, bool)> {
        doc["kinds"]
            .as_array()
            .unwrap_or_else(|| panic!("{doc}"))
            .iter()
            .map(|k| {
                (
                    k["name"].as_str().unwrap().to_string(),
                    k["sensitive"].as_bool().unwrap(),
                )
            })
            .collect()
    };
    // the reviewer's own step, and the operator under the reviewer's ceiling
    let (status, own) = server.request("GET", "/api/ask/catalog", None, reviewer);
    assert_eq!(status, 200, "{own}");
    let (status, narrowed) = server.request_with("GET", "/api/ask/catalog", None, ops, ceiling);
    assert_eq!(status, 200, "{narrowed}");
    for doc in [&own, &narrowed] {
        let listed = kinds(doc);
        assert!(listed.iter().any(|(k, _)| k == "EDSS"), "{listed:?}");
        assert!(
            listed
                .iter()
                .all(|(k, sensitive)| k != "HIV Status" && !sensitive),
            "a sensitive kind listed for a caller without the class: {listed:?}"
        );
        assert!(!doc.to_string().contains("HIV"), "{doc}");
    }
    let (status, page) = server.request_with("GET", "/api/ask/catalog/event", None, ops, ceiling);
    assert_eq!(status, 200, "{page}");
    assert!(!page.to_string().contains("HIV"), "{page}");
    // what the catalog does not list, validate refuses under the same ceiling
    let doc = serde_json::json!({
        "ast_version": 1,
        "sets": {"e": {"grain": "event", "where": [["=", {}, ["field", {}, "kind"], "HIV Status"]]}},
        "out": {"set": "e", "level": "count"}
    });
    let request = body(serde_json::json!({"document": doc, "mode": "strict"}));
    let (status, refused) =
        server.request_with("POST", "/api/ask/validate", Some(&request), ops, ceiling);
    assert_eq!(status, 400, "{refused}");
    assert_eq!(refused["issues"][0]["code"], "forbidden_field", "{refused}");
    // the class opens the kind, and the kind says it is sensitive
    let (status, full) = server.request("GET", "/api/ask/catalog", None, ops);
    assert_eq!(status, 200, "{full}");
    assert!(
        kinds(&full).contains(&("HIV Status".to_string(), true)),
        "{full}"
    );
    assert!(
        kinds(&full)
            .iter()
            .all(|(k, sensitive)| *sensitive == (k == "HIV Status")),
        "{full}"
    );
    let (status, valid) = server.request("POST", "/api/ask/validate", Some(&request), ops);
    assert_eq!(status, 200, "{valid}");
    server.finish();
}

/// Record 55 K7 (spec §7.1, T13): the quasi-identifier rule at every door
/// that runs a question. A run, a preview and a queued job answer a quasi
/// identifying column (the station name, the stack's day, the subject's
/// code) as its shape below detail quasi and raw at quasi and above; the
/// series description and the protocol name are sequence names, answered
/// raw at every detail, and the value sampler lists them as values.
#[test]
fn every_door_that_runs_a_question_holds_quasi_fields_to_the_detail() {
    let home = synthetic();
    // thirteen requests: three runs, three previews, five samples, two jobs
    let server = Server::start(
        &home,
        13,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "a-reviewer-token-of-leng=rev@lab:reviewer",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
    );
    let reader = Some("a-reader-token-of-length");
    let reviewer = Some("a-reviewer-token-of-leng");
    let ops = Some("an-operator-token-of-len");
    let doc = serde_json::json!({
        "ast_version": 1,
        "name": "k7 doors",
        "sets": {"s": {"grain": "stack", "where": [["not_null", {}, ["field", {}, "station_name"]]]}},
        "out": {
            "set": "s",
            "level": "record",
            "columns": [
                ["field", {}, "text_series_description"],
                ["field", {}, "text_protocol_name"],
                ["field", {}, "station_name"],
                ["field", {}, "day"],
                ["field", {}, "subject.code"],
                ["field", {}, "n_instances"]
            ],
            "order": [[["field", {}, "id"], "asc"]],
            "limit": 40
        }
    });
    // the named columns of an answer, by name
    fn column(answer: &serde_json::Value, name: &str) -> Vec<serde_json::Value> {
        let names = answer["columns"].as_array().unwrap();
        let i = names
            .iter()
            .position(|c| c == name)
            .unwrap_or_else(|| panic!("no column {name} in {answer}"));
        answer["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r[i].clone())
            .collect()
    }
    fn shapes(raw: &[serde_json::Value]) -> Vec<serde_json::Value> {
        raw.iter()
            .map(|v| match v {
                serde_json::Value::Null => serde_json::Value::Null,
                serde_json::Value::String(t) => nils_ask::validate::shape(t).into(),
                other => nils_ask::validate::shape(&other.to_string()).into(),
            })
            .collect()
    }
    let held = ["station_name", "day", "subject.code"];
    let shown = [
        "text_series_description",
        "text_protocol_name",
        "n_instances",
    ];
    // what each door answers, checked against the sensitive caller's raw rows
    let check = |door: &str,
                 plain: &serde_json::Value,
                 quasi: &serde_json::Value,
                 raw: &serde_json::Value| {
        assert!(
            !raw["rows"].as_array().unwrap().is_empty(),
            "{door}: no rows to compare: {raw}"
        );
        // the answer says which columns this detail sees as shapes, and
        // holds nothing back where it reads no group's mean
        assert_eq!(plain["shaped"], serde_json::json!(held), "{door}");
        assert_eq!(quasi["shaped"], serde_json::json!([]), "{door}");
        assert_eq!(plain["held_back"], serde_json::json!([]), "{door}");
        assert_eq!(quasi["held_back"], serde_json::json!([]), "{door}");
        for name in held {
            let r = column(raw, name);
            assert!(
                r.iter().any(|v| !v.is_null()),
                "{door}: {name} is never filled: {raw}"
            );
            assert_eq!(column(plain, name), shapes(&r), "{door}: {name} at plain");
            assert_ne!(column(plain, name), r, "{door}: {name} at plain is raw");
            assert_eq!(column(quasi, name), r, "{door}: {name} at quasi");
        }
        for name in shown {
            let r = column(raw, name);
            assert!(r.iter().any(|v| !v.is_null()), "{door}: {name}: {raw}");
            assert_eq!(column(plain, name), r, "{door}: {name} at plain");
            assert_eq!(column(quasi, name), r, "{door}: {name} at quasi");
        }
    };
    // the run door, at each detail
    let ran = |token: Option<&str>| {
        let (status, answer) = server.request(
            "POST",
            "/api/ask/run",
            Some(&body(serde_json::json!({"document": doc, "fresh": true}))),
            token,
        );
        assert_eq!(status, 200, "{answer}");
        answer
    };
    let (plain, quasi, raw) = (ran(reader), ran(reviewer), ran(ops));
    check("run", &plain, &quasi, &raw);
    // the preview door
    let previewed = |token: Option<&str>| {
        let (status, answer) = server.request(
            "POST",
            "/api/ask/preview",
            Some(&body(serde_json::json!({"document": doc, "rows": 40}))),
            token,
        );
        assert_eq!(status, 200, "{answer}");
        answer
    };
    let (p_plain, p_quasi, p_raw) = (previewed(reader), previewed(reviewer), previewed(ops));
    check("preview", &p_plain, &p_quasi, &p_raw);
    // the value sampler: sequence names are values at every detail, the
    // station name a shape
    for token in [reader, reviewer] {
        for field in ["text_series_description", "text_protocol_name"] {
            let (status, sample) = server.request(
                "GET",
                &format!("/api/ask/catalog/stack/{field}/values"),
                None,
                token,
            );
            assert_eq!(status, 200, "{sample}");
            assert_eq!(sample["kind"], "values", "{field}: {sample}");
        }
    }
    let (status, sample) = server.request(
        "GET",
        "/api/ask/catalog/stack/station_name/values",
        None,
        reader,
    );
    assert_eq!(status, 200, "{sample}");
    assert_eq!(sample["kind"], "shapes", "{sample}");
    // the job door: each job runs under the detail its door recorded
    let queued = |token: Option<&str>, name: &str| {
        let (status, q) = server.request(
            "POST",
            "/api/ask/jobs",
            Some(&body(serde_json::json!({"document": doc, "name": name}))),
            token,
        );
        assert_eq!(status, 202, "{q}");
        q["job"].as_i64().unwrap()
    };
    let jobs = [queued(reader, "k7-plain"), queued(reviewer, "k7-quasi")];
    server.finish();
    for _ in jobs {
        run(&home, &["jobs", "work", "--once"], None);
    }
    let listed = run(&home, &["jobs", "list", "--all", "--json"], None);
    let listed: serde_json::Value = serde_json::from_str(&listed).unwrap();
    let handle_of = |id: i64| -> i64 {
        let job = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == id)
            .unwrap_or_else(|| panic!("no job {id}: {listed}"));
        assert_eq!(job["state"], "done", "{job}");
        job["result"]["handle"].as_i64().unwrap()
    };
    let handles: Vec<i64> = jobs.iter().map(|j| handle_of(*j)).collect();
    // a job's result says which columns its detail answered as shapes
    let shaped_of = |id: i64| {
        listed
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == id)
            .map(|j| j["result"]["shaped"].clone())
            .unwrap_or_default()
    };
    assert_eq!(shaped_of(jobs[0]), serde_json::json!(held));
    assert_eq!(shaped_of(jobs[1]), serde_json::json!([]));
    for id in jobs {
        let job = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == id)
            .unwrap();
        assert_eq!(job["result"]["held_back"], serde_json::json!([]), "{job}");
    }
    let server = Server::start(
        &home,
        2,
        &[
            "--auth",
            "token",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
    );
    let page = |h: i64| {
        let (status, page) = server.request(
            "GET",
            &format!("/api/ask/handles/{h}/rows?page=0"),
            None,
            ops,
        );
        assert_eq!(status, 200, "{page}");
        // a page's columns are objects with a name
        let mut page = page;
        if let Some(cols) = page["columns"].as_array() {
            let names: Vec<serde_json::Value> = cols
                .iter()
                .map(|c| c.get("name").cloned().unwrap_or_else(|| c.clone()))
                .collect();
            page["columns"] = names.into();
        }
        page
    };
    let (j_plain, j_quasi) = (page(handles[0]), page(handles[1]));
    server.finish();
    check("job", &j_plain, &j_quasi, &raw);
}

/// Record 55 K7 on aggregates (the chat sandbox bench, and the ruling of
/// 2026-10-12), on each backend: the bench's grouped question, the spread of
/// the age at the first visit, at every door that answers rows. Below
/// detail quasi the youngest and the oldest come back as their shapes, the
/// mean age as the number detail quasi sees, since the group holds 5
/// subjects or more, and the count of subjects as a number; each answer
/// says which columns it shaped and which it held back: a fresh run, the
/// cached run, the preview, the handle and a page of it, and a queued job.
/// The same question asked per subject, a group of one each, holds the mean
/// back as null at every door and says why. At detail quasi nothing is
/// shaped or held. The document as the bench wrote it, the column as an
/// option, is refused at the draft door with the form to write.
#[test]
fn every_door_says_which_columns_of_an_aggregate_it_shaped_or_held_back() {
    let dsn = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty());
    if dsn.is_none() {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
    }
    let reader = Some("a-reader-token-of-length");
    let reviewer = Some("a-reviewer-token-of-leng");
    let spread = |by: serde_json::Value, youngest: serde_json::Value, oldest: serde_json::Value| {
        serde_json::json!({
            "ast_version": 1,
            "name": "spread of age at the first visit in ms-cohort-a",
            "params": {"all": {"type": "text", "value": "all"}},
            "sets": {
                "scope": {"grain": "cohort", "where": [["=", {}, ["field", {}, "name"], "ms-cohort-a"]]},
                "people": {"grain": "subject", "of": "scope"},
                "visits": {"grain": "session", "of": "people", "bind": {
                    "n": ["ordinal", {}],
                    "age": ["age_at", {}, ["field", {}, "subject.birth_date"], ["field", {}, "first"]]
                }},
                "firsts": {"grain": "session", "from": "visits", "where": [["=", {}, ["field", {}, "n"], 1]]},
                "spread": {"grain": "group", "group": {"of": "firsts", "by": by}, "bind": {
                    "n_subjects": ["count", {"set": "firsts"}],
                    "youngest": youngest,
                    "oldest": oldest,
                    "mean_age": ["avg", {"set": "firsts"}, ["field", {}, "age"]]
                }}
            },
            "out": {"set": "spread", "level": "aggregate", "columns": [
                ["field", {}, "n_subjects"],
                ["field", {}, "youngest"],
                ["field", {}, "oldest"],
                ["field", {}, "mean_age"]
            ]}
        })
    };
    let min = serde_json::json!(["min", {"set": "firsts"}, ["field", {}, "age"]]);
    let max = serde_json::json!(["max", {"set": "firsts"}, ["field", {}, "age"]]);
    let doc = spread(
        serde_json::json!([["param", {}, "all"]]),
        min.clone(),
        max.clone(),
    );
    let each = spread(serde_json::json!([["field", {}, "subject.id"]]), min, max);
    let shaped = serde_json::json!(["youngest", "oldest"]);
    let none = serde_json::json!([]);
    let mean_held = serde_json::json!([{"column": "mean_age", "why": "a group under 5 subjects"}]);
    // a column of an answer, by its name
    fn column(answer: &serde_json::Value, name: &str) -> Vec<serde_json::Value> {
        let i = answer["columns"]
            .as_array()
            .unwrap_or_else(|| panic!("no columns: {answer}"))
            .iter()
            .position(|c| c == name || c["name"] == name)
            .unwrap_or_else(|| panic!("no column {name} in {answer}"));
        answer["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r[i].clone())
            .collect()
    }
    for (backend, dsn) in [("sqlite", None), ("postgres", dsn.clone())] {
        let home = match (backend, &dsn) {
            ("sqlite", _) => synthetic(),
            (_, Some(dsn)) => synthetic_postgres(dsn, HELD_SCHEMA),
            _ => continue,
        };
        let server = Server::start(
            &home,
            16,
            &[
                "--auth",
                "token",
                "--token",
                "a-reader-token-of-length=reader@lab:reader",
                "--token",
                "a-reviewer-token-of-leng=rev@lab:reviewer",
            ],
        );
        let ran = |document: &serde_json::Value, token: Option<&str>, fresh: bool| {
            let (status, answer) = server.request(
                "POST",
                "/api/ask/run",
                Some(&body(
                    serde_json::json!({"document": document, "fresh": fresh}),
                )),
                token,
            );
            assert_eq!(status, 200, "{backend}: {answer}");
            answer
        };
        let previewed = |document: &serde_json::Value, token: Option<&str>| {
            let (status, answer) = server.request(
                "POST",
                "/api/ask/preview",
                Some(&body(serde_json::json!({"document": document, "rows": 50}))),
                token,
            );
            assert_eq!(status, 200, "{backend}: {answer}");
            answer
        };
        let handle = |answer: &serde_json::Value| {
            let h = answer["handle"].as_i64().unwrap();
            let (status, page) = server.request(
                "GET",
                &format!("/api/ask/handles/{h}/rows?page=0"),
                None,
                reader,
            );
            assert_eq!(status, 200, "{backend}: {page}");
            let (status, shown) =
                server.request("GET", &format!("/api/ask/handles/{h}"), None, reader);
            assert_eq!(status, 200, "{backend}: {shown}");
            (page, shown)
        };

        // the bench's question: one group of 38
        let plain = ran(&doc, reader, true);
        let quasi = ran(&doc, reviewer, true);
        assert_eq!(plain["shaped"], shaped, "{backend}: {plain}");
        assert_eq!(plain["held_back"], none, "{backend}: {plain}");
        assert_eq!(quasi["shaped"], none, "{backend}: {quasi}");
        assert_eq!(quasi["held_back"], none, "{backend}: {quasi}");
        for name in ["youngest", "oldest"] {
            let raw = &column(&quasi, name)[0];
            assert!(raw.is_number(), "{name}: {quasi}");
            let text = match raw.as_f64() {
                Some(x) if x.fract() == 0.0 => format!("{}", x as i64),
                _ => raw.to_string(),
            };
            assert_eq!(
                column(&plain, name)[0],
                serde_json::json!(nils_ask::validate::shape(&text)),
                "{backend}: {name}"
            );
        }
        assert!(column(&plain, "mean_age")[0].is_f64(), "{backend}: {plain}");
        assert_eq!(column(&plain, "mean_age"), column(&quasi, "mean_age"));
        assert!(column(&plain, "n_subjects")[0].as_i64().unwrap() > 20);
        assert_eq!(column(&plain, "n_subjects"), column(&quasi, "n_subjects"));
        let cached = ran(&doc, reader, false);
        assert_eq!(cached["cached"], true, "{backend}: {cached}");
        assert_eq!(cached["handle"], plain["handle"]);
        assert_eq!(cached["shaped"], shaped, "{backend}: {cached}");
        assert_eq!(cached["held_back"], none, "{backend}: {cached}");
        assert_eq!(column(&cached, "mean_age"), column(&plain, "mean_age"));
        let p_plain = previewed(&doc, reader);
        assert_eq!(p_plain["shaped"], shaped, "{backend}: {p_plain}");
        assert_eq!(p_plain["held_back"], none, "{backend}: {p_plain}");
        assert_eq!(column(&p_plain, "oldest"), column(&plain, "oldest"));
        let p_quasi = previewed(&doc, reviewer);
        assert_eq!(p_quasi["shaped"], none);
        assert_eq!(p_quasi["held_back"], none);
        let (page, shown) = handle(&plain);
        assert_eq!(page["shaped"], shaped, "{backend}: {page}");
        assert_eq!(page["held_back"], none, "{backend}: {page}");
        assert_eq!(column(&page, "mean_age"), column(&plain, "mean_age"));
        let flagged: Vec<&str> = page["columns"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["shaped"] == true)
            .filter_map(|c| c["name"].as_str())
            .collect();
        assert_eq!(flagged, vec!["youngest", "oldest"], "{backend}: {page}");
        assert_eq!(shown["shaped"], shaped, "{backend}: {shown}");
        assert_eq!(shown["held_back"], none, "{backend}: {shown}");

        // per subject: a group of one each, its mean held back and named
        let e_plain = ran(&each, reader, true);
        let e_quasi = ran(&each, reviewer, true);
        assert_eq!(e_plain["held_back"], mean_held, "{backend}: {e_plain}");
        assert_eq!(e_plain["shaped"], shaped, "{backend}: {e_plain}");
        assert_eq!(e_quasi["held_back"], none, "{backend}: {e_quasi}");
        assert!(
            column(&e_plain, "mean_age").iter().all(|v| v.is_null()),
            "{backend}: {e_plain}"
        );
        assert!(
            column(&e_quasi, "mean_age").iter().any(|v| v.is_number()),
            "{backend}: {e_quasi}"
        );
        assert_eq!(
            column(&e_plain, "n_subjects"),
            column(&e_quasi, "n_subjects")
        );
        let e_cached = ran(&each, reader, false);
        assert_eq!(e_cached["cached"], true, "{backend}: {e_cached}");
        assert_eq!(e_cached["held_back"], mean_held, "{backend}: {e_cached}");
        let e_preview = previewed(&each, reader);
        assert_eq!(e_preview["held_back"], mean_held, "{backend}: {e_preview}");
        assert!(column(&e_preview, "mean_age").iter().all(|v| v.is_null()));
        let (e_page, e_shown) = handle(&e_plain);
        assert_eq!(e_page["held_back"], mean_held, "{backend}: {e_page}");
        assert_eq!(e_shown["held_back"], mean_held, "{backend}: {e_shown}");
        let why: Vec<&serde_json::Value> = e_page["columns"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c.get("held_back"))
            .collect();
        assert_eq!(why, vec!["a group under 5 subjects"], "{backend}: {e_page}");

        // the document as the bench wrote it, the column as an option
        let bench = spread(
            serde_json::json!([["param", {}, "all"]]),
            serde_json::json!(["min", {"set": "firsts", "column": ["field", {}, "age"]}]),
            serde_json::json!(["max", {"set": "firsts", "field": "age"}]),
        );
        let (status, drafted) = server.request(
            "POST",
            "/api/ask/draft",
            Some(&body(serde_json::json!({"text": bench.to_string()}))),
            reader,
        );
        assert_eq!(status, 200, "{backend}: {drafted}");
        assert_eq!(drafted["document"], serde_json::Value::Null, "{drafted}");
        let issues = drafted["diagnosis"]["issues"].as_array().unwrap();
        let at = |path: &str| {
            issues
                .iter()
                .find(|i| i["path"] == path)
                .unwrap_or_else(|| panic!("nothing at {path}: {drafted}"))
        };
        assert_eq!(at("sets.spread.bind.youngest")["code"], "unknown_field");
        assert_eq!(
            at("sets.spread.bind.youngest")["next"],
            r#"write ["min", {set: firsts}, ["field",{},"age"]]"#
        );
        assert_eq!(
            at("sets.spread.bind.oldest")["next"],
            r#"write ["max", {set: firsts}, ["field", {}, "age"]]"#
        );

        // a queued job runs under the detail its door recorded and says the
        // same in its result
        let queued = |document: &serde_json::Value, name: &str| {
            let (status, q) = server.request(
                "POST",
                "/api/ask/jobs",
                Some(&body(
                    serde_json::json!({"document": document, "name": name}),
                )),
                reader,
            );
            assert_eq!(status, 202, "{backend}: {q}");
            q["job"].as_i64().unwrap()
        };
        let jobs = [queued(&each, "held-each"), queued(&doc, "held-spread")];
        server.finish();
        for _ in jobs {
            run(&home, &["jobs", "work", "--once"], None);
        }
        let listed: serde_json::Value =
            serde_json::from_str(&run(&home, &["jobs", "list", "--all", "--json"], None)).unwrap();
        let result = |id: i64| {
            let job = listed
                .as_array()
                .unwrap()
                .iter()
                .find(|j| j["id"] == id)
                .unwrap_or_else(|| panic!("no job {id}: {listed}"));
            assert_eq!(job["state"], "done", "{backend}: {job}");
            job["result"].clone()
        };
        assert_eq!(result(jobs[0])["held_back"], mean_held, "{backend}");
        assert_eq!(result(jobs[0])["shaped"], shaped, "{backend}");
        assert_eq!(result(jobs[1])["held_back"], none, "{backend}");
        assert_eq!(result(jobs[1])["shaped"], shaped, "{backend}");
        if let Some(dsn) = &dsn {
            drop_schema(dsn, HELD_SCHEMA);
        }
    }
}

/// The schema the Postgres half of the held-back door test registers in.
const HELD_SCHEMA: &str = "nils_ask_serve_held_test";

/// Wave 7a: two datasets planted on a synthetic home, as the ask reads
/// them. Two source places, each with a digest root and its batch under
/// its folder, and a root place above both; the stacks of every subject
/// whose id is 1 modulo 3 first read under the first, 2 modulo 3 under the
/// second, the rest under neither; and one stack of a subject of the first
/// read under the second. What a door must answer, per dataset: its T1w
/// stacks (rows and subjects), its stacks, its subjects; the subject of
/// both; and the second dataset's place.
struct Planted {
    t1w: std::collections::BTreeMap<&'static str, (i64, i64)>,
    stacks: std::collections::BTreeMap<Option<&'static str>, i64>,
    subjects: std::collections::BTreeMap<&'static str, std::collections::BTreeSet<i64>>,
    shared: i64,
    small: i64,
}

fn plant_datasets(home: &TempDir, dir: &TempDir) -> Planted {
    use nils_registry::place::{self, New, Role};
    use nils_registry::schema::table;
    use nils_registry::{Insert, Param};
    use std::collections::{BTreeMap, BTreeSet};
    let mut registry = nils_registry::home::Home::new(home.path()).open().unwrap();
    let store = registry.store();
    let add = |store: &mut nils_registry::Store, name: &str, path: &Path, d: serde_json::Value| {
        place::add(
            store,
            &New {
                name,
                role: Role::Source,
                path: &path.display().to_string(),
                guarantees: serde_json::json!({}),
                probed: serde_json::Value::Null,
                handling: serde_json::Value::Null,
                dataset: d,
            },
        )
        .unwrap()
    };
    add(
        store,
        "archive",
        dir.path(),
        serde_json::json!({"kind": "root"}),
    );
    let (mut batches, mut sources) = (Vec::new(), Vec::new());
    let mut small = 0;
    for name in ["study-big", "study-small"] {
        let tree = dir.path().join(name).join("derivatives/dcm-anon");
        std::fs::create_dir_all(&tree).unwrap();
        let id = add(store, name, &dir.path().join(name), serde_json::Value::Null);
        if name == "study-small" {
            small = id;
        }
        let root = tree.canonicalize().unwrap().display().to_string();
        let now = "2026-10-09T08:00:00Z";
        let source = store
            .insert(
                &Insert::new(
                    table("source"),
                    &["root", "root_canonical", "first_seen_at"],
                )
                .returning(&["id"]),
                &[vec![
                    Param::from(root.as_str()),
                    Param::from(root.as_str()),
                    Param::from(now),
                ]],
            )
            .unwrap()[0]
            .int(0)
            .unwrap();
        let batch = store
            .insert(
                &Insert::new(
                    table("ingest_batch"),
                    &[
                        "source_id",
                        "name",
                        "config",
                        "started_at",
                        "finished_at",
                        "state",
                    ],
                )
                .returning(&["id"]),
                &[vec![
                    Param::Int(source),
                    Param::from("read"),
                    Param::from("{}"),
                    Param::from(now),
                    Param::from(now),
                    Param::from("done"),
                ]],
            )
            .unwrap()[0]
            .int(0)
            .unwrap();
        batches.push(batch);
        sources.push(source);
    }
    // the stacks a stack set sees, with their subject, session, T1w or not
    let seen = |store: &mut nils_registry::Store| -> Vec<(i64, i64, Option<i64>, i64, bool)> {
        store
            .query(
                "SELECT st.id, se.subject_id, sc.id, st.first_batch_id, \
                 EXISTS (SELECT 1 FROM classification_axis b WHERE b.stack_id = st.id AND b.axis = 'base' AND b.value = 'T1w') \
                 FROM stack st JOIN series se ON se.id = st.series_id JOIN study sy ON sy.id = se.study_id \
                 JOIN subject su ON su.id = se.subject_id JOIN stack_fingerprint f ON f.stack_id = st.id \
                 LEFT JOIN session_cache_study scs ON scs.study_id = sy.id AND scs.window_days = 0 \
                 LEFT JOIN session_cache sc ON sc.id = scs.session_id AND sc.subject_id = se.subject_id \
                 WHERE NOT EXISTS (SELECT 1 FROM classification_axis x WHERE x.stack_id = st.id AND x.axis = 'disposition' AND x.value = 'excluded') \
                 ORDER BY st.id",
                &[],
            )
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r.int(0).unwrap(),
                    r.int(1).unwrap(),
                    r.opt_int(2).unwrap(),
                    r.int(3).unwrap(),
                    r.int(4).unwrap() == 1,
                )
            })
            .collect()
    };
    let all = seen(store);
    let (mut big, mut small_stacks) = (Vec::new(), Vec::new());
    let mut by_session: BTreeMap<i64, Vec<(i64, i64)>> = BTreeMap::new();
    for (stack, subject, session, _, _) in &all {
        match subject % 3 {
            1 => big.push(*stack),
            2 => small_stacks.push(*stack),
            _ => {}
        }
        if let Some(s) = session
            && subject % 3 == 1
        {
            by_session.entry(*s).or_default().push((*stack, *subject));
        }
    }
    let (moved, shared) = *by_session
        .values()
        .find(|v| v.len() >= 2)
        .expect("a session of two stacks")
        .last()
        .unwrap();
    big.retain(|s| *s != moved);
    small_stacks.push(moved);
    for (batch, ids) in [(batches[0], &big), (batches[1], &small_stacks)] {
        let ids: Vec<String> = ids.iter().map(i64::to_string).collect();
        store
            .execute(
                &format!(
                    "UPDATE stack SET first_batch_id = {batch} WHERE id IN ({})",
                    ids.join(", ")
                ),
                &[],
            )
            .unwrap();
    }
    // each tree holds a file of its stacks, as a read records them (record
    // 55): a dataset is a folder of stacks, and its stacks are the ones it
    // holds a file of
    for (source, ids) in [(sources[0], &big), (sources[1], &small_stacks)] {
        let held: BTreeSet<i64> = ids.iter().copied().collect();
        nils_registry::location::record(store, source, &held, "2026-10-09T08:00:00Z").unwrap();
    }
    let mut planted = Planted {
        t1w: BTreeMap::new(),
        stacks: BTreeMap::new(),
        subjects: BTreeMap::new(),
        shared,
        small,
    };
    let mut t1w_subjects: BTreeMap<&'static str, BTreeSet<i64>> = BTreeMap::new();
    for (_, subject, _, batch, t1w) in seen(store) {
        let ds = if batch == batches[0] {
            Some("study-big")
        } else if batch == batches[1] {
            Some("study-small")
        } else {
            None
        };
        *planted.stacks.entry(ds).or_default() += 1;
        if let Some(ds) = ds {
            planted.subjects.entry(ds).or_default().insert(subject);
            if t1w {
                planted.t1w.entry(ds).or_default().0 += 1;
                t1w_subjects.entry(ds).or_default().insert(subject);
            }
        }
    }
    for (ds, subjects) in t1w_subjects {
        planted.t1w.entry(ds).or_default().1 = subjects.len() as i64;
    }
    planted
}

/// Wave 7a: the ask's `dataset` field at the doors, for a reader at detail
/// plain, since a dataset's name is technical: the catalog lists it on the
/// stack, session and subject levels and names the datasets (the root
/// above them is none); the run and the preview count a dataset's T1w
/// stacks; the value sampler lists the names as values; a subject of both
/// datasets is found under each; a queued job groups the stacks by
/// dataset and its handle's rows say so; and a dataset retired while the
/// engine runs, which moves no epoch, is no dataset at the next request.
#[test]
fn the_dataset_field_answers_at_every_door_that_runs_a_question() {
    let home = synthetic();
    let dir = TempDir::new("ask-serve-datasets");
    let planted = plant_datasets(&home, &dir);
    let tokens = [
        "--auth",
        "token",
        "--token",
        "a-reader-token-of-length=reader@lab:reader",
    ];
    let reader = Some("a-reader-token-of-length");
    let server = Server::start(&home, 12, &tokens);
    // the catalog names the datasets, and each level's page from just
    // before the field starts with it
    let (status, catalog) = server.request("GET", "/api/ask/catalog", None, reader);
    assert_eq!(status, 200, "{catalog}");
    assert_eq!(
        catalog["datasets"],
        serde_json::json!(["study-big", "study-small"]),
        "{}",
        catalog["datasets"]
    );
    for level in ["stack", "session", "subject"] {
        let (status, page) = server.request(
            "GET",
            // `datas`, past the subject's `data_tier` (2026-12-06)
            &format!("/api/ask/catalog/{level}?after=datas"),
            None,
            reader,
        );
        assert_eq!(status, 200, "{page}");
        let f = &page["fields"][0];
        assert_eq!(f["path"], "dataset", "{level}: {page}");
        assert_eq!(f["class"], "technical", "{f}");
        assert_eq!(f["type"], "text", "{f}");
        assert!(
            f["description"].as_str().unwrap().contains("dataset"),
            "{f}"
        );
    }
    let t1w = serde_json::json!({
        "ast_version": 1,
        "name": "T1w of study-big",
        "sets": {"t1": {"grain": "stack", "where": [
            ["=", {}, ["field", {}, "dataset"], "study-big"],
            ["=", {}, ["axis", {}, "base"], "T1w"]
        ]}},
        "out": {"set": "t1", "level": "count"}
    });
    let (n, subjects) = planted.t1w["study-big"];
    assert!(n > 0, "nothing planted");
    // the run door
    let (status, ran) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(serde_json::json!({"document": t1w, "fresh": true}))),
        reader,
    );
    assert_eq!(status, 200, "{ran}");
    assert_eq!(ran["rows"][0], serde_json::json!([n, subjects]), "{ran}");
    // the preview door
    let (status, shown) = server.request(
        "POST",
        "/api/ask/preview",
        Some(&body(serde_json::json!({"document": t1w}))),
        reader,
    );
    assert_eq!(status, 200, "{shown}");
    assert_eq!(
        shown["rows"][0],
        serde_json::json!([n, subjects]),
        "{shown}"
    );
    // the value sampler: names, as values, at plain
    let (status, sample) =
        server.request("GET", "/api/ask/catalog/stack/dataset/values", None, reader);
    assert_eq!(status, 200, "{sample}");
    assert_eq!(sample["kind"], "values", "{sample}");
    for ds in ["study-big", "study-small"] {
        let n = planted.stacks[&Some(ds)];
        assert!(
            sample["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i[0] == ds && i[1] == n),
            "{ds} {n}: {sample}"
        );
    }
    // a subject of both datasets is of each
    for ds in ["study-big", "study-small"] {
        let (status, people) = server.request(
            "POST",
            "/api/ask/run",
            Some(&body(serde_json::json!({"document": {
                "ast_version": 1,
                "sets": {"people": {"grain": "subject", "where": [["=", {}, ["field", {}, "dataset"], ds]]}},
                "out": {"set": "people", "level": "record", "columns": [["field", {}, "id"]],
                        "order": [[["field", {}, "id"], "asc"]]}
            }, "fresh": true}))),
            reader,
        );
        assert_eq!(status, 200, "{people}");
        let i = people["columns"]
            .as_array()
            .unwrap()
            .iter()
            .position(|c| c == "id" || c["name"] == "id")
            .unwrap();
        let got: std::collections::BTreeSet<i64> = people["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r[i].as_i64().unwrap())
            .collect();
        assert_eq!(got, planted.subjects[ds], "{ds}");
        assert!(got.contains(&planted.shared), "{ds}");
    }
    // a queued job groups the stacks by dataset
    let grouped = serde_json::json!({
        "ast_version": 1,
        "name": "stacks by dataset",
        "sets": {
            "t": {"grain": "stack"},
            "g": {"grain": "group", "group": {"of": "t", "by": [["field", {}, "dataset"]]}}
        },
        "out": {"set": "g", "level": "aggregate", "columns": [["field", {}, "dataset"], ["field", {}, "_rows"]]}
    });
    let (status, queued) = server.request(
        "POST",
        "/api/ask/jobs",
        Some(&body(
            serde_json::json!({"document": grouped, "name": "by-dataset"}),
        )),
        reader,
    );
    assert_eq!(status, 202, "{queued}");
    let job = queued["job"].as_i64().unwrap();
    // the second dataset retired while the engine runs: no epoch moves,
    // and the next request reads the places in force
    run(
        &home,
        &["place", "retire", &planted.small.to_string()],
        None,
    );
    let (status, catalog) = server.request("GET", "/api/ask/catalog", None, reader);
    assert_eq!(status, 200, "{catalog}");
    assert_eq!(catalog["datasets"], serde_json::json!(["study-big"]));
    let (status, refused) = server.request(
        "POST",
        "/api/ask/validate",
        Some(&body(serde_json::json!({"document": {
            "ast_version": 1,
            "sets": {"t": {"grain": "stack", "where": [["=", {}, ["field", {}, "dataset"], "study-small"]]}},
            "out": {"set": "t", "level": "count"}
        }}))),
        reader,
    );
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused.to_string().contains("study-small is not a dataset"),
        "{refused}"
    );
    server.finish();
    // the worker runs the job; its handle's rows group the stacks, the
    // retired dataset's under none
    run(&home, &["jobs", "work", "--once"], None);
    let listed = run(&home, &["jobs", "list", "--all", "--json"], None);
    let listed: serde_json::Value = serde_json::from_str(&listed).unwrap();
    let done = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == job)
        .unwrap_or_else(|| panic!("no job {job}: {listed}"));
    assert_eq!(done["state"], "done", "{done}");
    let handle = done["result"]["handle"].as_i64().unwrap();
    let server = Server::start(&home, 1, &tokens);
    let (status, page) = server.request(
        "GET",
        &format!("/api/ask/handles/{handle}/rows?page=0"),
        None,
        reader,
    );
    server.finish();
    assert_eq!(status, 200, "{page}");
    let names: Vec<String> = page["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap_or_default().to_string())
        .collect();
    let at = |n: &str| names.iter().position(|c| c == n).unwrap();
    let rows: std::collections::BTreeMap<Option<String>, i64> = page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r[at("dataset")].as_str().map(str::to_string),
                r[at("_rows")].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        std::collections::BTreeMap::from([
            (
                None,
                planted.stacks[&None] + planted.stacks[&Some("study-small")]
            ),
            (
                Some("study-big".to_string()),
                planted.stacks[&Some("study-big")]
            ),
        ]),
        "{page}"
    );
}

/// The schema the Postgres half of a door test registers in.
const DRAFT_SCHEMA: &str = "nils_ask_serve_draft_test";

fn drop_schema(dsn: &str, schema: &str) {
    if let Ok(mut store) = nils_registry::Store::connect_postgres(dsn, "public") {
        let _ = store.batch(&format!(
            "DROP SCHEMA IF EXISTS {schema} CASCADE; DROP SCHEMA IF EXISTS {schema}_linkage CASCADE"
        ));
    }
}

/// [`synthetic`] on Postgres, in a schema of its own, dropped first so a
/// run killed mid-test leaves nothing that refuses the next.
fn synthetic_postgres(dsn: &str, schema: &str) -> TempDir {
    drop_schema(dsn, schema);
    let home = TempDir::new("ask-serve-home");
    run(&home, &["key", "add", "k"], Some("an ask serve test key\n"));
    run(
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
    run(&home, &["synth", "--seed", "11", "--subjects", "48"], None);
    run(&home, &["session", "rebuild"], None);
    home
}

/// The chat sandbox bench (2026-10-12), on each backend: a `bucket` bound
/// without its unit passed the validator and failed the compiler while the
/// draft door's diagnosis counted, so the door answered a bare 500. The
/// draft door refuses it now with the reason and the form to write, as it
/// refuses any malformed clause; the run door refuses the same document;
/// the diagnose door refuses what only the compiler refuses (a parameter
/// without a value) before it counts; and the form named drafts and is
/// stored.
#[test]
fn the_draft_door_refuses_a_bucket_without_its_unit_with_its_form() {
    let dsn = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty());
    if dsn.is_none() {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
    }
    let document = |month: serde_json::Value| {
        serde_json::json!({
            "ast_version": 1,
            "name": "visits by month",
            "sets": {
                "people": {"grain": "subject"},
                "visits": {"grain": "session", "of": "people", "bind": {"month": month}},
                "by_month": {
                    "grain": "group",
                    "group": {"of": "visits", "by": [["field", {}, "month"]]},
                    "bind": {"n": ["count", {"set": "visits"}]}
                }
            },
            "out": {"set": "by_month", "level": "aggregate",
                    "columns": [["field", {}, "month"], ["field", {}, "n"]]}
        })
    };
    let bench = document(serde_json::json!(["bucket", {}, ["field", {}, "first"]]));
    let named = document(serde_json::json!(["bucket", {"unit": "month"}, ["field", {}, "first"]]));
    let mut unbound = document(serde_json::json!([
        "shift",
        {},
        ["field", {}, "first"],
        ["param", {}, "later"]
    ]));
    unbound["params"] = serde_json::json!({"later": {"type": "integer"}});
    let form = r#"write ["bucket", {unit: month}, ["field",{},"first"]]"#;
    for (backend, dsn) in [("sqlite", None), ("postgres", dsn)] {
        let home = match (backend, &dsn) {
            ("sqlite", _) => synthetic(),
            (_, Some(dsn)) => synthetic_postgres(dsn, DRAFT_SCHEMA),
            _ => continue,
        };
        let server = Server::start(&home, 5, &[]);
        let (status, drafted) = server.request(
            "POST",
            "/api/ask/draft",
            Some(&body(serde_json::json!({"text": bench.to_string()}))),
            None,
        );
        assert_eq!(status, 200, "{backend}: {drafted}");
        let d = &drafted["diagnosis"];
        assert_eq!(d["valid"], false, "{backend}: {drafted}");
        assert!(drafted["document"].is_null(), "{backend}: {drafted}");
        assert_eq!(d["issues"][0]["code"], "not_compilable", "{backend}: {d}");
        assert_eq!(d["issues"][0]["path"], "sets.visits.bind.month", "{d}");
        assert_eq!(
            d["issues"][0]["message"], "bucket needs its unit: year, month or day",
            "{d}"
        );
        assert_eq!(d["issues"][0]["next"], form, "{d}");
        assert_eq!(d["next"], serde_json::json!([form]), "{d}");
        // the run door refuses the same document as a document
        let (status, ran) = server.request(
            "POST",
            "/api/ask/run",
            Some(&body(serde_json::json!({"document": bench}))),
            None,
        );
        assert_eq!(status, 400, "{backend}: {ran}");
        assert_eq!(ran["error"], "the document is refused", "{ran}");
        assert_eq!(ran["next"], serde_json::json!([form]), "{ran}");
        // what only the compiler refuses, the diagnosis refuses before it
        // counts anything
        let (status, diagnosed) = server.request(
            "POST",
            "/api/ask/diagnose",
            Some(&body(serde_json::json!({"document": unbound}))),
            None,
        );
        assert_eq!(status, 200, "{backend}: {diagnosed}");
        assert_eq!(diagnosed["valid"], false, "{backend}: {diagnosed}");
        assert_eq!(
            diagnosed["issues"][0]["code"], "not_compilable",
            "{diagnosed}"
        );
        assert_eq!(
            diagnosed["issues"][0]["path"], "sets.visits.bind.month",
            "{diagnosed}"
        );
        assert_eq!(
            diagnosed["issues"][0]["message"], "parameter later has no value",
            "{diagnosed}"
        );
        assert_eq!(diagnosed["funnel"], serde_json::json!([]), "{diagnosed}");
        let (status, drafted) = server.request(
            "POST",
            "/api/ask/draft",
            Some(&body(serde_json::json!({"text": unbound.to_string()}))),
            None,
        );
        assert_eq!(status, 200, "{backend}: {drafted}");
        assert_eq!(drafted["diagnosis"]["valid"], false, "{drafted}");
        assert!(drafted["document"].is_null(), "{drafted}");
        // the form named drafts, and is stored
        let (status, drafted) = server.request(
            "POST",
            "/api/ask/draft",
            Some(&body(serde_json::json!({"text": named.to_string()}))),
            None,
        );
        assert_eq!(status, 200, "{backend}: {drafted}");
        assert_eq!(drafted["diagnosis"]["valid"], true, "{backend}: {drafted}");
        assert!(drafted["document"].is_number(), "{backend}: {drafted}");
        server.finish();
        if let Some(dsn) = &dsn
            && backend == "postgres"
        {
            drop_schema(dsn, DRAFT_SCHEMA);
        }
    }
}

/// What only the compiler refuses of a document the validator passes: a
/// parameter declared without a value, read by a binding.
fn unbound() -> serde_json::Value {
    serde_json::json!({
        "ast_version": 1,
        "name": "visits shifted by a parameter without a value",
        "params": {"later": {"type": "integer"}},
        "sets": {
            "people": {"grain": "subject"},
            "visits": {"grain": "session", "of": "people", "bind": {
                "month": ["shift", {}, ["field", {}, "first"], ["param", {}, "later"]]
            }}
        },
        "out": {"set": "visits", "level": "record", "columns": [["field", {}, "month"]]}
    })
}

/// The compiler's refusal of [`unbound`], as every door that runs a
/// question answers it: 400, as a validation refusal is, with the
/// compiler's words at the path it names.
fn refused_as_a_document(backend: &str, door: &str, status: u16, refused: &serde_json::Value) {
    assert_eq!(status, 400, "{backend} {door}: {refused}");
    assert_eq!(refused["error"], "the document is refused", "{refused}");
    assert_eq!(refused["disclosure"], "safe", "{refused}");
    let issues = refused["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{refused}");
    assert_eq!(issues[0]["code"], "not_compilable", "{refused}");
    assert_eq!(issues[0]["path"], "sets.visits.bind.month", "{refused}");
    assert_eq!(
        issues[0]["message"], "parameter later has no value",
        "{refused}"
    );
    assert_eq!(
        refused["next"],
        serde_json::json!([
            "change the document as the message says; validate compiles what run would"
        ]),
        "{refused}"
    );
}

/// One door that runs a question, sent [`unbound`] on each backend, the
/// Postgres half in a schema of its own. The jobs door also queues
/// nothing.
fn compile_refusal_at(door: &str, schema: &str, request: serde_json::Value) {
    let dsn = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty());
    if dsn.is_none() {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
    }
    for (backend, dsn) in [("sqlite", None), ("postgres", dsn)] {
        let home = match (backend, &dsn) {
            ("sqlite", _) => synthetic(),
            (_, Some(dsn)) => synthetic_postgres(dsn, schema),
            _ => continue,
        };
        let jobs = || -> usize {
            let listed = run(&home, &["jobs", "list", "--all", "--json"], None);
            serde_json::from_str::<serde_json::Value>(&listed)
                .unwrap()
                .as_array()
                .map_or(0, Vec::len)
        };
        let before = jobs();
        let server = Server::start(&home, 1, &[]);
        let (status, refused) = server.request("POST", door, Some(&body(request.clone())), None);
        refused_as_a_document(backend, door, status, &refused);
        server.finish();
        assert_eq!(jobs(), before, "{backend} {door}: nothing is queued");
        if let Some(dsn) = &dsn
            && backend == "postgres"
        {
            drop_schema(dsn, schema);
        }
    }
}

/// 2026-10-12: what only the compiler refuses, a parameter without a
/// value, was a bare 500 at the run door; it is refused as a document.
#[test]
fn the_run_door_refuses_what_only_the_compiler_refuses() {
    compile_refusal_at(
        "/api/ask/run",
        "nils_ask_serve_compile_run",
        serde_json::json!({"document": unbound()}),
    );
}

/// The same at the preview door, whose answer compiles the document.
#[test]
fn the_preview_door_refuses_what_only_the_compiler_refuses() {
    compile_refusal_at(
        "/api/ask/preview",
        "nils_ask_serve_compile_preview",
        serde_json::json!({"document": unbound()}),
    );
}

/// The same at the explain door, which compiles for both backends.
#[test]
fn the_explain_door_refuses_what_only_the_compiler_refuses() {
    compile_refusal_at(
        "/api/ask/explain",
        "nils_ask_serve_compile_explain",
        serde_json::json!({"document": unbound()}),
    );
}

/// The jobs door queued such a document, and the worker failed on it; it
/// refuses it before anything is queued, as it refuses what the validator
/// refuses (Wave 4c section 6.1).
#[test]
fn the_jobs_door_refuses_what_only_the_compiler_refuses_before_it_queues() {
    compile_refusal_at(
        "/api/ask/jobs",
        "nils_ask_serve_compile_jobs",
        serde_json::json!({"document": unbound(), "name": "never-queued"}),
    );
}

/// 2026-10-12: a `picked` whose role the served pack does not pick read no
/// rows, and the run door answered 200 with none. It is refused as a
/// document, naming the roles the pack picks, on each backend; a role the
/// pack picks runs.
#[test]
fn the_run_door_refuses_a_picked_role_the_pack_does_not_pick() {
    let dsn = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty());
    if dsn.is_none() {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
    }
    let schema = "nils_ask_serve_picked_role";
    let main_scans = |role: &str| {
        serde_json::json!({"document": {
            "ast_version": 1,
            "name": "main scans of a role",
            "sets": {"t": {"grain": "stack", "where": [["picked", {"role": role}]]}},
            "out": {"set": "t", "level": "count"}
        }})
    };
    for (backend, dsn) in [("sqlite", None), ("postgres", dsn)] {
        let home = match (backend, &dsn) {
            ("sqlite", _) => synthetic(),
            (_, Some(dsn)) => synthetic_postgres(dsn, schema),
            _ => continue,
        };
        let server = Server::start(&home, 2, &[]);
        let (status, refused) =
            server.request("POST", "/api/ask/run", Some(&body(main_scans("t2"))), None);
        assert_eq!(status, 400, "{backend}: {refused}");
        assert_eq!(refused["error"], "the document is refused", "{refused}");
        let issue = &refused["issues"][0];
        assert_eq!(issue["code"], "unknown_value", "{refused}");
        assert_eq!(issue["path"], "sets.t.where[0]", "{refused}");
        assert_eq!(
            issue["message"], "picked reads no role named t2; the pack's roles are t1w, flair, t2w",
            "{refused}"
        );
        let (status, ran) =
            server.request("POST", "/api/ask/run", Some(&body(main_scans("t2w"))), None);
        assert_eq!(status, 200, "{backend}: {ran}");
        server.finish();
        if let Some(dsn) = &dsn
            && backend == "postgres"
        {
            drop_schema(dsn, schema);
        }
    }
}

/// 2026-10-12, found by the chat bench: the catalog door listed cohorts by
/// name and size only, so the chat could not say which cohort was made
/// third. Each cohort it lists says when it was made, as the cohorts door
/// says it, and the cohort level carries the cohort's own dates, made and
/// retired, as technical fields, on each backend.
#[test]
fn the_catalog_door_says_when_each_cohort_was_made() {
    let dsn = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty());
    if dsn.is_none() {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
    }
    let schema = "nils_ask_serve_cohort_dates";
    for (backend, dsn) in [("sqlite", None), ("postgres", dsn)] {
        let home = match (backend, &dsn) {
            ("sqlite", _) => synthetic(),
            (_, Some(dsn)) => synthetic_postgres(dsn, schema),
            _ => continue,
        };
        let server = Server::start(&home, 3, &[]);
        let (status, catalog) = server.request("GET", "/api/ask/catalog", None, None);
        assert_eq!(status, 200, "{backend}: {catalog}");
        let (status, cohorts) = server.request("GET", "/api/cohorts", None, None);
        assert_eq!(status, 200, "{backend}: {cohorts}");
        let made: std::collections::BTreeMap<String, String> = cohorts
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["name"].as_str().unwrap().to_string(),
                    c["created_at"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        let listed = catalog["cohorts"].as_array().unwrap();
        assert!(!listed.is_empty(), "{backend}: {catalog}");
        for c in listed {
            let name = c["name"].as_str().unwrap();
            assert_eq!(c["created_at"], made[name], "{backend}: {c}");
        }
        let (status, level) = server.request("GET", "/api/ask/catalog/cohort", None, None);
        assert_eq!(status, 200, "{backend}: {level}");
        for path in ["created_at", "retired_at"] {
            let f = level["fields"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["path"] == path)
                .unwrap_or_else(|| panic!("{backend}: no cohort.{path} in {level}"));
            assert_eq!(f["class"], "technical", "{backend}: {f}");
            assert_eq!(f["type"], "timestamp", "{backend}: {f}");
        }
        server.finish();
        if let Some(dsn) = &dsn
            && backend == "postgres"
        {
            drop_schema(dsn, schema);
        }
    }
}

/// The backends a door test runs on, the Postgres half in a schema of its
/// own when a DSN is set.
fn backends(schema: &str) -> Vec<(&'static str, TempDir, Option<String>)> {
    let dsn = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty());
    let mut out = vec![("sqlite", synthetic(), None)];
    match dsn {
        Some(dsn) => out.push(("postgres", synthetic_postgres(&dsn, schema), Some(dsn))),
        None => eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped"),
    }
    out
}

/// One count a run answers, at the run door.
fn counted(server: &Server, backend: &str, document: serde_json::Value) -> i64 {
    let (status, ran) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(serde_json::json!({"document": document}))),
        None,
    );
    assert_eq!(status, 200, "{backend}: {ran}");
    ran["rows"][0][0]
        .as_i64()
        .unwrap_or_else(|| panic!("{ran}"))
}

/// 2026-10-12: Postgres compares no date with text, and the run door
/// answered `first >= "2020-01-01"` with 500 there, the kind of filter the
/// chat writes. A date written as text, a day or an instant, is read as a
/// date wherever it meets one: a comparison, a list, a date function, an
/// instant of a cohort's. Each answers what a date parameter answers, the
/// same on both backends.
#[test]
fn the_run_door_reads_a_date_written_as_text_as_a_date() {
    let schema = "nils_ask_serve_dates_as_text";
    let sessions = |clauses: serde_json::Value| {
        serde_json::json!({
            "ast_version": 1,
            "name": "sessions against a date written as text",
            "sets": {"s": {"grain": "session", "where": clauses}},
            "out": {"set": "s", "level": "count"}
        })
    };
    let mut answers: Vec<(&str, Vec<i64>)> = Vec::new();
    for (backend, home, dsn) in backends(schema) {
        let server = Server::start(&home, 9, &[]);
        let mut by_param = sessions(serde_json::json!([[
            ">=",
            {},
            ["field", {}, "first"],
            ["param", {}, "since"]
        ]]));
        by_param["params"] = serde_json::json!({"since": {"type": "date", "value": "2010-01-01"}});
        let want = counted(&server, backend, by_param);
        assert!(want > 0, "{backend}: some session is since 2010");
        let day = counted(
            &server,
            backend,
            sessions(serde_json::json!([[
                ">=",
                {},
                ["field", {}, "first"],
                "2010-01-01"
            ]])),
        );
        let instant = counted(
            &server,
            backend,
            sessions(serde_json::json!([[
                ">=",
                {},
                ["field", {}, "first"],
                "2010-01-01T00:00:00Z"
            ]])),
        );
        let flipped = counted(
            &server,
            backend,
            sessions(serde_json::json!([[
                "<=",
                {},
                "2010-01-01",
                ["field", {}, "first"]
            ]])),
        );
        assert_eq!((day, instant, flipped), (want, want, want), "{backend}");
        let between = counted(
            &server,
            backend,
            sessions(serde_json::json!([
                [">=", {}, ["field", {}, "first"], "2010-01-01"],
                ["<", {}, ["field", {}, "first"], "2015-01-01T00:00:00Z"]
            ])),
        );
        let listed = counted(
            &server,
            backend,
            sessions(serde_json::json!([[
                "not_in",
                {},
                ["field", {}, "first"],
                ["1990-01-01", "1991-02-02T10:00:00Z"]
            ]])),
        );
        let since = counted(
            &server,
            backend,
            sessions(serde_json::json!([[
                ">=",
                {},
                ["days_between", {}, ["field", {}, "first"], "2010-01-01"],
                0
            ]])),
        );
        assert_eq!(since, want, "{backend}");
        // a cohort's instant of making against a day and an instant
        let cohorts = |clause: serde_json::Value| {
            serde_json::json!({
                "ast_version": 1,
                "sets": {"c": {"grain": "cohort", "where": [clause]}},
                "out": {"set": "c", "level": "count"}
            })
        };
        let made = counted(
            &server,
            backend,
            cohorts(serde_json::json!([
                ">=",
                {},
                ["field", {}, "created_at"],
                "2020-01-01"
            ])),
        );
        let before = counted(
            &server,
            backend,
            cohorts(serde_json::json!([
                "<",
                {},
                ["field", {}, "created_at"],
                "2020-01-01T00:00:00Z"
            ])),
        );
        assert_eq!((made, before), (2, 0), "{backend}");
        server.finish();
        answers.push((backend, vec![want, between, listed]));
        if let Some(dsn) = &dsn {
            drop_schema(dsn, schema);
        }
    }
    let first = &answers[0].1;
    for (backend, seen) in &answers {
        assert_eq!(seen, first, "{backend} answers as {}", answers[0].0);
    }
}

/// 2026-10-12: a text that writes no date, met by a date, is refused as a
/// document at every door, on both backends, where SQLite compared it as
/// text and Postgres answered 500: at the clause by validate, and where
/// only the compiler can tell the date it meets (a binding), at the
/// clause by the compiler; a date parameter holds a date.
#[test]
fn a_text_that_writes_no_date_is_refused_where_a_date_meets_it() {
    let schema = "nils_ask_serve_no_date";
    let forms = "a date is written YYYY-MM-DD, or YYYY-MM-DDTHH:MM:SSZ in UTC";
    for (backend, home, dsn) in backends(schema) {
        let server = Server::start(&home, 4, &[]);
        let slashed = serde_json::json!({
            "ast_version": 1,
            "sets": {"s": {"grain": "session", "where": [[">=", {}, ["field", {}, "first"], "2020/01/01"]]}},
            "out": {"set": "s", "level": "count"}
        });
        for door in ["/api/ask/validate", "/api/ask/run"] {
            let (status, refused) = server.request(
                "POST",
                door,
                Some(&body(serde_json::json!({"document": slashed}))),
                None,
            );
            assert_eq!(status, 400, "{backend} {door}: {refused}");
            let issue = &refused["issues"][0];
            assert_eq!(issue["code"], "unknown_value", "{refused}");
            assert_eq!(issue["path"], "sets.s.where[0]", "{refused}");
            assert_eq!(issue["message"], "2020/01/01 is not a date", "{refused}");
            assert!(
                issue["next"].as_str().unwrap().starts_with(forms),
                "{refused}"
            );
        }
        // a binding the validator cannot read as a date, which the compiler can
        let bound = serde_json::json!({
            "ast_version": 1,
            "sets": {"s": {"grain": "session",
                           "bind": {"due": ["shift", {}, ["field", {}, "first"], 30]},
                           "where": [[">", {}, ["field", {}, "due"], "soon"]]}},
            "out": {"set": "s", "level": "count"}
        });
        let (status, refused) = server.request(
            "POST",
            "/api/ask/run",
            Some(&body(serde_json::json!({"document": bound}))),
            None,
        );
        assert_eq!(status, 400, "{backend}: {refused}");
        assert_eq!(refused["issues"][0]["code"], "not_compilable", "{refused}");
        assert_eq!(refused["issues"][0]["path"], "sets.s.where[0]", "{refused}");
        assert_eq!(
            refused["issues"][0]["message"],
            format!("soon is not a date; {forms}"),
            "{refused}"
        );
        // a date parameter holds a date
        let mut by_param = slashed.clone();
        by_param["sets"]["s"]["where"] =
            serde_json::json!([[">=", {}, ["field", {}, "first"], ["param", {}, "since"]]]);
        by_param["params"] = serde_json::json!({"since": {"type": "date", "value": "2020-02-30"}});
        let (status, refused) = server.request(
            "POST",
            "/api/ask/run",
            Some(&body(serde_json::json!({"document": by_param}))),
            None,
        );
        assert_eq!(status, 400, "{backend}: {refused}");
        assert_eq!(refused["issues"][0]["path"], "params.since", "{refused}");
        assert_eq!(
            refused["issues"][0]["message"], "2020-02-30 is not a date",
            "{refused}"
        );
        server.finish();
        if let Some(dsn) = &dsn {
            drop_schema(dsn, schema);
        }
    }
}

/// 2026-10-12: a stored document whose session scheme was removed since
/// it was stored answered 500 at the run door, and at the jobs door once
/// it checked what the compiler refuses. Every door that reads a stored
/// document now refuses it with 409, naming the document, the scheme gone
/// and what to do, and queues nothing; the same document carried in the
/// request is refused with 400; and the command line, which runs a queued
/// ask, refuses it with exit 2. On each backend.
#[test]
fn a_stored_document_whose_scheme_is_gone_is_refused_with_what_to_do() {
    let schema = "nils_ask_serve_scheme_gone";
    let ask = serde_json::json!({
        "ast_version": 1,
        "name": "visits under a kept scheme",
        "scheme": "visits",
        "sets": {"s": {"grain": "session"}},
        "out": {"set": "s", "level": "count"}
    });
    let doors = [
        "/api/ask/run",
        "/api/ask/jobs",
        "/api/ask/validate",
        "/api/ask/explain",
        "/api/ask/preview",
        "/api/ask/diagnose",
        "/api/ask/describe",
        "/api/ask/options",
        "/api/ask/profile",
        "/api/ask/documents",
    ];
    for (backend, home, dsn) in backends(schema) {
        let file = home.path().join("visits.yml");
        std::fs::write(&file, "session:\n  window_days: 30\n").unwrap();
        run(
            &home,
            &["session", "scheme", "add", "visits", file.to_str().unwrap()],
            None,
        );
        let server = Server::start(&home, 1, &[]);
        let (status, stored) = server.request(
            "POST",
            "/api/ask/documents",
            Some(&body(serde_json::json!({"document": ask}))),
            None,
        );
        assert_eq!(status, 200, "{backend}: {stored}");
        let id = stored["document"].as_i64().unwrap();
        server.finish();
        run(&home, &["session", "scheme", "remove", "visits"], None);
        let jobs = || -> usize {
            let listed = run(&home, &["jobs", "list", "--all", "--json"], None);
            serde_json::from_str::<serde_json::Value>(&listed)
                .unwrap()
                .as_array()
                .map_or(0, Vec::len)
        };
        let queued = jobs();
        let server = Server::start(&home, doors.len() + 2, &[]);
        let gone = format!(
            "document {id} reads the session scheme visits, which this registry no longer keeps"
        );
        let refused_as_gone = |door: &str, status: u16, refused: &serde_json::Value| {
            assert_eq!(status, 409, "{backend} {door}: {refused}");
            assert_eq!(refused["error"], "the document is refused", "{refused}");
            let issue = &refused["issues"][0];
            assert_eq!(issue["code"], "scheme_mismatch", "{refused}");
            assert_eq!(issue["path"], "scheme", "{refused}");
            assert_eq!(issue["message"], gone.as_str(), "{refused}");
            let next = issue["next"].as_str().unwrap();
            assert!(
                next.starts_with("store the document again with a scheme the registry keeps")
                    && next.contains("`nils session scheme add visits FILE`"),
                "{refused}"
            );
        };
        for door in doors {
            let (status, refused) = server.request(
                "POST",
                door,
                Some(&body(serde_json::json!({"document_id": id}))),
                None,
            );
            refused_as_gone(door, status, &refused);
        }
        let (status, refused) = server.request(
            "POST",
            "/api/ask/start",
            Some(&body(serde_json::json!({"from": {"document": id}}))),
            None,
        );
        refused_as_gone("/api/ask/start", status, &refused);
        // the same document, carried in the request
        let (status, refused) = server.request(
            "POST",
            "/api/ask/run",
            Some(&body(serde_json::json!({"document": ask}))),
            None,
        );
        assert_eq!(status, 400, "{backend}: {refused}");
        assert_eq!(refused["issues"][0]["code"], "scheme_mismatch", "{refused}");
        assert_eq!(
            refused["issues"][0]["message"], "no session scheme named visits is kept",
            "{refused}"
        );
        server.finish();
        assert_eq!(jobs(), queued, "{backend}: nothing is queued");
        // the command line, as the worker runs a queued ask
        let out = nils()
            .arg("--registry")
            .arg(home.path())
            .args(["ask", "run", "--document", &id.to_string()])
            .args(["--pack-dir", packs().to_str().unwrap()])
            .env("USER", "anna")
            .env("HOSTNAME", "ward-3")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{backend}: {stderr}");
        assert!(
            stderr.contains(&format!("scheme_mismatch at scheme: {gone}")),
            "{backend}: {stderr}"
        );
        if let Some(dsn) = &dsn {
            drop_schema(dsn, schema);
        }
    }
}

/// Record 55 K7, small counts at plain (the ruling of 2026-10-12), at every
/// door on both backends: the subjects per ten-year band of their age at the
/// first visit hold the band of 2 back, and the band of 8 beside it, at a
/// run, its cached answer, the preview, the handle and a page of it, and a
/// queued job; the diagnosis holds the stages an age chose of few, or that
/// dropped few; the profile of a set an age chose holds its counts; a count
/// of 2 subjects an age chose is null. At detail quasi every count is a
/// number.
#[test]
fn every_door_holds_a_count_under_five_that_an_age_chose() {
    let dsn = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty());
    if dsn.is_none() {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
    }
    let reader = Some("a-reader-token-of-length");
    let reviewer = Some("a-reviewer-token-of-leng");
    let sets = serde_json::json!({
        "people": {"grain": "subject"},
        "visits": {"grain": "session", "of": "people", "bind": {
            "n": ["ordinal", {}],
            "age": ["age_at", {}, ["field", {}, "subject.birth_date"], ["field", {}, "first"]],
            "band": ["+", {}, ["*", {}, ["round", {"key": true}, ["/", {}, ["-", {}, ["field", {}, "age"], 9.5], 10], 0], 10], 5]
        }},
        "firsts": {"grain": "session", "from": "visits", "where": [
            ["=", {}, ["field", {}, "n"], 1],
            ["not_null", {}, ["field", {}, "age"]]
        ]},
        "bands": {"grain": "group", "group": {"of": "firsts", "by": [["field", {}, "band"]]}},
        "older": {"grain": "session", "from": "firsts", "where": [[">=", {}, ["field", {}, "age"], 45]]}
    });
    let bands = serde_json::json!({
        "ast_version": 1,
        "name": "subjects per ten-year band of their age at the first visit",
        "sets": sets,
        "out": {"set": "bands", "level": "aggregate",
            "columns": [["field", {}, "band"], ["field", {}, "_subjects"]],
            "order": [[["field", {}, "band"], "asc"]]}
    });
    let few = serde_json::json!({
        "ast_version": 1,
        "name": "subjects 45 or older at their first visit",
        "sets": sets,
        "out": {"set": "older", "level": "count"}
    });
    let why = nils_ask::validate::held_count_why();
    let held = serde_json::json!([{"column": "_subjects", "why": why}]);
    let none = serde_json::json!([]);
    let subjects = |answer: &serde_json::Value, name: &str| -> Vec<serde_json::Value> {
        let i = answer["columns"]
            .as_array()
            .unwrap_or_else(|| panic!("no columns: {answer}"))
            .iter()
            .position(|c| c == name || c["name"] == name)
            .unwrap_or_else(|| panic!("no column {name} in {answer}"));
        answer["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r[i].clone())
            .collect()
    };
    for (backend, dsn) in [("sqlite", None), ("postgres", dsn.clone())] {
        let home = match (backend, &dsn) {
            ("sqlite", _) => synthetic(),
            (_, Some(dsn)) => synthetic_postgres(dsn, SMALL_SCHEMA),
            _ => continue,
        };
        let server = Server::start(
            &home,
            13,
            &[
                "--auth",
                "token",
                "--token",
                "a-reader-token-of-length=reader@lab:reader",
                "--token",
                "a-reviewer-token-of-leng=rev@lab:reviewer",
            ],
        );
        let post = |path: &str, b: serde_json::Value, token: Option<&str>| {
            let (status, answer) = server.request("POST", path, Some(&body(b)), token);
            assert_eq!(status, 200, "{backend} {path}: {answer}");
            answer
        };
        let get = |path: &str| {
            let (status, answer) = server.request("GET", path, None, reader);
            assert_eq!(status, 200, "{backend} {path}: {answer}");
            answer
        };

        // the bands: 8, 34 and 2 subjects
        let quasi = post(
            "/api/ask/run",
            serde_json::json!({"document": bands, "fresh": true}),
            reviewer,
        );
        assert_eq!(quasi["held_back"], none, "{backend}: {quasi}");
        assert_eq!(
            subjects(&quasi, "_subjects"),
            vec![
                serde_json::json!(8),
                serde_json::json!(34),
                serde_json::json!(2)
            ],
            "{backend}: {quasi}"
        );
        let plain = post(
            "/api/ask/run",
            serde_json::json!({"document": bands, "fresh": true}),
            reader,
        );
        let shown = vec![
            serde_json::Value::Null,
            serde_json::json!(34),
            serde_json::Value::Null,
        ];
        assert_eq!(plain["held_back"], held, "{backend}: {plain}");
        assert_eq!(subjects(&plain, "_subjects"), shown, "{backend}: {plain}");
        let cached = post(
            "/api/ask/run",
            serde_json::json!({"document": bands}),
            reader,
        );
        assert_eq!(cached["cached"], true, "{backend}: {cached}");
        assert_eq!(cached["held_back"], held, "{backend}: {cached}");
        assert_eq!(subjects(&cached, "_subjects"), shown);
        let previewed = post(
            "/api/ask/preview",
            serde_json::json!({"document": bands, "rows": 50}),
            reader,
        );
        assert_eq!(previewed["held_back"], held, "{backend}: {previewed}");
        assert_eq!(subjects(&previewed, "_subjects"), shown);
        let h = plain["handle"].as_i64().unwrap();
        let page = get(&format!("/api/ask/handles/{h}/rows?page=0"));
        assert_eq!(page["held_back"], held, "{backend}: {page}");
        assert_eq!(subjects(&page, "_subjects"), shown);
        assert_eq!(get(&format!("/api/ask/handles/{h}"))["held_back"], held);

        // the count of 2 an age chose, and whether any is
        let count = post(
            "/api/ask/run",
            serde_json::json!({"document": few, "fresh": true}),
            reader,
        );
        assert_eq!(
            subjects(&count, "subjects"),
            vec![serde_json::Value::Null],
            "{backend}: {count}"
        );
        let count = post(
            "/api/ask/run",
            serde_json::json!({"document": few, "fresh": true}),
            reviewer,
        );
        assert_eq!(
            subjects(&count, "subjects"),
            vec![serde_json::json!(2)],
            "{backend}: {count}"
        );

        // the diagnosis: the subjects with an age dropped 4 of 48, the
        // older are 2
        let stages = |d: &serde_json::Value, set: &str| -> Vec<serde_json::Value> {
            d["funnel"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|s| s["set"] == set)
                .cloned()
                .collect()
        };
        let d = post(
            "/api/ask/diagnose",
            serde_json::json!({"document": few}),
            reader,
        );
        assert_eq!(
            stages(&d, "firsts")[2]["subjects"],
            serde_json::Value::Null,
            "{backend}: {d}"
        );
        assert_eq!(stages(&d, "firsts")[2]["held_back"], why.as_str());
        assert_eq!(stages(&d, "older")[1]["subjects"], serde_json::Value::Null);
        assert_eq!(stages(&d, "people")[0]["subjects"], 48);
        let d = post(
            "/api/ask/diagnose",
            serde_json::json!({"document": few}),
            reviewer,
        );
        assert_eq!(stages(&d, "firsts")[2]["subjects"], 44, "{backend}: {d}");
        assert_eq!(stages(&d, "older")[1]["subjects"], 2);

        // the profile of the set an age chose
        let p = post(
            "/api/ask/profile",
            serde_json::json!({"document": few, "set": "older"}),
            reader,
        );
        assert_eq!(
            p["counts"]["subjects"],
            serde_json::Value::Null,
            "{backend}: {p}"
        );
        assert_eq!(
            p["counts"]["sessions"],
            serde_json::Value::Null,
            "{backend}: {p}"
        );
        let p = post(
            "/api/ask/profile",
            serde_json::json!({"document": few, "set": "older"}),
            reviewer,
        );
        assert_eq!(p["counts"]["subjects"], 2, "{backend}: {p}");

        // a queued job says the same in its result
        let (status, q) = server.request(
            "POST",
            "/api/ask/jobs",
            Some(&body(
                serde_json::json!({"document": bands, "name": "small-bands"}),
            )),
            reader,
        );
        assert_eq!(status, 202, "{backend}: {q}");
        let job = q["job"].as_i64().unwrap();
        server.finish();
        run(&home, &["jobs", "work", "--once"], None);
        let listed: serde_json::Value =
            serde_json::from_str(&run(&home, &["jobs", "list", "--all", "--json"], None)).unwrap();
        let done = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == job)
            .unwrap_or_else(|| panic!("no job {job}: {listed}"));
        assert_eq!(done["state"], "done", "{backend}: {done}");
        assert_eq!(done["result"]["held_back"], held, "{backend}: {done}");
        if let Some(dsn) = &dsn {
            drop_schema(dsn, SMALL_SCHEMA);
        }
    }
}

/// The schema the Postgres half of the small counts door test registers in.
const SMALL_SCHEMA: &str = "nils_ask_serve_small_test";

/// Record 55 K7, small lists at plain (the ruling of 2026-10-13), at every
/// door on both backends: a list of the first visits of the 2 subjects 45
/// or older answers no row at plain, names every column as held back and
/// gives no row count, at a run, its cached answer, the preview, the handle,
/// the list of handles, a page, a queued job and the CSV export; the handle
/// is no source, neither for a run nor for a start; the diagnosis with keys
/// holds the stage. A list of 36 subjects is answered at plain, and the
/// reviewer at detail quasi lists the 2.
#[test]
fn every_door_holds_a_list_of_fewer_than_five_that_an_age_chose() {
    let dsn = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty());
    if dsn.is_none() {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
    }
    let reader = Some("a-reader-token-of-length");
    let reviewer = Some("a-reviewer-token-of-leng");
    let list = |from: i64| {
        serde_json::json!({
            "ast_version": 1,
            "name": format!("the first visits of the subjects {from} or older"),
            "sets": {
                "people": {"grain": "subject"},
                "visits": {"grain": "session", "of": "people", "bind": {
                    "n": ["ordinal", {}],
                    "age": ["age_at", {}, ["field", {}, "subject.birth_date"], ["field", {}, "first"]]
                }},
                "older": {"grain": "session", "from": "visits", "where": [
                    ["=", {}, ["field", {}, "n"], 1],
                    [">=", {}, ["field", {}, "age"], from]
                ]}
            },
            "out": {"set": "older", "level": "record", "columns": [["field", {}, "n"]]}
        })
    };
    let (few, many) = (list(45), list(35));
    let why = nils_ask::validate::held_list_why();
    let held = serde_json::json!([
        {"column": "_key", "why": why},
        {"column": "_subject", "why": why},
        {"column": "n", "why": why}
    ]);
    for (backend, dsn) in [("sqlite", None), ("postgres", dsn.clone())] {
        let home = match (backend, &dsn) {
            ("sqlite", _) => synthetic(),
            (_, Some(dsn)) => synthetic_postgres(dsn, LIST_SCHEMA),
            _ => continue,
        };
        let server = Server::start(
            &home,
            12,
            &[
                "--auth",
                "token",
                "--token",
                "a-reader-token-of-length=reader@lab:reader",
                "--token",
                "a-reviewer-token-of-leng=rev@lab:reviewer",
            ],
        );
        let post = |path: &str, b: serde_json::Value, token: Option<&str>, want: u16| {
            let (status, answer) = server.request("POST", path, Some(&body(b)), token);
            assert_eq!(status, want, "{backend} {path}: {answer}");
            answer
        };
        let get = |path: &str, want: u16| {
            let (status, answer) = server.request("GET", path, None, reader);
            assert_eq!(status, want, "{backend} {path}: {answer}");
            answer
        };

        // at detail quasi: the 2 subjects' first visits
        let quasi = post(
            "/api/ask/run",
            serde_json::json!({"document": few, "fresh": true}),
            reviewer,
            200,
        );
        assert_eq!(quasi["row_count"], 2, "{backend}: {quasi}");
        assert_eq!(quasi["held_back"], serde_json::json!([]));

        // at detail plain: no row, every column held, no length
        let plain = post(
            "/api/ask/run",
            serde_json::json!({"document": few, "fresh": true}),
            reader,
            200,
        );
        assert_eq!(plain["rows"], serde_json::json!([]), "{backend}: {plain}");
        assert_eq!(plain["row_count"], serde_json::Value::Null, "{backend}");
        assert_eq!(plain["pages"], 0);
        assert_eq!(plain["truncated"], false);
        assert_eq!(plain["held_back"], held, "{backend}: {plain}");
        let cached = post(
            "/api/ask/run",
            serde_json::json!({"document": few}),
            reader,
            200,
        );
        assert_eq!(cached["cached"], true, "{backend}: {cached}");
        assert_eq!(cached["rows"], serde_json::json!([]));
        assert_eq!(cached["row_count"], serde_json::Value::Null);
        assert_eq!(cached["held_back"], held, "{backend}: {cached}");
        let previewed = post(
            "/api/ask/preview",
            serde_json::json!({"document": few, "rows": 50}),
            reader,
            200,
        );
        assert_eq!(previewed["rows"], serde_json::json!([]), "{backend}");
        assert_eq!(previewed["held_back"], held, "{backend}: {previewed}");

        // the handle: no length, no page, every column held
        let h = plain["handle"].as_i64().unwrap();
        let one = get(&format!("/api/ask/handles/{h}"), 200);
        assert_eq!(
            one["row_count"],
            serde_json::Value::Null,
            "{backend}: {one}"
        );
        assert_eq!(one["pages"], 0);
        assert_eq!(one["held_back"], held);
        let all = get("/api/ask/handles?limit=50", 200);
        let listed = all["handles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == h)
            .unwrap_or_else(|| panic!("{backend}: no handle {h} in {all}"))
            .clone();
        assert_eq!(listed["row_count"], serde_json::Value::Null, "{backend}");
        get(&format!("/api/ask/handles/{h}/rows?page=0"), 404);

        // no source: a start from it, and a set read from it
        let start = post(
            "/api/ask/start",
            serde_json::json!({"from": {"handle": h}}),
            reader,
            409,
        );
        assert!(
            start["error"]
                .as_str()
                .is_some_and(|e| e.contains("holds no rows")),
            "{backend}: {start}"
        );
        post(
            "/api/ask/run",
            serde_json::json!({"document": {
                "ast_version": 1,
                "sets": {"t": {"grain": "session", "from": format!("handle:{h}")}},
                "out": {"set": "t", "level": "count"}
            }}),
            reader,
            409,
        );

        // the diagnosis with keys holds the stage
        let d = post(
            "/api/ask/diagnose",
            serde_json::json!({"document": few, "keys": true}),
            reader,
            200,
        );
        let last = d["funnel"]
            .as_array()
            .unwrap()
            .iter()
            .rfind(|s| s["set"] == "older")
            .unwrap()
            .clone();
        assert_eq!(last["subjects"], serde_json::Value::Null, "{backend}: {d}");
        assert!(last.get("keys").is_none(), "{backend}: {last}");

        // 36 subjects: listed at plain
        let listed = post(
            "/api/ask/run",
            serde_json::json!({"document": many, "fresh": true}),
            reader,
            200,
        );
        assert_eq!(listed["row_count"], 36, "{backend}: {listed}");
        assert_eq!(listed["held_back"], serde_json::json!([]));

        // a queued job says the same in its result
        let q = post(
            "/api/ask/jobs",
            serde_json::json!({"document": few, "name": "small-list"}),
            reader,
            202,
        );
        let job = q["job"].as_i64().unwrap();
        server.finish();
        run(&home, &["jobs", "work", "--once"], None);
        let jobs: serde_json::Value =
            serde_json::from_str(&run(&home, &["jobs", "list", "--all", "--json"], None)).unwrap();
        let done = jobs
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == job)
            .unwrap_or_else(|| panic!("no job {job}: {jobs}"));
        assert_eq!(done["state"], "done", "{backend}: {done}");
        assert_eq!(done["result"]["held_back"], held, "{backend}: {done}");
        assert_eq!(done["result"]["row_count"], serde_json::Value::Null);

        // the CSV export: the header alone
        let csv = run(
            &home,
            &["ask", "handles", "export", "--handle", &h.to_string()],
            None,
        );
        assert_eq!(csv.trim_end(), "_key,_subject,n", "{backend}: {csv}");
        if let Some(dsn) = &dsn {
            drop_schema(dsn, LIST_SCHEMA);
        }
    }
}

/// The schema the Postgres half of the small lists door test registers in.
const LIST_SCHEMA: &str = "nils_ask_serve_list_test";

/// Record 55 K6: an assistant's draft is a card on the Query page's list only
/// once a person keeps it. The draft door stores a draft nobody kept; the
/// list answers the kept cards, the drafts with `kept=no` and both with
/// `kept=all`; keeping and putting back are a person's acts under query:work,
/// refused for a caller who may only see and for a caller that acts as an
/// agent; the mark sits on the first document of the line, so keeping any
/// version keeps the line and the first keeper stays; storing a document the
/// request carries as a person keeps its card, as an agent keeps nothing, and
/// naming one already stored keeps nothing; and the doors are listed and in
/// the policy.
#[test]
fn a_draft_is_listed_as_a_card_only_when_a_person_keeps_it() {
    let home = synthetic();
    let server = Server::start(
        &home,
        28,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=seer@lab:query:see",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
            "--token",
            "a-second-operator-token-=bo@lab:operator",
        ],
    );
    let reader = Some("a-reader-token-of-length");
    let ops = Some("an-operator-token-of-len");
    let bo = Some("a-second-operator-token-");
    let agent = [("X-Nils-Actor", r#"{"kind":"agent","name":"assistant"}"#)];
    let ids = |listed: &serde_json::Value| -> Vec<i64> {
        listed["documents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["document"].as_i64().unwrap())
            .collect()
    };
    let list = |query: &str, who: Option<&str>| {
        let (status, listed) =
            server.request("GET", &format!("/api/ask/documents{query}"), None, who);
        assert_eq!(status, 200, "{listed}");
        listed
    };
    // the assistant drafts, as the agent it acts as: stored, and nobody's card
    let text = serde_json::to_string(&plain("women over forty")).unwrap();
    let (status, drafted) = server.request_with(
        "POST",
        "/api/ask/draft",
        Some(&body(serde_json::json!({"text": text}))),
        ops,
        &agent,
    );
    assert_eq!(status, 200, "{drafted}");
    let draft = drafted["document"].as_i64().expect("stored");
    let listed = list("", ops);
    assert!(!ids(&listed).contains(&draft), "{listed}");
    assert_eq!(
        (listed["cards"].as_i64(), listed["drafts"].as_i64()),
        (Some(0), Some(1)),
        "{listed}"
    );
    let listed = list("?kept=no", ops);
    assert_eq!(ids(&listed), [draft], "{listed}");
    assert!(listed["documents"][0]["kept"].is_null(), "{listed}");
    assert_eq!(ids(&list("?kept=all", ops)), [draft]);
    let (status, refused) = server.request("GET", "/api/ask/documents?kept=maybe", None, ops);
    assert_eq!(status, 400, "{refused}");
    // a document says whether its card is kept
    let (status, read) =
        server.request("GET", &format!("/api/ask/documents/{draft}"), None, reader);
    assert_eq!(status, 200, "{read}");
    assert!(read["kept"].is_null(), "{read}");
    // keeping is a person's act, under query:work
    let door = format!("/api/ask/documents/{draft}/kept");
    let (status, refused) = server.request_with("PUT", &door, None, ops, &agent);
    assert_eq!(status, 403, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("a person's act"),
        "{refused}"
    );
    let (status, refused) = server.request("PUT", &door, None, reader);
    assert_eq!(status, 403, "{refused}");
    let (status, refused) = server.request_with("DELETE", &door, None, ops, &agent);
    assert_eq!(status, 403, "{refused}");
    let (status, nothing) = server.request("PUT", "/api/ask/documents/999999/kept", None, ops);
    assert_eq!(status, 404, "{nothing}");
    let (status, nothing) = server.request("DELETE", "/api/ask/documents/999999/kept", None, ops);
    assert_eq!(status, 404, "{nothing}");
    assert!(ids(&list("", ops)).is_empty());
    // a person keeps it: who and when, and it is a card
    let (status, kept) = server.request("PUT", &door, None, ops);
    assert_eq!(status, 200, "{kept}");
    assert_eq!(
        (kept["document"].as_i64(), kept["first"].as_i64()),
        (Some(draft), Some(draft))
    );
    assert_eq!(kept["kept"]["by"], "ops@lab", "{kept}");
    let at = kept["kept"]["at"].as_str().expect("when").to_string();
    assert!(at.ends_with('Z') && at.len() == 20, "{at}");
    let listed = list("", reader);
    assert_eq!(ids(&listed), [draft], "{listed}");
    assert_eq!(listed["documents"][0]["kept"], kept["kept"], "{listed}");
    assert_eq!(
        (listed["cards"].as_i64(), listed["drafts"].as_i64()),
        (Some(1), Some(0)),
        "{listed}"
    );
    assert!(ids(&list("?kept=no", ops)).is_empty());
    let (_, read) = server.request("GET", &format!("/api/ask/documents/{draft}"), None, reader);
    assert_eq!(read["kept"], kept["kept"], "{read}");
    // another person keeping it leaves the first keeper
    let (status, again) = server.request("PUT", &door, None, bo);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["kept"]["by"], "ops@lab", "{again}");
    assert_eq!(again["kept"]["at"], at.as_str(), "{again}");
    // put back, it is a draft again, kept=no lists it, and nothing was deleted
    let (status, back) = server.request("DELETE", &door, None, bo);
    assert_eq!(status, 200, "{back}");
    assert!(back["kept"].is_null(), "{back}");
    assert!(ids(&list("", ops)).is_empty());
    assert_eq!(ids(&list("?kept=no", ops)), [draft]);
    // naming a document already stored, as keeping a draft under a parent does, keeps nothing
    let (status, named) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(serde_json::json!({"document_id": draft}))),
        ops,
    );
    assert_eq!(status, 200, "{named}");
    assert_eq!(named["document"], draft, "{named}");
    assert!(named["kept"].is_null(), "{named}");
    // storing a document the request carries, as a person, keeps its card; as an agent keeps nothing
    let (status, card) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(
            serde_json::json!({"document": plain("a card by hand")}),
        )),
        bo,
    );
    assert_eq!(status, 200, "{card}");
    assert_eq!(card["kept"]["by"], "bo@lab", "{card}");
    let card_id = card["document"].as_i64().unwrap();
    let (status, proposed) = server.request_with(
        "POST",
        "/api/ask/documents",
        Some(&body(serde_json::json!({"document": plain("a proposal")}))),
        ops,
        &agent,
    );
    assert_eq!(status, 200, "{proposed}");
    assert!(proposed["kept"].is_null(), "{proposed}");
    let proposal = proposed["document"].as_i64().unwrap();
    assert_eq!(ids(&list("", ops)), [card_id]);
    // a version stored under a draft is part of its line: keeping the version keeps the line
    let (status, version) = server.request_with(
        "POST",
        "/api/ask/documents",
        Some(&body(
            serde_json::json!({"document": plain("a proposal, narrowed"), "parent": proposal}),
        )),
        ops,
        &agent,
    );
    assert_eq!(status, 200, "{version}");
    assert_eq!(version["parent"], proposal, "{version}");
    let version = version["document"].as_i64().unwrap();
    let (status, kept_line) = server.request(
        "PUT",
        &format!("/api/ask/documents/{version}/kept"),
        None,
        ops,
    );
    assert_eq!(status, 200, "{kept_line}");
    assert_eq!(kept_line["first"], proposal, "{kept_line}");
    let listed = list("", ops);
    let row = listed["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["document"] == version)
        .unwrap_or_else(|| panic!("{listed}"));
    assert_eq!(
        (row["versions"].as_i64(), row["kept"]["by"].as_str()),
        (Some(2), Some("ops@lab")),
        "{row}"
    );
    assert_eq!(ids(&listed), [version, card_id], "{listed}");
    // the doors are listed and have their policy rows
    let (status, caps) = server.request("GET", "/api/capabilities", None, ops);
    assert_eq!(status, 200, "{caps}");
    for door in [
        "PUT /api/ask/documents/{id}/kept",
        "DELETE /api/ask/documents/{id}/kept",
    ] {
        assert!(
            caps["doors"].as_array().unwrap().iter().any(|d| d == door),
            "{door}"
        );
        let row = caps["policy"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["door"] == door)
            .unwrap_or_else(|| panic!("{door}"));
        assert_eq!(row["grant"], "query:work", "{row}");
        assert_eq!(row["writes"], true, "{row}");
    }
    server.finish();
}

/// Every read of the clinical events made slow, on a registry where each
/// statement answers in milliseconds: the table is put aside under another
/// name and a view takes its place that counts to some millions before its
/// first row (SQLite has no sleep). A statement that reads events then takes
/// far longer than the 250 ms the test below gives an answer, and one that
/// reads none is as fast as before.
fn slow_events(home: &TempDir) {
    let registry = rusqlite::Connection::open(home.path().join("registry.db")).unwrap();
    registry
        .execute_batch(
            "ALTER TABLE event RENAME TO event_kept; \
             CREATE VIEW event AS SELECT e.* FROM event_kept e WHERE \
             (WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 6000000) \
              SELECT count(*) FROM c) > 0",
        )
        .unwrap();
}

/// 2026-11-13, met on an install: a question whose statement is slow was
/// stopped at the answer's limit when it ran as a job, with the advice to
/// queue it as a job; its draft answered 504 with nothing stored, so no
/// caller could tell a wrong document from a slow one or had an id to queue.
/// Here the answer's limit and the draft's time are 250 ms and the statement
/// takes seconds: the draft is valid, stored and says its counts ran out of
/// time; the doors whose whole work is the statement answer 504 with a code,
/// the document and the job path; and the job runs past the answer's limit
/// to a whole answer, and fails in a job's own words only past a job's time.
#[test]
fn a_slow_question_is_drafted_valid_and_answered_as_a_job() {
    let home = synthetic();
    slow_events(&home);
    let server = Server::start(
        &home,
        1000,
        &[
            "--ask-caps",
            r#"{"sync_timeout_ms": 250, "draft_timeout_ms": 250}"#,
        ],
    );
    let events = serde_json::json!({
        "ast_version": 1,
        "sets": {"e": {"grain": "event"}},
        "out": {"set": "e", "level": "count"},
    });

    // the draft: valid, with its cost class, stored, the counts unavailable
    let (status, drafted) = server.request(
        "POST",
        "/api/ask/draft",
        Some(&body(serde_json::json!({"text": events.to_string()}))),
        None,
    );
    assert_eq!(status, 200, "{drafted}");
    let document = drafted["document"]
        .as_i64()
        .unwrap_or_else(|| panic!("a valid draft is stored: {drafted}"));
    let diagnosis = &drafted["diagnosis"];
    assert_eq!(diagnosis["valid"], true, "{drafted}");
    assert_eq!(diagnosis["issues"], serde_json::json!([]), "{drafted}");
    assert_eq!(diagnosis["cost"]["class"], "small", "{drafted}");
    assert_eq!(diagnosis["unavailable"]["code"], "timeout", "{drafted}");
    assert_eq!(diagnosis["unavailable"]["budget_ms"], 250, "{drafted}");
    assert_eq!(
        diagnosis["unavailable"]["parts"],
        serde_json::json!(["funnel", "drops", "ties", "coarse"]),
        "{drafted}"
    );
    let job_door = format!("POST /api/ask/jobs with document_id {document}");
    assert!(
        diagnosis["next"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().starts_with(&job_door)),
        "{drafted}"
    );
    let by_id = body(serde_json::json!({"document_id": document}));

    // whether a document is valid never waits for a statement
    let (status, valid) = server.request("POST", "/api/ask/validate", Some(&by_id), None);
    assert_eq!(status, 200, "{valid}");
    assert_eq!(valid["hash"], drafted["hash"], "{valid}");

    // the doors whose whole work is the statement: 504, said so that no
    // caller reads a refusal of the document in it
    for door in ["/api/ask/preview", "/api/ask/run"] {
        let (status, late) = server.request("POST", door, Some(&by_id), None);
        assert_eq!(status, 504, "{door}: {late}");
        assert_eq!(late["code"], "timeout", "{door}: {late}");
        assert_eq!(late["limit_ms"], 250, "{door}: {late}");
        assert_eq!(late["document_id"], document, "{door}: {late}");
        assert!(late.get("issues").is_none(), "{door}: {late}");
        assert!(
            late["next"].as_str().unwrap().starts_with(&job_door),
            "{door}: {late}"
        );
        let words = late["error"].as_str().unwrap();
        assert!(words.contains("ran past 250 ms"), "{door}: {words}");
        assert!(words.contains("POST /api/ask/jobs"), "{door}: {words}");
    }
    // a document the request carries has no id to name
    let (status, late) = server.request(
        "POST",
        "/api/ask/run",
        Some(&body(serde_json::json!({"document": events}))),
        None,
    );
    assert_eq!(status, 504, "{late}");
    assert_eq!(late["code"], "timeout", "{late}");
    assert!(late.get("document_id").is_none(), "{late}");
    // a preview takes a shorter time than the door's own, never a longer
    for (asked, limit) in [(100, 100), (60_000, 250)] {
        let (status, late) = server.request(
            "POST",
            "/api/ask/preview",
            Some(&body(
                serde_json::json!({"document_id": document, "timeout_ms": asked}),
            )),
            None,
        );
        assert_eq!(status, 504, "{late}");
        assert_eq!(late["limit_ms"], limit, "{late}");
    }

    // the diagnosis: the same facts, on a stored document by its id
    let (status, diagnosed) = server.request("POST", "/api/ask/diagnose", Some(&by_id), None);
    assert_eq!(status, 200, "{diagnosed}");
    assert_eq!(diagnosed["valid"], true, "{diagnosed}");
    assert_eq!(diagnosed["unavailable"]["code"], "timeout", "{diagnosed}");
    assert!(
        diagnosed["next"][0]
            .as_str()
            .unwrap()
            .starts_with(&job_door),
        "{diagnosed}"
    );

    // the command line prints the same facts
    let url = format!("http://127.0.0.1:{}", server.port);
    let file = home.path().join("events.ask.json");
    std::fs::write(&file, events.to_string()).unwrap();
    let printed = run(
        &home,
        &[
            "ask",
            "draft",
            "--server",
            &url,
            "--file",
            file.to_str().unwrap(),
        ],
        None,
    );
    assert!(printed.contains("nils ask draft   document "), "{printed}");
    assert!(
        printed.contains("valid, not counted (timeout after 250 ms): funnel, drops, ties, coarse"),
        "{printed}"
    );
    assert!(printed.contains("cost    small"), "{printed}");
    assert!(
        printed.contains("next    POST /api/ask/jobs with document_id "),
        "{printed}"
    );
    let printed = run(
        &home,
        &[
            "ask",
            "diagnose",
            "--server",
            &url,
            "--document",
            &document.to_string(),
        ],
        None,
    );
    assert!(printed.contains("cost small"), "{printed}");
    assert!(
        printed.contains("valid, not counted (timeout after 250 ms)"),
        "{printed}"
    );
    assert!(printed.contains(&job_door), "{printed}");

    // the job path, by the document's id. A worker whose jobs have 250 ms
    // stops it past a job's time, and says so in a job's words
    let queue = |server: &Server| -> i64 {
        let (status, queued) = server.request("POST", "/api/ask/jobs", Some(&by_id), None);
        assert_eq!(status, 202, "{queued}");
        assert_eq!(queued["document"], document, "{queued}");
        queued["job"].as_i64().unwrap()
    };
    let work = |short: bool| {
        let mut worker = nils();
        worker
            .arg("--registry")
            .arg(home.path())
            .args(["jobs", "work", "--once"])
            .env("USER", "anna")
            .env("HOSTNAME", "ward-3")
            .stdin(Stdio::null());
        if short {
            worker.env("NILS_ASK_JOB_TIMEOUT_MS", "250");
        } else {
            worker.env_remove("NILS_ASK_JOB_TIMEOUT_MS");
        }
        worker.output().unwrap();
    };
    let job = queue(&server);
    work(true);
    let (status, failed) = server.request("GET", &format!("/api/jobs/{job}"), None, None);
    assert_eq!(status, 200, "{failed}");
    assert_eq!(failed["state"], "failed", "{failed}");
    let words = failed["error"].as_str().unwrap();
    assert!(
        words.contains("ran past 250 ms, the time a job has"),
        "{words}"
    );
    assert!(words.contains("NILS_ASK_JOB_TIMEOUT_MS"), "{words}");
    assert!(!words.contains("queue it as a job"), "{words}");

    // with a job's own time, the statement that every door above stopped at
    // 250 ms runs to its answer, whole and hashed
    let job = queue(&server);
    let started = std::time::Instant::now();
    work(false);
    assert!(
        started.elapsed() > std::time::Duration::from_millis(250),
        "the statement is slower than an answer's limit: {:?}",
        started.elapsed()
    );
    let (status, done) = server.request("GET", &format!("/api/jobs/{job}"), None, None);
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["error"], serde_json::Value::Null, "{done}");
    let result = &done["result"];
    assert!(result["handle"].as_i64().unwrap() > 0, "{done}");
    assert_eq!(result["truncated"], false, "{done}");
    assert_eq!(result["row_count"], 1, "{done}");
    assert!(result["content_hash"].is_string(), "{done}");
}

/// 2026-11-13: a document that will not parse is refused with where its
/// reading stopped. The draft door told a model `invalid type: integer 1,
/// expected a sequence` and `unknown field foo, expected one of as, set,
/// optional`, and not which part of its document either was about. The 400
/// keeps `error` as it was and gains `path`, the dotted path an issue names,
/// with `code` and `next`: for a YAML and a JSON text at the draft door, and
/// for a document at the doors that take one. A text that is neither YAML
/// nor JSON has no place to name, and is answered as before.
#[test]
fn a_document_that_will_not_parse_is_refused_with_where() {
    let home = synthetic();
    let server = Server::start(&home, 8, &[]);
    let not_a_list = "the ask will not parse: invalid type: integer `1`, expected a sequence";
    let no_such_key =
        "the ask will not parse: unknown field `foo`, expected one of `as`, `set`, `optional`";
    let refused = |door: &str, request: serde_json::Value, error: &str, path: &str| {
        let (status, r) = server.request("POST", door, Some(&body(request)), None);
        assert_eq!(status, 400, "{door}: {r}");
        assert_eq!(r["error"], error, "{door}: {r}");
        assert_eq!(r["disclosure"], "safe", "{door}: {r}");
        assert_eq!(r["code"], "not_parsed", "{door}: {r}");
        assert_eq!(r["path"], path, "{door}: {r}");
        assert_eq!(
            r["next"],
            format!(
                "change the document at {path} as the error says; GET /api/ask/schema describes a document"
            ),
            "{door}: {r}"
        );
    };
    let document = |attach: serde_json::Value| {
        serde_json::json!({
            "ast_version": 1,
            "sets": {
                "scans": {"grain": "stack"},
                "good": {"grain": "session", "attach": attach}
            },
            "out": {"set": "good", "level": "count"}
        })
    };
    let number = document(serde_json::json!(1));
    let key = document(serde_json::json!([{"as": "scan", "set": "scans", "foo": 1}]));
    // the draft door, a text as YAML and as JSON
    let yaml = |attach: &str| {
        format!(
            "ast_version: 1\nsets:\n  scans: {{grain: stack}}\n  good:\n    grain: session\n    attach: {attach}\nout: {{set: good, level: count}}\n"
        )
    };
    let draft = |text: String| serde_json::json!({"text": text});
    refused(
        "/api/ask/draft",
        draft(yaml("1")),
        not_a_list,
        "sets.good.attach",
    );
    refused(
        "/api/ask/draft",
        draft(number.to_string()),
        not_a_list,
        "sets.good.attach",
    );
    refused(
        "/api/ask/draft",
        draft(yaml("[{as: scan, set: scans, foo: 1}]")),
        no_such_key,
        "sets.good.attach[0]",
    );
    refused(
        "/api/ask/draft",
        draft(key.to_string()),
        no_such_key,
        "sets.good.attach[0]",
    );
    // the doors that take a document, strictly and under repair
    refused(
        "/api/ask/validate",
        serde_json::json!({"document": number}),
        &format!("the document is refused: {not_a_list}"),
        "sets.good.attach",
    );
    refused(
        "/api/ask/validate",
        serde_json::json!({"document": key, "mode": "repair"}),
        no_such_key,
        "sets.good.attach[0]",
    );
    refused(
        "/api/ask/run",
        serde_json::json!({"document": key}),
        &format!("the document is refused: {no_such_key}"),
        "sets.good.attach[0]",
    );
    // a text that is no document at all: the words alone, as before
    let (status, r) = server.request(
        "POST",
        "/api/ask/draft",
        Some(&body(draft("sets: [unclosed".to_string()))),
        None,
    );
    assert_eq!(status, 400, "{r}");
    assert!(
        r["error"]
            .as_str()
            .is_some_and(|e| e.starts_with("the ask will not parse: ")),
        "{r}"
    );
    assert_eq!(r["disclosure"], "safe", "{r}");
    for absent in ["path", "code", "next"] {
        assert_eq!(r[absent], serde_json::Value::Null, "{absent}: {r}");
    }
    server.finish();
}

/// 2026-11-13, on each backend: the value sampler answered 500 where it was
/// asked for the values of `signature`, a derived field of a stack and no
/// stored one. A name that is no field of the level is the caller's to
/// change: 404, safe to show, with `next`. For a derived field `next` says
/// that it is derived, that it has no list of values and how a question
/// reads it; for any other name it names the door that lists the level's
/// fields. A level the catalog does not have, a field and an axis answer as
/// they did.
#[test]
fn the_sampler_answers_404_and_the_next_step_for_a_name_that_is_no_field() {
    for (backend, home, dsn) in backends("nils_ask_serve_sampler_test") {
        let server = Server::start(&home, 8, &[]);
        let sampled = |level: &str, field: &str| {
            server.request(
                "GET",
                &format!("/api/ask/catalog/{level}/{field}/values"),
                None,
                None,
            )
        };
        let refused = |level: &str, field: &str, next: &str| {
            let (status, r) = sampled(level, field);
            assert_eq!(status, 404, "{backend}: {r}");
            assert_eq!(
                r,
                serde_json::json!({
                    "error": format!("no field {field} at {level} in this scope"),
                    "disclosure": "safe",
                    "next": next,
                }),
                "{backend}"
            );
        };
        refused(
            "stack",
            "signature",
            "signature is a derived field of a stack: it is worked out for each row and stored nowhere, \
             so it has no list of values; a question reads it as [\"derived\", {\"level\": \"loose\"}, \"signature\"], \
             with level one of the pack's comparability levels: exact, strict, loose",
        );
        refused(
            "stack",
            "voxel",
            "voxel is a derived field of a stack: it is worked out for each row and stored nowhere, \
             so it has no list of values; a question reads it as [\"derived\", {}, \"voxel\"]; \
             GET /api/ask/catalog names its options (third) under derived",
        );
        refused(
            "stack",
            "no_such_field",
            "GET /api/ask/catalog/stack lists the fields of stack, page by page",
        );
        refused(
            "stack",
            "sex",
            "GET /api/ask/catalog/stack lists the fields of stack, page by page; sex is a field of subject",
        );
        // a level the catalog does not have, as before
        let (status, r) = sampled("nowhere", "signature");
        assert_eq!(status, 404, "{backend}: {r}");
        assert_eq!(
            r,
            serde_json::json!({
                "error": "nowhere is not a level of the catalog",
                "disclosure": "safe",
            }),
            "{backend}"
        );
        // a field, one answered as shapes and an axis, as before
        let (status, sample) = sampled("subject", "sex");
        assert_eq!(status, 200, "{backend}: {sample}");
        assert_eq!(sample["kind"], "shapes", "{backend}: {sample}");
        let (status, sample) = sampled("cohort", "name");
        assert_eq!(status, 200, "{backend}: {sample}");
        assert_eq!(sample["level"], "cohort", "{backend}: {sample}");
        assert_eq!(sample["field"], "name", "{backend}: {sample}");
        assert_eq!(sample["kind"], "values", "{backend}: {sample}");
        assert!(
            sample["items"].as_array().is_some_and(|i| !i.is_empty())
                && sample["distinct"].as_i64().is_some_and(|d| d >= 1),
            "{backend}: {sample}"
        );
        let (status, sample) = sampled("stack", "base");
        assert_eq!(status, 200, "{backend}: {sample}");
        assert_eq!(sample["kind"], "values", "{backend}: {sample}");
        assert!(
            sample["items"].as_array().is_some_and(|i| !i.is_empty()),
            "{backend}: {sample}"
        );
        server.finish();
        if let Some(dsn) = &dsn {
            drop_schema(dsn, "nils_ask_serve_sampler_test");
        }
    }
}

/// 2026-11-13, on each backend: a draft whose group read three keys that
/// are "not projected in this layer" was refused three times, each refusal
/// naming one key, and the model that wrote it spent a turn on each. Every
/// door that compiles names all of a group's keys the compiler cannot read
/// in one refusal, each at its own path with the message and the next step
/// it had alone: the draft in its diagnosis, validate and run as a 400. And
/// `cohort.id` on a subject set drawn `from` another, which the validator
/// passed and the compiler then refused, is refused by the validator, every
/// reader of it in the one answer.
#[test]
fn a_refusal_names_every_key_of_a_group_that_cannot_be_read() {
    let document = |by: serde_json::Value| {
        serde_json::json!({
            "ast_version": 1,
            "name": "scans by what no layer projects",
            "sets": {
                "cohorts": {"grain": "cohort"},
                "people": {"grain": "subject", "of": "cohorts"},
                "some": {"grain": "subject", "from": "people"},
                "visits": {"grain": "session", "of": "people"},
                "scans": {"grain": "stack", "of": "visits"},
                "by_reach": {"grain": "group", "group": {"of": "scans", "by": by}},
                "by_cohort": {"grain": "group", "group": {"of": "some", "by": [
                    ["field", {}, "sex"]
                ]}}
            },
            "out": {"set": "by_reach", "level": "aggregate", "columns": [["field", {}, "_rows"]]}
        })
    };
    let keys = [
        "visits.people.cohort.id",
        "visits.people.sex",
        "visits.people.code",
    ];
    let three = document(serde_json::json!([
        ["field", {}, keys[0]],
        ["field", {}, keys[1]],
        ["field", {}, keys[2]]
    ]));
    let expected: Vec<serde_json::Value> = keys
        .iter()
        .enumerate()
        .map(|(n, key)| {
            serde_json::json!({
                "code": "not_compilable",
                "path": format!("sets.by_reach.group.by[{n}]"),
                "message": format!("{key} is not projected in this layer"),
                "next": "change the document as the message says; validate compiles what run would",
            })
        })
        .collect();
    // the cohort edge on a set drawn from another, three readers of it
    let mut edge = document(serde_json::json!([["field", {}, "subject.sex"]]));
    edge["sets"]["by_cohort"]["group"]["by"] = serde_json::json!([
        ["field", {}, "cohort.id"],
        ["field", {}, "sex"],
        ["field", {}, "cohort.id"]
    ]);
    edge["out"] = serde_json::json!({"set": "by_cohort", "level": "aggregate",
        "columns": [["field", {}, "cohort.id"], ["field", {}, "_rows"]]});
    let edge_paths = ["sets.by_cohort.group.by[0]", "sets.by_cohort.group.by[2]"];
    for (backend, home, dsn) in backends("nils_ask_serve_keys_test") {
        let server = Server::start(&home, 7, &[]);
        let post = |door: &str, request: serde_json::Value| {
            server.request("POST", door, Some(&body(request)), None)
        };
        // the draft door: one diagnosis, the three keys
        let (status, drafted) = post(
            "/api/ask/draft",
            serde_json::json!({"text": three.to_string()}),
        );
        assert_eq!(status, 200, "{backend}: {drafted}");
        let d = &drafted["diagnosis"];
        assert_eq!(d["valid"], false, "{backend}: {drafted}");
        assert_eq!(drafted["document"], serde_json::Value::Null, "{backend}");
        assert_eq!(
            d["issues"],
            serde_json::json!(expected),
            "{backend}: {drafted}"
        );
        // validate and run: one 400, the three keys and their next steps
        for door in ["/api/ask/validate", "/api/ask/run"] {
            let (status, refused) = post(door, serde_json::json!({"document": three}));
            assert_eq!(status, 400, "{backend} {door}: {refused}");
            assert_eq!(
                refused["error"], "the document is refused",
                "{backend} {door}"
            );
            assert_eq!(refused["disclosure"], "safe", "{backend} {door}");
            assert_eq!(
                refused["issues"],
                serde_json::json!(expected),
                "{backend} {door}: {refused}"
            );
            assert_eq!(
                refused["next"].as_array().map(Vec::len),
                Some(3),
                "{backend} {door}: {refused}"
            );
        }
        // the cohort edge, decided by the validator: every reader at once
        let (status, drafted) = post(
            "/api/ask/draft",
            serde_json::json!({"text": edge.to_string()}),
        );
        assert_eq!(status, 200, "{backend}: {drafted}");
        let issues = drafted["diagnosis"]["issues"].as_array().unwrap();
        let paths: Vec<&str> = issues.iter().map(|i| i["path"].as_str().unwrap()).collect();
        assert_eq!(paths, edge_paths, "{backend}: {drafted}");
        for i in issues {
            assert_eq!(i["code"], "unknown_field", "{backend}: {drafted}");
            assert!(
                i["message"].as_str().unwrap().starts_with(
                    "cohort.id is carried by a subject set drawn of a cohort set, and some is not: "
                ),
                "{backend}: {drafted}"
            );
        }
        // the same group over the set that has the edge drafts and is stored
        let mut sound = edge.clone();
        sound["sets"]["by_cohort"]["group"]["of"] = serde_json::json!("people");
        let (status, drafted) = post(
            "/api/ask/draft",
            serde_json::json!({"text": sound.to_string()}),
        );
        assert_eq!(status, 200, "{backend}: {drafted}");
        assert_eq!(drafted["diagnosis"]["valid"], true, "{backend}: {drafted}");
        assert!(
            drafted["document"].as_i64().is_some(),
            "{backend}: {drafted}"
        );
        let (status, ran) = post("/api/ask/run", serde_json::json!({"document": sound}));
        assert_eq!(status, 200, "{backend}: {ran}");
        assert!(
            ran["row_count"].as_i64().is_some_and(|n| n >= 1),
            "{backend}: {ran}"
        );
        // and so does the set drawn from another once it names a cohort set
        // in its own `of`, as the refusal says to write
        let mut own = edge.clone();
        own["sets"]["some"]["of"] = serde_json::json!("cohorts");
        let (status, ran) = post("/api/ask/run", serde_json::json!({"document": own}));
        assert_eq!(status, 200, "{backend}: {ran}");
        assert!(
            ran["row_count"].as_i64().is_some_and(|n| n >= 1),
            "{backend}: {ran}"
        );
        server.finish();
        if let Some(dsn) = &dsn {
            drop_schema(dsn, "nils_ask_serve_keys_test");
        }
    }
}

/// 2026-11-14, on each backend: the count of a group set said its groups
/// twice, once as `rows` and once as `subjects`, so a card read seven
/// subjects where five made the groups. At every door that answers the
/// count (a run and its handle's rows, a preview, the profile a card is
/// drawn from) `subjects` is the distinct subjects under the groups that
/// survive, and for groups of rows with no subject it is null, and the
/// profile leaves it out.
#[test]
fn the_count_of_a_group_set_says_its_subjects_at_every_door() {
    let cells = serde_json::json!({
        "ast_version": 1,
        "name": "subjects seen twice",
        "sets": {
            "scans": {"grain": "stack"},
            "cells": {"grain": "group",
                "group": {"of": "scans", "by": [["field", {}, "subject.id"], ["field", {}, "session.id"]]},
                "where": [[">=", {}, ["field", {}, "_rows"], 2]]}
        },
        "out": {"set": "cells", "level": "count"}
    });
    // the same groups listed, for what their rows say
    let mut listed = cells.clone();
    listed["out"] = serde_json::json!({"set": "cells", "level": "aggregate",
        "columns": [["field", {}, "subject.id"]], "limit": 5000});
    let cohorts = serde_json::json!({
        "ast_version": 1,
        "name": "cohorts by name",
        "sets": {
            "all": {"grain": "cohort"},
            "names": {"grain": "group", "group": {"of": "all", "by": [["field", {}, "name"]]}}
        },
        "out": {"set": "names", "level": "count"}
    });
    for (backend, home, dsn) in backends("nils_ask_serve_groups_test") {
        let server = Server::start(&home, 9, &[]);
        let post = |door: &str, request: serde_json::Value| {
            let (status, answer) = server.request("POST", door, Some(&body(request)), None);
            assert_eq!(status, 200, "{backend} {door}: {answer}");
            answer
        };
        let rows = post("/api/ask/run", serde_json::json!({"document": listed}));
        let at = rows["columns"]
            .as_array()
            .unwrap()
            .iter()
            .position(|c| c == "subject.id")
            .unwrap();
        let groups = rows["rows"].as_array().unwrap();
        let subjects: std::collections::BTreeSet<i64> =
            groups.iter().map(|r| r[at].as_i64().unwrap()).collect();
        let (groups, subjects) = (groups.len() as i64, subjects.len() as i64);
        assert!(groups > subjects && subjects > 0, "{backend}: {rows}");
        // a run, and the rows of its handle
        let ran = post("/api/ask/run", serde_json::json!({"document": cells}));
        assert_eq!(
            ran["columns"],
            serde_json::json!(["rows", "subjects"]),
            "{backend}"
        );
        assert_eq!(
            ran["rows"],
            serde_json::json!([[groups, subjects]]),
            "{backend}: {ran}"
        );
        let (status, page) = server.request(
            "GET",
            &format!("/api/ask/handles/{}/rows?page=0", ran["handle"]),
            None,
            None,
        );
        assert_eq!(status, 200, "{backend}: {page}");
        assert_eq!(
            page["rows"],
            serde_json::json!([[groups, subjects]]),
            "{backend}: {page}"
        );
        // a preview
        let previewed = post("/api/ask/preview", serde_json::json!({"document": cells}));
        assert_eq!(
            previewed["rows"],
            serde_json::json!([[groups, subjects]]),
            "{backend}: {previewed}"
        );
        // the profile a card is drawn from
        let profile = post("/api/ask/profile", serde_json::json!({"document": cells}));
        assert_eq!(profile["grain"], "group", "{backend}: {profile}");
        assert_eq!(
            profile["counts"],
            serde_json::json!({"rows": groups, "subjects": subjects}),
            "{backend}: {profile}"
        );
        // groups of rows with no subject: null, and no count in the profile
        let ran = post("/api/ask/run", serde_json::json!({"document": cohorts}));
        let named = ran["rows"][0][0].as_i64().unwrap();
        assert!(named >= 2, "{backend}: {ran}");
        assert_eq!(
            ran["rows"],
            serde_json::json!([[named, null]]),
            "{backend}: {ran}"
        );
        assert_eq!(ran["held_back"], serde_json::json!([]), "{backend}: {ran}");
        let profile = post("/api/ask/profile", serde_json::json!({"document": cohorts}));
        assert_eq!(
            profile["counts"],
            serde_json::json!({"rows": named}),
            "{backend}: {profile}"
        );
        // a subject set's profile counts its sessions and stacks as it did
        let people = serde_json::json!({
            "ast_version": 1,
            "sets": {"people": {"grain": "subject"}},
            "out": {"set": "people", "level": "count"}
        });
        let profile = post("/api/ask/profile", serde_json::json!({"document": people}));
        let counts = &profile["counts"];
        let stacks = post(
            "/api/ask/run",
            serde_json::json!({"document": {
                "ast_version": 1,
                "sets": {"people": {"grain": "subject"}, "scans": {"grain": "stack", "of": "people"}},
                "out": {"set": "scans", "level": "count"}
            }}),
        );
        assert_eq!(
            counts["stacks"], stacks["rows"][0][0],
            "{backend}: {profile}"
        );
        assert!(
            counts["subjects"].as_i64().is_some_and(|n| n > 0)
                && counts["sessions"].as_i64().is_some_and(|n| n > 0),
            "{backend}: {profile}"
        );
        server.finish();
        if let Some(dsn) = &dsn {
            drop_schema(dsn, "nils_ask_serve_groups_test");
        }
    }
}

/// What a question authored as text names a value by is read at the doors
/// that repair, and said: the draft door and validation under repair read
/// another name of a value as the word the pack stores, and a fine value
/// the pack reads as its wider one where it is written alone; each reading
/// is an entry of `repairs` with `read`, the document stored is the one
/// read, and the catalog says which value is read as which. A door that
/// takes a document as it is written reads nothing.
#[test]
fn the_doors_that_repair_read_a_value_and_say_so_and_the_others_take_it_as_written() {
    let home = synthetic();
    let server = Server::start(&home, 1000, &[]);
    let text = "\
ast_version: 1
name: brain scans
sets:
  eligible:
    grain: stack
    where:
      - [\"=\", {}, [\"axis\", {}, \"technique\"], \"FLASH\"]
      - [\"=\", {}, [\"axis\", {}, \"body_part\"], \"brain\"]
out: {set: eligible, level: count}
";
    let exact = "[\"=\", {exact: true}, [\"axis\", {}, \"body_part\"], \"brain\"]";
    let word = serde_json::json!({
        "path": "sets.eligible.where[0]",
        "what": "On technique, FLASH is another name of SPGRE, the word the pack stores: it was \
                 read as SPGRE.",
        "read": {
            "kind": "word", "axis": "technique", "wrote": "FLASH",
            "as_axis": "technique", "as_value": "SPGRE"
        }
    });
    let wider = serde_json::json!({
        "path": "sets.eligible.where[1]",
        "what": format!(
            "body_part = brain was read as body_region = head, which covers brain and \
             brain-neck: the pack reads brain written alone as the wider head. To keep brain \
             alone, write {exact}."
        ),
        "read": {
            "kind": "wider", "axis": "body_part", "wrote": "brain",
            "as_axis": "body_region", "as_value": "head", "exact": exact
        }
    });
    let is = |axis: &str, value: &str| serde_json::json!(["=", {}, ["axis", {}, axis], value]);
    // the kinds of scan a question counts unless it says: the clause a
    // draft adds to a stack set that names no disposition, and its reading
    let kinds = serde_json::json!([
        "in",
        {"unset": true},
        ["axis", {}, "disposition"],
        ["acquisition", "scanner_derived"]
    ]);
    let by_default = |set: &str, at: usize| {
        serde_json::json!({
            "path": format!("sets.{set}.where[{at}]"),
            "what": format!(
                "No clause of {set} names a disposition, so disposition among [acquisition, \
                 scanner_derived] (or none yet) was added: a question counts those unless it \
                 says, and a stack that holds no disposition yet with them. Reformat, \
                 working_scan, scout, display_composite and excluded stacks are left out. To \
                 count another kind, write the disposition clause the words ask for in {set}, \
                 for example [\"in\", {{unset: true}}, [\"axis\", {{}}, \"disposition\"], \
                 [\"acquisition\", \"scanner_derived\", \"reformat\"]]."
            ),
            "read": {
                "kind": "default", "axis": "disposition", "wrote": "",
                "as_axis": "disposition", "as_value": "acquisition, scanner_derived",
                "as_values": ["acquisition", "scanner_derived"]
            }
        })
    };
    let read = serde_json::json!([is("technique", "SPGRE"), is("body_region", "head"), kinds]);
    let written = serde_json::json!([is("technique", "FLASH"), is("body_part", "brain")]);

    // the draft door
    let (status, drafted) = server.request(
        "POST",
        "/api/ask/draft",
        Some(&body(serde_json::json!({"text": text}))),
        None,
    );
    assert_eq!(status, 200, "{drafted}");
    assert_eq!(
        drafted["repairs"],
        serde_json::json!([word, wider, by_default("eligible", 2)]),
        "{drafted}"
    );
    assert_eq!(
        drafted["diagnosis"]["repairs"], drafted["repairs"],
        "{drafted}"
    );
    assert_eq!(drafted["diagnosis"]["valid"], true, "{drafted}");
    let document = drafted["document"].as_i64().unwrap();
    let (status, fetched) =
        server.request("GET", &format!("/api/ask/documents/{document}"), None, None);
    assert_eq!(status, 200, "{fetched}");
    assert_eq!(
        fetched["ask"]["sets"]["eligible"]["where"], read,
        "{fetched}"
    );

    // validation under repair: the same readings, and the hash of the
    // document a draft stores
    let as_json = serde_json::json!({
        "ast_version": 1, "name": "brain scans",
        "sets": {"eligible": {"grain": "stack", "where": written}},
        "out": {"set": "eligible", "level": "count"}
    });
    let (status, repaired) = server.request(
        "POST",
        "/api/ask/validate",
        Some(&body(
            serde_json::json!({"document": as_json, "mode": "repair"}),
        )),
        None,
    );
    assert_eq!(status, 200, "{repaired}");
    assert_eq!(repaired["repairs"], drafted["repairs"], "{repaired}");
    assert_eq!(repaired["hash"], drafted["hash"], "{repaired}");

    // the doors that take a document as it is written: no reading, another
    // hash, and the document stored as it was written
    let (status, strict) = server.request(
        "POST",
        "/api/ask/validate",
        Some(&body(serde_json::json!({"document": as_json}))),
        None,
    );
    assert_eq!(status, 200, "{strict}");
    assert_eq!(strict["repairs"], serde_json::json!([]), "{strict}");
    assert_ne!(strict["hash"], drafted["hash"], "{strict}");
    let (status, posted) = server.request(
        "POST",
        "/api/ask/documents",
        Some(&body(serde_json::json!({"document": as_json}))),
        None,
    );
    assert_eq!(status, 200, "{posted}");
    let as_written = posted["document"].as_i64().unwrap();
    assert_ne!(as_written, document);
    let (status, fetched) = server.request(
        "GET",
        &format!("/api/ask/documents/{as_written}"),
        None,
        None,
    );
    assert_eq!(status, 200, "{fetched}");
    assert_eq!(
        fetched["ask"]["sets"]["eligible"]["where"], written,
        "{fetched}"
    );
    let (status, diagnosed) = server.request(
        "POST",
        "/api/ask/diagnose",
        Some(&body(serde_json::json!({"document_id": as_written}))),
        None,
    );
    assert_eq!(status, 200, "{diagnosed}");
    assert_eq!(diagnosed["repairs"], serde_json::json!([]), "{diagnosed}");

    // a word the pack lists for one value is read at the draft door, and
    // refused where a document is taken as it is written, which names the
    // value
    let listed = |word: &str| {
        serde_json::json!({
            "ast_version": 1, "name": "listed",
            "sets": {"t1": {"grain": "stack", "where": [is("technique", word)]}},
            "out": {"set": "t1", "level": "count"}
        })
    };
    let (status, drafted_word) = server.request(
        "POST",
        "/api/ask/draft",
        Some(&body(
            serde_json::json!({"text": listed("BRAVO").to_string()}),
        )),
        None,
    );
    assert_eq!(status, 200, "{drafted_word}");
    assert_eq!(
        drafted_word["repairs"],
        serde_json::json!([
            {
                "path": "sets.t1.where[0]",
                "what": "On technique, the pack lists BRAVO as a word for MPRAGE: it was read \
                         as MPRAGE, the word the pack stores.",
                "read": {
                    "kind": "word", "axis": "technique", "wrote": "BRAVO",
                    "as_axis": "technique", "as_value": "MPRAGE"
                }
            },
            by_default("t1", 1)
        ]),
        "{drafted_word}"
    );
    assert!(
        drafted_word["document"].as_i64().is_some(),
        "{drafted_word}"
    );
    for door in ["/api/ask/documents", "/api/ask/validate", "/api/ask/run"] {
        let (status, refused) = server.request(
            "POST",
            door,
            Some(&body(serde_json::json!({"document": listed("BRAVO")}))),
            None,
        );
        assert_eq!(status, 400, "{door}: {refused}");
        assert_eq!(
            refused["issues"][0]["code"], "unknown_value",
            "{door}: {refused}"
        );
        assert_eq!(
            refused["issues"][0]["message"],
            "BRAVO is not a value of axis technique; the pack lists it as a word for MPRAGE",
            "{door}: {refused}"
        );
    }
    // a word two values share is refused at the draft door too, by name
    let (status, shared) = server.request(
        "POST",
        "/api/ask/draft",
        Some(&body(serde_json::json!({"text": serde_json::json!({
            "ast_version": 1,
            "sets": {"t": {"grain": "stack", "where": [["has", {}, ["axis", {}, "construct"], "isotropic DWI"]]}},
            "out": {"set": "t", "level": "count"}
        }).to_string()}))),
        None,
    );
    assert_eq!(status, 200, "{shared}");
    assert_eq!(shared["document"], serde_json::Value::Null, "{shared}");
    // nothing is read of the word; the kinds of scan are added all the same
    assert_eq!(
        shared["repairs"],
        serde_json::json!([by_default("t", 1)]),
        "{shared}"
    );
    assert_eq!(
        shared["diagnosis"]["issues"][0]["message"],
        "isotropic DWI is not a value of axis construct; the pack has it as a word for more \
         than one value: Trace or isoDWI",
        "{shared}"
    );

    // the catalog says which value is read as which
    let (status, catalog) = server.request("GET", "/api/ask/catalog", None, None);
    assert_eq!(status, 200, "{catalog}");
    let value = |axis: &str, id: &str| -> serde_json::Value {
        catalog["axes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == axis)
            .unwrap()["values"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(
        value("body_part", "brain")["read_as"],
        serde_json::json!({"axis": "body_region", "value": "head"}),
        "{catalog}"
    );
    assert!(value("body_part", "brain-neck").get("read_as").is_none());
    assert_eq!(
        value("body_region", "head")["read_for"],
        serde_json::json!(["brain"])
    );

    // the keyboard says each reading, through the door and in process
    let url = format!("http://127.0.0.1:{}", server.port);
    let file = home.path().join("brain.ask.yml");
    std::fs::write(&file, text).unwrap();
    let f = file.to_str().unwrap();
    let printed = run(
        &home,
        &["ask", "draft", "--server", &url, "--file", f],
        None,
    );
    assert!(printed.contains("nils ask draft   document "), "{printed}");
    assert!(
        printed.contains(
            "read    sets.eligible.where[1]: body_part = brain was read as body_region = head"
        ),
        "{printed}"
    );
    assert!(
        printed.contains(
            "read    sets.eligible.where[0]: On technique, FLASH is another name of SPGRE"
        ),
        "{printed}"
    );
    drop(server);
    let p = packs();
    let p = p.to_str().unwrap();
    let printed = run(
        &home,
        &["ask", "draft", "--file", f, "--pack-dir", p, "--json"],
        None,
    );
    let in_process: serde_json::Value = serde_json::from_str(&printed).unwrap();
    assert_eq!(in_process["repairs"], drafted["repairs"], "{printed}");
    assert_eq!(in_process["hash"], drafted["hash"], "{printed}");
    let printed = run(
        &home,
        &["ask", "validate", "--repair", "--file", f, "--pack-dir", p],
        None,
    );
    assert!(
        printed.contains("repaired sets.eligible.where[1]: body_part = brain was read as"),
        "{printed}"
    );
    // and a file validated as it is written is read as nothing
    let printed = run(
        &home,
        &["ask", "validate", "--file", f, "--pack-dir", p, "--json"],
        None,
    );
    let strict_file: serde_json::Value = serde_json::from_str(&printed).unwrap();
    assert_eq!(strict_file["repairs"], serde_json::json!([]), "{printed}");
    assert_eq!(strict_file["hash"], strict["hash"], "{printed}");
}

/// The values door searches a text field: `contains` answers the values
/// that hold a text, letter case aside, under the same limit, and refuses
/// a text too short and a field whose values are not listed.
#[test]
fn the_values_door_finds_the_values_that_hold_a_text() {
    let home = synthetic();
    let server = Server::start(&home, 1000, &[]);
    let door = "/api/ask/catalog/stack/text_series_description/values";
    let (status, listed) = server.request("GET", &format!("{door}?limit=50"), None, None);
    assert_eq!(status, 200, "{listed}");
    let value = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i[0].as_str())
        .find(|v| {
            *v != "null"
                && v.chars().count() > 4
                && v.chars().take(4).all(|c| c.is_ascii_alphanumeric())
        })
        .unwrap()
        .to_string();
    let needle: String = value.chars().take(4).collect::<String>().to_uppercase();
    let (status, found) = server.request("GET", &format!("{door}?contains={needle}"), None, None);
    assert_eq!(status, 200, "{found}");
    assert_eq!(found["kind"], "values", "{found}");
    let items = found["items"].as_array().unwrap();
    assert!(!items.is_empty(), "{found}");
    let plain = needle.to_lowercase();
    assert!(
        items
            .iter()
            .all(|i| i[0].as_str().unwrap().to_lowercase().contains(&plain)),
        "{found}"
    );
    assert!(
        items.iter().any(|i| i[0].as_str() == Some(value.as_str())),
        "{found}"
    );
    assert_eq!(found["distinct"], items.len(), "{found}");
    // under the limit
    let (status, one) = server.request(
        "GET",
        &format!("{door}?contains={needle}&limit=1"),
        None,
        None,
    );
    assert_eq!(status, 200, "{one}");
    assert_eq!(one["items"].as_array().unwrap().len(), 1, "{one}");
    // no value holds the text
    let (status, none) = server.request(
        "GET",
        &format!("{door}?contains=zzqqxx-no-such"),
        None,
        None,
    );
    assert_eq!(status, 200, "{none}");
    assert_eq!(none["items"], serde_json::json!([]), "{none}");
    assert_eq!(none["distinct"], 0, "{none}");
    // too short: refused, with the least and what to do
    let (status, short) = server.request("GET", &format!("{door}?contains=ab"), None, None);
    assert_eq!(status, 400, "{short}");
    assert!(
        short["error"]
            .as_str()
            .is_some_and(|e| e.starts_with("contains takes at least 3 characters")),
        "{short}"
    );
    assert!(short["next"].is_string(), "{short}");
    // a field shown as shapes is not searched
    let (status, shaped) = server.request(
        "GET",
        "/api/ask/catalog/stack/station_name/values?contains=station",
        None,
        None,
    );
    assert_eq!(status, 400, "{shaped}");
    assert!(
        shaped["error"]
            .as_str()
            .is_some_and(|e| e.contains("shown as shapes")),
        "{shaped}"
    );
}
