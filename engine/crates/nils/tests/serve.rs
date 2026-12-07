// SPDX-License-Identifier: AGPL-3.0-only

//! `nils serve` (Wave 4a §11.1): the one door, driven as a second process
//! would drive it, over plain HTTP.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use dicom_core::VR;
use dicom_dictionary_std::tags;
use nils_dicom::synth::{self, MetaFields, TempDir};

fn nils() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nils"))
}

/// Run the command line in the registry and hand back its stdout.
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

fn packs() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs")
}

/// A registry with two classified stacks and their questions.
fn registry() -> TempDir {
    let home = TempDir::new("serve-home");
    let dir = TempDir::new("serve-src");
    for (study, sop) in [("1.2.3.A", "1.2.3.A.1.1"), ("1.2.3.B", "1.2.3.B.1.1")] {
        let mut e = synth::minimal_mr(study, &format!("{study}.1"), sop);
        e.push(synth::text(tags::PATIENT_ID, VR::LO, "P1"));
        e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, "t1 mprage"));
        dir.file(
            &format!("{study}/{sop}"),
            &synth::part10(&MetaFields::mr(sop), &e, true),
        );
    }
    let run = |args: &[&str], stdin: Option<&str>| {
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
    };
    run(&["key", "add", "k"], Some("a serve test key\n"));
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
    run(
        &[
            "classify",
            "--review-below",
            "1.0",
            "--pack-dir",
            packs().to_str().unwrap(),
        ],
        None,
    );
    // The tree must outlive the registry's use only for the digest; the
    // registry keeps its own copy of what it read.
    std::mem::forget(dir);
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
    /// Start `nils serve` on a free port, serving `requests` requests.
    fn start(home: &TempDir, requests: usize, extra: &[&str], env: &[(&str, &str)]) -> Server {
        let mut cmd = nils();
        cmd.arg("--registry")
            .arg(home.path())
            .args([
                "serve",
                "--bind",
                "127.0.0.1:0",
                "--workers",
                "2",
                "--requests",
            ])
            .arg(requests.to_string())
            .args(["--pack-dir", packs().to_str().unwrap()])
            .args(extra)
            .env("USER", "anna")
            .env("HOSTNAME", "ward-3")
            .env_remove("NILS_PACK_DIR")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let child = cmd.spawn().unwrap();
        // held from here, so that a panic below kills it too
        let mut held = Server { child, port: 0 };
        let stdout = held.child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        // A server that dies before it listens says why, never a bare unwrap.
        let Some(Ok(first)) = lines.next() else {
            let mut err = String::new();
            if let Some(mut e) = held.child.stderr.take() {
                let _ = e.read_to_string(&mut err);
            }
            panic!("nils serve did not listen: {err}");
        };
        // "nils serve   127.0.0.1:PORT   auth ..."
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
        let (status, text) = self.raw(method, path, body, token);
        let json = serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
        (status, json)
    }

    fn raw(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        token: Option<&str>,
    ) -> (u16, String) {
        self.raw_with(method, path, body, token, &[])
    }

    fn request_with(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        token: Option<&str>,
        headers: &[(&str, &str)],
    ) -> (u16, serde_json::Value) {
        let (status, text) = self.raw_with(method, path, body, token, headers);
        let json = serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
        (status, json)
    }

    fn raw_with(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        token: Option<&str>,
        headers: &[(&str, &str)],
    ) -> (u16, String) {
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
        (status, body.to_string())
    }

    /// The server exits on its own once it has served the count the test
    /// started it with; a count that is wrong fails the test, never hangs
    /// it, and the server is killed as the test unwinds.
    fn finish(mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            match self.child.try_wait().unwrap() {
                Some(status) => {
                    assert!(status.success(), "nils serve exited {status}");
                    return;
                }
                None if std::time::Instant::now() > deadline => panic!(
                    "nils serve still waiting for requests after 120 s: the test's request count is wrong"
                ),
                None => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
    }
}

#[test]
fn the_door_serves_what_the_command_line_has() {
    let home = registry();
    let server = Server::start(&home, 18, &[], &[]);

    // C26: the capabilities name the contracts, the pack, the epoch.
    let (status, caps) = server.request("GET", "/api/capabilities", None, None);
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["contracts"]["openapi"], "7", "{caps}");
    assert_eq!(caps["contracts"]["review_item"], "4", "{caps}");
    // Wave 4c §4.5: the engine's document is the `engine` part of the
    // deployment capabilities document, and carries what the suite requires.
    assert_eq!(caps["contracts"]["suite"], "3", "{caps}");
    assert_eq!(caps["contracts"]["mcp"], "2", "{caps}");
    assert_eq!(caps["contracts"]["model"], "1", "{caps}");
    let suite: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../contracts/suite/v3/capabilities.schema.json"),
        )
        .unwrap(),
    )
    .unwrap();
    for key in suite["properties"]["engine"]["required"]
        .as_array()
        .unwrap()
    {
        let key = key.as_str().unwrap();
        assert!(
            !caps[key].is_null(),
            "the suite requires {key} of the engine: {caps}"
        );
    }
    for row in caps["policy"].as_array().unwrap() {
        for key in suite["$defs"]["policy_row"]["required"].as_array().unwrap() {
            assert!(!row[key.as_str().unwrap()].is_null(), "policy row {row}");
        }
        let costs: Vec<&str> = suite["$defs"]["policy_row"]["properties"]["cost"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c.as_str())
            .collect();
        assert!(
            costs.contains(&row["cost"].as_str().unwrap()),
            "policy row {row}"
        );
    }
    assert!(
        caps["packs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "mri"),
        "{caps}"
    );
    let epoch = caps["registry"]["epoch"].as_i64().unwrap();
    assert!(epoch > 0, "{caps}");
    assert_eq!(caps["auth"], "off", "{caps}");
    assert_eq!(caps["principal"], "anna@ward-3", "{caps}");
    // the suite contract, version 3: off holds every grant and detail sensitive
    assert_eq!(caps["grants"].as_array().unwrap().len(), 30, "{caps}");
    assert_eq!(caps["detail"], "sensitive", "{caps}");
    assert_eq!(
        caps["roles"],
        serde_json::json!(["reader", "reviewer", "operator"]),
        "{caps}"
    );
    let doors: Vec<&str> = caps["doors"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d.as_str())
        .collect();
    assert!(doors.contains(&"POST /api/review/{id}/apply"), "{doors:?}");

    // Every door the engine lists is in the contract document.
    let version = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../contracts/openapi/VERSION"),
    )
    .unwrap();
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../../contracts/openapi/v{}/openapi.yaml",
        version.trim()
    )))
    .unwrap();
    for door in &doors {
        let path = door.split_whitespace().nth(1).unwrap();
        assert!(
            text.contains(&format!("  {path}:")),
            "{door} is not in the contract"
        );
    }

    // Record 28: the engine serves the tag policy it owns, so that nothing
    // reading it has to keep a copy. v0's four categories and the ids
    // category (the review of Wave 7a's merge, 2026-10-10), never the times,
    // which are a release's.
    assert!(doors.contains(&"GET /api/pseudonymize/tags"), "{doors:?}");
    let (status, policy) = server.request("GET", "/api/pseudonymize/tags", None, None);
    assert_eq!(status, 200, "{policy}");
    assert_eq!(policy["count"], 145, "{policy}");
    assert_eq!(
        policy["categories"],
        serde_json::json!([
            {"category": "patient", "count": 34},
            {"category": "trial", "count": 23},
            {"category": "provider", "count": 38},
            {"category": "institution", "count": 5},
            {"category": "ids", "count": 47},
        ]),
        "{policy}"
    );
    assert!(!policy.to_string().contains("times"), "{policy}");
    assert_eq!(policy["code"]["tag"], "0010,0020", "{policy}");
    assert_eq!(policy["code"]["fate"], "replaced", "{policy}");
    assert_eq!(policy["mandatory"][0]["tag"], "0008,0016", "{policy}");
    assert_eq!(policy["mandatory"][1]["tag"], "0008,0018", "{policy}");
    // The accession number and the study id leave every file (2026-10-09).
    assert_eq!(policy["examination"][0]["tag"], "0008,0050", "{policy}");
    assert_eq!(policy["examination"][1]["tag"], "0020,0010", "{policy}");
    assert_eq!(
        policy["covariates"]["opt_out"], "keep_demographics",
        "{policy}"
    );
    // Wave 7a §6.2: the version a cache keys on, a reason on every row, and
    // the marks every pseudonymised file carries, per writer.
    assert_eq!(policy["version"], env!("CARGO_PKG_VERSION"), "{policy}");
    assert!(
        policy["tags"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["reason"].is_string()),
        "{policy}"
    );
    assert_eq!(policy["marks"]["tags"][0]["tag"], "0012,0062", "{policy}");
    assert_eq!(
        policy["marks"]["writers"][0]["writer"], "pseudonymise",
        "{policy}"
    );
    assert_eq!(
        policy["marks"]["writers"][1]["writer"], "release",
        "{policy}"
    );

    let (status, doc) = server.request("GET", "/api/status", None, None);
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["registry"]["epoch"], epoch, "{doc}");
    let (status, doc) = server.request("GET", "/api/custody", None, None);
    assert_eq!(status, 200, "{doc}");
    assert!(
        doc["stores"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["store"] == "audit log"),
        "{doc}"
    );

    // The review queue: grouped questions, one applied through the door.
    let (status, listed) = server.request("GET", "/api/review?status=open", None, None);
    assert_eq!(status, 200, "{listed}");
    let base = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "base:low_confidence")
        .unwrap()
        .clone();
    assert_eq!(base["scope"], "group", "{base}");
    let id = base["id"].as_i64().unwrap();
    let (status, shown) = server.request("GET", &format!("/api/review/{id}"), None, None);
    assert_eq!(status, 200, "{shown}");
    assert_eq!(
        shown["member_stacks"].as_array().unwrap().len(),
        2,
        "{shown}"
    );
    let (status, applied) = server.request(
        "POST",
        &format!("/api/review/{id}/apply"),
        Some(r#"{"value": "T2w", "why": "through the door"}"#),
        None,
    );
    assert_eq!(status, 200, "{applied}");
    assert_eq!(applied["scope"], "group", "{applied}");
    assert_eq!(applied["members"], 2, "{applied}");
    let decision = applied["decision"].as_i64().unwrap();
    // Twice is a refusal, 409.
    let (status, again) = server.request(
        "POST",
        &format!("/api/review/{id}/apply"),
        Some(r#"{"value": "T2w"}"#),
        None,
    );
    assert_eq!(status, 409, "{again}");
    // Withdrawn through the door, with the principal on the audit row.
    let (status, withdrawn) = server.request(
        "POST",
        &format!("/api/decisions/{decision}/withdraw"),
        None,
        None,
    );
    assert_eq!(status, 200, "{withdrawn}");
    assert_eq!(withdrawn["reopened"], 1, "{withdrawn}");
    let (status, audit) = server.request("GET", "/api/audit?action=decision&limit=5", None, None);
    assert_eq!(status, 200, "{audit}");
    assert_eq!(audit["rows"][0]["principal"], "anna@ward-3", "{audit}");

    // Anything heavy is a queued job, 202, read back by its id.
    let (status, queued) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["fingerprint", "--name", "through-the-door"], "name": "door"}"#),
        None,
    );
    assert_eq!(status, 202, "{queued}");
    let job = queued["job"].as_i64().unwrap();
    let (status, shown) = server.request("GET", &format!("/api/jobs/{job}"), None, None);
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["state"], "queued", "{shown}");
    assert_eq!(shown["args"]["principal"], "anna@ward-3", "{shown}");
    let (status, refused) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["linkage", "purge", "--all"]}"#),
        None,
    );
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("linkage import"),
        "{refused}"
    );
    // Wave 4c §6.5: linkage import is queued, over a registered location only
    let (status, refused) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["linkage", "import", "/etc/passwd"]}"#),
        None,
    );
    assert_eq!(status, 400, "{refused}");
    let (status, cancelled) =
        server.request("POST", &format!("/api/jobs/{job}/cancel"), None, None);
    assert_eq!(status, 200, "{cancelled}");
    assert_eq!(cancelled["state"], "cancelled", "{cancelled}");

    // The bounded synchronous path: a selection, previewed.
    let (status, selected) =
        server.request("POST", "/api/select", Some(r#"{"subjects": ["P1"]}"#), None);
    assert_eq!(status, 200, "{selected}");
    assert_eq!(selected["reaches"]["subjects"], 1, "{selected}");
    assert_eq!(
        selected["items"][0]["how"]["kind"], "identifier",
        "{selected}"
    );

    // Nothing released yet; a door that does not exist says so.
    let (status, releases) = server.request("GET", "/api/releases", None, None);
    assert_eq!(status, 200, "{releases}");
    assert_eq!(releases["count"], 0, "{releases}");
    let (status, _) = server.request("GET", "/api/nothing", None, None);
    assert_eq!(status, 404);
    server.finish();
}

/// The epoch the capabilities say is the registry's own, whichever worker
/// answers. Each worker keeps its registry open with the meta it read at its
/// opening, and a desk follows that number to know that something was
/// written: a worker that did not take the write went on saying the epoch
/// from before it (2026-11-12, the Data page read nothing again after a
/// write from elsewhere).
#[test]
fn the_capabilities_say_the_epoch_a_write_on_another_worker_left() {
    let home = registry();
    const AT_ONCE: usize = 6;
    const EACH: usize = 6;
    let server = Server::start(&home, 2 * AT_ONCE * EACH + 1, &[], &[]);
    // asked by several at once, so that every worker answers some of them
    let epochs = |server: &Server| -> Vec<i64> {
        std::thread::scope(|s| {
            let asking: Vec<_> = (0..AT_ONCE)
                .map(|_| {
                    s.spawn(|| {
                        (0..EACH)
                            .map(|_| {
                                let (status, caps) =
                                    server.request("GET", "/api/capabilities", None, None);
                                assert_eq!(status, 200, "{caps}");
                                caps["registry"]["epoch"].as_i64().unwrap()
                            })
                            .collect::<Vec<i64>>()
                    })
                })
                .collect();
            asking.into_iter().flat_map(|a| a.join().unwrap()).collect()
        })
    };
    let before = epochs(&server);
    assert!(before.iter().all(|e| *e == before[0]), "{before:?}");
    let (status, made) = server.request("POST", "/api/cohorts", Some(r#"{"name": "moved"}"#), None);
    assert!(status == 200 || status == 201, "{status}: {made}");
    let after = epochs(&server);
    assert!(
        after.iter().all(|e| *e > before[0]),
        "a new cohort moves the epoch, and every worker says so: {before:?} then {after:?}"
    );
}

#[test]
fn under_token_auth_the_token_names_the_principal() {
    let home = registry();
    let server = Server::start(
        &home,
        3,
        &[
            "--auth",
            "token",
            "--token",
            "sixteen-characters-long=bo@lab-2",
        ],
        &[],
    );
    let (status, doc) = server.request("GET", "/api/capabilities", None, None);
    assert_eq!(status, 401, "{doc}");
    let (status, doc) = server.request(
        "GET",
        "/api/capabilities",
        None,
        Some("wrong-token-of-length"),
    );
    assert_eq!(status, 401, "{doc}");
    let (status, doc) = server.request(
        "GET",
        "/api/capabilities",
        None,
        Some("sixteen-characters-long"),
    );
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["auth"], "token", "{doc}");
    assert_eq!(doc["principal"], "bo@lab-2", "{doc}");
    server.finish();
}

/// `NILS_TOKENS` holds the entries `--token` takes, and an entry's own list
/// of grants survives the commas between the entries.
#[test]
fn nils_tokens_keeps_an_entry_s_own_list() {
    let home = registry();
    let server = Server::start(
        &home,
        2,
        &["--auth", "token"],
        &[(
            "NILS_TOKENS",
            "a-listed-token-of-length=bo@lab-2:reader,kvasir:see, a-machine-token-of-length=cy@lab-2",
        )],
    );
    let (status, doc) = server.request(
        "GET",
        "/api/capabilities",
        None,
        Some("a-listed-token-of-length"),
    );
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["principal"], "bo@lab-2", "{doc}");
    assert_eq!(
        doc["grants"],
        serde_json::json!(["data:see", "kvasir:see", "query:see", "query:work"]),
        "{doc}"
    );
    assert_eq!(doc["detail"], "plain", "{doc}");
    let (status, doc) = server.request(
        "GET",
        "/api/capabilities",
        None,
        Some("a-machine-token-of-length"),
    );
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["principal"], "cy@lab-2", "{doc}");
    assert_eq!(doc["grants"].as_array().unwrap().len(), 30, "{doc}");
    assert_eq!(doc["detail"], "sensitive", "{doc}");
    server.finish();
}

#[test]
fn the_event_stream_is_display_plumbing() {
    let home = registry();
    let server = Server::start(&home, 1, &[], &[("NILS_EVENTS_ONCE", "1")]);
    let (status, text) = server.raw("GET", "/api/events", None, None);
    assert_eq!(status, 200, "{text}");
    assert!(text.starts_with("event: hello"), "{text}");
    assert!(text.contains("event: jobs\ndata: {"), "{text}");
    server.finish();
}

/// 2026-10-11: the capabilities answer while the host's container runtime
/// is slow to say what it is. The door ran `podman info` itself whenever
/// its finding was half a minute old, which took 5 s on a busy laptop, and
/// the desk, which gives the engine 5 s, said every half minute that the
/// engine did not answer. The look now runs behind the doors.
///
/// The stand-in podman answers `info` only once the test lets it, so the
/// test holds the look out as long as it likes: every read meanwhile must
/// answer that pipelines wait for the look, which a door that asked podman
/// itself could not. No read is held to a time: the first read of a cold
/// debug engine on a busy machine took up to 9 s with an instant podman.
#[test]
fn the_capabilities_answer_while_a_slow_runtime_is_looked_at() {
    let home = registry();
    let bin = TempDir::new("serve-slow-runtime-bin");
    let release = bin.path().join("release");
    // a podman that says it is rootless only once released (or after 25 s), and no GPU
    let podman = bin.file(
        "podman",
        format!(
            "#!/bin/sh\nif [ \"$1\" = info ]; then\n  i=0\n  while [ ! -e '{}' ] && [ $i -lt 250 ]; do sleep 0.1; i=$((i+1)); done\n  echo true; exit 0\nfi\necho 'podman version 9.9.9-test'\n",
            release.display()
        )
        .as_bytes(),
    );
    let smi = bin.file("nvidia-smi", b"#!/bin/sh\nexit 1\n");
    {
        use std::os::unix::fs::PermissionsExt;
        for f in [&podman, &smi] {
            std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = format!(
        "{}:{}",
        bin.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let server = Server::start(&home, 1000, &[], &[("PATH", &path)]);
    let read = |server: &Server| {
        let (status, doc) = server.request("GET", "/api/capabilities", None, None);
        assert_eq!(status, 200, "{doc}");
        doc["pipelines"].clone()
    };
    let waits = |p: &serde_json::Value| {
        assert_eq!(p["enabled"], false, "{p}");
        assert_eq!(p["runtime"], serde_json::Value::Null, "{p}");
        assert!(
            p["reason"]
                .as_str()
                .is_some_and(|r| r.contains("still looking for a container runtime")),
            "a read waited for podman instead of answering that the look is out: {p}"
        );
    };
    // while the look is out, the door answers, and says pipelines wait
    for _ in 0..3 {
        waits(&read(&server));
    }
    // and several callers at once are none of them held behind podman
    std::thread::scope(|s| {
        let calls: Vec<_> = (0..3).map(|_| s.spawn(|| read(&server))).collect();
        for c in calls {
            waits(&c.join().unwrap());
        }
    });
    // podman answers: the look comes back behind the door, and a read has its finding
    std::fs::write(&release, b"").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let p = read(&server);
        if p["runtime"]["name"] == "podman" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the look behind the door never came back: {p}"
        );
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// Wave 4a §11.2: the `oidc` mode. The engine validates the token against
/// the issuer's keys and audience, maps groups to grants, makes the subject
/// the audit principal, and keeps no user table beyond a cache of claims.
#[test]
fn under_oidc_the_subject_is_the_principal_and_groups_give_grants() {
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/oidc");
    let jwks = fixtures.join("jwks.json");
    let pem = std::fs::read(fixtures.join("signing-key.pem")).unwrap();
    let key = EncodingKey::from_rsa_pem(&pem).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let token = |sub: &str, groups: &[&str], aud: &str, exp: u64, kid: Option<&str>| -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = kid.map(String::from);
        let claims = serde_json::json!({
            "iss": "https://id.example.org/application/o/nils/",
            "aud": aud,
            "sub": sub,
            "exp": exp,
            "iat": now,
            "groups": groups,
        });
        encode(&header, &claims, &key).unwrap()
    };
    let home = registry();
    let server = Server::start(
        &home,
        12,
        &[
            "--auth",
            "oidc",
            "--oidc-issuer",
            "https://id.example.org/application/o/nils/",
            "--oidc-audience",
            "nils",
            "--oidc-jwks",
            jwks.to_str().unwrap(),
            "--role",
            "students=reader",
            "--role",
            "neuro-reviewers=reviewer",
            "--role",
            "neuro-ops=operator",
        ],
        &[],
    );
    // No token, a token for another audience, an expired one: 401.
    let (status, doc) = server.request("GET", "/api/capabilities", None, None);
    assert_eq!(status, 401, "{doc}");
    let other = token("anna", &[], "someone-else", now + 600, Some("test-2026"));
    let (status, doc) = server.request("GET", "/api/capabilities", None, Some(&other));
    assert_eq!(status, 401, "{doc}");
    let stale = token("anna", &[], "nils", now - 600, Some("test-2026"));
    let (status, doc) = server.request("GET", "/api/capabilities", None, Some(&stale));
    assert_eq!(status, 401, "{doc}");

    // Wave 4b §12.4: a token whose groups map to nothing holds no grant and
    // is refused at every door, never defaulted to a reader.
    let unmapped = token("kit", &["guests"], "nils", now + 600, Some("test-2026"));
    let (status, doc) = server.request("GET", "/api/capabilities", None, Some(&unmapped));
    assert_eq!(status, 403, "{doc}");
    assert!(doc["error"].as_str().unwrap().contains("no grant"), "{doc}");

    // A reader: the subject at the issuer's node, the reader's set only, and
    // a door that needs more says which grant with 403.
    let reader = token("anna", &["students"], "nils", now + 600, Some("test-2026"));
    let (status, caps) = server.request("GET", "/api/capabilities", None, Some(&reader));
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["auth"], "oidc", "{caps}");
    assert_eq!(caps["principal"], "anna@id.example.org", "{caps}");
    assert_eq!(caps["roles"], serde_json::json!(["reader"]), "{caps}");
    assert_eq!(
        caps["grants"],
        serde_json::json!(["data:see", "query:see", "query:work"]),
        "{caps}"
    );
    assert_eq!(caps["detail"], "plain", "{caps}");
    let (status, doc) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["fingerprint"]}"#),
        Some(&reader),
    );
    assert_eq!(status, 403, "{doc}");
    assert!(
        doc["error"].as_str().unwrap().contains("pipelines:work"),
        "{doc}"
    );
    let (status, doc) = server.request("GET", "/api/review?status=open", None, Some(&reader));
    assert_eq!(status, 403, "{doc}");
    assert!(
        doc["error"].as_str().unwrap().contains("review:see"),
        "{doc}"
    );

    // A reviewer reads what waits and decides, and the audit row carries
    // the subject.
    let reviewer = token(
        "bo",
        &["neuro-reviewers"],
        "nils",
        now + 600,
        Some("test-2026"),
    );
    let (status, listed) = server.request("GET", "/api/review?status=open", None, Some(&reviewer));
    assert_eq!(status, 200, "{listed}");
    let id = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "base:low_confidence")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let (status, applied) = server.request(
        "POST",
        &format!("/api/review/{id}/apply"),
        Some(r#"{"value": "T2w"}"#),
        Some(&reviewer),
    );
    assert_eq!(status, 200, "{applied}");
    // An operator reads the audit? No: audit:see is the admin's; an
    // operator queues work. The operator's set holds the reader's and the
    // reviewer's, so the operator reads and decides too.
    let operator = token(
        "cy",
        &["neuro-ops", "students"],
        "nils",
        now + 600,
        Some("test-2026"),
    );
    let (status, caps) = server.request("GET", "/api/capabilities", None, Some(&operator));
    assert_eq!(status, 200, "{caps}");
    assert_eq!(
        caps["roles"],
        serde_json::json!(["reader", "reviewer", "operator"]),
        "{caps}"
    );
    let (status, doc) = server.request(
        "GET",
        "/api/audit?action=decision&limit=1",
        None,
        Some(&operator),
    );
    assert_eq!(status, 403, "{doc}");
    let (status, queued) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["fingerprint"]}"#),
        Some(&operator),
    );
    assert_eq!(status, 202, "{queued}");
    server.finish();
    // The audit row of the decision names the subject at the issuer's node.
    let mut store = nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap();
    let who = store
        .query(
            "SELECT principal FROM audit WHERE action = 'decision' ORDER BY id DESC LIMIT 1",
            &[],
        )
        .unwrap()[0]
        .text(0)
        .unwrap()
        .to_string();
    assert_eq!(who, "bo@id.example.org");
    let queued_by = store
        .query(
            "SELECT args FROM job WHERE state = 'queued' ORDER BY id DESC LIMIT 1",
            &[],
        )
        .unwrap()[0]
        .text(0)
        .unwrap()
        .to_string();
    assert!(queued_by.contains("cy@id.example.org"), "{queued_by}");
}

#[test]
fn oidc_refuses_a_misconfiguration_before_it_listens() {
    let home = registry();
    let out = nils()
        .arg("--registry")
        .arg(home.path())
        .args(["serve", "--auth", "oidc", "--bind", "127.0.0.1:0"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--oidc-issuer"));
}

/// A JWKS document served over HTTP from a thread, replaceable while the
/// engine runs: what an issuer looks like to `--oidc-trust jwks=URL`.
fn serve_jwks(doc: std::sync::Arc<std::sync::Mutex<String>>) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    serve_jwks_listener(listener, doc);
    port
}

/// The same, on a port already chosen, for an issuer that starts late.
fn serve_jwks_on(port: u16, doc: std::sync::Arc<std::sync::Mutex<String>>) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    serve_jwks_listener(listener, doc);
}

fn serve_jwks_listener(
    listener: std::net::TcpListener,
    doc: std::sync::Arc<std::sync::Mutex<String>>,
) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf);
            let body = doc.lock().unwrap().clone();
            let _ = s.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
}

/// Wave 4c §5.3 and §5.9: a trust list of two issuers, each with its own
/// audience and keys; keys by URL refetched on a key id the engine does not
/// hold; the `act` claim read as the actor; the display name and mail kept.
#[test]
fn a_trust_list_verifies_two_issuers_and_refetches_a_rotated_key_by_url() {
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/oidc");
    let key1 = EncodingKey::from_rsa_pem(&std::fs::read(fixtures.join("signing-key.pem")).unwrap())
        .unwrap();
    let key2 =
        EncodingKey::from_rsa_pem(&std::fs::read(fixtures.join("signing-key-2.pem")).unwrap())
            .unwrap();
    let served = std::sync::Arc::new(std::sync::Mutex::new(
        std::fs::read_to_string(fixtures.join("jwks.json")).unwrap(),
    ));
    let port = serve_jwks(served.clone());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mint = |key: &EncodingKey, kid: &str, mut claims: serde_json::Value| -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(kid.to_string());
        claims["exp"] = serde_json::json!(now + 600);
        claims["iat"] = serde_json::json!(now);
        encode(&header, &claims, key).unwrap()
    };
    let iss1 = "https://id.example.org/application/o/nils/";
    let iss2 = "https://other.example.org/";
    let home = registry();
    let trust1 = format!("issuer={iss1},audience=nils,jwks=http://127.0.0.1:{port}/jwks");
    let trust2 = format!(
        "issuer={iss2},audience=desk,jwks={}",
        fixtures.join("jwks-2.json").display()
    );
    let server = Server::start(
        &home,
        7,
        &[
            "--auth",
            "oidc",
            "--oidc-trust",
            &trust1,
            "--oidc-trust",
            &trust2,
            "--jwks-refetch-secs",
            "0",
            "--role",
            "students=reader",
            "--role",
            "neuro-ops=operator",
        ],
        &[],
    );
    // 1. the first issuer, its key fetched by URL at start
    let t = mint(
        &key1,
        "test-2026",
        serde_json::json!({"iss": iss1, "aud": "nils", "sub": "anna", "groups": ["students"], "preferred_username": "Anna", "email": "anna@example.org"}),
    );
    let (status, caps) = server.request("GET", "/api/capabilities", None, Some(&t));
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["principal"], "anna@id.example.org");
    assert_eq!(caps["display"], "Anna", "{caps}");
    assert_eq!(caps["email"], "anna@example.org", "{caps}");
    assert_eq!(caps["actor"]["kind"], "absent", "{caps}");
    // 2. a key the issuer has not published: refetched, still absent, refused
    let rotated = mint(
        &key2,
        "test-2027",
        serde_json::json!({"iss": iss1, "aud": "nils", "sub": "anna", "groups": ["students"]}),
    );
    let (status, doc) = server.request("GET", "/api/capabilities", None, Some(&rotated));
    assert_eq!(status, 401, "{doc}");
    // 3. the issuer rotates: the next call refetches and verifies
    *served.lock().unwrap() = std::fs::read_to_string(fixtures.join("jwks-rotated.json")).unwrap();
    let (status, caps) = server.request("GET", "/api/capabilities", None, Some(&rotated));
    assert_eq!(status, 200, "{caps}");
    // 4. the second issuer, with its own audience, from a file
    let t2 = mint(
        &key2,
        "test-2027",
        serde_json::json!({"iss": iss2, "aud": "desk", "sub": "kit", "groups": ["neuro-ops"]}),
    );
    let (status, caps) = server.request("GET", "/api/capabilities", None, Some(&t2));
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["principal"], "kit@other.example.org", "{caps}");
    assert_eq!(
        caps["roles"],
        serde_json::json!(["reader", "reviewer", "operator"]),
        "{caps}"
    );
    // 5. an audience that is the other issuer's is refused
    let crossed = mint(
        &key2,
        "test-2027",
        serde_json::json!({"iss": iss2, "aud": "nils", "sub": "kit", "groups": ["neuro-ops"]}),
    );
    let (status, doc) = server.request("GET", "/api/capabilities", None, Some(&crossed));
    assert_eq!(status, 401, "{doc}");
    // 6. an exchanged token names its actor
    let acted = mint(
        &key2,
        "test-2027",
        serde_json::json!({"iss": iss1, "aud": "nils", "sub": "anna", "groups": ["students"], "act": {"sub": "nils-assistant"}}),
    );
    let (status, caps) = server.request("GET", "/api/capabilities", None, Some(&acted));
    assert_eq!(status, 200, "{caps}");
    assert_eq!(
        caps["actor"],
        serde_json::json!({"kind": "agent", "name": "nils-assistant"}),
        "{caps}"
    );
    // 7. a ceiling narrows an operator to a reviewer, and says so
    let (status, caps) = server.request_with(
        "GET",
        "/api/capabilities",
        None,
        Some(&t2),
        &[("X-Nils-Ceiling", "reviewer")],
    );
    assert_eq!(status, 200, "{caps}");
    assert_eq!(
        caps["roles"],
        serde_json::json!(["reader", "reviewer"]),
        "{caps}"
    );
    assert_eq!(caps["ceiling"], "reviewer", "{caps}");
    assert_eq!(caps["actor"]["ceiling"], "reviewer", "{caps}");
    server.finish();
}

/// An issuer that is not up when the engine starts is a matter of order,
/// not a fault in the configuration. In a container run the desk that mints
/// the tokens usually comes up after the engine that trusts it, and an
/// engine that exits there never comes back on its own. So the engine
/// starts holding no key of that issuer, says so, and asks again when the
/// first token arrives, without waiting out the refetch floor.
#[test]
fn an_issuer_that_is_not_up_yet_does_not_stop_the_engine() {
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/oidc");
    let key = EncodingKey::from_rsa_pem(&std::fs::read(fixtures.join("signing-key.pem")).unwrap())
        .unwrap();
    // A port with nothing behind it: the issuer this engine trusts has not
    // started yet.
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();
    drop(held);
    let iss = "https://id.example.org/application/o/nils/";
    let home = registry();
    let trust = format!("issuer={iss},audience=nils,jwks=http://127.0.0.1:{port}/jwks");
    // Server::start panics when the engine dies before it listens, so
    // reaching the next line is half of what this test says.
    // Two requests, which is what this server is told to serve: one while
    // the issuer is down, one after it comes up.
    let server = Server::start(
        &home,
        2,
        &[
            "--auth",
            "oidc",
            "--oidc-trust",
            &trust,
            "--role",
            "students=reader",
        ],
        &[],
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-2026".to_string());
    let token = encode(
        &header,
        &serde_json::json!({"iss": iss, "aud": "nils", "sub": "anna", "groups": ["students"], "exp": now + 600, "iat": now}),
        &key,
    )
    .unwrap();
    // The issuer is still down: the token is refused, and the engine is the
    // one refusing it, which is the point.
    let (status, doc) = server.request("GET", "/api/capabilities", None, Some(&token));
    assert_eq!(status, 401, "{doc}");
    // The issuer comes up. The engine asks again on its own, without the
    // sixty second floor this engine was given, because it holds no key of
    // that issuer at all. It does wait the short floor that replaces it,
    // which is what keeps an issuer that stays down from costing every
    // request a fetch of its own.
    let served = std::sync::Arc::new(std::sync::Mutex::new(
        std::fs::read_to_string(fixtures.join("jwks.json")).unwrap(),
    ));
    serve_jwks_on(port, served);
    std::thread::sleep(std::time::Duration::from_millis(5_200));
    let (status, caps) = server.request("GET", "/api/capabilities", None, Some(&token));
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["principal"], "anna@id.example.org", "{caps}");
    server.finish();
}

/// Wave 4c §6.5: the deployment surface. Packs, batches and quarantine
/// have doors; a queued tree is named by a registered location, never by
/// a path; backup is a job whose archive verifies; the policy table names
/// every door; restore is a command that refuses without --yes.
#[test]
fn the_deployment_surface_has_doors_locations_and_an_archive_that_verifies() {
    let home = registry();
    let root = TempDir::new("a5-root");
    std::fs::create_dir_all(root.path().join("sub")).unwrap();
    let backups = TempDir::new("a5-backups");
    let root_flag = format!("src={}", root.path().display());
    let server = Server::start(
        &home,
        14,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
            "--token",
            "an-admin-token-of-length=adm@lab:admin",
            "--ingest-root",
            &root_flag,
            "--backup-dir",
            backups.path().to_str().unwrap(),
        ],
        &[],
    );
    let reader = Some("a-reader-token-of-length");
    let ops = Some("an-operator-token-of-len");
    let admin = Some("an-admin-token-of-length");
    let (status, caps) = server.request("GET", "/api/capabilities", None, ops);
    assert_eq!(status, 200, "{caps}");
    assert!(
        caps["policy"].as_array().is_some_and(|p| p.len() >= 40),
        "{caps}"
    );
    assert_eq!(caps["ingest_roots"], serde_json::json!(["src"]), "{caps}");
    assert_eq!(caps["backup_dir"], true, "{caps}");
    let (status, packs_doc) = server.request("GET", "/api/packs", None, reader);
    assert_eq!(status, 200, "{packs_doc}");
    assert_eq!(packs_doc["packs"][0]["name"], "mri", "{packs_doc}");
    let (status, pack) = server.request("GET", "/api/packs/mri", None, reader);
    assert_eq!(status, 200, "{pack}");
    assert!(
        pack["axes"].as_array().is_some_and(|a| !a.is_empty()),
        "{pack}"
    );
    // record 26: every axis with its values, their words and how else they
    // are reached, the flags count, the thresholds and the amendable lists
    let technique = pack["axes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["axis"] == "technique")
        .unwrap_or_else(|| panic!("{pack}"));
    assert_eq!(
        technique["count"],
        technique["values"].as_array().unwrap().len()
    );
    let tse = technique["values"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "TSE")
        .unwrap_or_else(|| panic!("{technique}"));
    assert_eq!(tse["label"], "TSE", "{tse}");
    assert_eq!(tse["family"], "SE", "{tse}");
    assert_eq!(tse["tried"], true, "{tse}");
    assert_eq!(tse["list"], "technique.TSE", "{tse}");
    assert_eq!(tse["keywords"][0], "tse", "{tse}");
    assert!(tse["site"].is_null(), "no overlay adopted: {tse}");
    let mprage = technique["values"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "MPRAGE")
        .unwrap();
    assert_eq!(mprage["detection"]["exclusive"], "is_mprage", "{mprage}");
    assert!(pack["flags"].as_i64().unwrap() > 100, "{pack}");
    assert_eq!(pack["review"]["low_confidence"]["default"], 0.7, "{pack}");
    assert_eq!(
        pack["review"]["low_confidence"]["per_axis"]["body_part"], 0.65,
        "{pack}"
    );
    assert_eq!(
        pack["review"]["missing"],
        serde_json::json!(["technique"]),
        "{pack}"
    );
    let lists = pack["lists"].as_array().unwrap();
    assert!(lists.len() > 100, "{}", lists.len());
    assert!(
        lists.iter().any(|l| l == "base.T1w"),
        "a longhand rule's words"
    );
    assert_eq!(packs_doc["packs"][0]["lists"], lists.len(), "{packs_doc}");
    assert_eq!(packs_doc["packs"][0]["contract"], 11, "{packs_doc}");
    let (status, batches) = server.request("GET", "/api/batches", None, reader);
    assert_eq!(status, 200, "{batches}");
    assert!(batches["count"].as_i64().unwrap() >= 1, "{batches}");
    let (status, batch) = server.request("GET", "/api/batches/1", None, reader);
    assert_eq!(status, 200, "{batch}");
    assert!(batch["report"].is_object(), "{batch}");
    let (status, refused) = server.request("GET", "/api/quarantine", None, reader);
    assert_eq!(status, 403, "{refused}");
    let (status, quarantine) = server.request("GET", "/api/quarantine", None, ops);
    assert_eq!(status, 200, "{quarantine}");
    assert_eq!(quarantine["count"], 0, "{quarantine}");
    // a path a caller composes is refused; a location is resolved
    for bad in ["/etc", "@src/../x", "@nowhere/x"] {
        let (status, doc) = server.request(
            "POST",
            "/api/jobs",
            Some(&format!(r#"{{"command": ["digest", "{bad}"]}}"#)),
            ops,
        );
        assert_eq!(status, 400, "{bad}: {doc}");
    }
    let (status, queued) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["digest", "@src/sub"]}"#),
        ops,
    );
    assert_eq!(status, 202, "{queued}");
    let digest_job = queued["job"].as_i64().unwrap();
    let (status, shown) = server.request("GET", &format!("/api/jobs/{digest_job}"), None, ops);
    assert_eq!(status, 200, "{shown}");
    let argv = shown["args"]["argv"].to_string();
    assert!(
        argv.contains(&root.path().join("sub").display().to_string()),
        "{argv}"
    );
    assert!(!argv.contains("@src"), "{argv}");
    // a backup is the database page's work, which an operator does not hold
    let (status, doc) =
        server.request("POST", "/api/jobs", Some(r#"{"command": ["backup"]}"#), ops);
    assert_eq!(status, 403, "{doc}");
    let (status, queued) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["backup"]}"#),
        admin,
    );
    assert_eq!(status, 202, "{queued}");
    server.finish();
    // a worker runs both; the archive verifies; the audit log says so
    run(&home, &["jobs", "work", "--once"], None);
    run(&home, &["jobs", "work", "--once"], None);
    let archives: Vec<_> = std::fs::read_dir(backups.path())
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(archives.len(), 1, "one archive");
    let archive = archives[0].path();
    let verified = run(
        &home,
        &["verify", archive.to_str().unwrap(), "--json"],
        None,
    );
    let v: serde_json::Value = serde_json::from_str(&verified).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    assert!(v["files"].as_array().unwrap().len() >= 2, "{v}");
    let audited = run(
        &home,
        &["audit", "list", "--action", "backup", "--json"],
        None,
    );
    assert!(audited.contains("\"backup\""), "{audited}");
    // restore refuses without --yes, and puts the archive back with it
    let out = nils()
        .arg("--registry")
        .arg(home.path())
        .args(["restore", archive.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let restored = run(
        &home,
        &["restore", archive.to_str().unwrap(), "--yes"],
        None,
    );
    assert!(restored.contains("pre-restore archive"), "{restored}");
    let status = run(&home, &["status", "--json"], None);
    assert!(status.contains("registry_id"), "{status}");
}

/// Wave 5 §10.3: the archives are listed, kept to a number and rehearsed; the
/// schedule and the registry's calendar are an admin's, and the schedule is
/// read in the registry's timezone.
#[test]
fn backups_are_listed_kept_and_rehearsed_and_the_schedule_and_the_calendar_are_an_admins() {
    let home = registry();
    let backups = TempDir::new("w5-backups");
    let dir = backups.path().to_str().unwrap();
    let flags = [
        "--auth",
        "token",
        "--token",
        "a-reader-token-of-length=reader@lab:reader",
        "--token",
        "an-admin-token-of-length=admin@lab:operator,admin",
        "--backup-dir",
        dir,
    ];
    let reader = Some("a-reader-token-of-length");
    let admin = Some("an-admin-token-of-length");
    let server = Server::start(&home, 12, &flags, &[]);
    let (status, _) = server.request("GET", "/api/backups", None, reader);
    assert_eq!(status, 403);
    let (status, doc) = server.request("GET", "/api/backups", None, admin);
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["count"], 0, "{doc}");
    assert_eq!(doc["schedule"]["every"], "off", "{doc}");
    assert!(doc["schedule"]["next"].is_null(), "{doc}");
    let (status, _) = server.request(
        "PUT",
        "/api/backups/schedule",
        Some(r#"{"every": "day"}"#),
        reader,
    );
    assert_eq!(status, 403);
    let (status, refused) = server.request(
        "PUT",
        "/api/backups/schedule",
        Some(r#"{"every": "hourly"}"#),
        admin,
    );
    assert_eq!(status, 400, "{refused}");
    let (status, schedule) = server.request(
        "PUT",
        "/api/backups/schedule",
        Some(r#"{"every": "day", "at": "02:00", "keep": 2}"#),
        admin,
    );
    assert_eq!(status, 200, "{schedule}");
    assert_eq!(schedule["keep"], 2, "{schedule}");
    assert!(
        schedule["next_local"]
            .as_str()
            .is_some_and(|n| n.ends_with("T02:00")),
        "{schedule}"
    );
    let (status, refused) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["backup", "--everything"]}"#),
        admin,
    );
    assert_eq!(status, 400, "{refused}");
    let (status, queued) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["backup", "--keep", "2", "--rehearse"]}"#),
        admin,
    );
    assert_eq!(status, 202, "{queued}");
    let job = queued["job"].as_i64().unwrap();
    let (status, calendar) = server.request("GET", "/api/settings", None, reader);
    assert_eq!(status, 200, "{calendar}");
    assert_eq!(calendar["timezone"], "UTC", "{calendar}");
    assert!(
        calendar["timezones"]
            .as_array()
            .unwrap()
            .iter()
            .any(|z| z == "Europe/Stockholm"),
        "{calendar}"
    );
    let epoch = calendar["epoch"].as_i64().unwrap();
    let (status, _) = server.request(
        "PUT",
        "/api/settings",
        Some(r#"{"timezone": "Europe/Stockholm"}"#),
        reader,
    );
    assert_eq!(status, 403);
    let (status, refused) = server.request(
        "PUT",
        "/api/settings",
        Some(r#"{"timezone": "Mars/Olympus_Mons"}"#),
        admin,
    );
    assert_eq!(status, 400, "{refused}");
    let (status, calendar) = server.request(
        "PUT",
        "/api/settings",
        Some(r#"{"timezone": "Europe/Stockholm", "week_start": "sunday"}"#),
        admin,
    );
    assert_eq!(status, 200, "{calendar}");
    assert_eq!(calendar["timezone"], "Europe/Stockholm", "{calendar}");
    assert_eq!(calendar["week_start"], "sunday", "{calendar}");
    assert_eq!(calendar["epoch"], epoch + 1, "{calendar}");
    let (status, doc) = server.request("GET", "/api/backups", None, admin);
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["schedule"]["timezone"], "Europe/Stockholm", "{doc}");
    assert!(
        doc["schedule"]["next_local"]
            .as_str()
            .is_some_and(|n| n.ends_with("T02:00")),
        "{doc}"
    );
    server.finish();

    // the worker runs the queued backup; two more by hand keep the newest two
    run(&home, &["jobs", "work", "--once"], None);
    for _ in 0..2 {
        // an archive is named to the second
        std::thread::sleep(std::time::Duration::from_millis(1100));
        run(
            &home,
            &[
                "backup",
                "--dir",
                dir,
                "--keep",
                "2",
                "--rehearse",
                "--json",
            ],
            None,
        );
    }
    let archives: Vec<_> = std::fs::read_dir(backups.path())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(archives.len(), 2, "{archives:?}");
    for archive in &archives {
        let checked: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(archive.join("checked.json")).unwrap())
                .unwrap();
        assert_eq!(checked["ok"], true, "{checked}");
        assert_eq!(checked["rehearsed"], true, "{checked}");
    }
    let rehearsed = run(
        &home,
        &[
            "verify",
            archives[0].to_str().unwrap(),
            "--rehearse",
            "--json",
        ],
        None,
    );
    let rehearsed: serde_json::Value = serde_json::from_str(&rehearsed).unwrap();
    let opened = rehearsed["opened"].as_array().unwrap();
    assert_eq!(opened.len(), 2, "{rehearsed}");
    assert!(opened.iter().all(|o| o["state"] == "opens"), "{rehearsed}");
    for action in ["backup.schedule", "settings.set"] {
        let audited = run(
            &home,
            &["audit", "list", "--action", action, "--json"],
            None,
        );
        assert!(audited.contains(action), "{audited}");
    }
    let out = nils()
        .arg("--registry")
        .arg(home.path())
        .args(["settings", "set", "timezone", "Mars/Olympus_Mons"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let server = Server::start(&home, 2, &flags, &[]);
    let (status, doc) = server.request("GET", "/api/backups", None, admin);
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["count"], 2, "{doc}");
    let newest = &doc["archives"][0];
    assert_eq!(newest["ours"], true, "{doc}");
    assert_eq!(newest["checked"]["rehearsed"], true, "{doc}");
    assert!(
        newest["bytes"].as_u64().is_some_and(|b| b > 0) && newest["seconds"].is_u64(),
        "{doc}"
    );
    let (status, shown) = server.request("GET", &format!("/api/jobs/{job}"), None, admin);
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["result"]["checked"]["ok"], true, "{shown}");
    server.finish();
}

/// A registry of two stacks whose sequence names differ by a site word, so
/// that an overlay adding the word to the localizer bucket moves exactly one.
fn knob_registry() -> TempDir {
    let home = TempDir::new("knob-home");
    let dir = TempDir::new("knob-src");
    for (study, sop, description) in [
        ("1.2.3.A", "1.2.3.A.1.1", "t1 mprage zzmedel"),
        ("1.2.3.B", "1.2.3.B.1.1", "t1 mprage"),
    ] {
        let mut e = synth::minimal_mr(study, &format!("{study}.1"), sop);
        e.push(synth::text(tags::PATIENT_ID, VR::LO, "P1"));
        e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, description));
        e.push(synth::text(tags::SEQUENCE_NAME, VR::SH, "tfl3d1_16"));
        e.push(synth::text(tags::MANUFACTURER, VR::LO, "SYNTHETIC"));
        dir.file(
            &format!("{study}/{sop}"),
            &synth::part10(&MetaFields::mr(sop), &e, true),
        );
    }
    run(&home, &["key", "add", "k"], Some("a knob test key\n"));
    run(&home, &["init", "--key", "k"], None);
    run(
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
    run(&home, &["fingerprint"], None);
    run(
        &home,
        &["classify", "--pack-dir", packs().to_str().unwrap()],
        None,
    );
    std::mem::forget(dir);
    home
}

const SITE_OVERLAY: &str = r#"{
  "overlay": "site", "version": "1.0.0", "pack": "mri",
  "scope": {"manufacturer": "SYNTHETIC"},
  "buckets": {"contrast_positive": {"add": ["zzmedel", "zzznever"]}},
  "cases": [{"name": "the site's own agent",
             "stack": {"text_series_description": "t1 mprage zzmedel"},
             "axes": {"post_contrast": "1"}}]
}"#;

/// Wave 4c §6.6: the knob engine. A site word added to an overlay: `try`
/// names the stacks that would move and adopt moves exactly those; the
/// probe on a synthetic tree names the placeholder by shape and no field of
/// its answer is a seeded value or a path segment.
#[test]
fn the_knob_engine_rehearses_proposes_adopts_and_probes() {
    let home = knob_registry();
    let root = TempDir::new("knob-root");
    for (person, study) in [("AAA111", "A"), ("BBB222", "B"), ("CCC333", "C")] {
        for i in 1..=8 {
            let sop = format!("{study}.1.{i}");
            let mut e = synth::minimal_mr(study, &format!("{study}.1"), &sop);
            e.push(synth::text(tags::PATIENT_ID, VR::LO, "XXXX"));
            root.file(
                &format!("{person}/{study}/IM_{i:04}"),
                &synth::part10(&MetaFields::mr(&sop), &e, true),
            );
        }
    }
    let root_flag = format!("src={}", root.path().display());
    let server = Server::start(
        &home,
        17,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "a-reviewer-token-of-len=rev@lab:reviewer",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
            "--ingest-root",
            &root_flag,
        ],
        &[],
    );
    let reader = Some("a-reader-token-of-length");
    let reviewer = Some("a-reviewer-token-of-len");
    let ops = Some("an-operator-token-of-len");

    // 1-3: the signals are a reviewer's, over a scope that parses
    let (status, doc) = server.request("GET", "/api/classify/signals?scope=batch:1", None, reader);
    assert_eq!(status, 403, "{doc}");
    let (status, doc) = server.request(
        "GET",
        "/api/classify/signals?scope=nonsense",
        None,
        reviewer,
    );
    assert_eq!(status, 400, "{doc}");
    let (status, signals) =
        server.request("GET", "/api/classify/signals?scope=batch:1", None, reviewer);
    assert_eq!(status, 200, "{signals}");
    assert!(
        signals["axes"]["technique"]["tiers"].is_object(),
        "{signals}"
    );
    assert!(signals["diagnostics"].is_object(), "{signals}");
    // kineuro/nils#94: the text each unresolved axis was matched against,
    // folded and bounded, and the stacks it counts are the diagnostics'.
    // Two stacks of one subject are under the showing threshold, so every
    // text is withheld and counted.
    let unresolved = &signals["unresolved_texts"];
    assert_eq!(unresolved["read"], 2, "{signals}");
    assert_eq!(unresolved["complete"], true, "{signals}");
    assert_eq!(unresolved["text"], "search_text", "{signals}");
    assert_eq!(
        unresolved["shown_when"],
        serde_json::json!({"stacks": 5, "subjects": 3}),
        "{signals}"
    );
    let axes = unresolved["axes"]
        .as_object()
        .unwrap_or_else(|| panic!("{signals}"));
    let mut stacks = 0;
    for doc in axes.values() {
        assert_eq!(doc["texts"], serde_json::json!([]), "{signals}");
        assert_eq!(doc["withheld"]["stacks"], doc["stacks"], "{signals}");
        stacks += doc["stacks"].as_i64().unwrap();
    }
    assert_eq!(
        stacks,
        signals["diagnostics"]["axis_unresolved"]
            .as_i64()
            .unwrap_or(0),
        "{signals}"
    );
    // kineuro/nils#94, the rest: the text each axis the rules resolved was
    // matched against, per value, over the same sample and under the same
    // threshold, so the two stacks of one subject show none
    let resolved = &signals["resolved_texts"];
    for key in [
        "pack",
        "overlay",
        "text",
        "sample",
        "read",
        "complete",
        "shown_when",
    ] {
        assert_eq!(resolved[key], unresolved[key], "{key}: {signals}");
    }
    let technique = &resolved["axes"]["technique"];
    assert_eq!(technique["stacks"], 2, "{signals}");
    let values = technique["values"]
        .as_object()
        .unwrap_or_else(|| panic!("{signals}"));
    assert!(!values.is_empty(), "{signals}");
    for doc in values.values() {
        assert_eq!(doc["texts"], serde_json::json!([]), "{signals}");
        assert_eq!(doc["withheld"]["stacks"], doc["stacks"], "{signals}");
    }
    // record 26: the same by value, and the origins for the scope chips
    let by_value = signals["by_value"]["technique"]
        .as_object()
        .unwrap_or_else(|| panic!("{signals}"));
    assert_eq!(
        by_value
            .values()
            .map(|v| v["decided"].as_i64().unwrap())
            .sum::<i64>(),
        2,
        "{signals}"
    );
    assert!(
        signals["origins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["name"] == "SYNTHETIC" && o["kind"] == "manufacturer" && o["stacks"] == 2),
        "{signals}"
    );

    // 4: a rehearsal writes nothing and names what would move
    let body = format!(r#"{{"overlay": {SITE_OVERLAY}, "scope": "batch:1", "sample": 100}}"#);
    let (status, tried) = server.request("POST", "/api/classify/try", Some(&body), reviewer);
    assert_eq!(status, 200, "{tried}");
    assert_eq!(tried["sample"]["read"], 2, "{tried}");
    assert_eq!(tried["cases"]["passed"], 1, "{tried}");
    assert_eq!(tried["cases"]["failed"], 0, "{tried}");
    let moves = tried["moves"].as_array().unwrap();
    assert!(
        moves
            .iter()
            .any(|m| m["axis"] == "post_contrast" && m["to"] == "given"),
        "the site's agent moves post_contrast: {tried}"
    );
    assert!(
        moves.iter().all(|m| m["stacks"] == 1),
        "exactly the one stack with the word: {tried}"
    );
    // the overlays are the Review page's, which a reader does not see
    let (status, doc) = server.request("GET", "/api/overlays", None, reviewer);
    assert_eq!(status, 200, "{doc}");
    assert_eq!(
        doc["overlays"].as_array().unwrap().len(),
        0,
        "nothing was stored: {doc}"
    );

    // 6-8: a proposal is stored with its rehearsal and a review item beside it
    let body = format!(
        r#"{{"name": "site words", "overlay": {SITE_OVERLAY}, "scope": "batch:1", "why": "the site's localizer word"}}"#
    );
    let (status, doc) = server.request("POST", "/api/overlays", Some(&body), reader);
    assert_eq!(status, 403, "{doc}");
    let (status, proposed) = server.request("POST", "/api/overlays", Some(&body), reviewer);
    assert_eq!(status, 201, "{proposed}");
    let id = proposed["overlay"]["id"].as_i64().unwrap();
    let item = proposed["review_item"].as_i64().unwrap();
    assert_eq!(proposed["overlay"]["status"], "proposed", "{proposed}");
    assert_eq!(proposed["overlay"]["author_kind"], "person", "{proposed}");
    assert_eq!(
        proposed["overlay"]["tried"]["moves"], tried["moves"],
        "{proposed}"
    );
    let (status, shown) = server.request("GET", &format!("/api/review/{item}"), None, reviewer);
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["kind"], "overlay.proposed", "{shown}");
    assert_eq!(shown["scope"], "overlay", "{shown}");

    // 9-11: adoption is an operator's, once, and queues the reclassify
    let (status, doc) =
        server.request("POST", &format!("/api/overlays/{id}/adopt"), None, reviewer);
    assert_eq!(status, 403, "{doc}");
    let (status, adopted) = server.request("POST", &format!("/api/overlays/{id}/adopt"), None, ops);
    assert_eq!(status, 202, "{adopted}");
    let adopt_job = adopted["job"].as_i64().unwrap();
    // record 56 §5.6: kept as the scoped change it is
    let kept_id = adopted["proposal"].as_i64().unwrap();
    let kept = format!("proposal:{kept_id}");
    let (status, doc) = server.request("POST", &format!("/api/overlays/{id}/adopt"), None, ops);
    assert_eq!(status, 409, "{doc}");

    // 12-15: the probe is an operator's, over a registered location, with
    // rules that parse; the queued command line carries no path
    let rules = r#"[{"id_type": "patient-id", "from": [{"field": "PatientID"}]},
                    {"id_type": "subject-code", "code": "verbatim", "from": [{"field": "PatientID", "pattern": "^(?<id>[A-Z]{3}[0-9]{3})$"}, {"path": {"segment": 1}, "pattern": "^(?<id>.+)$"}]}]"#;
    let body = format!(r#"{{"location": "src", "sample": 50, "rules": {rules}}}"#);
    let (status, doc) = server.request("POST", "/api/ingest/probe", Some(&body), reviewer);
    assert_eq!(status, 403, "{doc}");
    let (status, doc) = server.request(
        "POST",
        "/api/ingest/probe",
        Some(&format!(r#"{{"location": "nowhere", "rules": {rules}}}"#)),
        ops,
    );
    assert_eq!(status, 400, "{doc}");
    let (status, doc) = server.request(
        "POST",
        "/api/ingest/probe",
        Some(r#"{"location": "src", "rules": [{"id_type": "patient-id", "from": [{"field": "NotAKeyword"}]}]}"#),
        ops,
    );
    assert_eq!(status, 400, "{doc}");
    let (status, queued) = server.request("POST", "/api/ingest/probe", Some(&body), ops);
    assert_eq!(status, 202, "{queued}");
    let probe_job = queued["job"].as_i64().unwrap();
    // 16
    let (status, shown) = server.request("GET", &format!("/api/jobs/{probe_job}"), None, ops);
    assert_eq!(status, 200, "{shown}");
    let argv = shown["args"]["argv"].to_string();
    assert!(argv.contains("@src"), "{argv}");
    assert!(!argv.contains(&root.path().display().to_string()), "{argv}");
    // 17
    let (status, listed) = server.request("GET", &format!("/api/overlays/{id}"), None, reviewer);
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["status"], "adopted", "{listed}");
    assert_eq!(listed["job"], adopt_job, "{listed}");
    server.finish();

    // a worker runs the reclassify under the adopted overlay, then the probe
    for _ in 0..2 {
        let _ = run(
            &home,
            &["jobs", "work", "--once", "--ingest-root", &root_flag],
            None,
        );
    }
    let job = run(
        &home,
        &["jobs", "show", &adopt_job.to_string(), "--json"],
        None,
    );
    let job: serde_json::Value = serde_json::from_str(&job).unwrap();
    assert_eq!(job["state"], "done", "{job}");
    // adopt moved exactly what try said: the stack whose evidence cites the
    // site's word now stores `to`, the other is unchanged. Which id is
    // which depends on the digest's walk, so the word decides, not the id.
    let explained: Vec<serde_json::Value> = [1, 2]
        .iter()
        .map(|id| {
            let text = run(&home, &["explain", &id.to_string(), "--json"], None);
            serde_json::from_str(&text).unwrap()
        })
        .collect();
    // record 26 section 11: the evidence sits under each axis
    let cites = |doc: &serde_json::Value| {
        doc["axes"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|a| a["evidence"].as_array().into_iter().flatten())
            .any(|e| e["matched"] == "zzmedel")
    };
    let moved = explained
        .iter()
        .find(|d| cites(d))
        .expect("one stack cites the site's word");
    let still = explained
        .iter()
        .find(|d| !cites(d))
        .expect("and one does not");
    // both stacks are of the overlay's maker, so its scoped change sorted both
    assert_eq!(moved["overlay"], kept.as_str(), "{moved}");
    assert_eq!(still["overlay"], kept.as_str(), "{still}");
    let value_of = |doc: &serde_json::Value, axis: &str| -> String {
        doc["axes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["axis"] == axis)
            .filter_map(|a| a["value"].as_str().map(str::to_string))
            .collect::<Vec<_>>()
            .join(",")
    };
    for m in moves {
        let axis = m["axis"].as_str().unwrap();
        assert_eq!(
            value_of(moved, axis),
            m["to"].as_str().unwrap(),
            "{axis}: {moved}"
        );
        assert_eq!(
            value_of(still, axis),
            m["from"].as_str().unwrap(),
            "{axis}: {still}"
        );
    }
    // kineuro/nils#94 review: the texts the signals call unresolved are
    // read under the pack as the registry was classified, with the adopted
    // overlay, so the stack the site's word resolved is no longer counted
    // unresolved, and the stacks it counts are still the diagnostics'.
    let server = Server::start(
        &home,
        1,
        &[
            "--auth",
            "token",
            "--token",
            "a-reviewer-token-of-len=rev@lab:reviewer",
        ],
        &[],
    );
    let (status, signals) =
        server.request("GET", "/api/classify/signals?scope=batch:1", None, reviewer);
    server.finish();
    assert_eq!(status, 200, "{signals}");
    let unresolved = &signals["unresolved_texts"];
    // record 56 §6.5: read with the adopted overlay's scoped change on the
    // stacks of its origin, as the registry was sorted
    assert!(unresolved["overlay"].is_null(), "{signals}");
    assert_eq!(
        unresolved["scoped"],
        serde_json::json!([kept_id]),
        "{signals}"
    );
    assert_eq!(
        unresolved["axes"]["post_contrast"]["stacks"], 1,
        "{signals}"
    );
    // and the stack the site's word resolved is the resolved sample's, under
    // the value the word reached
    let resolved = &signals["resolved_texts"];
    // record 56 §6.5: read with the adopted overlay's scoped change on the
    // stacks of its origin, as the registry was sorted
    assert!(resolved["overlay"].is_null(), "{signals}");
    assert_eq!(
        resolved["scoped"],
        serde_json::json!([kept_id]),
        "{signals}"
    );
    assert_eq!(
        resolved["axes"]["post_contrast"]["values"]["given"]["stacks"], 1,
        "{signals}"
    );
    assert_eq!(resolved["axes"]["post_contrast"]["stacks"], 1, "{signals}");
    let counted: i64 = unresolved["axes"]
        .as_object()
        .unwrap()
        .values()
        .map(|d| d["stacks"].as_i64().unwrap())
        .sum();
    assert_eq!(
        counted,
        signals["diagnostics"]["axis_unresolved"]
            .as_i64()
            .unwrap_or(0),
        "{signals}"
    );
    let audited = run(
        &home,
        &["audit", "list", "--action", "overlay.adopt", "--json"],
        None,
    );
    assert!(audited.contains("\"overlay.adopt\""), "{audited}");

    // the probe's answer: shapes, counts, no value and no path
    let job = run(
        &home,
        &["jobs", "show", &probe_job.to_string(), "--json"],
        None,
    );
    let job: serde_json::Value = serde_json::from_str(&job).unwrap();
    assert_eq!(job["state"], "done", "{job}");
    let result = &job["result"];
    assert_eq!(result["sample"]["files"], 24, "{result}");
    let c = &result["candidates"];
    assert_eq!(c[0]["subjects"], 1, "{result}");
    assert_eq!(c[0]["identity_constant"]["constant"], true, "{result}");
    assert_eq!(c[0]["identity_constant"]["shape"], "AAAA", "{result}");
    assert_eq!(c[1]["subjects"], 3, "{result}");
    assert_eq!(c[1]["sources"][1]["shapes"]["AAA999"], 24, "{result}");
    let text = result.to_string();
    for marker in ["XXXX", "AAA111", "BBB222", "CCC333", "IM_0001"] {
        assert!(!text.contains(marker), "{marker} escaped: {text}");
    }
    assert!(!text.contains(&root.path().display().to_string()), "{text}");
    // and the command line verbs read the same objects
    let listed = run(&home, &["overlay", "list"], None);
    assert!(
        listed.contains("adopted") && listed.contains("site words@1.0.0"),
        "{listed}"
    );
    let out = TempDir::new("knob-export");
    let wrote = run(
        &home,
        &[
            "overlay",
            "export",
            &id.to_string(),
            "--to",
            out.path().to_str().unwrap(),
        ],
        None,
    );
    assert!(wrote.contains("site-1.0.0.overlay.json"), "{wrote}");
    let exported = nils_pack::Overlay::load(&out.path().join("site-1.0.0.overlay.json")).unwrap();
    assert_eq!(exported.id, "site@1.0.0");
}

/// Wave 7a and record 55 K9: a dataset is probed by its name, its
/// originals read, shapes only, at data:work and detail quasi; the probe
/// names the subjects whose birth date and sex agree and whose visits
/// overlap by their codes, which a caller below quasi reads as a count.
/// What the dataset's structure says decides whether there is anything to
/// read: a root is no dataset, and a dataset whose structure is unknown, or
/// one that is anonymised, holds no originals to probe.
#[test]
fn a_dataset_is_probed_by_name_and_its_alike_subjects_are_named_at_quasi() {
    let home = registry();
    let data = TempDir::new("probe-ds");
    // four people under four identifiers; the first two are one person
    // (the same birth date, sex and days), the fourth is that person too
    // under an identifier no map names, the third is someone else
    let people = [
        ("KM5101", "19580214", "F", &["20210510", "20220512"][..]),
        ("KM5102", "19580214", "F", &["20210510", "20220512"][..]),
        ("KM5103", "19611120", "M", &["20210510", "20220512"][..]),
        ("KM5104", "19580214", "F", &["20220512"][..]),
    ];
    let mut n = 0;
    for (id, birth, sex, days) in people {
        for day in days {
            n += 1;
            let study = format!("1.2.826.9.{n}");
            let sop = format!("{study}.1.1");
            let mut e = synth::minimal_mr(&study, &format!("{study}.1"), &sop);
            e.push(synth::text(tags::PATIENT_ID, VR::LO, id));
            e.push(synth::text(tags::PATIENT_BIRTH_DATE, VR::DA, birth));
            e.push(synth::text(tags::PATIENT_SEX, VR::CS, sex));
            e.push(synth::text(tags::STUDY_DATE, VR::DA, day));
            data.file(
                &format!("derivatives/dcm-original/{id}/{day}/a.dcm"),
                &synth::part10(&MetaFields::mr(&sop), &e, true),
            );
        }
    }
    let empty = TempDir::new("probe-ds-empty");
    empty.file("derivatives/dcm-anon/x/a.txt", b"nothing identified here");
    // a dataset whose structure is unknown: DICOM beside derivatives/
    let unknown = TempDir::new("probe-ds-unknown");
    let loose = synth::part10(
        &MetaFields::mr("1.2.826.9.90.1.1"),
        &synth::minimal_mr("1.2.826.9.90", "1.2.826.9.90.1", "1.2.826.9.90.1.1"),
        true,
    );
    unknown.file("derivatives/dcm-original/KM5190/a.dcm", &loose);
    unknown.file("scans/IM_0001", &loose);
    // a root: each folder under it a dataset of its own, once a person adds it
    let site = TempDir::new("probe-root");
    site.file("site-a/notes.txt", b"a folder nobody has added");
    run(
        &home,
        &[
            "place",
            "add",
            "ds",
            data.path().to_str().unwrap(),
            "--role",
            "source",
            "--identity",
            &common::patient_id_rule(&home),
        ],
        None,
    );
    run(
        &home,
        &[
            "place",
            "add",
            "anon-only",
            empty.path().to_str().unwrap(),
            "--role",
            "source",
        ],
        None,
    );
    for (name, dir) in [("unknown-ds", &unknown), ("site-root", &site)] {
        run(
            &home,
            &[
                "place",
                "add",
                name,
                dir.path().to_str().unwrap(),
                "--role",
                "source",
            ],
            None,
        );
    }
    // the command line refuses as the door does, before a job is claimed
    let refused = |name: &str| {
        let out = nils()
            .arg("--registry")
            .arg(home.path())
            .args(["ingest", "probe", "--dataset", name])
            .env("USER", "anna")
            .env("HOSTNAME", "ward-3")
            .output()
            .unwrap();
        assert!(!out.status.success(), "{name} was probed");
        String::from_utf8_lossy(&out.stderr).to_string()
    };
    for (name, why) in [
        ("anon-only", "anonymised"),
        ("unknown-ds", "structure is unknown"),
        ("site-root", "is a root"),
    ] {
        let said = refused(name);
        assert!(said.contains(why), "{name}: {said}");
    }
    let map = data.path().join("map.csv");
    std::fs::write(
        &map,
        "identifier,code\nKM5101,BENM01\nKM5102,BENM02\nKM5103,BENM03\n",
    )
    .unwrap();
    run(
        &home,
        &[
            "linkage",
            "import",
            map.to_str().unwrap(),
            "--id-type",
            "patient-id",
            "--place",
            "ds",
        ],
        None,
    );
    std::fs::remove_file(&map).unwrap();

    let server = Server::start(
        &home,
        14,
        &[
            "--auth",
            "token",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
            "--token",
            "a-plain-data-worker-tok=pl@lab:data:work,pipelines:see",
            "--token",
            "a-quasi-data-worker-tok=qu@lab:reviewer,data:work",
        ],
        &[],
    );
    let ops = Some("an-operator-token-of-len");
    let plain = Some("a-plain-data-worker-tok");
    let quasi = Some("a-quasi-data-worker-tok");
    let rules = r#"[{"id_type": "patient-id", "from": [{"field": "PatientID"}]},
                    {"id_type": "subject-code", "code": "verbatim", "from": [{"path": {"segment": 1}, "pattern": "^(?<id>[A-Z]{2}[0-9]{4})$"}]}]"#;
    let body = |more: &str| format!(r#"{{{more}, "sample": 100, "rules": {rules}}}"#);

    // 1: below detail quasi a dataset's originals are not probed
    let (status, doc) = server.request(
        "POST",
        "/api/ingest/probe",
        Some(&body(r#""dataset": "ds""#)),
        plain,
    );
    assert_eq!(status, 403, "{doc}");
    assert!(doc["error"].as_str().unwrap().contains("quasi"), "{doc}");
    // 2-3: one of dataset and location, never both, never neither
    let (status, doc) = server.request(
        "POST",
        "/api/ingest/probe",
        Some(&body(r#""dataset": "ds", "location": "src""#)),
        ops,
    );
    assert_eq!(status, 400, "{doc}");
    let (status, doc) = server.request(
        "POST",
        "/api/ingest/probe",
        Some(&format!(r#"{{"rules": {rules}}}"#)),
        ops,
    );
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap()
            .contains("dataset or location"),
        "{doc}"
    );
    // 4: a name that is no dataset is refused naming the datasets
    let (status, doc) = server.request(
        "POST",
        "/api/ingest/probe",
        Some(&body(r#""dataset": "nowhere""#)),
        ops,
    );
    assert_eq!(status, 404, "{doc}");
    assert!(doc["error"].as_str().unwrap().contains("ds"), "{doc}");
    // 5: a path is not a dataset's name
    let (status, doc) = server.request(
        "POST",
        "/api/ingest/probe",
        Some(&body(r#""dataset": "ds/derivatives/dcm-original""#)),
        ops,
    );
    assert_eq!(status, 400, "{doc}");
    // 6: a dataset with no originals has nothing identified to probe
    let (status, doc) = server.request(
        "POST",
        "/api/ingest/probe",
        Some(&body(r#""dataset": "anon-only""#)),
        ops,
    );
    assert_eq!(status, 409, "{doc}");
    assert!(
        doc["error"].as_str().unwrap().contains("anonymised"),
        "{doc}"
    );
    // 6a: nor has a dataset whose structure is unknown, until a person says
    // which tree its entries go into
    let (status, doc) = server.request(
        "POST",
        "/api/ingest/probe",
        Some(&body(r#""dataset": "unknown-ds""#)),
        ops,
    );
    assert_eq!(status, 409, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap()
            .contains("structure is unknown"),
        "{doc}"
    );
    // 6b: a root is no dataset, and the datasets it is refused with are
    // the datasets alone
    let (status, doc) = server.request(
        "POST",
        "/api/ingest/probe",
        Some(&body(r#""dataset": "site-root""#)),
        ops,
    );
    assert_eq!(status, 404, "{doc}");
    let said = doc["error"].as_str().unwrap();
    assert!(said.contains("is a root"), "{doc}");
    let (_, listed) = said.split_once("the datasets are ").unwrap();
    assert!(
        listed.contains("ds") && listed.contains("unknown-ds") && !listed.contains("site-root"),
        "{doc}"
    );
    // 7: at quasi with data:work it is queued, and the command line names
    // the dataset, never its path
    let (status, queued) = server.request(
        "POST",
        "/api/ingest/probe",
        Some(&body(r#""dataset": "@ds""#)),
        quasi,
    );
    assert_eq!(status, 202, "{queued}");
    let job = queued["job"].as_i64().unwrap();
    // 8
    let (status, shown) = server.request("GET", &format!("/api/jobs/{job}"), None, ops);
    assert_eq!(status, 200, "{shown}");
    let argv = shown["args"]["argv"].to_string();
    assert!(
        argv.contains("--dataset") && argv.contains("\"ds\""),
        "{argv}"
    );
    assert!(!argv.contains(&data.path().display().to_string()), "{argv}");

    // the worker runs it
    let _ = run(&home, &["jobs", "work", "--once"], None);
    // 9: at quasi the job names the alike pair by its codes, shapes only
    let (status, done) = server.request("GET", &format!("/api/jobs/{job}"), None, quasi);
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["state"], "done", "{done}");
    let result = &done["result"];
    assert_eq!(result["dataset"], "ds", "{result}");
    assert_eq!(result["sample"]["parsed"], 7, "{result}");
    let tag = &result["candidates"][0];
    assert_eq!(tag["subjects"], 4, "{tag}");
    assert_eq!(tag["sources"][0]["shapes"]["AA9999"], 7, "{tag}");
    assert_eq!(
        tag["alike"]["pairs"],
        serde_json::json!([{
            "subjects": ["BENM01", "BENM02"],
            "agree": ["birth_date", "sex"],
            "visits": {"shared": 2, "of": [2, 2]},
        }]),
        "{tag}"
    );
    // the fourth identifier is held, not mapped: a map names it, not a merge
    assert_eq!(tag["alike"]["unmapped"], 2, "{tag}");
    assert_eq!(tag["alike"]["linked"], 0, "{tag}");
    // the folder rule reads codes verbatim that are no subject's: nothing named
    let path = &result["candidates"][1];
    assert_eq!(path["alike"]["pairs"], serde_json::json!([]), "{path}");
    let text = done.to_string();
    for value in ["KM5101", "KM5104", "19580214", "20210510", "dcm-original"] {
        assert!(!text.contains(value), "{value} escaped: {text}");
    }
    assert!(!text.contains(&data.path().display().to_string()), "{text}");
    // 10: below quasi the pair is a count
    let (status, low) = server.request("GET", &format!("/api/jobs/{job}"), None, plain);
    assert_eq!(status, 200, "{low}");
    let alike = &low["result"]["candidates"][0]["alike"];
    assert_eq!(alike["pairs"], serde_json::json!([]), "{low}");
    assert_eq!(alike["withheld"], 1, "{low}");
    assert!(!low.to_string().contains("BENM01"), "{low}");
    // 11: and so is the list
    let (status, list) = server.request("GET", "/api/jobs", None, plain);
    assert_eq!(status, 200, "{list}");
    assert!(!list.to_string().contains("BENM01"), "{list}");
    // 12: the merge stays a person's act at its own door, at sensitive
    let (status, doc) = server.request(
        "POST",
        "/api/linkage/merge",
        Some(r#"{"canonical": "BENM01", "alias": "BENM02", "why": "same birth date, sex and visits"}"#),
        quasi,
    );
    assert_eq!(status, 403, "{doc}");
    server.finish();
}

/// Wave 4c §5.3: the trust list vectors of `contracts/suite/v3` run against
/// the engine. Each case is minted with the key it names and presented; what
/// happened is compared with what the vector expects.
#[test]
fn the_trust_list_vectors_hold() {
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    let vectors = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../contracts/suite/v3/vectors");
    let t: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vectors.join("trust-list.json")).unwrap())
            .unwrap();
    let keys: std::collections::BTreeMap<String, EncodingKey> = t["keys"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(kid, pem)| {
            let pem = std::fs::read(vectors.join(pem.as_str().unwrap())).unwrap();
            (kid.clone(), EncodingKey::from_rsa_pem(&pem).unwrap())
        })
        .collect();
    // the first entry's JWKS by URL, the second's by file
    let served = std::sync::Arc::new(std::sync::Mutex::new(
        std::fs::read_to_string(vectors.join(t["trust"][0]["jwks"].as_str().unwrap())).unwrap(),
    ));
    let port = serve_jwks(served.clone());
    let trust1 = format!(
        "issuer={},audience={},jwks=http://127.0.0.1:{port}/jwks",
        t["trust"][0]["issuer"].as_str().unwrap(),
        t["trust"][0]["audience"].as_str().unwrap()
    );
    let trust2 = format!(
        "issuer={},audience={},jwks={}",
        t["trust"][1]["issuer"].as_str().unwrap(),
        t["trust"][1]["audience"].as_str().unwrap(),
        vectors
            .join(t["trust"][1]["jwks"].as_str().unwrap())
            .display()
    );
    let mut extra: Vec<String> = vec![
        "--auth".into(),
        "oidc".into(),
        "--oidc-trust".into(),
        trust1,
        "--oidc-trust".into(),
        trust2,
        "--jwks-refetch-secs".into(),
        "0".into(),
        "--oidc-groups-claim".into(),
        t["groups_claim"].as_str().unwrap().into(),
    ];
    for (group, role) in t["roles"].as_object().unwrap() {
        extra.push("--role".into());
        extra.push(format!("{group}={}", role.as_str().unwrap()));
    }
    let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
    let cases = t["cases"].as_array().unwrap();
    let home = registry();
    let server = Server::start(&home, cases.len(), &extra, &[]);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let mut header = Header::new(Algorithm::RS256);
        let kid = case["key"].as_str().unwrap();
        header.kid = Some(kid.to_string());
        let mut claims = case["claims"].clone();
        let expired = case["expired"].as_bool() == Some(true);
        claims["iat"] = serde_json::json!(if expired { now - 1200 } else { now });
        claims["exp"] = serde_json::json!(if expired { now - 600 } else { now + 600 });
        let token = encode(&header, &claims, &keys[kid]).unwrap();
        let (status, doc) = server.request("GET", "/api/capabilities", None, Some(&token));
        let expect = &case["expect"];
        if expect["admitted"] == true {
            assert_eq!(status, 200, "{name}: {doc}");
            for key in ["principal", "roles", "display", "email"] {
                if !expect[key].is_null() {
                    assert_eq!(doc[key], expect[key], "{name}: {key}: {doc}");
                }
            }
            if let Some(actor) = expect["actor"].as_object() {
                for (k, v) in actor {
                    assert_eq!(&doc["actor"][k], v, "{name}: actor.{k}: {doc}");
                }
            }
        } else {
            let want = expect["status"].as_u64().unwrap_or(401) as u16;
            assert_eq!(status, want, "{name}: {doc}");
        }
    }
    server.finish();
}

/// Wave 4c §5.8: `nils login --desk` keeps a token of one day in the
/// configuration directory, every `--server` verb reads it when `--token`
/// and `NILS_TOKEN` are absent, and `nils logout` forgets it.
#[test]
fn login_keeps_a_token_the_server_verbs_read() {
    // a fake desk: one request, the command line's login
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let desk_port = listener.local_addr().unwrap().port();
    let minted = "a-cli-token-of-length-24";
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // the headers, then the body the content length promises
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        let req = loop {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break String::from_utf8_lossy(&got).to_string();
            }
            got.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&got).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let length = text[..end]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if got.len() >= end + 4 + length {
                    break text;
                }
            }
        };
        assert!(req.starts_with("POST /desk/cli-login"), "{req}");
        assert!(req.contains("\"username\":\"bo\""), "{req}");
        assert!(
            req.contains("\"password\":\"another long password\""),
            "{req}"
        );
        let body = format!(
            r#"{{"token":"{minted}","expires_at":{},"issuer":"http://desk"}}"#,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 86_400
        );
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(reply.as_bytes()).unwrap();
    });
    let config = TempDir::new("login-config");
    let mut cmd = nils();
    cmd.args([
        "login",
        "--desk",
        &format!("http://127.0.0.1:{desk_port}"),
        "--username",
        "bo",
        "--password-stdin",
    ])
    .env("NILS_CONFIG_DIR", config.path())
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"another long password\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let kept = config.path().join("token.json");
    assert!(kept.is_file(), "the token is kept");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&kept).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&kept).unwrap()).unwrap();
    assert_eq!(doc["token"], minted);
    assert_eq!(doc["kind"], "desk");

    // an engine that knows that token; a --server verb reads it unasked
    let home = registry();
    let server = Server::start(
        &home,
        1,
        &[
            "--auth",
            "token",
            "--token",
            &format!("{minted}=bo@lab:reader"),
        ],
        &[],
    );
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../gate/fixtures/gold-a.ask.yml");
    let out = nils()
        .args([
            "ask",
            "validate",
            "--server",
            &format!("http://127.0.0.1:{}", server.port),
            "--file",
            fixture.to_str().unwrap(),
        ])
        .env("NILS_CONFIG_DIR", config.path())
        .env_remove("NILS_TOKEN")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    server.finish();

    // logout forgets it
    let out = nils()
        .args(["logout"])
        .env("NILS_CONFIG_DIR", config.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(!kept.exists());
}

/// Wave 5 §12.4 and §12.8 (slice A5): adopting an overlay names the stacks
/// that move and the handles that stop reproducing; the adoption
/// invalidates them, the invalidation is a row and an event, and a stale
/// handle is refused at the server with the reason in the desk's order.
#[test]
fn an_adoption_names_the_stacks_that_move_and_the_handles_that_stop_reproducing() {
    let home = knob_registry();
    let server = Server::start(
        &home,
        14,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "a-reviewer-token-of-len=rev@lab:reviewer",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
            "--token",
            "an-admin-token-of-length=adm@lab:admin",
        ],
        &[],
    );
    let reader = Some("a-reader-token-of-length");
    let reviewer = Some("a-reviewer-token-of-len");
    let ops = Some("an-operator-token-of-len");
    let admin = Some("an-admin-token-of-length");

    // 1: a handle over every stack, its keys named
    let ask = r#"{"document": {"ast_version": 1, "sets": {"all": {"grain": "stack"}}, "out": {"set": "all", "level": "record"}}, "name": "every stack"}"#;
    let (status, ran) = server.request("POST", "/api/ask/run", Some(ask), reader);
    assert_eq!(status, 200, "{ran}");
    let handle = ran["handle"].as_i64().unwrap();
    assert_eq!(ran["row_count"], 2, "{ran}");

    // 2-3: a kind the door does not serve, and an object it cannot find
    let (status, doc) = server.request("GET", "/api/depends/rule/1", None, reader);
    assert_eq!(status, 404, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap()
            .contains("overlay, pack, subject, stack"),
        "{doc}"
    );
    let (status, doc) = server.request("GET", "/api/depends/overlay/99", None, reader);
    assert_eq!(status, 404, "{doc}");

    // 4-5: the proposal, and its closure before anything moves
    let body = format!(
        r#"{{"name": "site words", "overlay": {SITE_OVERLAY}, "scope": "batch:1", "why": "the site's localizer word"}}"#
    );
    let (status, proposed) = server.request("POST", "/api/overlays", Some(&body), reviewer);
    assert_eq!(status, 201, "{proposed}");
    let id = proposed["overlay"]["id"].as_i64().unwrap();
    let (status, closure) =
        server.request("GET", &format!("/api/depends/overlay/{id}"), None, reader);
    assert_eq!(status, 200, "{closure}");
    assert_eq!(
        closure["stacks"]["count"], 1,
        "one stack carries the word: {closure}"
    );
    assert_eq!(
        closure["stacks"]["sample"].as_array().unwrap().len(),
        1,
        "{closure}"
    );
    let named: Vec<i64> = closure["handles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["handle"].as_i64().unwrap())
        .collect();
    assert_eq!(
        named,
        vec![handle],
        "the handle over the stacks stops reproducing: {closure}"
    );
    assert!(
        closure["handles"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("names stacks the overlay moves"),
        "{closure}"
    );
    assert_eq!(
        closure["releases"].as_array().unwrap().len(),
        0,
        "{closure}"
    );

    // 6: a subject's erasure closes over its stacks and the same handle
    let (status, subject) = server.request("GET", "/api/depends/subject/1", None, reader);
    assert_eq!(status, 200, "{subject}");
    assert!(
        subject["stacks"]["count"].as_i64().unwrap() >= 1,
        "{subject}"
    );
    assert_eq!(subject["handles"][0]["handle"], handle, "{subject}");

    // 7: the handle reproduces before the adoption
    let (status, before) =
        server.request("GET", &format!("/api/ask/handles/{handle}"), None, reader);
    assert_eq!(status, 200, "{before}");
    assert_eq!(before["stale"], false, "{before}");
    assert!(before["invalidated"].is_null(), "{before}");

    // 8: adoption records the closure and invalidates the handle
    let (status, adopted) = server.request("POST", &format!("/api/overlays/{id}/adopt"), None, ops);
    assert_eq!(status, 202, "{adopted}");
    assert_eq!(adopted["closure"]["stacks"], 1, "{adopted}");
    assert_eq!(
        adopted["invalidated"],
        serde_json::json!([handle]),
        "{adopted}"
    );

    // 9-10: the handle reads as invalidated, and its timeline says so
    let (status, after) =
        server.request("GET", &format!("/api/ask/handles/{handle}"), None, reader);
    assert_eq!(status, 200, "{after}");
    assert_eq!(after["stale"], true, "{after}");
    assert!(
        after["invalidated"]["reason"]
            .as_str()
            .unwrap()
            .contains("adopted"),
        "{after}"
    );
    assert_eq!(after["invalidated"]["kind"], "overlay", "{after}");
    let (status, timeline) = server.request(
        "GET",
        &format!("/api/timeline/handle/{handle}"),
        None,
        reader,
    );
    assert_eq!(status, 200, "{timeline}");
    assert!(
        timeline["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "invalidated"),
        "{timeline}"
    );

    // 11-12: the closure after the adoption names nothing twice; the audit row keeps the counts
    let (status, again) =
        server.request("GET", &format!("/api/depends/overlay/{id}"), None, reader);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["handles"].as_array().unwrap().len(), 0, "{again}");
    let (status, audit) = server.request("GET", "/api/audit?action=overlay.adopt", None, admin);
    assert_eq!(status, 200, "{audit}");
    assert_eq!(
        audit["rows"][0]["details"]["closure"]["handles"], 1,
        "{audit}"
    );

    // 13-14: a stale answer is refused at the server: promote, and a page read for an export
    let (status, refused) = server.request(
        "POST",
        &format!("/api/ask/handles/{handle}/promote"),
        Some(r#"{"cohort": "x"}"#),
        ops,
    );
    assert_eq!(status, 409, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("a stale answer is not promoted"),
        "{refused}"
    );
    let (status, refused) = server.request(
        "GET",
        &format!("/api/ask/handles/{handle}/rows?purpose=export"),
        None,
        reader,
    );
    assert_eq!(status, 409, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("stale"),
        "{refused}"
    );
    server.finish();
}

/// Wave 5 §12.5 and §10.2: places as registry objects, and the rules at
/// the doors. A registry place without a backup is refused; a release to
/// a path outside an export place is refused at the door; a retired place
/// binds nothing.
#[test]
fn places_are_registry_objects_and_the_rules_hold_at_the_doors() {
    let home = registry();
    let export = TempDir::new("a4-export");
    let backup = TempDir::new("a4-backup");
    let elsewhere = TempDir::new("a4-elsewhere");
    let server = Server::start(
        &home,
        16,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
        &[],
    );
    let reader = Some("a-reader-token-of-length");
    let ops = Some("an-operator-token-of-len");
    // before any place is declared, nothing is enforced and the door says so
    let (status, caps) = server.request("GET", "/api/capabilities", None, reader);
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["places"]["enforced"], false, "{caps}");
    assert!(
        caps["doors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d == "GET /api/places"),
        "{caps}"
    );
    let (status, none) = server.request("GET", "/api/places", None, reader);
    assert_eq!(status, 200, "{none}");
    assert_eq!(none["count"], 0, "{none}");
    assert_eq!(none["enforced"], false, "{none}");
    // a reader may read, not declare
    let body = |name: &str, role: &str, path: &std::path::Path, guarantees: serde_json::Value| {
        serde_json::json!({"name": name, "role": role, "path": path.display().to_string(), "guarantees": guarantees}).to_string()
    };
    let (status, refused) = server.request(
        "POST",
        "/api/places",
        Some(&body(
            "vault",
            "backup",
            backup.path(),
            serde_json::json!({}),
        )),
        reader,
    );
    assert_eq!(status, 403, "{refused}");
    // the registry role without a backup is refused, with the rule in the sentence
    let (status, refused) = server.request(
        "POST",
        "/api/places",
        Some(&body(
            "reg",
            "registry",
            home.path(),
            serde_json::json!({"protected": true}),
        )),
        ops,
    );
    assert_eq!(status, 409, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("without a backup"),
        "{refused}"
    );
    // the backup place first, then the registry place naming it
    let (status, vault) = server.request(
        "POST",
        "/api/places",
        Some(&body(
            "vault",
            "backup",
            backup.path(),
            serde_json::json!({"protected": true}),
        )),
        ops,
    );
    assert_eq!(status, 201, "{vault}");
    assert_eq!(vault["probed"]["directory"], true, "{vault}");
    assert_eq!(vault["probed"]["writable"], true, "{vault}");
    let (status, reg) = server.request(
        "POST",
        "/api/places",
        Some(&body(
            "reg",
            "registry",
            home.path(),
            serde_json::json!({"protected": true, "backup": "vault"}),
        )),
        ops,
    );
    assert_eq!(status, 201, "{reg}");
    // an unknown role, a taken name
    let (status, bad) = server.request(
        "POST",
        "/api/places",
        Some(&body("x", "attic", elsewhere.path(), serde_json::json!({}))),
        ops,
    );
    assert_eq!(status, 400, "{bad}");
    let (status, taken) = server.request(
        "POST",
        "/api/places",
        Some(&body(
            "vault",
            "backup",
            elsewhere.path(),
            serde_json::json!({}),
        )),
        ops,
    );
    assert_eq!(status, 409, "{taken}");
    // the export place; now the rules are in force
    let (status, out) = server.request(
        "POST",
        "/api/places",
        Some(&body(
            "out",
            "export",
            export.path(),
            serde_json::json!({"snapshots": true}),
        )),
        ops,
    );
    assert_eq!(status, 201, "{out}");
    let out_id = out["id"].as_i64().unwrap();
    let (status, listed) = server.request("GET", "/api/places?probe=1", None, reader);
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["count"], 3, "{listed}");
    assert_eq!(listed["enforced"], true, "{listed}");
    assert!(
        listed["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["role"] == "export"),
        "{listed}"
    );
    // a release to a path outside any export place is refused at the door, naming the rule
    let (status, refused) = server.request(
        "POST",
        "/api/releases",
        Some(&serde_json::json!({"name": "d", "out": elsewhere.path().join("tree").display().to_string()}).to_string()),
        ops,
    );
    assert_eq!(status, 409, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("export place"),
        "{refused}"
    );
    // record 38 S3: a date policy other than the dates is refused at the
    // door, before a job is queued
    let (status, refused) = server.request(
        "POST",
        "/api/releases",
        Some(&serde_json::json!({"name": "d", "dates": "shift", "out": export.path().join("tree").display().to_string()}).to_string()),
        ops,
    );
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("record 38"),
        "{refused}"
    );
    // and one under the export place is queued
    let (status, queued) = server.request(
        "POST",
        "/api/releases",
        Some(&serde_json::json!({"name": "d", "out": export.path().join("tree").display().to_string()}).to_string()),
        ops,
    );
    assert_eq!(status, 202, "{queued}");
    // a handover writes only to an exchange place, and none is declared
    let (status, refused) = server.request(
        "POST",
        "/api/handovers",
        Some(
            &serde_json::json!({"release": "d", "out": export.path().display().to_string()})
                .to_string(),
        ),
        ops,
    );
    assert_eq!(status, 409, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("exchange place"),
        "{refused}"
    );
    // retiring the export place takes the binding away
    let (status, retired) = server.request(
        "PUT",
        &format!("/api/places/{out_id}"),
        Some(r#"{"retired": true}"#),
        ops,
    );
    assert_eq!(status, 200, "{retired}");
    assert_eq!(retired["retired"], true, "{retired}");
    let (status, refused) = server.request(
        "POST",
        "/api/releases",
        Some(&serde_json::json!({"name": "d", "out": export.path().join("tree").display().to_string()}).to_string()),
        ops,
    );
    assert_eq!(status, 409, "{refused}");
    server.finish();
    // the acts are on the audit log
    let audited = run(
        &home,
        &["audit", "list", "--action", "place.add", "--json"],
        None,
    );
    assert!(audited.contains("\"place.add\""), "{audited}");
}

/// Gate T31, step 22.8 (record 55, ruling 35 (c)): the clinical vocabulary
/// loaded and clinical rows imported at their doors, as the command line
/// does: read with data:see, written with data:work, a preview writing
/// nothing, an apply under the caller and a re-run changing nothing, the
/// subject codes of the preview shown from detail quasi up, a mapping that
/// names subjects by an identifier refused below detail sensitive, and each
/// load and apply audited under its caller.
#[test]
fn the_clinical_vocabulary_and_import_doors_do_what_the_command_line_does() {
    let home = registry();
    let code = {
        let mut store =
            nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap();
        store
            .query("SELECT code FROM subject LIMIT 1", &[])
            .unwrap()[0]
            .text(0)
            .unwrap()
            .to_string()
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
            "a-plain-data-worker-tok=pl@lab:data:work,data:see",
            "--token",
            "a-quasi-data-worker-tok=qu@lab:reviewer,data:work",
            "--token",
            "an-admin-token-of-length=ad@lab:admin",
        ],
        &[],
    );
    let reader = Some("a-reader-token-of-length");
    let plain = Some("a-plain-data-worker-tok");
    let quasi = Some("a-quasi-data-worker-tok");
    let admin = Some("an-admin-token-of-length");

    let (status, none) = server.request("GET", "/api/clinical/vocabulary", None, reader);
    assert_eq!(status, 200, "{none}");
    assert_eq!(none["diseases"], serde_json::json!([]), "{none}");
    let (status, _) = server.request("POST", "/api/clinical/vocabulary", Some("{}"), reader);
    assert_eq!(status, 403);
    let (status, bad) = server.request(
        "POST",
        "/api/clinical/vocabulary",
        Some(r#"{"text": "diseases: [", "name": "broken.yml"}"#),
        plain,
    );
    assert_eq!(status, 400, "{bad}");
    // no text: the pack's own vocabulary
    let (status, loaded) = server.request("POST", "/api/clinical/vocabulary", Some("{}"), plain);
    assert_eq!(status, 200, "{loaded}");
    assert_eq!(loaded["diseases"]["added"], 8, "{loaded}");
    assert_eq!(
        loaded["from"], "the pack's clinical/vocabulary.yml",
        "{loaded}"
    );
    let (status, held) = server.request("GET", "/api/clinical/vocabulary", None, reader);
    assert_eq!(status, 200, "{held}");
    assert_eq!(held["diseases"].as_array().unwrap().len(), 8, "{held}");
    assert_eq!(
        held["observation_types"].as_array().unwrap().len(),
        16,
        "{held}"
    );

    let mapping = "import:\n  target: event\n  subject: {column: code}\n  observation_type: EDSS\n  columns:\n    event_date: {column: date, parser: date, format: '%Y-%m-%d'}\n    value: {column: edss, parser: float}\n";
    let csv = format!("code,date,edss\n{code},2022-01-15,2.5\nnobody,2022-01-15,1\n");
    let ask = |apply: bool| {
        serde_json::json!({"mapping": mapping, "csv": csv, "apply": apply}).to_string()
    };
    let (status, _) = server.request("POST", "/api/clinical/import", Some(&ask(false)), reader);
    assert_eq!(status, 403);
    // a preview at plain: the counts, no subject code
    let (status, preview) =
        server.request("POST", "/api/clinical/import", Some(&ask(false)), plain);
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["applied"], false, "{preview}");
    assert_eq!(preview["added"], 1, "{preview}");
    assert_eq!(
        preview["refused"]["a subject the registry does not know"], 1,
        "{preview}"
    );
    assert!(!preview.to_string().contains(&code), "{preview}");
    // at quasi the codes, and the apply under the caller
    let (status, shown) = server.request("POST", "/api/clinical/import", Some(&ask(false)), quasi);
    assert_eq!(status, 200, "{shown}");
    assert!(shown.to_string().contains(&code), "{shown}");
    let (status, applied) = server.request("POST", "/api/clinical/import", Some(&ask(true)), quasi);
    assert_eq!(status, 200, "{applied}");
    assert_eq!(applied["applied"], true, "{applied}");
    assert_eq!(applied["added"], 1, "{applied}");
    let (status, again) = server.request("POST", "/api/clinical/import", Some(&ask(true)), quasi);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["skipped"], 1, "{again}");
    assert_eq!(again["changes"], 0, "{again}");
    // refused in words: no csv, a mapping the engine cannot run
    let (status, refused) = server.request(
        "POST",
        "/api/clinical/import",
        Some(&serde_json::json!({"mapping": mapping}).to_string()),
        plain,
    );
    assert_eq!(status, 400, "{refused}");
    let (status, refused) = server.request(
        "POST",
        "/api/clinical/import",
        Some(&serde_json::json!({"mapping": "import: {target: event}", "csv": csv}).to_string()),
        plain,
    );
    assert_eq!(status, 400, "{refused}");
    // Wave 7b, the import privacy fix: a refused cell is never in the
    // answer (the place and the fault are), and a file without a header is
    // never echoed in the 400 for a missing column
    let planted = format!("code,date,edss\n{code},1961-02-31,2\n");
    let body = serde_json::json!({"mapping": mapping, "csv": planted}).to_string();
    let (status, refused) = server.request("POST", "/api/clinical/import", Some(&body), quasi);
    assert_eq!(status, 200, "{refused}");
    assert_eq!(
        refused["refused"]["event_date (column 2): not a day of the calendar"], 1,
        "{refused}"
    );
    assert!(!refused.to_string().contains("1961"), "{refused}");
    let headerless = format!("{code},1961-02-31,2\n");
    let body = serde_json::json!({"mapping": mapping, "csv": headerless}).to_string();
    let (status, refused) = server.request("POST", "/api/clinical/import", Some(&body), quasi);
    assert_eq!(status, 400, "{refused}");
    let text = refused.to_string();
    assert!(!text.contains("1961") && !text.contains(&code), "{refused}");
    // rows named by an identifier: sensitive, checked before anything is read
    let by_id = mapping.replace(
        "{column: code}",
        "{column: code, by: identifier, id_type: mrn}",
    );
    let body = serde_json::json!({"mapping": by_id, "csv": csv}).to_string();
    let (status, refused) = server.request("POST", "/api/clinical/import", Some(&body), quasi);
    assert_eq!(status, 403, "{refused}");
    let (status, refused) = server.request("POST", "/api/clinical/import", Some(&body), admin);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("no identifier type named mrn"),
        "{refused}"
    );
    server.finish();
    let audited = run(
        &home,
        &["audit", "list", "--action", "clinical.import", "--json"],
        None,
    );
    assert!(audited.contains("qu@lab"), "{audited}");
    let audited = run(
        &home,
        &["audit", "list", "--action", "vocabulary.load", "--json"],
        None,
    );
    assert!(audited.contains("pl@lab"), "{audited}");
}

/// Gate T31, step 13.8: the release form's expert options reach the job as
/// the flags of `nils release`, and one the command would refuse is refused
/// at the door before anything is queued. The converter is the engine's own
/// `dcm2niix` for anyone; a path is taken only from an admin (install:work),
/// and only to a regular file named dcm2niix, not a link, owned by root or
/// the engine's account and writable by nobody else, since the job runs it.
#[cfg(unix)]
#[test]
fn the_release_doors_expert_options_become_the_commands_flags() {
    use std::os::unix::fs::PermissionsExt;
    let home = registry();
    let export = TempDir::new("t31-export");
    let out = export.path().join("tree").display().to_string();
    // a converter an admin may name, one in the open, a link and a folder
    let tools = TempDir::new("t31-tools");
    let good = tools.path().join("trusted").join("dcm2niix");
    let open = tools.path().join("open").join("dcm2niix");
    let link = tools.path().join("link").join("dcm2niix");
    let folder = tools.path().join("folder").join("dcm2niix");
    for (file, mode) in [(&good, 0o755), (&open, 0o777)] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "#!/bin/sh\necho v1\n").unwrap();
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&good, &link).unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    let path = |p: &std::path::Path| p.display().to_string();

    let server = Server::start(
        &home,
        18,
        &[
            "--auth",
            "token",
            "--token",
            "an-admin-token-of-length=ad@lab:admin",
            "--token",
            "a-release-worker-tokenx=rel@lab:release:work,release:see",
        ],
        &[],
    );
    let admin = Some("an-admin-token-of-length");
    let worker = Some("a-release-worker-tokenx");
    let (status, caps) = server.request("GET", "/api/capabilities", None, admin);
    assert_eq!(status, 200, "{caps}");
    assert_eq!(
        caps["releases"]["expert"].as_array().map(Vec::len),
        Some(10),
        "{caps}"
    );
    let (status, queued) = server.request(
        "POST",
        "/api/releases",
        Some(
            &serde_json::json!({
                "name": "expert", "out": out, "layout": "bids",
                "localizers": "drop", "synthetic": "anat", "dicom": "none",
                "converter": path(&good), "compress": false,
                "authors": ["Ada Lovelace", "Alan Turing"],
                "categories": ["patient", "ids"], "uid_root": "1.2.826.0.1.3680043.10.543",
                "picked": true, "roles": ["t1", "flair"],
            })
            .to_string(),
        ),
        admin,
    );
    assert_eq!(status, 202, "{queued}");
    let command: Vec<&str> = queued["command"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w.as_str().unwrap())
        .collect();
    let line = command.join(" ");
    for flag in [
        "--localizers drop",
        "--synthetic anat",
        "--dicom none",
        &format!("--dcm2niix {}", path(&good)),
        "--no-compress",
        "--author Ada Lovelace",
        "--author Alan Turing",
        "--categories patient,ids",
        "--uid-root 1.2.826.0.1.3680043.10.543",
        "--picked",
        "--role t1",
        "--role flair",
    ] {
        assert!(line.contains(flag), "{flag} is not in {line}");
    }
    // nothing asked, nothing added: the command's defaults stand, the
    // engine's own dcm2niix among them
    let (status, plain) = server.request(
        "POST",
        "/api/releases",
        Some(
            &serde_json::json!({"name": "plain", "out": out, "compress": true, "picked": false, "converter": "dcm2niix"})
                .to_string(),
        ),
        admin,
    );
    assert_eq!(status, 202, "{plain}");
    let line = plain["command"].to_string();
    for flag in [
        "--localizers",
        "--no-compress",
        "--picked",
        "--categories",
        "--dcm2niix",
        "--author",
        "--role",
    ] {
        assert!(!line.contains(flag), "{flag} is in {line}");
    }
    // a person with release work names the engine's own, never a path
    let (status, own) = server.request(
        "POST",
        "/api/releases",
        Some(&serde_json::json!({"name": "own", "out": out, "converter": "dcm2niix"}).to_string()),
        worker,
    );
    assert_eq!(status, 202, "{own}");
    let (status, refused) = server.request(
        "POST",
        "/api/releases",
        Some(
            &serde_json::json!({"name": "theirs", "out": out, "converter": path(&good)})
                .to_string(),
        ),
        worker,
    );
    assert_eq!(status, 403, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("install:work"),
        "{refused}"
    );
    // refused before a job is queued, even for an admin
    for (bad, words) in [
        (serde_json::json!({"converter": "/bin/sh"}), "converter"),
        (
            serde_json::json!({"converter": "tools/dcm2niix"}),
            "converter",
        ),
        (
            serde_json::json!({"converter": "/opt/../bin/dcm2niix"}),
            "converter",
        ),
        (
            serde_json::json!({"converter": path(&tools.path().join("none").join("dcm2niix"))}),
            "cannot be read",
        ),
        (
            serde_json::json!({"converter": path(&link)}),
            "not a regular file",
        ),
        (
            serde_json::json!({"converter": path(&folder)}),
            "not a regular file",
        ),
        (
            serde_json::json!({"converter": path(&open)}),
            "written by anyone",
        ),
        (serde_json::json!({"localizers": "attic"}), "localizers"),
        (serde_json::json!({"categories": []}), "categories"),
        (
            serde_json::json!({"categories": ["patient", "shoes"]}),
            "shoes",
        ),
        (serde_json::json!({"uid_root": "1.2.x"}), "uid_root"),
        (serde_json::json!({"picked": "yes"}), "picked"),
    ] {
        let mut doc = bad.clone();
        doc["name"] = serde_json::json!("refused");
        doc["out"] = serde_json::json!(out);
        let (status, refused) =
            server.request("POST", "/api/releases", Some(&doc.to_string()), admin);
        assert_eq!(status, 400, "{bad}: {refused}");
        assert!(
            refused["error"].as_str().unwrap().contains(words),
            "{bad}: {refused}"
        );
    }
    let (status, jobs) = server.request("GET", "/api/jobs", None, admin);
    assert_eq!(status, 200, "{jobs}");
    assert_eq!(jobs["jobs"].as_array().map(Vec::len), Some(3), "{jobs}");
    server.finish();
}

#[test]
fn a_job_queued_at_the_door_runs_when_serve_runs_its_queue() {
    let home = registry();
    // every request counts toward the limit, and the ones not spent polling
    // are spent at the end so the server stops
    const LIMIT: usize = 90;
    let server = Server::start(&home, LIMIT, &["--worker"], &[]);
    let (status, queued) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["fingerprint", "--name", "by-the-worker"], "name": "worker"}"#),
        None,
    );
    assert_eq!(status, 202, "{queued}");
    let job = queued["job"].as_i64().unwrap();
    let mut used = 1;
    let mut shown = serde_json::Value::Null;
    while used < LIMIT - 1 {
        let (status, now) = server.request("GET", &format!("/api/jobs/{job}"), None, None);
        used += 1;
        assert_eq!(status, 200, "{now}");
        shown = now;
        if matches!(shown["state"].as_str(), Some("done" | "failed")) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    assert_eq!(
        shown["state"], "done",
        "no worker was started by hand: {shown}"
    );
    while used < LIMIT {
        let _ = server.request("GET", "/api/capabilities", None, None);
        used += 1;
    }
    server.finish();
}

/// The Data page's door: a source place lists its digests, what they added
/// and how it is handled, and a handling that is not one is refused.
#[test]
fn a_source_lists_its_digests_what_they_added_and_how_it_is_handled() {
    let home = TempDir::new("sources-home");
    let dir = TempDir::new("sources-src");
    for (study, sop) in [("1.2.3.A", "1.2.3.A.1.1"), ("1.2.3.B", "1.2.3.B.1.1")] {
        let mut e = synth::minimal_mr(study, &format!("{study}.1"), sop);
        e.push(synth::text(tags::PATIENT_ID, VR::LO, "P1"));
        e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, "t1 mprage"));
        dir.file(
            &format!("{study}/{sop}"),
            &synth::part10(&MetaFields::mr(sop), &e, true),
        );
    }
    let tree = dir.path().to_str().unwrap();
    run(&home, &["key", "add", "k"], Some("a serve test key\n"));
    run(&home, &["init", "--key", "k"], None);
    run(
        &home,
        &[
            "place",
            "add",
            "incoming",
            tree,
            "--role",
            "source",
            "--move-into",
            "anon",
            "--confirm-move",
            "--patient-id",
            "id-type:patient-id",
            "--subjects",
            "map",
        ],
        None,
    );
    // record 26: the map makes the subject and the digest meets it, which
    // is what a dataset with a map looks like; the door counts the subjects
    // whose files the tree holds, not the ones a digest made
    let map = home.file("map.csv", b"PatientID,subject_code\nP1,mapped-0001\n");
    run(
        &home,
        &[
            "linkage",
            "import",
            map.to_str().unwrap(),
            "--id-column",
            "PatientID",
            "--code-column",
            "subject_code",
        ],
        None,
    );
    run(
        &home,
        &["digest", "--name", "first", "--no-private", "@incoming"],
        None,
    );
    run(&home, &["fingerprint"], None);
    run(
        &home,
        &[
            "classify",
            "--review-below",
            "1.0",
            "--pack-dir",
            packs().to_str().unwrap(),
        ],
        None,
    );
    let server = Server::start(
        &home,
        7,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
        &[],
    );
    let reader = Some("a-reader-token-of-length");
    let ops = Some("an-operator-token-of-len");

    let (status, doc) = server.request("GET", "/api/sources", None, reader);
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["count"], 1, "{doc}");
    let source = &doc["sources"][0];
    assert_eq!(source["name"], "incoming", "{doc}");
    // record 26: a source declared de-identified reads its pseudonymised
    // tree, its loose entries moved there on the person's word (Wave 7a),
    // and the handling mirrors it
    assert_eq!(source["handling"]["arrives"], "deidentified", "{doc}");
    assert_eq!(source["handling_declared"], false, "{doc}");
    assert_eq!(source["arrives"], "deidentified", "{doc}");
    assert_eq!(
        source["trees"]["originals"],
        serde_json::Value::Null,
        "{doc}"
    );
    assert_eq!(
        source["trees"]["anon"]["path"],
        format!("{tree}/derivatives/dcm-anon"),
        "{doc}"
    );
    assert_eq!(
        source["held"],
        serde_json::json!({"files": 0, "identifiers": 0}),
        "{doc}"
    );
    assert_eq!(source["unmapped"], "code", "{doc}");
    assert_eq!(source["originals_kept"], "kept", "{doc}");
    assert_eq!(source["dataset"]["arrives"], "deidentified", "{doc}");
    assert_eq!(source["digests"]["count"], 1, "{doc}");
    assert_eq!(source["digests"]["last"]["name"], "first", "{doc}");
    let digest = &source["digests"]["recent"][0];
    assert_eq!(digest["files"]["seen"], 2, "{doc}");
    assert_eq!(digest["pseudonymised"], serde_json::Value::Null, "{doc}");
    assert_eq!(digest["stacks_added"], 2, "{doc}");
    assert_eq!(digest["classified"], 2, "{doc}");
    assert_eq!(source["totals"]["stacks"], 2, "{doc}");
    assert_eq!(source["totals"]["studies"], 2, "{doc}");
    assert_eq!(source["totals"]["subjects"], 1, "{doc}");
    let id = source["id"].as_i64().unwrap();
    let path = format!("/api/places/{id}");

    // a reader reads the sources and declares nothing
    let (status, refused) = server.request(
        "PUT",
        &path,
        Some(r#"{"handling": {"arrives": "deidentified"}}"#),
        reader,
    );
    assert_eq!(status, 403, "{refused}");
    // record 38 S3: the dates are kept, and a policy that moves them is
    // refused in words saying what to do instead
    for dates in ["shift", "year"] {
        let (status, refused) = server.request(
            "PUT",
            &path,
            Some(&format!(
                r#"{{"handling": {{"on_release": {{"dates": "{dates}", "uids": "remap"}}}}}}"#
            )),
            ops,
        );
        assert_eq!(status, 400, "{refused}");
        assert!(refused.to_string().contains("record 38"), "{refused}");
    }
    // `keep` from a desk from before is taken and not stored
    let (status, place) = server.request(
        "PUT",
        &path,
        Some(r#"{"handling": {"arrives": "deidentified", "on_release": {"dates": "keep"}}}"#),
        ops,
    );
    assert_eq!(status, 200, "{place}");
    assert_eq!(
        place["handling"],
        serde_json::json!({"arrives": "deidentified", "on_release": {"uids": "remap", "deface": false}}),
        "{place}"
    );
    assert_eq!(place["handling_declared"], true, "{place}");
    let (_, doc) = server.request("GET", "/api/sources", None, reader);
    assert_eq!(
        doc["sources"][0]["handling"]["arrives"], "deidentified",
        "{doc}"
    );
    assert_eq!(doc["sources"][0]["arrives"], "deidentified", "{doc}");
    let (status, caps) = server.request("GET", "/api/capabilities", None, reader);
    assert_eq!(status, 200, "{caps}");
    assert!(
        caps["doors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d == "GET /api/sources"),
        "{caps}"
    );
    assert!(
        caps["policy"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["door"] == "GET /api/sources"),
        "{caps}"
    );
    server.finish();
}

/// Record 26: a source place is a dataset. Declaring one looks at its
/// folder: an identified dataset's loose entries move into the originals and
/// an empty pseudonymised tree is made; a v0 cohort folder has `dcm-raw`
/// renamed; a de-identified folder moves into the tree only when asked, and
/// reads itself otherwise. The dataset fields need `data:work` beside
/// `places:work`, a folder that is another dataset's tree is refused,
/// `@name` is the pseudonymised tree and its originals are never digested,
/// and the sources and places doors show the dataset.
#[test]
fn a_dataset_is_declared_on_a_source_place_and_named_by_its_name() {
    let home = registry();
    let identified = TempDir::new("ds-identified");
    let v0 = TempDir::new("ds-v0");
    let plain = TempDir::new("ds-plain");
    let bare = TempDir::new("ds-bare");
    let loose = TempDir::new("ds-loose");
    let dicom = |study: &str, sop: &str| {
        let e = synth::minimal_mr(study, &format!("{study}.1"), sop);
        synth::part10(&MetaFields::mr(sop), &e, true)
    };
    identified.file("sub-1/ses-1/a.dcm", &dicom("1.2.3.C", "1.2.3.C.1.1"));
    identified.file("notes.txt", b"n");
    v0.file(
        "derivatives/dcm-original/sub-1/a.dcm",
        &dicom("1.2.3.D", "1.2.3.D.1.1"),
    );
    v0.file(
        "derivatives/dcm-raw/sub-1/a.dcm",
        &dicom("1.2.3.D", "1.2.3.D.1.1"),
    );
    plain.file("sub-1/a.dcm", &dicom("1.2.3.E", "1.2.3.E.1.1"));
    loose.file("sub-9/a.dcm", &dicom("1.2.3.F", "1.2.3.F.1.1"));
    loose.file("sub-8/notes.txt", b"no dicom here");
    const LIMIT: usize = 108;
    let used = std::cell::Cell::new(0usize);
    let server = Server::start(
        &home,
        LIMIT,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
            "--token",
            "a-places-token-of-length=pl@lab:places:work,data:see",
            "--token",
            "an-admin-token-of-length=ad@lab:admin",
            "--token",
            "a-plain-work-token-of-ln=pw@lab:places:work,data:work,data:see",
            "--ingest-root",
            &format!("ds={}", identified.path().display()),
            "--ingest-root",
            &format!("old={}", v0.path().display()),
            "--ingest-root",
            &format!("loose={}", loose.path().display()),
        ],
        &[],
    );
    let reader = Some("a-reader-token-of-length");
    let ops = Some("an-operator-token-of-len");
    let places_only = Some("a-places-token-of-length");
    let admin = Some("an-admin-token-of-length");
    let plain_work = Some("a-plain-work-token-of-ln");
    let ask = |method: &str, path: &str, body: Option<&str>, token: Option<&str>| {
        used.set(used.get() + 1);
        server.request(method, path, body, token)
    };
    let ends = |v: &serde_json::Value, tail: &str| v.as_str().is_some_and(|s| s.ends_with(tail));

    // what the registry held before any source was added (T4 below)
    let (_, before) = ask("GET", "/api/status", None, ops);
    let (_, jobs_before) = ask("GET", "/api/jobs?all=1", None, ops);
    // before anything is declared, a look says what the folder holds
    let (status, look) = ask("POST", "/api/ingest/look", Some(r#"{"at": "@old"}"#), ops);
    assert_eq!(status, 200, "{look}");
    assert_eq!(look["layout"]["v0"]["original_files"], 1, "{look}");
    assert_eq!(look["layout"]["v0"]["raw_files"], 1, "{look}");
    assert_eq!(look["layout"]["v0"]["renamed"], false, "{look}");
    let (_, look) = ask("POST", "/api/ingest/look", Some(r#"{"at": "@ds"}"#), ops);
    assert_eq!(look["layout"]["v0"], serde_json::Value::Null, "{look}");
    assert_eq!(look["layout"]["loose"], 2, "{look}");
    // record 26: a folder under no location, by its absolute path, which is
    // how the desk looks at what it is about to declare; the same look,
    // bounded the same way, and the answer names no location
    let (status, look) = ask(
        "POST",
        "/api/ingest/look",
        Some(&serde_json::json!({"path": plain.path().display().to_string()}).to_string()),
        ops,
    );
    assert_eq!(status, 200, "{look}");
    assert_eq!(look["at"], serde_json::Value::Null, "{look}");
    assert_eq!(look["root"], serde_json::Value::Null, "{look}");
    assert_eq!(look["layout"]["v0"], serde_json::Value::Null, "{look}");
    assert_eq!(look["layout"]["loose"], 1, "{look}");
    assert_eq!(look["folders"][0]["name"], "sub-1", "{look}");
    assert_eq!(look["folders"][0]["dicom"], 1, "{look}");
    // a path that is not absolute is refused in words
    let (status, refused) = ask(
        "POST",
        "/api/ingest/look",
        Some(r#"{"path": "sub-1"}"#),
        ops,
    );
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap_or_default()
            .contains("absolute path"),
        "{refused}"
    );

    // the dataset fields need data:work beside places:work, and a source place
    let body = |name: &str, role: &str, path: &std::path::Path, more: serde_json::Value| {
        let mut doc =
            serde_json::json!({"name": name, "role": role, "path": path.display().to_string()});
        for (k, v) in more.as_object().into_iter().flatten() {
            doc[k] = v.clone();
        }
        doc.to_string()
    };
    let (status, refused) = ask(
        "POST",
        "/api/places",
        Some(&body(
            "ds",
            "source",
            identified.path(),
            serde_json::json!({"arrives": "identified"}),
        )),
        places_only,
    );
    assert_eq!(status, 403, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("data:work"),
        "{refused}"
    );
    let (status, refused) = ask(
        "POST",
        "/api/places",
        Some(&body(
            "out",
            "export",
            bare.path(),
            serde_json::json!({"arrives": "coded"}),
        )),
        ops,
    );
    assert_eq!(status, 400, "{refused}");
    assert!(identified.path().join("sub-1").is_dir());

    // Wave 7a: the arrival is the structure's, never declared
    let (status, refused) = ask(
        "POST",
        "/api/places",
        Some(&body(
            "ds",
            "source",
            identified.path(),
            serde_json::json!({"arrives": "identified"}),
        )),
        ops,
    );
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("read from its folder"),
        "{refused}"
    );
    // 2026-11-11: entries that would become a dataset's originals come with
    // the identity rule, the one thing that says what PatientID holds. With
    // no rule the door refuses before it asks anything, in so many words,
    // and nothing is moved or written
    for more in [
        serde_json::json!({"move_into": "originals"}),
        serde_json::json!({"move_into": "originals", "confirm_move": true}),
    ] {
        let (status, refused) = ask(
            "POST",
            "/api/places",
            Some(&body("ds", "source", identified.path(), more)),
            ops,
        );
        assert_eq!(status, 400, "{refused}");
        let words = refused["error"].as_str().unwrap();
        for part in [
            "holds identified files (derivatives/dcm-original)",
            "nothing says what PatientID holds",
            "id_type is personnummer",
            "Nothing was written",
        ] {
            assert!(words.contains(part), "{part}: {refused}");
        }
        assert!(refused.get("confirm").is_none(), "{refused}");
        assert!(identified.path().join("sub-1").is_dir());
        assert!(!identified.path().join("derivatives").exists());
    }
    // T4: a dataset's entries move into the tree a person names only on the
    // person's word; named without it, the door answers the question,
    // naming the entries and the trees, and nothing is written
    let (status, asked) = ask(
        "POST",
        "/api/places",
        Some(&body(
            "ds",
            "source",
            identified.path(),
            serde_json::json!({
                "move_into": "originals",
                "identity": common::patient_id_rule_json(),
            }),
        )),
        ops,
    );
    assert_eq!(status, 409, "{asked}");
    assert_eq!(asked["confirm"], "confirm_move", "{asked}");
    assert_eq!(
        asked["layout"]["loose_entries"],
        serde_json::json!(["notes.txt", "sub-1"]),
        "{asked}"
    );
    // the notes hold no DICOM: only the study would move
    assert_eq!(
        asked["layout"]["loose_dicom"],
        serde_json::json!(["sub-1"]),
        "{asked}"
    );
    assert_eq!(
        asked["layout"]["move_into"]["trees"]["originals"], "derivatives/dcm-original",
        "{asked}"
    );
    assert!(identified.path().join("sub-1").is_dir());
    assert!(!identified.path().join("derivatives").exists());
    let (status, none) = ask("GET", "/api/places", None, ops);
    assert_eq!(status, 200, "{none}");
    assert!(
        !none["places"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "ds"),
        "{none}"
    );
    // a folder without derivatives/ is a root: each folder under it a
    // dataset, here one of unknown structure; nothing moved, and no digest
    // or bring-in of either is queued
    let (status, undeclared) = ask(
        "POST",
        "/api/places",
        Some(&body(
            "loose",
            "source",
            loose.path(),
            serde_json::json!({}),
        )),
        ops,
    );
    assert_eq!(status, 201, "{undeclared}");
    assert_eq!(
        undeclared["dataset"]["arrives"], "undeclared",
        "{undeclared}"
    );
    assert_eq!(
        undeclared["handling"]["arrives"], "undeclared",
        "{undeclared}"
    );
    assert_eq!(
        undeclared["dataset"]["trees"]["anon"],
        serde_json::Value::Null,
        "{undeclared}"
    );
    // Wave 7a (Nima, 2026-10-08): the root alone; its folders listed as
    // they are; a folder a dataset only when a person adds it
    assert_eq!(undeclared["dataset"]["kind"], "root", "{undeclared}");
    assert_eq!(undeclared["layout"]["folders"], 2, "{undeclared}");
    assert_eq!(
        undeclared["datasets"],
        serde_json::Value::Null,
        "{undeclared}"
    );
    let (status, listed) = ask("GET", "/api/places/loose/folders", None, reader);
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["root"], "loose", "{listed}");
    assert_eq!(listed["count"], 2, "{listed}");
    assert_eq!(listed["matching"], 2, "{listed}");
    assert_eq!(listed["next"], serde_json::Value::Null, "{listed}");
    assert_eq!(listed["folders"][0]["name"], "sub-8", "{listed}");
    // the listing never looks inside a folder
    assert_eq!(listed["folders"][0].get("holds_dicom"), None, "{listed}");
    assert_eq!(listed["folders"][0]["added"], false, "{listed}");
    assert_eq!(
        listed["folders"][0]["dataset_id"],
        serde_json::Value::Null,
        "{listed}"
    );
    assert_eq!(listed["folders"][1]["name"], "sub-9", "{listed}");
    // found by name, a page at a time
    let (status, found) = ask(
        "GET",
        "/api/places/loose/folders?q=SUB-9&limit=1",
        None,
        reader,
    );
    assert_eq!(status, 200, "{found}");
    assert_eq!(found["count"], 1, "{found}");
    assert_eq!(found["folders"][0]["name"], "sub-9", "{found}");
    let (status, refused) = ask("GET", "/api/places/loose/folders?limit=500", None, reader);
    assert_eq!(status, 400, "{refused}");
    // one folder looked at before it is added: a bounded look and the
    // structure it would have; nothing changed
    let (status, look) = ask("GET", "/api/places/loose/folders/sub-9", None, reader);
    assert_eq!(status, 200, "{look}");
    assert_eq!(look["holds_dicom"], "yes", "{look}");
    assert_eq!(look["has_derivatives"], false, "{look}");
    assert_eq!(look["added"], false, "{look}");
    assert_eq!(look["layout"]["state"], "unknown", "{look}");
    assert_eq!(look["layout"]["question"], true, "{look}");
    let (status, look) = ask("GET", "/api/places/loose/folders/sub-8", None, reader);
    assert_eq!(status, 200, "{look}");
    assert_eq!(look["holds_dicom"], "no", "{look}");
    // looking at the roots again adds no dataset; it writes, so it is a
    // POST that needs Places and Data work and is audited (the review of
    // Wave 7a's merge, 2026-10-10), and a read never explores
    let (status, refused) = ask("GET", "/api/places?explore=1", None, ops);
    assert_eq!(status, 400, "{refused}");
    let (status, refused) = ask("POST", "/api/places/explore", Some("{}"), reader);
    assert_eq!(status, 403, "{refused}");
    let (status, refused) = ask("POST", "/api/places/explore", Some("{}"), places_only);
    assert_eq!(status, 403, "{refused}");
    let (status, explored) = ask("POST", "/api/places/explore", Some("{}"), ops);
    assert_eq!(status, 200, "{explored}");
    assert_eq!(explored["errors"], serde_json::json!([]), "{explored}");
    assert!(
        explored["roots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == "loose"),
        "{explored}"
    );
    let (_, audit) = ask("GET", "/api/audit?action=place.set", None, admin);
    assert!(
        audit["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["scope"]["explore"] == true),
        "{audit}"
    );
    // an error's words may name a folder: shaped for a caller who may not
    // read a folder's names, and always in the audit row (2026-10-10)
    let person = TempDir::new("ds-person");
    person.file(
        "Svensson Anna 1912/derivatives/dcm-anon/a.dcm",
        &dicom("1.2.3.P", "1.2.3.P.1.1"),
    );
    let folder = person.path().join("Svensson Anna 1912");
    let (status, made) = ask(
        "POST",
        "/api/places",
        Some(
            &serde_json::json!({"role": "source", "name": "person", "path": folder.display().to_string()})
                .to_string(),
        ),
        ops,
    );
    assert_eq!(status, 201, "{made}");
    std::fs::rename(&folder, person.path().join("gone")).unwrap();
    let (status, shaped) = ask("POST", "/api/places/explore", Some("{}"), plain_work);
    assert_eq!(status, 200, "{shaped}");
    let words = shaped["errors"].to_string();
    assert!(words.contains("Aaaaaaaa Aaaa 9999"), "{shaped}");
    assert!(!words.contains("Svensson"), "{shaped}");
    let (_, named) = ask("POST", "/api/places/explore", Some("{}"), ops);
    assert!(
        named["errors"].to_string().contains("Svensson Anna 1912"),
        "{named}"
    );
    let (_, audit) = ask("GET", "/api/audit?action=place.set", None, admin);
    assert!(!audit.to_string().contains("Svensson"), "{audit}");
    std::fs::rename(person.path().join("gone"), &folder).unwrap();
    let (status, again) = ask("GET", "/api/places", None, ops);
    assert_eq!(status, 200, "{again}");
    assert!(
        !again["places"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "sub-9" || p["name"] == "sub-8"),
        "{again}"
    );
    let (status, under) = ask(
        "POST",
        "/api/places",
        Some(r#"{"role": "source", "root": "loose", "folder": "sub-9"}"#),
        ops,
    );
    assert_eq!(status, 201, "{under}");
    let (status, notes) = ask(
        "POST",
        "/api/places",
        Some(
            &serde_json::json!({
                "role": "source",
                "name": "notes",
                "path": loose.path().join("sub-8").display().to_string(),
            })
            .to_string(),
        ),
        ops,
    );
    assert_eq!(status, 201, "{notes}");
    assert_eq!(notes["dataset"]["root"], "loose", "{notes}");
    assert_eq!(notes["dataset"]["state"], "unknown", "{notes}");
    assert_eq!(under["name"], "sub-9", "{under}");
    assert_eq!(under["dataset"]["state"], "unknown", "{under}");
    assert_eq!(under["dataset"]["root"], "loose", "{under}");
    assert_eq!(under["layout"]["question"], true, "{under}");
    assert!(
        under["not_read"].as_str().unwrap().contains("unknown"),
        "{under}"
    );
    assert_eq!(
        under["layout"]["loose_dicom"],
        serde_json::json!(["a.dcm"]),
        "{under}"
    );
    assert_eq!(under["layout"]["entry_names"], "names", "{under}");
    assert!(loose.path().join("sub-9/a.dcm").is_file());
    // the review of Wave 7a's merge (2026-10-10): a loose entry may be
    // named after a person, so its name goes only to Data work at detail
    // sensitive; a reader sees its shape, and no audit row keeps the name
    let (status, read) = ask("GET", "/api/places", None, reader);
    assert_eq!(status, 200, "{read}");
    let row = read["places"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "sub-9")
        .unwrap();
    assert_eq!(
        row["layout"]["loose_dicom"],
        serde_json::json!(["a.aaa"]),
        "{row}"
    );
    assert_eq!(row["layout"]["entry_names"], "shapes", "{row}");
    let (status, look) = ask("GET", "/api/places/loose/folders/sub-9", None, reader);
    assert_eq!(status, 200, "{look}");
    assert_eq!(
        look["layout"]["loose_dicom"],
        serde_json::json!(["a.aaa"]),
        "{look}"
    );
    let (status, look) = ask("GET", "/api/places/loose/folders/sub-9", None, ops);
    assert_eq!(status, 200, "{look}");
    assert_eq!(
        look["layout"]["loose_dicom"],
        serde_json::json!(["a.dcm"]),
        "{look}"
    );
    let (status, audit) = ask("GET", "/api/audit?action=place.add", None, admin);
    assert_eq!(status, 200, "{audit}");
    let text = audit.to_string();
    assert!(text.contains("a.aaa"), "{audit}");
    assert!(!text.contains("a.dcm"), "{audit}");
    assert!(!text.contains("notes.txt"), "{audit}");
    for command in [
        r#"["digest", "@loose"]"#,
        r#"["digest", "@loose/sub-9"]"#,
        r#"["bring-in", "@loose"]"#,
    ] {
        let (status, refused) = ask(
            "POST",
            "/api/jobs",
            Some(&format!(r#"{{"command": {command}}}"#)),
            ops,
        );
        assert_eq!(status, 409, "{command}: {refused}");
        let error = refused["error"].as_str().unwrap();
        assert!(
            error.contains("undeclared")
                || error.contains("not read")
                || error.contains("by its own name"),
            "{command}: {refused}"
        );
    }
    // T4 (Wave 7a §17): every source added through the door so far, the
    // root and the folders of unknown structure under it among them, and 0
    // files digested: no batch, and no job queued, since the first look
    let (status, now) = ask("GET", "/api/status", None, ops);
    assert_eq!(status, 200, "{now}");
    assert_eq!(now["batches"], before["batches"], "{now}");
    let (status, jobs) = ask("GET", "/api/jobs?all=1", None, ops);
    assert_eq!(status, 200, "{jobs}");
    assert_eq!(jobs, jobs_before, "a job was queued");
    let (_, listed) = ask("GET", "/api/places", None, ops);
    let row = listed["places"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "loose")
        .cloned()
        .unwrap();
    assert_eq!(row["layout"]["root"], true, "{row}");
    assert_eq!(
        row["datasets"],
        serde_json::json!(["sub-9", "notes"]),
        "{row}"
    );
    assert!(row["not_read"].as_str().unwrap().contains("root"), "{row}");
    let row = listed["places"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "sub-9")
        .cloned()
        .unwrap();
    assert_eq!(row["layout"]["question"], true, "{row}");
    assert_eq!(row["layout"]["state"], "unknown", "{row}");
    assert!(
        row["not_read"].as_str().unwrap().contains("unknown"),
        "{row}"
    );
    // the unknown dataset's entries go into the tree the person names, at
    // the place's door, only with the confirmation
    let sub9 = format!("/api/places/{}", row["id"]);
    let (status, asked) = ask("PUT", &sub9, Some(r#"{"move_into": "anon"}"#), ops);
    assert_eq!(status, 409, "{asked}");
    assert_eq!(asked["confirm"], "confirm_move", "{asked}");
    assert!(loose.path().join("sub-9/a.dcm").is_file());
    let (status, moved) = ask(
        "PUT",
        &sub9,
        Some(r#"{"move_into": "anon", "confirm_move": true}"#),
        ops,
    );
    assert_eq!(status, 200, "{moved}");
    assert_eq!(moved["dataset"]["state"], "anonymised", "{moved}");
    assert_eq!(moved["dataset"]["root"], "loose", "{moved}");
    assert!(
        loose
            .path()
            .join("sub-9/derivatives/dcm-anon/a.dcm")
            .is_file()
    );

    // the type its rule names is the registry's before a dataset declares
    // it (2026-10-10): refused while the registry lacks it, nothing moved,
    // then made
    let early = body(
        "ds",
        "source",
        identified.path(),
        serde_json::json!({
            "move_into": "originals",
            "confirm_move": true,
            "identity": {"id_type": "study-id", "from": [{"field": "PatientID"}]},
        }),
    );
    let (status, refused) = ask("POST", "/api/places", Some(&early), ops);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap_or_default()
            .contains("no ID type named study-id"),
        "{refused}"
    );
    let (status, made) = ask(
        "POST",
        "/api/linkage/types",
        Some(r#"{"name": "study-id"}"#),
        ops,
    );
    assert_eq!(status, 201, "{made}");

    // the person's word: the study goes into the originals, and the
    // structure says identified
    let (status, ds) = ask(
        "POST",
        "/api/places",
        Some(&body(
            "ds",
            "source",
            identified.path(),
            serde_json::json!({
                "move_into": "originals",
                "confirm_move": true,
                "identity": {"id_type": "study-id", "from": [{"field": "PatientID"}]},
                "cohort": "study-a",
                "tags": {"remove": ["0010,1010"]},
            }),
        )),
        ops,
    );
    assert_eq!(status, 201, "{ds}");
    let ds_id = ds["id"].as_i64().unwrap();
    assert_eq!(ds["dataset"]["arrives"], "identified", "{ds}");
    assert_eq!(ds["handling"]["arrives"], "identified", "{ds}");
    assert_eq!(ds["dataset"]["unmapped"], "hold", "{ds}");
    assert_eq!(ds["dataset"]["cohort"], "study-a", "{ds}");
    assert_eq!(ds["dataset"]["identity"]["id_type"], "study-id", "{ds}");
    assert!(
        ends(
            &ds["dataset"]["trees"]["originals"]["path"],
            "derivatives/dcm-original"
        ),
        "{ds}"
    );
    assert!(
        ends(
            &ds["dataset"]["trees"]["anon"]["path"],
            "derivatives/dcm-anon"
        ),
        "{ds}"
    );
    assert_eq!(ds["dataset"]["state"], "identified", "{ds}");
    assert_eq!(ds["dataset"]["trees"]["originals"]["files"], 1, "{ds}");
    assert_eq!(ds["dataset"]["trees"]["anon"]["files"], 0, "{ds}");
    assert_eq!(ds["layout"]["v0"], serde_json::Value::Null, "{ds}");
    // the notes stay beside derivatives/, unread
    assert_eq!(ds["layout"]["loose"], 1, "{ds}");
    assert_eq!(
        ds["layout"]["moved"],
        serde_json::json!({"into": "derivatives/dcm-original", "entries": 1}),
        "{ds}"
    );
    assert!(
        identified
            .path()
            .join("derivatives/dcm-original/sub-1/ses-1/a.dcm")
            .is_file()
    );
    assert!(identified.path().join("notes.txt").is_file());
    assert!(identified.path().join("derivatives/dcm-anon").is_dir());
    assert!(!identified.path().join("sub-1").exists());

    // a v0 cohort folder: its structure says both, identified with its
    // anonymised copy. It holds originals, so it is declared with its
    // identity rule (2026-11-11): without one it is refused and its dcm-raw
    // is not renamed
    let (status, refused) = ask(
        "POST",
        "/api/places",
        Some(&body("old", "source", v0.path(), serde_json::json!({}))),
        ops,
    );
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("nothing says what PatientID holds"),
        "{refused}"
    );
    assert!(v0.path().join("derivatives/dcm-raw").is_dir());
    assert!(!v0.path().join("derivatives/dcm-anon").exists());
    // with its rule, dcm-raw is renamed, shown, nothing else touched
    let (status, old) = ask(
        "POST",
        "/api/places",
        Some(&body(
            "old",
            "source",
            v0.path(),
            serde_json::json!({"identity": common::patient_id_rule_json()}),
        )),
        ops,
    );
    assert_eq!(status, 201, "{old}");
    // and the rule is never taken away from a dataset that holds originals:
    // the door refuses, and the dataset keeps it
    let old_at = format!("/api/places/{}", old["id"].as_i64().unwrap());
    let (status, refused) = ask("PUT", &old_at, Some(r#"{"identity": null}"#), ops);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("never taken away"),
        "{refused}"
    );
    let (status, kept) = ask("GET", "/api/places", None, ops);
    assert_eq!(status, 200, "{kept}");
    assert!(
        kept["places"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "old" && p["dataset"]["identity"]["id_type"] == "patient-id"),
        "{kept}"
    );
    assert_eq!(old["dataset"]["arrives"], "identified", "{old}");
    assert_eq!(old["dataset"]["state"], "both", "{old}");
    assert_eq!(old["layout"]["renamed"], true, "{old}");
    assert_eq!(
        old["layout"]["v0"],
        serde_json::json!({"original_files": 1, "raw_files": 1, "partial": false, "renamed": true}),
        "{old}"
    );
    assert!(
        ends(
            &old["dataset"]["trees"]["originals"]["path"],
            "derivatives/dcm-original"
        ),
        "{old}"
    );
    assert!(
        ends(
            &old["dataset"]["trees"]["anon"]["path"],
            "derivatives/dcm-anon"
        ),
        "{old}"
    );
    assert!(!v0.path().join("derivatives/dcm-raw").exists());
    assert!(v0.path().join("derivatives/dcm-anon/sub-1/a.dcm").is_file());

    // a folder whose entries are anonymised goes into dcm-anon when the
    // person says so (by the move's name from before here), and the
    // structure says anonymised; a bare folder is a root with nothing in it
    let (status, moved) = ask(
        "POST",
        "/api/places",
        Some(&body(
            "plain",
            "source",
            plain.path(),
            serde_json::json!({"move_into_anon": true}),
        )),
        ops,
    );
    assert_eq!(status, 201, "{moved}");
    assert_eq!(moved["dataset"]["state"], "anonymised", "{moved}");
    assert_eq!(
        moved["dataset"]["trees"]["originals"],
        serde_json::Value::Null,
        "{moved}"
    );
    assert!(
        ends(
            &moved["dataset"]["trees"]["anon"]["path"],
            "derivatives/dcm-anon"
        ),
        "{moved}"
    );
    assert!(
        plain
            .path()
            .join("derivatives/dcm-anon/sub-1/a.dcm")
            .is_file()
    );
    let (status, bare_place) = ask(
        "POST",
        "/api/places",
        Some(&body("bare", "source", bare.path(), serde_json::json!({}))),
        ops,
    );
    assert_eq!(status, 201, "{bare_place}");
    assert_eq!(bare_place["dataset"]["kind"], "root", "{bare_place}");
    assert_eq!(bare_place["layout"]["folders"], 0, "{bare_place}");
    assert_eq!(
        bare_place["dataset"]["arrives"], "undeclared",
        "{bare_place}"
    );
    assert_eq!(
        bare_place["dataset"]["trees"]["anon"],
        serde_json::Value::Null,
        "{bare_place}"
    );
    assert_eq!(
        bare_place["dataset"]["trees"]["originals"],
        serde_json::Value::Null,
        "{bare_place}"
    );

    // a folder that is another dataset's tree is refused
    let (status, refused) = ask(
        "POST",
        "/api/places",
        Some(&body(
            "inside",
            "source",
            &identified.path().join("derivatives/dcm-original"),
            serde_json::json!({}),
        )),
        ops,
    );
    assert_eq!(status, 409, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("originals of the dataset ds"),
        "{refused}"
    );
    let (status, refused) = ask(
        "POST",
        "/api/places",
        Some(&body(
            "deeper",
            "source",
            &v0.path().join("derivatives/dcm-anon/sub-1"),
            serde_json::json!({}),
        )),
        ops,
    );
    assert_eq!(status, 409, "{refused}");

    // @name is the pseudonymised tree, and the originals are never digested
    let (status, queued) = ask(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["digest", "@ds"]}"#),
        ops,
    );
    assert_eq!(status, 202, "{queued}");
    assert!(
        ends(&queued["command"][1], "derivatives/dcm-anon"),
        "{queued}"
    );
    let (status, refused) = ask(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["digest", "@ds/originals"]}"#),
        ops,
    );
    assert_eq!(status, 409, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("pseudonymiser"),
        "{refused}"
    );
    let (status, refused) = ask(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["digest", "@old/originals/sub-1"]}"#),
        ops,
    );
    assert_eq!(status, 409, "{refused}");
    // the picker reads the trees the same way
    let (status, roots) = ask("POST", "/api/ingest/folders", Some("{}"), ops);
    assert_eq!(status, 200, "{roots}");
    let ds_root = roots["roots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "ds")
        .unwrap();
    assert!(ends(&ds_root["path"], "derivatives/dcm-anon"), "{roots}");
    assert!(
        ends(&ds_root["originals"], "derivatives/dcm-original"),
        "{roots}"
    );
    assert_eq!(ds_root["place"]["name"], "ds", "{roots}");
    let (status, look) = ask(
        "POST",
        "/api/ingest/look",
        Some(r#"{"at": "@ds/originals"}"#),
        ops,
    );
    assert_eq!(status, 200, "{look}");
    assert!(ends(&look["path"], "derivatives/dcm-original"), "{look}");
    assert_eq!(look["here"]["files"]["count"], 0, "{look}");
    let (_, look) = ask("POST", "/api/ingest/look", Some(r#"{"at": "@ds"}"#), ops);
    assert!(ends(&look["path"], "derivatives/dcm-anon"), "{look}");

    // the sources door shows the dataset, with the counts the probe kept
    let (status, doc) = ask("GET", "/api/sources?probe=1", None, reader);
    assert_eq!(status, 200, "{doc}");
    let source = doc["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "ds")
        .unwrap();
    assert_eq!(source["arrives"], "identified", "{doc}");
    assert_eq!(source["trees"]["originals"]["files"], 1, "{doc}");
    assert_eq!(source["trees"]["anon"]["files"], 0, "{doc}");
    assert_eq!(
        source["trees"]["anon"]["last_written"],
        serde_json::Value::Null,
        "{doc}"
    );
    assert_eq!(source["identity"]["from"][0]["field"], "PatientID", "{doc}");
    assert_eq!(source["unmapped"], "hold", "{doc}");
    assert_eq!(source["cohort"], "study-a", "{doc}");
    assert_eq!(
        source["tags"],
        serde_json::json!({"keep_demographics": true, "remove": ["0010,1010"], "keep": []}),
        "{doc}"
    );
    assert_eq!(source["originals_kept"], "kept", "{doc}");
    assert_eq!(
        source["held"],
        serde_json::json!({"files": 0, "identifiers": 0}),
        "{doc}"
    );

    // changing the dataset needs data:work too; the rest of a place does not
    let path = format!("/api/places/{ds_id}");
    let (status, refused) = ask("PUT", &path, Some(r#"{"cohort": null}"#), places_only);
    assert_eq!(status, 403, "{refused}");
    let (status, kept) = ask(
        "PUT",
        &path,
        Some(r#"{"guarantees": {"snapshots": true}}"#),
        places_only,
    );
    assert_eq!(status, 200, "{kept}");
    assert_eq!(kept["dataset"]["cohort"], "study-a", "{kept}");
    let (status, changed) = ask(
        "PUT",
        &path,
        Some(r#"{"cohort": null, "unmapped": "code", "tags": {"keep_demographics": false}}"#),
        ops,
    );
    assert_eq!(status, 200, "{changed}");
    assert_eq!(
        changed["dataset"]["cohort"],
        serde_json::Value::Null,
        "{changed}"
    );
    assert_eq!(changed["dataset"]["unmapped"], "code", "{changed}");
    assert_eq!(changed["dataset"]["originals_kept"], "kept", "{changed}");
    // lab 26c, finding 4: what became of the originals is the act's to
    // write, and this is the door the desk's Change form sends to. A
    // declaration naming it is refused, in words naming the act.
    let (status, refused) = ask("PUT", &path, Some(r#"{"originals_kept": "purged"}"#), ops);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("nils place originals"),
        "{refused}"
    );
    assert_eq!(
        changed["dataset"]["tags"]["keep_demographics"], false,
        "{changed}"
    );
    assert_eq!(
        changed["dataset"]["tags"]["remove"],
        serde_json::json!(["0010,1010"]),
        "{changed}"
    );
    assert_eq!(
        changed["dataset"]["identity"]["id_type"], "study-id",
        "{changed}"
    );
    let (status, refused) = ask("PUT", &path, Some(r#"{"unmapped": "ask"}"#), ops);
    assert_eq!(status, 400, "{refused}");

    // the places door shows the same, and the capabilities say what the fields need
    let (status, listed) = ask("GET", "/api/places", None, reader);
    assert_eq!(status, 200, "{listed}");
    let shown = listed["places"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "ds")
        .unwrap();
    assert_eq!(shown["dataset"]["arrives"], "identified", "{listed}");
    assert!(
        ends(
            &shown["dataset"]["trees"]["anon"]["path"],
            "derivatives/dcm-anon"
        ),
        "{listed}"
    );
    let (status, caps) = ask("GET", "/api/capabilities", None, reader);
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["places"]["dataset"]["grant"], "data:work", "{caps}");
    assert_eq!(
        caps["places"]["dataset"]["trees"]["anon"], "derivatives/dcm-anon",
        "{caps}"
    );
    let row = caps["policy"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["door"] == "POST /api/places")
        .unwrap();
    assert_eq!(row["grant"], "places:work", "{row}");
    assert_eq!(row["dataset"], "data:work", "{row}");
    // the review of Wave 7a's merge (2026-10-10): a folder's name in the
    // address is percent-encoded, so one with a space or å, ä, ö is found;
    // a name that leads out of the root by a symbolic link is refused, and
    // nothing past it is looked at
    loose.file("Åsa Öberg 7/a.dcm", &dicom("1.2.3.G", "1.2.3.G.1.1"));
    let outside = TempDir::new("ds-outside");
    outside.file("x/a.dcm", &dicom("1.2.3.H", "1.2.3.H.1.1"));
    std::os::unix::fs::symlink(outside.path().join("x"), loose.path().join("escape")).unwrap();
    let (status, look) = ask(
        "GET",
        "/api/places/loose/folders/%C3%85sa%20%C3%96berg%207",
        None,
        reader,
    );
    assert_eq!(status, 200, "{look}");
    assert_eq!(look["name"], "Åsa Öberg 7", "{look}");
    assert_eq!(look["holds_dicom"], "yes", "{look}");
    let (status, refused) = ask("GET", "/api/places/loose/folders/escape", None, reader);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("outside the root"),
        "{refused}"
    );
    while used.get() < LIMIT {
        ask("GET", "/api/capabilities", None, reader);
    }
    server.finish();
}

/// Lab 26c, finding 1 at the door: a dataset one of whose originals changed
/// after its copy was written. GET says a purge is not ready and counts the
/// file as changed, POST refuses in the same sentence rather than queueing a
/// job that fails later, and every original is still on disk afterwards.
#[test]
fn the_originals_door_refuses_a_purge_when_an_original_changed_after_its_copy() {
    let home = TempDir::new("originals-door-home");
    let dir = TempDir::new("originals-door-ds");
    let patient = "199001011234";
    for instance in 1..=2u32 {
        let study = format!("1.2.826.0.1.3680043.8.498.{patient}.1");
        let series = format!("{study}.1");
        let sop = format!("{series}.{instance}");
        let mut e = synth::minimal_mr(&study, &series, &sop);
        e.push(synth::text(tags::PATIENT_ID, VR::LO, patient));
        e.push(synth::text(tags::PATIENT_NAME, VR::PN, "Doe^Jane"));
        e.push(synth::text(tags::STUDY_DATE, VR::DA, "20240131"));
        e.push(synth::text(tags::SERIES_NUMBER, VR::IS, "1"));
        e.push(synth::text(
            tags::INSTANCE_NUMBER,
            VR::IS,
            &instance.to_string(),
        ));
        e.push(synth::bytes(
            tags::PIXEL_DATA,
            VR::OW,
            (0..4000u32).map(|i| (i % 251) as u8).collect(),
        ));
        dir.file(
            &format!("sub-0/IM_{instance:04}"),
            &synth::part10(&MetaFields::mr(&sop), &e, true),
        );
    }
    run(&home, &["key", "add", "k"], Some("an originals door key\n"));
    run(&home, &["init", "--key", "k"], None);
    run(
        &home,
        &[
            "place",
            "add",
            "ds",
            dir.path().to_str().unwrap(),
            "--role",
            "source",
            "--move-into",
            "originals",
            "--confirm-move",
            "--unmapped",
            "code",
            "--identity",
            &common::patient_id_rule(&home),
        ],
        None,
    );
    run(&home, &["pseudonymize", "@ds"], None);
    let places: serde_json::Value =
        serde_json::from_str(&run(&home, &["place", "list", "--json"], None)).unwrap();
    let id = places[0]["id"].as_i64().unwrap();

    let server = Server::start(
        &home,
        3,
        &[
            "--auth",
            "token",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
        &[],
    );
    let ops = Some("an-operator-token-of-len");
    let door = format!("/api/places/{id}/originals");

    let (status, ready) = server.request("GET", &door, None, ops);
    assert_eq!(status, 200, "{ready}");
    assert_eq!(ready["files"], 2, "{ready}");
    assert_eq!(ready["verified"], 2, "{ready}");
    assert_eq!(ready["ready"], true, "{ready}");

    // one original changed in place, to other bytes of exactly its length,
    // its modification time moving with them
    let changed = dir.path().join("derivatives/dcm-original/sub-0/IM_0001");
    let mut bytes = std::fs::read(&changed).unwrap();
    let n = bytes.len();
    for b in &mut bytes[n - 64..] {
        *b ^= 0xFF;
    }
    let moved = std::fs::metadata(&changed).unwrap().modified().unwrap()
        + std::time::Duration::from_secs(1);
    std::fs::write(&changed, &bytes).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&changed)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(moved))
        .unwrap();

    let (status, looked) = server.request("GET", &door, None, ops);
    assert_eq!(status, 200, "{looked}");
    assert_eq!(looked["ready"], false, "{looked}");
    assert_eq!(looked["verified"], 1, "{looked}");
    assert_eq!(looked["changed"], 1, "{looked}");
    assert_eq!(looked["copy_unverified"], 0, "{looked}");
    assert_eq!(looked["no_copy"], 0, "{looked}");
    let why = looked["why"].as_str().unwrap().to_string();
    assert!(why.contains("changed after being copied"), "{why}");
    assert!(why.contains("nils pseudonymize @ds"), "{why}");

    let (status, refused) = server.request(
        "POST",
        &door,
        Some(r#"{"do": "purge", "why": "the study is over"}"#),
        ops,
    );
    assert_eq!(status, 409, "{refused}");
    assert_eq!(
        refused["error"].as_str().unwrap(),
        why,
        "the door refuses in the sentence it answered with"
    );
    assert!(changed.is_file(), "a refused purge deletes nothing");
    assert!(
        dir.path()
            .join("derivatives/dcm-original/sub-0/IM_0002")
            .is_file()
    );
    server.finish();
}

/// The desk's picker: the ingest roots with the places that hold them, a page
/// of the folders inside a folder, filtered and paged after a name, and a
/// look inside a few of them, for an operator and never outside the roots.
#[cfg(unix)]
#[test]
fn an_operator_pages_through_the_ingest_roots_and_looks_inside_them_never_outside() {
    use serde_json::json;
    use std::os::unix::fs::symlink;
    let home = TempDir::new("browse-home");
    let scans = TempDir::new("browse-scans");
    let archive = TempDir::new("browse-archive");
    let elsewhere = TempDir::new("browse-elsewhere");
    for name in ["alpha", "Beta", "gamma"] {
        std::fs::create_dir_all(scans.path().join(name)).unwrap();
    }
    scans.file("notes/readme.txt", b"not dicom");
    scans.file("list.csv", b"a,b");
    for (i, (series, sop)) in [
        ("anat", "1.2.3.1.1.1"),
        ("anat", "1.2.3.1.1.2"),
        ("func", "1.2.3.2.1.1"),
    ]
    .into_iter()
    .enumerate()
    {
        let mr = synth::minimal_mr("1.2.3", &format!("1.2.3.{}", i + 1), sop);
        scans.file(
            &format!("sub-001/ses-1/{series}/IM_{i}"),
            &synth::part10(&MetaFields::mr(sop), &mr, true),
        );
    }
    // a link that leaves the root, and one that stays inside it: neither is listed
    symlink(elsewhere.path(), scans.path().join("outside")).unwrap();
    symlink(scans.path().join("alpha"), scans.path().join("alias")).unwrap();
    // a folder of twenty thousand folders, and forty folders of one DICOM file each
    for i in 0..20_000 {
        std::fs::create_dir_all(archive.path().join("many").join(format!("f{i:05}"))).unwrap();
    }
    for i in 0..40 {
        let sop = format!("1.2.4.{i}.1");
        let mr = synth::minimal_mr("1.2.4", "1.2.4.1", &sop);
        archive.file(
            &format!("looks/l{i:02}/IM"),
            &synth::part10(&MetaFields::mr(&sop), &mr, true),
        );
    }
    run(&home, &["key", "add", "k"], Some("a serve test key\n"));
    run(&home, &["init", "--key", "k"], None);
    let scans_path = scans.path().to_str().unwrap();
    let looks_path = archive.path().join("looks");
    run(
        &home,
        &["place", "add", "incoming", scans_path, "--role", "source"],
        None,
    );
    run(
        &home,
        &[
            "place",
            "add",
            "looked",
            looks_path.to_str().unwrap(),
            "--role",
            "source",
        ],
        None,
    );
    const LIMIT: usize = 45;
    let scans_flag = format!("scans={scans_path}");
    let archive_flag = format!("archive={}", archive.path().display());
    let server = Server::start(
        &home,
        LIMIT,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
            "--ingest-root",
            &scans_flag,
            "--ingest-root",
            &archive_flag,
        ],
        &[],
    );
    let reader = Some("a-reader-token-of-length");
    let ops = Some("an-operator-token-of-len");
    // every request counts toward the limit, and the ones not spent are spent
    // at the end so the server stops
    let used = std::cell::Cell::new(0usize);
    let call = |door: &str, body: serde_json::Value, token: Option<&str>| {
        used.set(used.get() + 1);
        server.request("POST", door, Some(&body.to_string()), token)
    };
    let listed = |body: serde_json::Value| {
        let (status, doc) = call("/api/ingest/folders", body, ops);
        assert_eq!(status, 200, "{doc}");
        assert_eq!(doc["timed_out"], false, "{doc}");
        doc
    };
    let names = |doc: &serde_json::Value| -> Vec<String> {
        doc["folders"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap().to_string())
            .collect()
    };

    used.set(used.get() + 1);
    let (status, caps) = server.request("GET", "/api/capabilities", None, ops);
    assert_eq!(status, 200, "{caps}");
    for door in ["POST /api/ingest/folders", "POST /api/ingest/look"] {
        assert!(
            caps["doors"].as_array().unwrap().iter().any(|d| d == door),
            "{door}: {caps}"
        );
        assert!(
            caps["policy"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["door"] == door && p["grant"] == "data:work"),
            "{door}: {caps}"
        );
    }

    // a reader is refused; an operator starts at the roots, sources first
    let (status, refused) = call("/api/ingest/folders", json!({}), reader);
    assert_eq!(status, 403, "{refused}");
    let roots = listed(json!({}));
    assert_eq!(roots["at"], serde_json::Value::Null, "{roots}");
    assert_eq!(roots["roots"][0]["name"], "scans", "{roots}");
    assert_eq!(roots["roots"][0]["path"], scans_path, "{roots}");
    assert_eq!(
        roots["roots"][0]["place"],
        json!({"name": "incoming", "role": "source"}),
        "{roots}"
    );
    assert_eq!(roots["roots"][1]["name"], "archive", "{roots}");
    assert_eq!(
        roots["roots"][1]["place"],
        serde_json::Value::Null,
        "{roots}"
    );

    // a folder's folders, sorted without regard to case, links left out, files counted
    let top = listed(json!({"at": "@scans"}));
    assert_eq!(names(&top), ["alpha", "Beta", "gamma", "notes", "sub-001"]);
    assert_eq!(top["at"], "@scans", "{top}");
    assert_eq!(top["rel"], "", "{top}");
    assert_eq!(top["parent"], serde_json::Value::Null, "{top}");
    assert_eq!(top["path"], scans_path, "{top}");
    assert_eq!(top["files"], json!({"count": 1, "more": false}), "{top}");
    assert_eq!(top["total"], 5, "{top}");
    assert_eq!(top["next"], serde_json::Value::Null, "{top}");
    assert_eq!(top["partial"], false, "{top}");
    assert_eq!(top["place"]["name"], "incoming", "{top}");
    assert_eq!(top["folders"][0]["readable"], true, "{top}");
    assert_eq!(top["folders"][0]["place"]["role"], "source", "{top}");
    // a page, the page after it, and a filter
    let first = listed(json!({"at": "@scans", "limit": 2}));
    assert_eq!(names(&first), ["alpha", "Beta"]);
    assert_eq!(first["next"], "Beta", "{first}");
    assert_eq!(first["total"], 5, "{first}");
    let second = listed(json!({"at": "@scans", "after": "Beta", "limit": 2}));
    assert_eq!(names(&second), ["gamma", "notes"]);
    assert_eq!(second["next"], "notes", "{second}");
    let filtered = listed(json!({"at": "@scans", "filter": "A"}));
    assert_eq!(names(&filtered), ["alpha", "Beta", "gamma"]);
    assert_eq!(filtered["total"], 3, "{filtered}");
    let deeper = listed(json!({"at": "@scans/sub-001/ses-1/"}));
    assert_eq!(names(&deeper), ["anat", "func"]);
    assert_eq!(deeper["at"], "@scans/sub-001/ses-1", "{deeper}");
    assert_eq!(deeper["parent"], "@scans/sub-001", "{deeper}");
    // a folder inside a root that is a place of its own says so; its neighbour does not
    let archived = listed(json!({"at": "@archive"}));
    assert_eq!(names(&archived), ["looks", "many"]);
    assert_eq!(archived["place"], serde_json::Value::Null, "{archived}");
    assert_eq!(
        archived["folders"][0]["place"],
        json!({"name": "looked", "role": "source"}),
        "{archived}"
    );
    assert_eq!(
        archived["folders"][1]["place"],
        serde_json::Value::Null,
        "{archived}"
    );

    // twenty thousand folders: the first page, then every page after it, quickly
    let began = std::time::Instant::now();
    let mut seen: Vec<String> = Vec::new();
    let mut after = serde_json::Value::Null;
    loop {
        let page = listed(json!({"at": "@archive/many", "limit": 1000, "after": after}));
        assert_eq!(page["total"], 20_000, "{}", page["total"]);
        seen.extend(names(&page));
        after = page["next"].clone();
        if after.is_null() {
            break;
        }
        assert!(seen.len() < 20_000, "a next past the last page");
    }
    assert_eq!(seen.len(), 20_000);
    assert_eq!(seen[0], "f00000");
    assert_eq!(seen[19_999], "f19999");
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "in order, none twice");
    assert!(
        began.elapsed() < std::time::Duration::from_secs(20),
        "twenty pages took {:?}",
        began.elapsed()
    );

    // nothing outside the roots: a parent step, a leading slash, an unknown
    // root, a link that leaves the root and a path of the host
    for bad in [
        "@scans/../x",
        "@scans//etc",
        "@nowhere/x",
        "@scans/outside",
        "/etc",
    ] {
        let (status, doc) = call("/api/ingest/folders", json!({"at": bad}), ops);
        assert_eq!(status, 400, "{bad}: {doc}");
    }
    let nowhere = listed(json!({"at": "@scans/nothing-here"}));
    assert_eq!(nowhere["exists"], false, "{nowhere}");
    let file = listed(json!({"at": "@scans/list.csv"}));
    assert_eq!(file["exists"], true, "{file}");
    assert_eq!(file["directory"], false, "{file}");

    // a look: DICOM found in a nested tree, a folder of other files, an empty
    // one and a name that is not there, each in the order named
    let (status, refused) = call("/api/ingest/look", json!({"at": "@scans"}), reader);
    assert_eq!(status, 403, "{refused}");
    let (status, seen) = call(
        "/api/ingest/look",
        json!({"at": "@scans", "names": ["sub-001", "notes", "alpha", "gone"]}),
        ops,
    );
    assert_eq!(status, 200, "{seen}");
    assert_eq!(seen["timed_out"], false, "{seen}");
    assert_eq!(names(&seen), ["sub-001", "notes", "alpha", "gone"]);
    let sub = &seen["folders"][0];
    assert_eq!(sub["looked"], true, "{seen}");
    assert_eq!(sub["sampled"], 3, "{seen}");
    assert_eq!(sub["dicom"], 3, "{seen}");
    assert_eq!(sub["modalities"]["MR"], 3, "{seen}");
    assert_eq!(sub["files"], json!({"count": 3, "more": false}), "{seen}");
    assert_eq!(seen["folders"][1]["sampled"], 1, "{seen}");
    assert_eq!(seen["folders"][1]["dicom"], 0, "{seen}");
    assert_eq!(seen["folders"][2]["sampled"], 0, "{seen}");
    assert_eq!(
        seen["folders"][2]["files"],
        json!({"count": 0, "more": false}),
        "{seen}"
    );
    assert_eq!(seen["folders"][3]["directory"], false, "{seen}");
    assert_eq!(
        seen["here"]["files"],
        json!({"count": 1, "more": false}),
        "{seen}"
    );
    assert_eq!(seen["here"]["dicom"], 0, "{seen}");
    // past a tiny budget the folders not reached say only that
    let (status, tiny) = call(
        "/api/ingest/look",
        json!({"at": "@archive/looks", "budget_ms": 1}),
        ops,
    );
    assert_eq!(status, 200, "{tiny}");
    let looks = tiny["folders"].as_array().unwrap();
    assert_eq!(looks.len(), 40, "every folder, as none were named: {tiny}");
    assert_eq!(looks[0]["name"], "l00", "{tiny}");
    let unreached: Vec<&serde_json::Value> =
        looks.iter().filter(|f| f["looked"] == false).collect();
    assert!(!unreached.is_empty(), "{tiny}");
    for f in unreached {
        assert_eq!(f.as_object().unwrap().len(), 2, "{f}");
    }
    for body in [
        json!({"at": "@scans/../x"}),
        json!({"at": "@scans", "names": ["../x"]}),
    ] {
        let (status, doc) = call("/api/ingest/look", body.clone(), ops);
        assert_eq!(status, 400, "{body}: {doc}");
    }
    assert!(used.get() <= LIMIT, "{} requests", used.get());
    while used.get() < LIMIT {
        used.set(used.get() + 1);
        let _ = server.request("GET", "/api/capabilities", None, ops);
    }
    server.finish();
}

/// The suite contract, version 2: the door table. A door of every row is
/// passed by a token that holds its grant and refused, naming the grant, to
/// a token that does not; a queued verb needs its own grant and a cancel
/// the grant of the job's verb; adopting a rule needs two grants; the detail
/// gates refuse below their detail; a queued job records the caller's
/// detail; the policy rows name the grant of their door; a ceiling can leave
/// a caller with no grant; and a name that is neither a ladder name nor a
/// grant stops the engine before it listens.
#[test]
fn every_door_needs_its_grant_and_a_refusal_names_it() {
    let home = registry();
    // what each token holds, by the name it is known by
    let holds: &[(&str, &str)] = &[
        ("none", ""),
        ("assist", "assist"),
        ("query-see", "query:see"),
        ("query-work", "query:work"),
        ("data-see", "data:see"),
        ("data-work", "data:work"),
        ("places-see", "places:see"),
        ("places-work", "places:work"),
        ("review-see", "review:see"),
        ("review-work", "review:work"),
        ("both-work", "review:work,data:work"),
        ("campaign-review", "campaigns:work,review:work"),
        ("release-see", "release:see"),
        ("release-work", "release:work"),
        ("pipelines-see", "pipelines:see"),
        ("pipelines-work", "pipelines:work"),
        ("database-see", "database:see"),
        ("database-work", "database:work"),
        ("audit-see", "audit:see"),
        ("models-see", "models:see"),
        ("models-work", "models:work"),
        ("reader", "reader"),
        ("reviewer", "reviewer"),
        ("operator", "operator"),
    ];
    let token = |name: &str| format!("a-token-that-holds-{name}");
    // a door of every row: who passes it, who is refused, and what the
    // refusal names
    let rows: &[(&str, &str, &str, &str, &str, &str)] = &[
        ("GET", "/api/status", "", "assist", "none", "no grant"),
        (
            "GET",
            "/api/ask/schema",
            "",
            "query-see",
            "data-see",
            "query:see",
        ),
        (
            "GET",
            "/api/instances/1/manifest",
            "",
            "query-see",
            "data-see",
            "query:see",
        ),
        (
            "GET",
            "/api/timeline/stack/1",
            "",
            "data-see",
            "places-see",
            "data:see, query:see",
        ),
        (
            "POST",
            "/api/ask/documents",
            "{}",
            "query-work",
            "query-see",
            "query:work",
        ),
        // record 55 K6: keeping a card is saving it, and putting it back too
        (
            "PUT",
            "/api/ask/documents/1/kept",
            "",
            "query-work",
            "query-see",
            "query:work",
        ),
        (
            "DELETE",
            "/api/ask/documents/1/kept",
            "",
            "query-work",
            "query-see",
            "query:work",
        ),
        (
            "PUT",
            "/api/ask/selections/kept",
            "{}",
            "reviewer",
            "query-work",
            "detail quasi",
        ),
        (
            "POST",
            "/api/ask/values",
            "{}",
            "reviewer",
            "reader",
            "detail quasi",
        ),
        (
            "POST",
            "/api/ask/start",
            r#"{"from": {"values": "nowhere"}}"#,
            "reviewer",
            "reader",
            "detail quasi",
        ),
        ("GET", "/api/packs", "", "data-see", "query-see", "data:see"),
        (
            "GET",
            "/api/places",
            "",
            "places-see",
            "query-see",
            "data:see, places:see",
        ),
        (
            "POST",
            "/api/ingest/folders",
            "{}",
            "data-work",
            "data-see",
            "data:work",
        ),
        (
            "GET",
            "/api/review",
            "",
            "review-see",
            "reader",
            "review:see",
        ),
        (
            "POST",
            "/api/classify/try",
            "{}",
            "review-work",
            "review-see",
            "review:work",
        ),
        // UX round 1: what models proposed, per model and axis, is read by
        // a reviewer; a campaign of the rest closes into decisions in force,
        // so it is a campaign's work and a reviewer's
        (
            "GET",
            "/api/review/proposals",
            "",
            "review-see",
            "data-see",
            "review:see",
        ),
        (
            "POST",
            "/api/review/proposals/campaign",
            "{}",
            "campaign-review",
            "review-work",
            "campaigns:work",
        ),
        // UX round 5: a model's proposals read as a grid by a reviewer, and
        // accepted in one move by one who works the review
        (
            "GET",
            "/api/review/proposals/scans",
            "",
            "review-see",
            "data-see",
            "review:see",
        ),
        (
            "POST",
            "/api/review/proposals/accept",
            "{}",
            "review-work",
            "review-see",
            "review:work",
        ),
        // record 56: rehearsing a rule change is the work of a reviewer
        // or of a pipeline's operator
        (
            "POST",
            "/api/packs/mri/rehearse",
            "{}",
            "review-work",
            "data-work",
            "pipelines:work, review:work",
        ),
        (
            "POST",
            "/api/packs/mri/rehearse",
            "{}",
            "pipelines-work",
            "review-see",
            "pipelines:work, review:work",
        ),
        (
            "POST",
            "/api/overlays/999/adopt",
            "",
            "both-work",
            "review-work",
            "review:work and data:work",
        ),
        (
            "POST",
            "/api/overlays/999/adopt",
            "",
            "both-work",
            "data-work",
            "review:work and data:work",
        ),
        (
            "GET",
            "/api/releases",
            "",
            "release-see",
            "query-work",
            "release:see",
        ),
        (
            "POST",
            "/api/handovers",
            "{}",
            "release-work",
            "release-see",
            "release:work",
        ),
        (
            "GET",
            "/api/jobs",
            "",
            "pipelines-see",
            "reader",
            "pipelines:see",
        ),
        // Wave 7b review: a pack and its replay over the whole registry are
        // read on the Pipelines page's grant, not by any signed-in holder
        (
            "GET",
            "/api/pipelines/1/replay",
            "",
            "pipelines-see",
            "reader",
            "pipelines:see",
        ),
        (
            "GET",
            "/api/pipelines/1/pack",
            "",
            "pipelines-see",
            "reader",
            "pipelines:see",
        ),
        // Wave 7b A7: the workflow catalog, its plan and its runs are the
        // Pipelines page's; starting one is pipelines:work; provenance is
        // read by whoever reads pipelines or data
        (
            "GET",
            "/api/workflows",
            "",
            "pipelines-see",
            "reader",
            "pipelines:see",
        ),
        (
            "POST",
            "/api/workflows/1/plan",
            "{}",
            "pipelines-see",
            "reader",
            "pipelines:see",
        ),
        (
            "POST",
            "/api/workflows/1/run",
            "{}",
            "pipelines-work",
            "pipelines-see",
            "pipelines:work",
        ),
        (
            "GET",
            "/api/workflow-runs",
            "",
            "pipelines-see",
            "reader",
            "pipelines:see",
        ),
        (
            "GET",
            "/api/provenance/stack/1",
            "",
            "data-see",
            "query-see",
            "pipelines:see",
        ),
        (
            "POST",
            "/api/sessions/rebuild",
            "{}",
            "pipelines-work",
            "pipelines-see",
            "pipelines:work",
        ),
        // 2026-11-06: a step over a saved selection runs as a dataset's does,
        // and what it would go over is read on the Pipelines or Query grant
        (
            "POST",
            "/api/selections/none/steps/body_part/run",
            "{}",
            "operator",
            "pipelines-see",
            "pipelines:work",
        ),
        (
            "GET",
            "/api/selections/none/steps",
            "",
            "pipelines-see",
            "data-see",
            "pipelines:see",
        ),
        (
            "POST",
            "/api/places",
            "{}",
            "places-work",
            "places-see",
            "places:work",
        ),
        (
            "GET",
            "/api/backups",
            "",
            "database-see",
            "pipelines-work",
            "database:see",
        ),
        (
            "PUT",
            "/api/settings",
            "{}",
            "database-work",
            "database-see",
            "database:work",
        ),
        (
            "GET",
            "/api/audit",
            "",
            "audit-see",
            "database-work",
            "audit:see",
        ),
        // record 42 R7: the model registry
        (
            "GET",
            "/api/models",
            "",
            "models-see",
            "review-work",
            "models:see",
        ),
        (
            "POST",
            "/api/models",
            "{}",
            "models-work",
            "models-see",
            "models:work",
        ),
        (
            "POST",
            "/api/models/1/promote",
            "{}",
            "models-work",
            "reviewer",
            "models:work",
        ),
    ];
    // a queued command: the door needs one of the verbs' grants, and each
    // verb its own
    let jobs: &[(&str, &str, u16, &str)] = &[
        ("query-see", r#"["fingerprint"]"#, 403, "one of the grants"),
        ("data-work", r#"["fingerprint"]"#, 403, "pipelines:work"),
        (
            "pipelines-work",
            r#"["digest", "@nowhere"]"#,
            403,
            "data:work",
        ),
        (
            "data-work",
            r#"["digest", "@nowhere"]"#,
            400,
            "is not a registered ingest location",
        ),
        (
            "data-work",
            r#"["linkage", "import", "@nowhere/codes.csv"]"#,
            403,
            "detail sensitive",
        ),
        (
            "operator",
            r#"["linkage", "import", "@nowhere/codes.csv"]"#,
            400,
            "is not a registered ingest location",
        ),
        ("pipelines-work", r#"["backup"]"#, 403, "database:work"),
        ("database-work", r#"["backup"]"#, 409, "no backup directory"),
        // record 26 section 9: a promotion is a cohort act, Data work
        (
            "query-work",
            r#"["ask", "promote", "--handle", "1", "--cohort", "c"]"#,
            403,
            "data:work",
        ),
        (
            "query-work",
            r#"["ask", "gate"]"#,
            400,
            "ask run and ask promote",
        ),
        (
            "release-see",
            r#"["release", "--name", "x"]"#,
            403,
            "release:work",
        ),
    ];
    // the rows twice, the jobs, then the cancels, the recorded detail, the
    // capabilities and the ceiling below
    let requests = rows.len() * 2 + jobs.len() + 11;
    let mut extra: Vec<String> = vec!["--auth".into(), "token".into()];
    for (name, list) in holds {
        extra.push("--token".into());
        extra.push(format!("{}={name}@lab:{list}", token(name)));
    }
    let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
    let server = Server::start(&home, requests, &extra, &[]);
    for (method, path, body, passes, refused, names) in rows {
        let body = (!body.is_empty()).then_some(*body);
        let (status, doc) = server.request(method, path, body, Some(&token(passes)));
        assert_ne!(status, 403, "{method} {path} as {passes}: {doc}");
        let (status, doc) = server.request(method, path, body, Some(&token(refused)));
        assert_eq!(status, 403, "{method} {path} as {refused}: {doc}");
        assert!(
            doc["error"].as_str().unwrap_or_default().contains(names),
            "{method} {path} as {refused} names {names}: {doc}"
        );
    }
    for (holder, command, want, says) in jobs {
        let (status, doc) = server.request(
            "POST",
            "/api/jobs",
            Some(&format!(r#"{{"command": {command}}}"#)),
            Some(&token(holder)),
        );
        assert_eq!(status, *want, "{command} as {holder}: {doc}");
        assert!(
            doc["error"].as_str().unwrap_or_default().contains(says),
            "{command} as {holder} says {says}: {doc}"
        );
    }
    // a cancel needs the grant of the job's verb
    let (status, queued) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["fingerprint"]}"#),
        Some(&token("pipelines-work")),
    );
    assert_eq!(status, 202, "{queued}");
    let cancel = format!("/api/jobs/{}/cancel", queued["job"]);
    let (status, doc) = server.request("POST", &cancel, None, Some(&token("data-work")));
    assert_eq!(status, 403, "{doc}");
    assert!(
        doc["error"].as_str().unwrap().contains("pipelines:work"),
        "{doc}"
    );
    let (status, doc) = server.request("POST", &cancel, None, Some(&token("pipelines-work")));
    assert_eq!(status, 200, "{doc}");
    // UX round 3: a job that is over goes again through the queue, under
    // the grant of its verb, as the command line's `jobs resume` does
    let resume = format!("/api/jobs/{}/resume", queued["job"]);
    let (status, doc) = server.request("POST", &resume, None, Some(&token("data-work")));
    assert_eq!(status, 403, "{doc}");
    let (status, again) = server.request("POST", &resume, None, Some(&token("pipelines-work")));
    assert_eq!(status, 202, "{again}");
    assert_eq!(again["again_of"], queued["job"], "{again}");
    assert_eq!(
        again["command"],
        serde_json::json!(["fingerprint"]),
        "{again}"
    );
    assert_ne!(again["job"], queued["job"], "{again}");
    let (status, doc) = server.request(
        "POST",
        "/api/jobs/99999/resume",
        None,
        Some(&token("pipelines-work")),
    );
    assert_eq!(status, 404, "{doc}");
    let (status, doc) = server.request(
        "POST",
        "/api/jobs/99999/cancel",
        None,
        Some(&token("pipelines-work")),
    );
    assert_eq!(status, 404, "{doc}");
    // a queued job records the caller's detail, which its verb runs under
    let (status, queued) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["ask", "run", "--document", "1"]}"#),
        Some(&token("reviewer")),
    );
    assert_eq!(status, 202, "{queued}");
    let (status, shown) = server.request(
        "GET",
        &format!("/api/jobs/{}", queued["job"]),
        None,
        Some(&token("pipelines-see")),
    );
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["args"]["detail"], "quasi", "{shown}");
    assert_eq!(shown["args"]["actor"]["kind"], "absent", "{shown}");
    // the capabilities: the caller's grants, detail and steps, and a policy
    // row that names the grant of its door, the four doors where the policy
    // and the code once disagreed at the stricter side
    let (status, caps) = server.request("GET", "/api/capabilities", None, Some(&token("reviewer")));
    assert_eq!(status, 200, "{caps}");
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
    assert_eq!(
        caps["roles"],
        serde_json::json!(["reader", "reviewer"]),
        "{caps}"
    );
    let row = |door: &str| -> serde_json::Value {
        caps["policy"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["door"] == door)
            .cloned()
            .unwrap_or_else(|| panic!("no policy row for {door}"))
    };
    assert!(
        caps["policy"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["role"].is_null() && !r["grant"].is_null()),
        "{caps}"
    );
    // any grant of the vocabulary, record 48's sealed:see among them
    assert_eq!(
        row("GET /api/status")["grant"].as_array().unwrap().len(),
        31
    );
    // record 42 R7: a rater is not a reviewer of the whole queue; closing a
    // campaign writes decisions, which needs both
    assert_eq!(
        row("POST /api/campaigns/{id}/claim")["grant"],
        "campaigns:work"
    );
    assert_eq!(row("GET /api/campaigns/{id}")["grant"], "campaigns:see");
    let close = row("POST /api/campaigns/{id}/close");
    assert_eq!(close["grant"], "campaigns:work", "{close}");
    assert_eq!(close["also"], "review:work", "{close}");
    assert_eq!(row("POST /api/decisions/commit")["grant"], "review:work");
    assert_eq!(row("GET /api/review")["grant"], "review:see");
    assert_eq!(row("GET /api/review/{id}")["grant"], "review:see");
    assert_eq!(row("POST /api/ask/values")["grant"], "query:work");
    assert_eq!(row("POST /api/ask/values")["detail"], "quasi");
    let tiles = row("GET /api/instances/{stack}/tiles/{level}/{z}");
    // record 48: or campaigns:work, for the stacks of one's own campaigns
    assert_eq!(
        tiles["grant"],
        serde_json::json!(["query:see", "campaigns:work"]),
        "{tiles}"
    );
    assert_eq!(tiles["detail"], "quasi", "{tiles}");
    assert_eq!(
        row("GET /api/places")["grant"],
        serde_json::json!(["data:see", "places:see"])
    );
    let adopt = row("POST /api/overlays/{id}/adopt");
    assert_eq!(adopt["grant"], "review:work", "{adopt}");
    assert_eq!(adopt["also"], "data:work", "{adopt}");
    assert_eq!(
        row("POST /api/jobs")["grant"],
        serde_json::json!([
            "data:work",
            "database:work",
            "pipelines:work",
            "query:work",
            "release:work"
        ])
    );
    // a ceiling keeps only what its step's set holds, which can be nothing
    let (status, doc) = server.request_with(
        "GET",
        "/api/status",
        None,
        Some(&token("places-work")),
        &[("X-Nils-Ceiling", "reader")],
    );
    assert_eq!(status, 403, "{doc}");
    assert!(doc["error"].as_str().unwrap().contains("no grant"), "{doc}");
    server.finish();

    // a name that is neither a ladder name nor a grant stops the engine
    // before it listens, in a token's list and in a binding, and so does a
    // trust entry whose keep_subject is neither true nor false
    let jwks = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/oidc/jwks.json");
    let trust = format!(
        "issuer=https://id.example.org/,audience=nils,jwks={}",
        jwks.display()
    );
    let keeps = format!("{trust},keep_subject=yes");
    for (args, says) in [
        (
            vec![
                "--auth",
                "token",
                "--token",
                "sixteen-characters-long=bo@lab:reader,coffee:work",
            ],
            "neither a ladder name nor a grant",
        ),
        (
            vec![
                "--auth",
                "oidc",
                "--oidc-trust",
                trust.as_str(),
                "--role",
                "students=assistant:see",
            ],
            "neither a ladder name nor a grant",
        ),
        (
            vec!["--auth", "oidc", "--oidc-trust", keeps.as_str()],
            "keep_subject is true or false",
        ),
    ] {
        let out = nils()
            .arg("--registry")
            .arg(home.path())
            .args(["serve", "--bind", "127.0.0.1:0"])
            .args(&args)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.contains(says), "{args:?}: {err}");
    }
}

/// The suite contract, version 2: the grants vectors run against the
/// engine. The claims and the ceilings are tokens of the trust list's first
/// issuer, bound by the vectors' `--role` bindings; a principal is a token
/// of the issuer its case names, whose entry keeps subjects when the case
/// says so; a named case is a token of `--auth token`.
/// What the capabilities say is compared with what each case expects.
#[test]
fn the_grants_vectors_hold() {
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    let vectors = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../contracts/suite/v3/vectors");
    let read = |name: &str| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(vectors.join(name)).unwrap()).unwrap()
    };
    let g = read("grants.json");
    let t = read("trust-list.json");
    let kid = "test-2026";
    let key = EncodingKey::from_rsa_pem(
        &std::fs::read(vectors.join(t["keys"][kid].as_str().unwrap())).unwrap(),
    )
    .unwrap();
    let jwks = vectors.join(t["trust"][0]["jwks"].as_str().unwrap());
    let issuer = t["trust"][0]["issuer"].as_str().unwrap();
    let audience = t["trust"][0]["audience"].as_str().unwrap();
    let mut extra: Vec<String> = vec![
        "--auth".into(),
        "oidc".into(),
        "--oidc-groups-claim".into(),
        g["groups_claim"].as_str().unwrap().into(),
        "--oidc-trust".into(),
        format!(
            "issuer={issuer},audience={audience},jwks={}",
            jwks.display()
        ),
    ];
    let claims = g["claims"].as_array().unwrap();
    let ceilings = g["ceilings"].as_array().unwrap();
    let principals = g["principals"].as_array().unwrap();
    // every issuer a principal case names, trusted with the same keys, one
    // entry each, keeping subjects when the case's entry does; an entry that
    // keeps none says nothing, so the default is what is tested
    let mut entries: Vec<(&str, bool)> = principals
        .iter()
        .map(|c| {
            (
                c["iss"].as_str().unwrap(),
                c["keep_subject"].as_bool().unwrap_or(false),
            )
        })
        .filter(|(i, _)| *i != issuer)
        .collect();
    entries.sort();
    entries.dedup();
    assert!(
        entries.windows(2).all(|w| w[0].0 != w[1].0),
        "one entry per issuer: {entries:?}"
    );
    for (iss, keep) in entries {
        extra.push("--oidc-trust".into());
        extra.push(format!(
            "issuer={iss},audience={audience},jwks={}{}",
            jwks.display(),
            if keep { ",keep_subject=true" } else { "" }
        ));
    }
    for (group, bound) in g["roles"].as_object().unwrap() {
        extra.push("--role".into());
        extra.push(format!("{group}={}", bound.as_str().unwrap()));
    }
    let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
    let home = registry();
    let server = Server::start(
        &home,
        claims.len() + ceilings.len() + principals.len(),
        &extra,
        &[],
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mint = |mut claims: serde_json::Value, iss: &str| -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(kid.to_string());
        claims["iss"] = iss.into();
        claims["aud"] = audience.into();
        if claims.get("sub").is_none() {
            claims["sub"] = "anna".into();
        }
        claims["iat"] = now.into();
        claims["exp"] = (now + 600).into();
        encode(&header, &claims, &key).unwrap()
    };
    let compare = |name: &str, status: u16, doc: &serde_json::Value, expect: &serde_json::Value| {
        if expect["refused"] == true {
            assert_eq!(status, 403, "{name}: {doc}");
            assert!(
                doc["error"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("no grant"),
                "{name}: {doc}"
            );
        } else {
            assert_eq!(status, 200, "{name}: {doc}");
            assert_eq!(doc["grants"], expect["grants"], "{name}: {doc}");
            assert_eq!(doc["detail"], expect["detail"], "{name}: {doc}");
        }
    };
    for case in claims {
        let name = case["name"].as_str().unwrap();
        let token = mint(case["claims"].clone(), issuer);
        let (status, doc) = server.request("GET", "/api/capabilities", None, Some(&token));
        compare(name, status, &doc, &case["expect"]);
    }
    for case in ceilings {
        let name = case["name"].as_str().unwrap();
        let token = mint(
            serde_json::json!({"grants": case["grants"], "detail": case["detail"]}),
            issuer,
        );
        let ceiling = case["ceiling"].as_str().unwrap();
        let (status, doc) = server.request_with(
            "GET",
            "/api/capabilities",
            None,
            Some(&token),
            &[("X-Nils-Ceiling", ceiling)],
        );
        compare(name, status, &doc, &case["expect"]);
        assert_eq!(doc["ceiling"], ceiling, "{name}: {doc}");
        assert_eq!(doc["actor"]["ceiling"], ceiling, "{name}: {doc}");
    }
    for case in principals {
        let name = case["name"].as_str().unwrap();
        let token = mint(
            serde_json::json!({"sub": case["sub"], "grants": ["query:see"]}),
            case["iss"].as_str().unwrap(),
        );
        let (status, doc) = server.request("GET", "/api/capabilities", None, Some(&token));
        assert_eq!(status, 200, "{name}: {doc}");
        assert_eq!(doc["principal"], case["expect"], "{name}: {doc}");
    }
    server.finish();

    // the named cases: one token of `--auth token` each
    let named = g["named"].as_array().unwrap();
    let tokens: Vec<String> = named
        .iter()
        .enumerate()
        .map(|(i, case)| {
            format!(
                "a-named-vector-token-{i}=named{i}@lab:{}",
                case["roles"].as_str().unwrap()
            )
        })
        .collect();
    let mut extra: Vec<&str> = vec!["--auth", "token"];
    for t in &tokens {
        extra.push("--token");
        extra.push(t.as_str());
    }
    let server = Server::start(&home, named.len(), &extra, &[]);
    for (i, case) in named.iter().enumerate() {
        let name = case["name"].as_str().unwrap();
        let token = format!("a-named-vector-token-{i}");
        let (status, doc) = server.request("GET", "/api/capabilities", None, Some(&token));
        compare(name, status, &doc, &case["expect"]);
    }
    server.finish();
}

/// Record 26 §7 and §14 through the doors: `bring-in @dataset` queues the
/// thread of a dataset as a chain the serve worker runs step by step, each
/// job naming the one before and after it, the sort followed by the pick
/// run after it (record 55 H2) and nothing after that; the batch page reads
/// the five stages off the thread and the timeline serves the batch; the
/// sources door fills the pseudonymise step in and the machine's rates; a
/// step the caller who queued the chain may not queue ends the chain and
/// the job says why; a chain that is not one is refused at the door; and a
/// dataset's originals are never digested.
#[test]
fn a_chain_runs_through_the_jobs_door_and_a_refused_step_ends_it() {
    let home = registry();
    let dir = TempDir::new("chain-ds");
    let identified = |patient: &str, instance: u32| {
        let study = format!("1.2.826.0.1.3680043.8.498.{patient}.1");
        let series = format!("{study}.1");
        let sop = format!("{series}.{instance}");
        let mut e = synth::minimal_mr(&study, &series, &sop);
        e.push(synth::text(tags::PATIENT_ID, VR::LO, patient));
        e.push(synth::text(tags::PATIENT_NAME, VR::PN, "Doe^Jane"));
        e.push(synth::text(tags::STUDY_DATE, VR::DA, "20240131"));
        e.push(synth::text(tags::SERIES_NUMBER, VR::IS, "1"));
        e.push(synth::text(
            tags::INSTANCE_NUMBER,
            VR::IS,
            &instance.to_string(),
        ));
        e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, "t1 mprage"));
        e.push(synth::bytes(
            tags::PIXEL_DATA,
            VR::OW,
            (0..2000u32).map(|i| (i % 251) as u8).collect(),
        ));
        synth::part10(&MetaFields::mr(&sop), &e, true)
    };
    for (p, patient) in ["199001011234", "198502023456"].iter().enumerate() {
        for instance in 1..=3 {
            dir.file(
                &format!("sub-{p}/IM_{instance:04}"),
                &identified(patient, instance),
            );
        }
    }
    run(
        &home,
        &[
            "place",
            "add",
            "ds",
            dir.path().to_str().unwrap(),
            "--role",
            "source",
            "--move-into",
            "originals",
            "--confirm-move",
            "--unmapped",
            "code",
            "--identity",
            &common::patient_id_rule(&home),
        ],
        None,
    );
    // a dataset declared before a rule was asked for (2026-11-11) stands
    // with none: the registry is written as such a declaration left it
    let ds_id = {
        let mut store =
            nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap();
        let changed = store
            .execute(
                "UPDATE place SET dataset = json_set(dataset, '$.identity', json('null')) \
                 WHERE name = 'ds'",
                &[],
            )
            .unwrap();
        assert_eq!(changed, 1);
        store
            .query("SELECT id FROM place WHERE name = 'ds'", &[])
            .unwrap()[0]
            .int(0)
            .unwrap()
    };
    // The requests the door answers before the server stops. Waiting on a
    // job reads the registry from the command line and asks the door once,
    // when the job is over, so the test asks the same 29 however slow the
    // runner is; the rest are capabilities at the end.
    const LIMIT: usize = 35;
    let used = std::cell::Cell::new(0usize);
    let server = Server::start(
        &home,
        LIMIT,
        &[
            "--worker",
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
            "--token",
            "a-data-token-of-length-x=data@lab:reviewer,data:work",
            "--ingest-root",
            &format!("ds={}", dir.path().display()),
        ],
        &[("NILS_PACK_DIR", packs().to_str().unwrap())],
    );
    let reader = Some("a-reader-token-of-length");
    let ops = Some("an-operator-token-of-len");
    let data = Some("a-data-token-of-length-x");
    let ask = |method: &str, path: &str, body: Option<&str>, token: Option<&str>| {
        used.set(used.get() + 1);
        server.request(method, path, body, token)
    };
    // a job as the registry has it, read beside the server
    let look = |job: i64| -> serde_json::Value {
        serde_json::from_str(&run(
            &home,
            &["jobs", "show", &job.to_string(), "--json"],
            None,
        ))
        .unwrap()
    };
    // until a job is over, two minutes at most, then the door's word on it
    let wait = |job: i64| -> serde_json::Value {
        let since = std::time::Instant::now();
        while !matches!(
            look(job)["state"].as_str(),
            Some("done" | "failed" | "cancelled")
        ) && since.elapsed().as_secs() < 120
        {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let (status, shown) = ask("GET", &format!("/api/jobs/{job}"), None, ops);
        assert_eq!(status, 200, "{shown}");
        shown
    };
    // What the worker writes on a job once the job is over: the job it
    // queued after it, or why the chain stopped there. The verb ends the
    // job's row and the worker goes on from it a moment later, so the mark
    // is waited for, read beside the server, two minutes at most.
    let marked = |job: i64, mark: fn(&serde_json::Value) -> serde_json::Value| {
        let since = std::time::Instant::now();
        loop {
            let found = mark(&look(job));
            if !found.is_null() || since.elapsed().as_secs() >= 120 {
                return found;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    };
    let after = |j: &serde_json::Value| j["chain"]["after"].clone();

    // 2026-11-11: nothing of a dataset that holds identified files and has
    // no identity rule is read. The door refuses the pseudonymiser and the
    // bring-in before a job is queued, saying why and what to give, and the
    // rule given at the places door opens both
    // the jobs that are no worker of the server's own, which start in their
    // own time
    let queued = |home: &TempDir| {
        serde_json::from_str::<serde_json::Value>(&run(
            home,
            &["jobs", "list", "--all", "--json"],
            None,
        ))
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter(|j| !j["kind"].as_str().is_some_and(|k| k.ends_with("worker")))
        .count()
    };
    let before = queued(&home);
    for command in [
        r#"{"command": ["pseudonymize", "@ds"]}"#,
        r#"{"command": ["bring-in", "@ds"]}"#,
    ] {
        let (status, refused) = ask("POST", "/api/jobs", Some(command), ops);
        assert_eq!(status, 409, "{refused}");
        let words = refused["error"].as_str().unwrap();
        for part in [
            "the dataset ds holds identified files and has no identity rule",
            "nothing says what PatientID holds",
            "--identity FILE",
            "id_type is personnummer",
        ] {
            assert!(words.contains(part), "{part}: {refused}");
        }
    }
    assert_eq!(queued(&home), before, "no job was queued");
    let (status, ruled) = ask(
        "PUT",
        &format!("/api/places/{ds_id}"),
        Some(&serde_json::json!({"identity": common::patient_id_rule_json()}).to_string()),
        ops,
    );
    assert_eq!(status, 200, "{ruled}");
    assert_eq!(
        ruled["dataset"]["identity"]["id_type"], "patient-id",
        "{ruled}"
    );

    // the originals are the pseudonymiser's: a digest of them is refused
    let (status, refused) = ask(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["digest", "@ds/originals"]}"#),
        ops,
    );
    assert_eq!(status, 409, "{refused}");
    // a chain that is not one, and a verb the door does not queue
    let (status, refused) = ask(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["digest", "@ds"], "then": [["bring-in", "@ds"]]}"#),
        ops,
    );
    assert_eq!(status, 400, "{refused}");
    let (status, refused) = ask(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["digest", "@ds"], "then": [["restore", "x"]]}"#),
        ops,
    );
    assert_eq!(status, 400, "{refused}");
    let (status, refused) = ask(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["pseudonymize", "@ds"]}"#),
        reader,
    );
    assert_eq!(status, 403, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("data:work"),
        "{refused}"
    );
    let (status, refused) = ask(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["pseudonymize", "@ds"]}"#),
        data,
    );
    assert_eq!(
        status, 403,
        "the pseudonymiser reads identifiers: {refused}"
    );
    assert!(
        refused["error"].as_str().unwrap().contains("sensitive"),
        "{refused}"
    );

    // bring-in: the thread queued as a chain
    let (status, queued) = ask(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["bring-in", "@ds", "--name", "chain-1"], "name": "chain-1"}"#),
        ops,
    );
    assert_eq!(status, 202, "{queued}");
    assert_eq!(queued["command"][0], "pseudonymize", "{queued}");
    assert_eq!(queued["command"][1], "@ds", "{queued}");
    let then = queued["then"].as_array().unwrap();
    // record 55 E5: the image models score the batch, last
    assert_eq!(then.len(), 4, "{queued}");
    assert_eq!(
        then[3],
        serde_json::json!(["score", "@ds", "--name", "chain-1", "--pack-dir", packs()]),
        "{queued}"
    );
    assert_eq!(then[0][0], "digest", "{queued}");
    assert!(
        then[0][1]
            .as_str()
            .unwrap()
            .ends_with("derivatives/dcm-anon"),
        "the digest's tree located: {queued}"
    );
    assert_eq!(then[1], serde_json::json!(["fingerprint"]), "{queued}");
    // the sort names the packs the engine serves (the T33 pipe test)
    assert_eq!(
        then[2],
        serde_json::json!(["classify", "--pack-dir", packs()]),
        "{queued}"
    );
    let first = queued["job"].as_i64().unwrap();
    let mut ids = vec![first];
    let mut job = wait(first);
    assert_eq!(job["state"], "done", "{job}");
    assert_eq!(job["kind"], "pseudonymize", "{job}");
    assert_eq!(job["result"]["files"]["written"], 6, "{job}");
    assert_eq!(job["then"].as_array().unwrap().len(), 4, "{job}");
    assert_eq!(job["chain"]["before"], serde_json::Value::Null, "{job}");
    // the chain, step by step, each job naming the one before
    for expected in ["digest", "fingerprint", "classify"] {
        let next = marked(*ids.last().unwrap(), after)
            .as_i64()
            .unwrap_or_else(|| panic!("no {expected} queued after {job}"));
        job = wait(next);
        assert_eq!(job["state"], "done", "{job}");
        assert_eq!(job["kind"], expected, "{job}");
        assert_eq!(
            job["chain"]["before"],
            serde_json::json!(ids.last().unwrap()),
            "{job}"
        );
        assert_eq!(job["args"]["principal"], "ops@lab", "{job}");
        assert_eq!(job["args"]["detail"], "sensitive", "{job}");
        ids.push(next);
    }
    // record 55 H2 (round 4): a sort that judged stacks is followed by
    // picking main scans for the subjects it judged, which the worker
    // queues and links once the sort is over; record 55 E5: the score
    // comes after the pick run, last
    let score_step =
        serde_json::json!([["score", "@ds", "--name", "chain-1", "--pack-dir", packs()]]);
    assert_eq!(job["then"], score_step, "{job}");
    let sort = *ids.last().unwrap();
    let pick = marked(sort, after)
        .as_i64()
        .unwrap_or_else(|| panic!("no pick run queued after the sort {job}"));
    let picked = wait(pick);
    assert_eq!(picked["state"], "done", "{picked}");
    assert_eq!(picked["kind"], "pick", "{picked}");
    assert_eq!(
        picked["args"]["queued"],
        serde_json::json!([
            "pick",
            "run",
            "--after-sort",
            sort.to_string(),
            "--pack-dir",
            packs()
        ]),
        "{picked}: the sort's packs"
    );
    assert_eq!(picked["chain"]["before"], sort, "{picked}");
    assert_eq!(picked["args"]["principal"], "ops@lab", "{picked}");
    assert_eq!(picked["args"]["detail"], "sensitive", "{picked}");
    assert_eq!(picked["then"], score_step, "{picked}");
    let score = marked(pick, after)
        .as_i64()
        .unwrap_or_else(|| panic!("no score queued after the pick run {picked}"));
    let scored = wait(score);
    assert_eq!(scored["state"], "done", "{scored}");
    assert_eq!(scored["kind"], "score", "{scored}");
    assert_eq!(scored["result"]["new_stacks"], 2, "{scored}");
    // ruling 35 (b): System 1 alone scores at arrival, and no pipeline
    // answers it here: it is skipped, and says why
    assert_eq!(
        scored["result"]["queued"],
        serde_json::json!([]),
        "{scored}"
    );
    assert_eq!(
        scored["result"]["skipped"][0]["reason"], "no_pipeline",
        "{scored}"
    );
    assert_eq!(
        scored["result"]["skipped"][0]["step"], "system1",
        "{scored}"
    );
    assert_eq!(
        scored["result"]["skipped"].as_array().map(Vec::len),
        Some(1),
        "{scored}"
    );
    assert_eq!(
        scored["chain"]["after"],
        serde_json::Value::Null,
        "{scored}"
    );

    // the batch is the thread: the two batches of one name, the stages
    let (status, batches) = ask("GET", "/api/batches", None, reader);
    assert_eq!(status, 200, "{batches}");
    let of = |kind: &str| {
        batches["batches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["name"] == "chain-1" && b["kind"] == kind)
            .cloned()
            .unwrap_or_else(|| panic!("no {kind} batch chain-1: {batches}"))
    };
    let pseudonymise = of("pseudonymize");
    let digest = of("digest");
    assert_eq!(pseudonymise["seen"], 6, "{pseudonymise}");
    let (status, page) = ask(
        "GET",
        &format!("/api/batches/{}", digest["id"]),
        None,
        reader,
    );
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["kind"], "digest", "{page}");
    let stages = &page["stages"];
    assert_eq!(stages["pseudonymised"]["files"], 6, "{page}");
    assert_eq!(stages["pseudonymised"]["changed"], 6, "{page}");
    assert_eq!(stages["pseudonymised"]["held"], 0, "{page}");
    assert_eq!(stages["pseudonymised"]["job"], first, "{page}");
    assert_eq!(
        stages["pseudonymised"]["batch"], pseudonymise["id"],
        "{page}"
    );
    assert_eq!(stages["walked"]["files"], 6, "{page}");
    assert_eq!(stages["walked"]["new"], 6, "{page}");
    assert_eq!(stages["walked"]["job"], ids[1], "{page}");
    assert_eq!(stages["digested"]["stacks"], 2, "{page}");
    // record 26 §14: the subjects whose files the batch holds, which the
    // pseudonymiser made and the digest found by their codes
    assert_eq!(stages["digested"]["subjects"], 2, "{page}");
    assert_eq!(stages["classified"]["of"], 2, "{page}");
    assert_eq!(stages["classified"]["stacks"], 2, "{page}");
    assert_eq!(
        stages["classified"]["jobs"],
        serde_json::json!([ids[3]]),
        "{page}"
    );
    assert!(
        stages["classified"]["pack"]
            .as_str()
            .unwrap()
            .starts_with("mri"),
        "{page}"
    );
    assert!(stages["classified"]["by_base"].is_object(), "{page}");
    assert!(stages["reviewed"]["of"].as_u64().is_some(), "{page}");
    let (status, page) = ask(
        "GET",
        &format!("/api/batches/{}", pseudonymise["id"]),
        None,
        reader,
    );
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["kind"], "pseudonymize", "{page}");
    assert_eq!(
        page["stages"]["pseudonymised"]["batch"], pseudonymise["id"],
        "{page}"
    );
    assert_eq!(page["stages"]["walked"]["batch"], digest["id"], "{page}");
    assert_eq!(page["report"]["files"]["written"], 6, "{page}");

    // the timeline of a batch
    let (status, line) = ask(
        "GET",
        &format!("/api/timeline/batch/{}", digest["id"]),
        None,
        reader,
    );
    assert_eq!(status, 200, "{line}");
    let kinds: Vec<&str> = line["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    for k in ["started", "finished", "pseudonymised", "classified"] {
        assert!(kinds.contains(&k), "{k} missing: {line}");
    }
    let (status, _) = ask("GET", "/api/timeline/batch/999999", None, reader);
    assert_eq!(status, 404);

    // the sources door: the pseudonymise step on the digest, the rates
    // (2026-11-12: the door answers the counts it kept at once and says
    // `counting` while it counts again what the chain moved; the counts
    // read here are the settled ones)
    let (mut status, mut sources) = ask("GET", "/api/sources", None, reader);
    for _ in 0..400 {
        if sources["counting"] != true {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        (status, sources) = ask("GET", "/api/sources", None, reader);
    }
    assert_eq!(status, 200, "{sources}");
    assert_ne!(sources["counting"], true, "{sources}");
    let source = sources["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "ds")
        .unwrap();
    let recent = &source["digests"]["recent"][0];
    assert_eq!(recent["name"], "chain-1", "{sources}");
    assert_eq!(recent["pseudonymised"]["files"], 6, "{sources}");
    assert_eq!(recent["pseudonymised"]["changed"], 6, "{sources}");
    assert_eq!(recent["pseudonymised"]["job"], first, "{sources}");
    // record 26 §14: the jobs of the thread by stage, the whole way from
    // the pseudonymise step to the runs that sorted the stacks
    assert_eq!(recent["chain"]["pseudonymize"], first, "{sources}");
    assert_eq!(recent["chain"]["digest"], ids[1], "{sources}");
    assert_eq!(
        recent["chain"]["classify"],
        serde_json::json!([ids[3]]),
        "{sources}"
    );
    assert_eq!(
        source["digests"]["count"], 1,
        "a pseudonymise step is not a digest: {sources}"
    );
    // record 26 §14: a rate says what it was measured over, so that a page
    // can say what the number is worth
    for step in ["pseudonymize", "digest"] {
        let rate = &sources["rates"][step];
        assert!(rate["files_per_s"].as_f64().is_some(), "{step}: {sources}");
        assert_eq!(rate["files"], 6, "{step}: {sources}");
    }

    // the jobs read as queued (lab 26, defect 19): the command line the
    // door located, what ran beside it, and the queue's worker left out
    // of the list unless asked for
    let (_, shown) = ask("GET", &format!("/api/jobs/{first}"), None, ops);
    assert_eq!(shown["args"]["queued"][0], "pseudonymize", "{shown}");
    assert_eq!(shown["args"]["queued"][2], "--name", "{shown}");
    assert!(
        shown["args"]["argv"][0].as_str().unwrap().ends_with("nils"),
        "what ran: {shown}"
    );
    assert_eq!(job["args"]["queued"][0], "classify", "{job}");
    let (_, open) = ask("GET", "/api/jobs", None, ops);
    assert!(
        !open["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|j| j["kind"] == "worker"),
        "{open}"
    );
    let (_, every) = ask("GET", "/api/jobs?all=1", None, ops);
    assert!(
        every["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|j| j["kind"] == "worker"),
        "{every}"
    );

    // a dry run at the door answers its report as the job's result (lab
    // 26, defect 17)
    let (status, queued) = ask(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["pseudonymize", "@ds", "--dry-run"]}"#),
        ops,
    );
    assert_eq!(status, 202, "{queued}");
    let dry = wait(queued["job"].as_i64().unwrap());
    assert_eq!(dry["state"], "done", "{dry}");
    assert_eq!(dry["result"]["dry_run"], true, "{dry}");
    assert_eq!(dry["result"]["files"]["seen"], 6, "{dry}");
    assert_eq!(dry["result"]["files"]["unchanged"], 6, "{dry}");

    // Wave 7a (2026-10-10): the pseudonymise run counted the dataset's
    // trees again when it ended, so the copy is counted with no probe, and
    // the dataset's step says it is done
    let source = &sources["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "ds")
        .unwrap()["dataset"];
    assert_eq!(source["trees"]["anon"]["files"], 6, "{sources}");
    let (status, summary) = ask("GET", "/api/datasets/ds/summary", None, reader);
    assert_eq!(status, 200, "{summary}");
    let step = summary["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["step"] == "pseudonymised")
        .unwrap_or_else(|| panic!("{summary}"));
    assert_eq!(step["state"], "done", "{step}");
    assert_eq!(step["files"], 6, "{step}");
    assert_eq!(step["waiting"], 0, "{step}");

    // a read that adds and changes nothing ends its chain: what it would
    // sort is sorted already, so the sort and the pick are not queued, and
    // the read says which steps it left and why
    let (status, queued) = ask(
        "POST",
        "/api/jobs",
        Some(
            r#"{"command": ["digest", "@ds", "--name", "chain-2"], "then": [["fingerprint"], ["classify"]]}"#,
        ),
        ops,
    );
    assert_eq!(status, 202, "{queued}");
    let second = queued["job"].as_i64().unwrap();
    let job = wait(second);
    assert_eq!(job["state"], "done", "{job}");
    let ended = marked(second, |j| j["result"]["chain_ended"].clone());
    assert_eq!(
        ended["skipped"],
        serde_json::json!([["fingerprint"], ["classify", "--pack-dir", packs()]]),
        "{ended}"
    );
    assert!(
        ended["why"].as_str().unwrap().contains("nothing new"),
        "{ended}"
    );
    let (_, again) = ask("GET", &format!("/api/jobs/{second}"), None, ops);
    assert_eq!(again["chain"]["after"], serde_json::Value::Null, "{again}");

    // a step the caller may not queue ends the chain, and the job says why
    let (status, queued) = ask(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["digest", "@ds", "--name", "chain-3"], "then": [["session"]]}"#),
        data,
    );
    assert_eq!(status, 202, "{queued}");
    let second = queued["job"].as_i64().unwrap();
    let job = wait(second);
    assert_eq!(job["state"], "done", "{job}");
    let stopped = marked(second, |j| j["result"]["chain_stopped"].clone());
    assert_eq!(stopped["step"], serde_json::json!(["session"]), "{job}");
    assert!(
        stopped["why"].as_str().unwrap().contains("pipelines:work"),
        "{stopped}"
    );
    let (_, again) = ask("GET", &format!("/api/jobs/{second}"), None, ops);
    assert_eq!(again["chain"]["after"], serde_json::Value::Null, "{again}");
    let (_, jobs) = ask("GET", "/api/jobs?all=1", None, ops);
    assert!(
        !jobs["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|j| j["chain"]["before"] == second),
        "nothing queued after the refused step: {jobs}"
    );

    while used.get() < LIMIT {
        ask("GET", "/api/capabilities", None, reader);
    }
    server.finish();
}

const LIST_OVERLAY: &str = r#"{
  "overlay": "site-lists", "version": "1.0.0", "pack": "mri",
  "scope": {"manufacturer": "SYNTHETIC"},
  "lists": {"technique.TSE": {"add": ["zzmedel"]}},
  "cases": [{"name": "the site's own turbo word",
             "stack": {"text_series_description": "zzmedel"},
             "axes": {"technique": "TSE"}}]
}"#;

/// Record 26, decision 12 (pack contract 5): a word added to an axis
/// value's list through an overlay moves a verdict in a rehearsal and after
/// adoption exactly as a bucket's does, the packs door then names the
/// site's term on that list, the overlay commands print and export it, and
/// the exported document loads on the command line.
#[test]
fn a_list_on_an_axis_value_rehearses_adopts_and_is_named_on_the_pack() {
    let home = knob_registry();
    let server = Server::start(
        &home,
        8,
        &[
            "--auth",
            "token",
            "--token",
            "a-reviewer-token-of-len=rev@lab:reviewer",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
        &[],
    );
    let reviewer = Some("a-reviewer-token-of-len");
    let ops = Some("an-operator-token-of-len");

    // 1: the rehearsal moves the one stack that carries the word, from the
    // technique the pack's own words decided to the one the site's word does
    let body = format!(r#"{{"overlay": {LIST_OVERLAY}, "scope": "batch:1", "sample": 100}}"#);
    let (status, tried) = server.request("POST", "/api/classify/try", Some(&body), reviewer);
    assert_eq!(status, 200, "{tried}");
    assert_eq!(tried["cases"]["passed"], 1, "{tried}");
    assert_eq!(tried["cases"]["failed"], 0, "{tried}");
    let moves = tried["moves"].as_array().unwrap();
    assert!(
        moves
            .iter()
            .any(|m| m["axis"] == "technique" && m["to"] == "TSE" && m["stacks"] == 1),
        "the site's word moves technique: {tried}"
    );
    // 2: a list an overlay names that the pack cannot reach is refused with why
    let bad = LIST_OVERLAY.replace("technique.TSE", "provenance.RawRecon");
    let body = format!(r#"{{"overlay": {bad}, "scope": "batch:1"}}"#);
    let (status, refused) = server.request("POST", "/api/classify/try", Some(&body), reviewer);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused
            .to_string()
            .contains("no word of the pack's reaches RawRecon on provenance"),
        "{refused}"
    );
    // 3-4: proposed with its rehearsal, adopted by an operator
    let body = format!(
        r#"{{"name": "site lists", "overlay": {LIST_OVERLAY}, "scope": "batch:1", "why": "the site's turbo word"}}"#
    );
    let (status, proposed) = server.request("POST", "/api/overlays", Some(&body), reviewer);
    assert_eq!(status, 201, "{proposed}");
    let id = proposed["overlay"]["id"].as_i64().unwrap();
    assert_eq!(
        proposed["overlay"]["document"]["lists"]["technique.TSE"]["add"],
        serde_json::json!(["zzmedel"]),
        "{proposed}"
    );
    let (status, adopted) = server.request("POST", &format!("/api/overlays/{id}/adopt"), None, ops);
    assert_eq!(status, 202, "{adopted}");
    let adopt_job = adopted["job"].as_i64().unwrap();
    let kept = format!("proposal:{}", adopted["proposal"].as_i64().unwrap());
    // 5: the packs door names the site's term on the list, on the value and
    // per list, and the overlay it came from
    let (status, pack) = server.request("GET", "/api/packs/mri", None, reviewer);
    assert_eq!(status, 200, "{pack}");
    assert_eq!(
        pack["site"]["technique.TSE"]["add"],
        serde_json::json!(["zzmedel"]),
        "{}",
        pack["site"]
    );
    assert_eq!(
        pack["site"]["technique.TSE"]["overlays"],
        serde_json::json!([id])
    );
    let tse = pack["axes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["axis"] == "technique")
        .and_then(|a| a["values"].as_array())
        .unwrap()
        .iter()
        .find(|v| v["name"] == "TSE")
        .cloned()
        .unwrap();
    assert_eq!(tse["site"]["add"], serde_json::json!(["zzmedel"]), "{tse}");
    assert_eq!(
        tse["keywords"][0], "tse",
        "the pack's own words are the pack's, unamended on disk: {tse}"
    );
    assert_eq!(pack["adopted"][0]["id"], id, "{}", pack["adopted"]);
    // 6-8: the overlay row keeps the document; the signals by value after
    // the rehearsal are unchanged, since a rehearsal writes nothing
    let (status, row) = server.request("GET", &format!("/api/overlays/{id}"), None, reviewer);
    assert_eq!(status, 200, "{row}");
    assert_eq!(
        row["document"]["lists"]["technique.TSE"]["add"][0], "zzmedel",
        "{row}"
    );
    let (status, signals) =
        server.request("GET", "/api/classify/signals?scope=batch:1", None, reviewer);
    assert_eq!(status, 200, "{signals}");
    assert!(
        signals["by_value"]["technique"]["TSE"].is_null(),
        "{signals}"
    );
    let (status, doc) = server.request("GET", "/api/overlays", None, reviewer);
    assert_eq!(status, 200, "{doc}");
    server.finish();

    // the worker runs the reclassify under the adopted overlay, and the
    // stack citing the site's word is TSE now, the other unchanged
    run(&home, &["jobs", "work", "--once"], None);
    let job = run(
        &home,
        &["jobs", "show", &adopt_job.to_string(), "--json"],
        None,
    );
    let job: serde_json::Value = serde_json::from_str(&job).unwrap();
    assert_eq!(job["state"], "done", "{job}");
    let explained: Vec<serde_json::Value> = [1, 2]
        .iter()
        .map(|id| {
            let text = run(&home, &["explain", &id.to_string(), "--json"], None);
            serde_json::from_str(&text).unwrap()
        })
        .collect();
    let technique_of = |doc: &serde_json::Value| -> String {
        doc["axes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["axis"] == "technique")
            .and_then(|a| a["value"].as_str())
            .unwrap_or("")
            .to_string()
    };
    let cites = |doc: &serde_json::Value| {
        doc["axes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["axis"] == "technique")
            .flat_map(|a| a["evidence"].as_array().cloned().unwrap_or_default())
            .any(|e| e["matched"] == "zzmedel")
    };
    let moved = explained
        .iter()
        .find(|d| cites(d))
        .expect("one stack cites the site's word");
    let still = explained
        .iter()
        .find(|d| !cites(d))
        .expect("and one does not");
    assert_eq!(technique_of(moved), "TSE", "{moved}");
    assert_eq!(moved["overlay"], kept.as_str(), "{moved}");
    assert_ne!(technique_of(still), "TSE", "{still}");
    assert_eq!(still["overlay"], kept.as_str(), "{still}");

    // `nils overlay show` prints the list, and the export loads on the
    // command line as `nils classify --overlay` loads it
    let shown = run(&home, &["overlay", "show", &id.to_string()], None);
    assert!(shown.contains("list technique.TSE: +zzmedel"), "{shown}");
    let out = TempDir::new("overlay-export");
    let wrote = run(
        &home,
        &[
            "overlay",
            "export",
            &id.to_string(),
            "--to",
            out.path().to_str().unwrap(),
        ],
        None,
    );
    assert!(wrote.contains("site-lists-1.0.0.overlay.json"), "{wrote}");
    let file = out.path().join("site-lists-1.0.0.overlay.json");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("\"lists\""), "{text}");
    let pack = run(
        &home,
        &[
            "pack",
            "show",
            "mri",
            "--json",
            "--overlay",
            file.to_str().unwrap(),
            "--pack-dir",
            packs().to_str().unwrap(),
        ],
        None,
    );
    let pack: serde_json::Value = serde_json::from_str(&pack).unwrap();
    assert_eq!(pack["overlay"], "site-lists@1.0.0", "{}", pack["overlay"]);
    let tse = pack["axes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["axis"] == "technique")
        .and_then(|a| a["values"].as_array())
        .unwrap()
        .iter()
        .find(|v| v["name"] == "TSE")
        .cloned()
        .unwrap();
    assert!(
        tse["keywords"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k == "zzmedel"),
        "loaded under the overlay, the value carries the site's word: {tse}"
    );
    let classified = run(
        &home,
        &[
            "classify",
            "--overlay",
            file.to_str().unwrap(),
            "--pack-dir",
            packs().to_str().unwrap(),
            "--json",
        ],
        None,
    );
    let classified: serde_json::Value = serde_json::from_str(&classified).unwrap();
    assert_eq!(classified["pack"], common::shipped_mri_id(), "{classified}");
}

/// Record 42 S1: the author of a decision is the verified actor, never the
/// body. An agent's token that says `person` in the body, or in the header,
/// is refused; a body that disagrees with the header is refused; an older
/// client whose body agrees with its header, or says nothing, still works;
/// and a decision names who put it in force.
#[test]
fn the_author_of_a_decision_is_the_verified_actor_never_the_body() {
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/oidc");
    let jwks = fixtures.join("jwks.json");
    let key = EncodingKey::from_rsa_pem(&std::fs::read(fixtures.join("signing-key.pem")).unwrap())
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let token = |act: Option<&str>| -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("test-2026".to_string());
        let mut claims = serde_json::json!({
            "iss": "https://id.example.org/application/o/nils/",
            "aud": "nils",
            "sub": "bo",
            "exp": now + 600,
            "iat": now,
            "groups": ["neuro-reviewers"],
        });
        if let Some(a) = act {
            claims["act"] = serde_json::json!({ "sub": a });
        }
        encode(&header, &claims, &key).unwrap()
    };
    let person = token(None);
    let agent = token(Some("nils-assistant"));
    let home = registry();
    let server = Server::start(
        &home,
        10,
        &[
            "--auth",
            "oidc",
            "--oidc-issuer",
            "https://id.example.org/application/o/nils/",
            "--oidc-audience",
            "nils",
            "--oidc-jwks",
            jwks.to_str().unwrap(),
            "--role",
            "neuro-reviewers=reviewer",
        ],
        &[],
    );
    let (status, listed) = server.request("GET", "/api/review?status=open", None, Some(&person));
    assert_eq!(status, 200, "{listed}");
    let groups: Vec<serde_json::Value> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["scope"] == "group")
        .cloned()
        .collect();
    let base = groups
        .iter()
        .find(|i| i["kind"] == "base:low_confidence")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let other = groups
        .iter()
        .find(|i| i["kind"] != "base:low_confidence")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let apply = format!("/api/review/{base}/apply");
    let (a, b) = {
        let mut store =
            nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap();
        let rows = store
            .query(
                &format!(
                    "SELECT stack_id FROM review_member WHERE item_id = {base} ORDER BY stack_id"
                ),
                &[],
            )
            .unwrap();
        (rows[0].int(0).unwrap(), rows[1].int(0).unwrap())
    };

    // An agent's token that says person in the body is refused, 403, and
    // nothing is written.
    let (status, doc) = server.request(
        "POST",
        &apply,
        Some(&format!(
            r#"{{"member": {a}, "value": "T2w", "author_kind": "person"}}"#
        )),
        Some(&agent),
    );
    assert_eq!(status, 403, "{doc}");
    assert!(
        doc["error"].as_str().unwrap().contains("acts as an agent"),
        "{doc}"
    );
    // Nor can its header make it a person.
    let (status, doc) = server.request_with(
        "POST",
        &apply,
        Some(&format!(r#"{{"member": {a}, "value": "T2w"}}"#)),
        Some(&agent),
        &[("X-Nils-Actor", r#"{"kind": "person"}"#)],
    );
    assert_eq!(status, 403, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap()
            .contains("cannot make it a person"),
        "{doc}"
    );
    // A person's token acting through an agent: the body cannot say person.
    let (status, doc) = server.request_with(
        "POST",
        &apply,
        Some(&format!(
            r#"{{"member": {a}, "value": "T2w", "author_kind": "person"}}"#
        )),
        Some(&person),
        &[("X-Nils-Actor", r#"{"kind": "agent", "name": "ask-help"}"#)],
    );
    assert_eq!(status, 403, "{doc}");
    // An older client whose body agrees with its header works as it did.
    let (status, doc) = server.request_with(
        "POST",
        &apply,
        Some(&format!(
            r#"{{"member": {a}, "value": "T2w", "author_kind": "agent"}}"#
        )),
        Some(&person),
        &[("X-Nils-Actor", r#"{"kind": "agent", "name": "ask-help"}"#)],
    );
    assert_eq!(status, 200, "{doc}");
    // A model's version from the body, with no model acting, is refused.
    let (status, doc) = server.request(
        "POST",
        &apply,
        Some(&format!(
            r#"{{"member": {b}, "value": "T2w", "model_version": "3"}}"#
        )),
        Some(&person),
    );
    assert_eq!(status, 403, "{doc}");
    // The agent's token saying nothing is recorded as the agent it is.
    let (status, doc) = server.request(
        "POST",
        &apply,
        Some(&format!(r#"{{"member": {b}, "value": "T2w"}}"#)),
        Some(&agent),
    );
    assert_eq!(status, 200, "{doc}");
    // A person stages, then commits: the committer is on the row.
    let (status, staged) = server.request(
        "POST",
        &format!("/api/review/{other}/apply"),
        Some(r#"{"value": "x", "stage": true}"#),
        Some(&person),
    );
    assert_eq!(status, 200, "{staged}");
    let staged = staged["decision"].as_i64().unwrap();
    let (status, doc) = server.request(
        "POST",
        &format!("/api/decisions/{staged}/commit"),
        Some(r#"{"anyway": true}"#),
        Some(&person),
    );
    assert_eq!(status, 200, "{doc}");
    // the agent does not withdraw the person's decision in force
    let (status, doc) = server.request(
        "POST",
        &format!("/api/decisions/{staged}/withdraw"),
        None,
        Some(&agent),
    );
    assert_eq!(status, 403, "{doc}");
    server.finish();

    let mut store = nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap();
    let rows = store
        .query(
            "SELECT ref, author_kind, actor, committed_by, actor_detail, staged_at IS NOT NULL \
             FROM decision ORDER BY id",
            &[],
        )
        .unwrap();
    assert_eq!(rows.len(), 3, "three decisions and no more");
    let detail =
        |i: usize| -> serde_json::Value { serde_json::from_str(rows[i].text(4).unwrap()).unwrap() };
    assert_eq!(rows[0].text(0).unwrap(), a.to_string());
    assert_eq!(rows[0].text(1).unwrap(), "agent");
    assert_eq!(rows[0].text(2).unwrap(), "bo@id.example.org");
    // an agent's answer is staged, whatever the body asked (R6)
    assert_eq!(rows[0].opt_text(3).unwrap(), None, "not committed");
    assert_eq!(rows[0].int(5).unwrap(), 1, "staged");
    assert_eq!(detail(0)["name"], "ask-help");
    assert_eq!(rows[1].text(0).unwrap(), b.to_string());
    assert_eq!(rows[1].text(1).unwrap(), "agent", "never a person");
    assert_eq!(rows[1].int(5).unwrap(), 1, "staged");
    assert_eq!(detail(1)["name"], "nils-assistant");
    assert_eq!(rows[2].text(1).unwrap(), "person");
    assert_eq!(rows[2].int(5).unwrap(), 1, "staged");
    assert_eq!(
        rows[2].text(3).unwrap(),
        "bo@id.example.org",
        "the person who committed it"
    );
}

/// Record 42 S2, through the doors: the model registry under its own
/// grants, a promotion refused before a check admits the model, a model's
/// answer refused for a model that is unknown or not admitted, staged for an
/// admitted one and answered with the model, and put in force by a person
/// and never by the agent that ran the model.
#[test]
fn the_model_doors_register_admit_promote_and_a_model_answers_through_apply() {
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/oidc");
    let jwks = fixtures.join("jwks.json");
    let key = EncodingKey::from_rsa_pem(&std::fs::read(fixtures.join("signing-key.pem")).unwrap())
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let token = |sub: &str, group: &str, act: Option<serde_json::Value>| -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("test-2026".to_string());
        let mut claims = serde_json::json!({
            "iss": "https://id.example.org/application/o/nils/",
            "aud": "nils",
            "sub": sub,
            "exp": now + 600,
            "iat": now,
            "groups": [group],
        });
        if let Some(a) = act {
            claims["act"] = a;
        }
        encode(&header, &claims, &key).unwrap()
    };
    let encoder = format!("sha256:{}", "e".repeat(64));
    let digest = format!("sha256:{}", "d".repeat(64));
    let stranger_digest = format!("sha256:{}", "f".repeat(64));
    let reviewer = token("bo", "neuro-reviewers", None);
    let operator = token("cy", "neuro-ops", None);
    // The issuer binds the model the pipeline runs into the token's act
    // claim; the header can name it, never another.
    let pipeline = token(
        "cy",
        "neuro-ops",
        Some(serde_json::json!({"sub": "bodypart-pipeline", "model": digest})),
    );
    let stranger = token(
        "cy",
        "neuro-ops",
        Some(serde_json::json!({"sub": "bodypart-pipeline", "model": stranger_digest})),
    );
    let bare_agent = token(
        "cy",
        "neuro-ops",
        Some(serde_json::json!({"sub": "bodypart-pipeline"})),
    );
    let home = registry();
    let server = Server::start(
        &home,
        18,
        &[
            "--auth",
            "oidc",
            "--oidc-issuer",
            "https://id.example.org/application/o/nils/",
            "--oidc-audience",
            "nils",
            "--oidc-jwks",
            jwks.to_str().unwrap(),
            "--role",
            "neuro-reviewers=reviewer",
            "--role",
            "neuro-ops=operator",
        ],
        &[],
    );
    // The question a model will answer.
    let (status, listed) = server.request("GET", "/api/review?status=open", None, Some(&reviewer));
    assert_eq!(status, 200, "{listed}");
    let asked = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| {
            i["kind"]
                .as_str()
                .unwrap_or("")
                .ends_with(":low_confidence")
                && i["evidence"]["value"].is_string()
        })
        .unwrap()
        .clone();
    let item = asked["id"].as_i64().unwrap();
    let axis = asked["evidence"]["axis"].as_str().unwrap();
    let value = asked["evidence"]["value"].as_str().unwrap();
    let head = serde_json::json!({
        "name": "a-head", "version": "1", "kind": "head", "digest": digest,
        "task": format!("axis:{axis}"), "encoder": {"digest": encoder},
    })
    .to_string();

    // models:work registers; a reviewer holds models:see only.
    let (status, doc) = server.request("POST", "/api/models", Some(&head), Some(&reviewer));
    assert_eq!(status, 403, "{doc}");
    assert!(
        doc["error"].as_str().unwrap().contains("models:work"),
        "{doc}"
    );
    let (status, enc) = server.request(
        "POST",
        "/api/models",
        Some(
            &serde_json::json!({"name": "an-encoder", "version": "1", "kind": "encoder", "digest": encoder, "task": "embed:image"})
                .to_string(),
        ),
        Some(&operator),
    );
    assert_eq!(status, 200, "{enc}");
    let (status, model) = server.request("POST", "/api/models", Some(&head), Some(&operator));
    assert_eq!(status, 200, "{model}");
    assert_eq!(model["encoder_model_id"], enc["id"], "{model}");
    let id = model["id"].as_i64().unwrap();
    // promotion before admission is refused
    let (status, doc) = server.request(
        "POST",
        &format!("/api/models/{id}/promote"),
        None,
        Some(&operator),
    );
    assert_eq!(status, 409, "{doc}");
    let (status, doc) = server.request("GET", "/api/models", None, Some(&reviewer));
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["count"], 2, "{doc}");

    // A model's answer, from the agent that ran it: refused while the model
    // is not admitted, and for a model nobody registered.
    let apply = format!("/api/review/{item}/apply");
    let body = serde_json::json!({ "value": value }).to_string();
    let as_model = |m: &str| serde_json::json!({ "kind": "model", "model": m }).to_string();
    let (status, doc) = server.request_with(
        "POST",
        &apply,
        Some(&body),
        Some(&pipeline),
        &[("X-Nils-Actor", &as_model(&digest))],
    );
    assert_eq!(status, 409, "{doc}");
    assert!(
        doc["error"].as_str().unwrap().contains("registered"),
        "{doc}"
    );
    let check = r#"{"suite": "heldout", "passed": true, "checks": [{"name": "accuracy", "passed": true, "value": 0.97, "threshold": 0.9}]}"#;
    let (status, doc) = server.request(
        "POST",
        &format!("/api/models/{id}/admit"),
        Some(check),
        Some(&operator),
    );
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["state"], "admitted", "{doc}");
    let (status, doc) = server.request_with(
        "POST",
        &apply,
        Some(&body),
        Some(&stranger),
        &[("X-Nils-Actor", &as_model(&stranger_digest))],
    );
    assert_eq!(status, 404, "{doc}");
    // The header cannot name a model the token does not carry, even the
    // same one by another name, nor a name the token does not prove, and
    // an agent's token that carries no model cannot act as one.
    for (token, actor, says) in [
        (&pipeline, as_model("a-head@1"), "the token carries"),
        (
            &pipeline,
            serde_json::json!({"kind": "model", "model": digest, "name": "someone-else"})
                .to_string(),
            "acts as bodypart-pipeline",
        ),
        (&bare_agent, as_model(&digest), "carries no model"),
    ] {
        let (status, doc) = server.request_with(
            "POST",
            &apply,
            Some(&body),
            Some(token),
            &[("X-Nils-Actor", &actor)],
        );
        assert_eq!(status, 403, "{actor}: {doc}");
        assert!(
            doc["error"].as_str().unwrap().contains(says),
            "{actor}: {doc}"
        );
    }
    // Admitted, it answers: staged, with the model named; the header may
    // leave the model to the token.
    let (status, applied) = server.request_with(
        "POST",
        &apply,
        Some(&body),
        Some(&pipeline),
        &[("X-Nils-Actor", r#"{"kind": "model"}"#)],
    );
    assert_eq!(status, 200, "{applied}");
    assert_eq!(applied["staged"], true, "{applied}");
    assert_eq!(applied["model"]["digest"], digest.as_str(), "{applied}");
    let decision = applied["decision"].as_i64().unwrap();
    // The agent does not put it in force; a person does.
    let commit = format!("/api/decisions/{decision}/commit");
    let (status, doc) = server.request("POST", &commit, None, Some(&pipeline));
    assert_eq!(status, 409, "{doc}");
    assert!(doc["error"].as_str().unwrap().contains("R6"), "{doc}");
    // Nor by a filter that takes it: the commit by filter holds the same
    // rule, and commits nothing when it refuses.
    let (status, doc) = server.request(
        "POST",
        "/api/decisions/commit",
        Some(r#"{"min_confidence": 0}"#),
        Some(&pipeline),
    );
    assert_eq!(status, 409, "{doc}");
    assert!(doc["error"].as_str().unwrap().contains("R6"), "{doc}");
    let (status, doc) = server.request("POST", &commit, None, Some(&operator));
    assert_eq!(status, 200, "{doc}");
    // promoted now, and the card and every transition read back
    let (status, doc) = server.request(
        "POST",
        &format!("/api/models/{id}/promote"),
        Some(r#"{"why": "it passed"}"#),
        Some(&operator),
    );
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["retired"], serde_json::Value::Null, "{doc}");
    assert_eq!(doc["retired_models"], serde_json::json!([]), "{doc}");
    let (status, doc) = server.request("GET", &format!("/api/models/{id}"), None, Some(&reviewer));
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["state"], "promoted", "{doc}");
    let transitions: Vec<&str> = doc["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["transition"].as_str().unwrap())
        .collect();
    assert_eq!(transitions, ["registered", "admitted", "promoted"], "{doc}");
    server.finish();

    let mut store = nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap();
    let row = &store
        .query(
            &format!(
                "SELECT author_kind, model_id, author_version, committed_by, actor FROM decision WHERE id = {decision}"
            ),
            &[],
        )
        .unwrap()[0];
    assert_eq!(row.text(0).unwrap(), "model");
    assert_eq!(row.int(1).unwrap(), id);
    assert_eq!(row.text(2).unwrap(), "1", "the registered model's version");
    assert_eq!(row.text(3).unwrap(), "cy@id.example.org");
    assert_eq!(row.text(4).unwrap(), "cy@id.example.org");
    let acts: Vec<String> = store
        .query(
            "SELECT action FROM audit WHERE action LIKE 'model.%' ORDER BY id",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.text(0).unwrap().to_string())
        .collect();
    assert_eq!(
        acts,
        [
            "model.register",
            "model.register",
            "model.admit",
            "model.promote"
        ]
    );
}

/// Record 42 S3 at the withdrawal as at the writing: a person's pick is a
/// person's to withdraw, so a call whose X-Nils-Actor names an agent or a
/// model is refused before anything is read.
#[test]
fn only_a_person_withdraws_a_person_s_pick() {
    let home = registry();
    let server = Server::start(&home, 2, &[], &[]);
    for actor in [
        r#"{"kind": "agent", "name": "helper"}"#,
        r#"{"kind": "model", "model": "1"}"#,
    ] {
        let (status, doc) = server.request_with(
            "POST",
            "/api/picks/1/withdraw",
            Some(r#"{"why": "not mine"}"#),
            None,
            &[("X-Nils-Actor", actor)],
        );
        assert_eq!(status, 403, "{actor}: {doc}");
        assert!(doc["error"].as_str().unwrap().contains("a person"), "{doc}");
    }
    server.finish();
}

/// Wave 7a (record 55 H2): a dataset's scans a page at a time, read from the
/// registry and never through a cohort. Keyset paged by stack id; below
/// detail quasi the subject's code, the day and a date label come back as
/// their shapes (K7), the ids and the series description as they are; a
/// sealed stack is never listed; an identified dataset nothing has read
/// lists nothing, and is no error.
#[test]
fn a_dataset_lists_its_scans_a_page_at_a_time_shaped_below_quasi() {
    scans_sweep(None);
}

/// The same on Postgres, where the dates are cast to text and the keyset is
/// a row comparison.
#[test]
fn a_dataset_lists_its_scans_on_postgres_too() {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
        return;
    };
    scans_sweep(Some(&dsn));
    scans_store(Some(&dsn))
        .batch(&format!(
            "DROP SCHEMA IF EXISTS {SCANS_SCHEMA} CASCADE; DROP SCHEMA IF EXISTS {SCANS_SCHEMA}_linkage CASCADE"
        ))
        .unwrap();
}

const SCANS_SCHEMA: &str = "nils_scans_door";

fn scans_store(dsn: Option<&str>) -> nils_registry::Store {
    match dsn {
        Some(dsn) => nils_registry::Store::connect_postgres(dsn, SCANS_SCHEMA).unwrap(),
        None => unreachable!(),
    }
}

fn scans_sweep(dsn: Option<&str>) {
    let home = TempDir::new("scans-home");
    let dir = TempDir::new("scans-src");
    let only_originals = TempDir::new("scans-originals");
    for (patient, study, date, series) in [
        ("P1", "1.2.3.A", "20260102", "t1 mprage"),
        ("P1", "1.2.3.B", "20260305", "flair"),
        ("P2", "1.2.3.C", "20260407", "dwi"),
    ] {
        let sop = format!("{study}.1.1");
        let mut e = synth::minimal_mr(study, &format!("{study}.1"), &sop);
        e.push(synth::text(tags::PATIENT_ID, VR::LO, patient));
        e.push(synth::text(tags::STUDY_DATE, VR::DA, date));
        e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, series));
        // a dataset is read from its structure: its anonymised tree
        dir.file(
            &format!("derivatives/dcm-anon/{study}/{sop}"),
            &synth::part10(&MetaFields::mr(&sop), &e, true),
        );
    }
    let e = synth::minimal_mr("1.2.3.Z", "1.2.3.Z.1", "1.2.3.Z.1.1");
    only_originals.file(
        "derivatives/dcm-original/sub-1/a.dcm",
        &synth::part10(&MetaFields::mr("1.2.3.Z.1.1"), &e, true),
    );
    let tree = dir.path().to_str().unwrap();
    run(&home, &["key", "add", "k"], Some("a serve test key\n"));
    match dsn {
        Some(dsn) => {
            scans_store(Some(dsn))
                .batch(&format!(
                    "DROP SCHEMA IF EXISTS {SCANS_SCHEMA} CASCADE; DROP SCHEMA IF EXISTS {SCANS_SCHEMA}_linkage CASCADE"
                ))
                .unwrap();
            run(
                &home,
                &[
                    "init",
                    "--backend",
                    "postgres",
                    "--dsn",
                    dsn,
                    "--schema",
                    SCANS_SCHEMA,
                    "--key",
                    "k",
                ],
                None,
            );
        }
        None => {
            run(&home, &["init", "--key", "k"], None);
        }
    }
    let open = || match dsn {
        Some(_) => scans_store(dsn),
        None => nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap(),
    };
    run(
        &home,
        &[
            "place",
            "add",
            "incoming",
            tree,
            "--role",
            "source",
            "--patient-id",
            "id-type:patient-id",
            "--subjects",
            "map",
        ],
        None,
    );
    let map = home.file(
        "map.csv",
        b"PatientID,subject_code\nP1,mapped-0001\nP2,mapped-0002\n",
    );
    run(
        &home,
        &[
            "linkage",
            "import",
            map.to_str().unwrap(),
            "--id-column",
            "PatientID",
            "--code-column",
            "subject_code",
        ],
        None,
    );
    run(
        &home,
        &[
            "place",
            "add",
            "identified",
            only_originals.path().to_str().unwrap(),
            "--role",
            "source",
            "--identity",
            &common::patient_id_rule(&home),
        ],
        None,
    );
    run(
        &home,
        &["digest", "--name", "first", "--no-private", "@incoming"],
        None,
    );
    run(&home, &["fingerprint"], None);
    run(&home, &["session", "rebuild"], None);
    let stacks: Vec<i64> = {
        let mut store = open();
        let stack = store.qualified("stack");
        store
            .query(&format!("SELECT id FROM {stack} ORDER BY id"), &[])
            .unwrap()
            .iter()
            .map(|r| r.int(0).unwrap())
            .collect()
    };
    assert_eq!(stacks.len(), 3, "{stacks:?}");

    const LIMIT: usize = 13;
    let used = std::cell::Cell::new(0usize);
    let server = Server::start(
        &home,
        LIMIT,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "a-reviewer-token-of-len=rev@lab:reader,reviewer",
            "--token",
            "a-places-token-of-length=pl@lab:places:see",
        ],
        &[],
    );
    let reader = Some("a-reader-token-of-length");
    let reviewer = Some("a-reviewer-token-of-len");
    let places_only = Some("a-places-token-of-length");
    let ask = |path: &str, token: Option<&str>| {
        used.set(used.get() + 1);
        server.request("GET", path, None, token)
    };

    // at detail quasi every value as it is, sorted by code, then day
    let (status, doc) = ask("/api/datasets/incoming/scans", reviewer);
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["dataset"], "incoming", "{doc}");
    assert_eq!(doc["detail"], "quasi", "{doc}");
    assert_eq!(doc["total"], 3, "{doc}");
    assert_eq!(doc["count"], 3, "{doc}");
    assert_eq!(doc["next"], serde_json::Value::Null, "{doc}");
    let scans = doc["scans"].as_array().unwrap();
    let mut listed: Vec<i64> = scans.iter().map(|s| s["stack"].as_i64().unwrap()).collect();
    listed.sort();
    assert_eq!(listed, stacks, "{doc}");
    let first = &scans[0];
    for key in [
        "stack",
        "subject",
        "session",
        "series_description",
        "orientation",
        "images",
        "day",
    ] {
        assert!(first.get(key).is_some(), "{key}: {doc}");
    }
    let days: Vec<&str> = scans.iter().map(|s| s["day"].as_str().unwrap()).collect();
    let codes: Vec<&str> = scans
        .iter()
        .map(|s| s["subject"]["code"].as_str().unwrap())
        .collect();
    assert!(codes.windows(2).all(|w| w[0] <= w[1]), "{doc}");
    assert!(days.contains(&"2026-01-02"), "{doc}");
    assert_eq!(first["images"], 1, "{doc}");
    let one = scans.iter().find(|s| s["day"] == "2026-03-05").unwrap();
    assert_eq!(one["series_description"], "flair", "{doc}");
    assert!(one["session"]["id"].as_i64().is_some(), "{doc}");
    assert_eq!(one["session"]["label"], "20260305", "{doc}");
    let quasi_codes: Vec<String> = codes.iter().map(|c| c.to_string()).collect();

    // the dataset view (2026-10-09): each scan's names, datatype, folder,
    // axes and series number, from its own decided axes
    let by_series = |d: &serde_json::Value, series: &str| -> i64 {
        d["scans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["series_description"] == series)
            .unwrap()["stack"]
            .as_i64()
            .unwrap()
    };
    {
        let mut store = open();
        let axis = store.qualified("classification_axis");
        let t1 = by_series(&doc, "t1 mprage");
        let flair = by_series(&doc, "flair");
        for (stack, name, value) in [
            (t1, "directory_type", "anat"),
            (t1, "base", "T1w"),
            (t1, "technique", "MPRAGE"),
            (flair, "directory_type", "anat"),
            (flair, "base", "T2w"),
            (flair, "modifier", "FLAIR"),
            (flair, "disposition", "scout"),
        ] {
            store
                .execute(
                    &format!(
                        "INSERT INTO {axis} (stack_id, axis, value, confidence, tier) \
                         VALUES ({stack}, '{name}', '{value}', 1.0, 'rule')"
                    ),
                    &[],
                )
                .unwrap();
        }
    }
    let (status, named) = ask("/api/datasets/incoming/scans", reviewer);
    assert_eq!(status, 200, "{named}");
    let scan = |series: &str| -> serde_json::Value {
        named["scans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["series_description"] == series)
            .unwrap()
            .clone()
    };
    let t1 = scan("t1 mprage");
    assert_eq!(t1["datatype"], "anat", "{named}");
    assert_eq!(t1["folder"], "anat", "{named}");
    let name = t1["name"].as_str().unwrap();
    assert!(name.contains("T1w") && name.contains("MPRAGE"), "{named}");
    let bids = t1["bids"].as_str().unwrap();
    assert!(bids.ends_with("_T1w") && bids.contains("MPRAGE"), "{named}");
    assert!(!bids.contains("sub-") && !bids.contains("ses-"), "{named}");
    assert_eq!(t1["axes"]["base"], "T1w", "{named}");
    assert!(t1.get("series_number").is_some(), "{named}");
    // the open questions come without pictures too
    assert!(t1["questions"].is_array(), "{named}");
    // a scout never takes a BIDS name and is shown under other
    let scout = scan("flair");
    assert_eq!(scout["datatype"], "other", "{named}");
    assert_eq!(scout["bids"], serde_json::Value::Null, "{named}");
    assert!(scout["name"].as_str().unwrap().contains("FLAIR"), "{named}");
    // nothing decided: a name all the same, and other
    let bare = scan("dwi");
    assert_eq!(bare["datatype"], "other", "{named}");
    assert_eq!(bare["bids"], serde_json::Value::Null, "{named}");
    assert_eq!(bare["axes"], serde_json::json!({}), "{named}");

    // at plain the code, the day and the date label are shapes; the ids and
    // the series description are not
    let (status, plain) = ask("/api/datasets/incoming/scans", reader);
    assert_eq!(status, 200, "{plain}");
    assert_eq!(plain["detail"], "plain", "{plain}");
    let text = plain.to_string();
    for code in &quasi_codes {
        assert!(!text.contains(code.as_str()), "{code} at plain: {plain}");
    }
    assert!(!text.contains("2026-"), "{plain}");
    assert!(!text.contains("20260305"), "{plain}");
    let one = plain["scans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["series_description"] == "flair")
        .unwrap();
    assert_eq!(one["day"], "9999-99-99", "{plain}");
    assert_eq!(one["session"]["label"], "99999999", "{plain}");
    assert!(one["subject"]["id"].as_i64().is_some(), "{plain}");
    // the same stacks in the same order, so a page reads the same either way
    let order = |d: &serde_json::Value| -> Vec<i64> {
        d["scans"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["stack"].as_i64().unwrap())
            .collect()
    };
    assert_eq!(order(&plain), order(&doc), "{plain}");

    // a page at a time, the cursor a stack id
    let (status, page) = ask("/api/datasets/incoming/scans?limit=2", reader);
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["count"], 2, "{page}");
    assert_eq!(page["total"], 3, "{page}");
    let next = page["next"].as_i64().unwrap();
    assert_eq!(next, order(&doc)[1], "{page}");
    let (status, rest) = ask(
        &format!("/api/datasets/incoming/scans?limit=2&after={next}"),
        reader,
    );
    assert_eq!(status, 200, "{rest}");
    assert_eq!(order(&rest), vec![order(&doc)[2]], "{rest}");
    assert_eq!(rest["next"], serde_json::Value::Null, "{rest}");

    // the limit and the cursor are checked
    let (status, refused) = ask("/api/datasets/incoming/scans?limit=0", reader);
    assert_eq!(status, 400, "{refused}");
    let (status, refused) = ask("/api/datasets/incoming/scans?after=x", reader);
    assert_eq!(status, 400, "{refused}");
    let (status, refused) = ask("/api/datasets/incoming/scans?after=999999", reader);
    assert_eq!(status, 400, "{refused}");
    // no such dataset, and the grant is data:see
    let (status, refused) = ask("/api/datasets/nowhere/scans", reader);
    assert_eq!(status, 404, "{refused}");
    let (status, refused) = ask("/api/datasets/incoming/scans", places_only);
    assert_eq!(status, 403, "{refused}");

    // an identified dataset nothing has read: an empty list, not an error
    let (status, empty) = ask("/api/datasets/identified/scans", reader);
    assert_eq!(status, 200, "{empty}");
    assert_eq!(empty["total"], 0, "{empty}");
    assert_eq!(empty["scans"], serde_json::json!([]), "{empty}");
    assert_eq!(empty["next"], serde_json::Value::Null, "{empty}");

    // a stack of a sample sealed now is never listed
    let sealed = order(&doc)[0];
    {
        let mut store = open();
        let [stack, series, sealed_stack] =
            ["stack", "series", "sealed_stack"].map(|t| store.qualified(t));
        let subject = store
            .query(
                &format!("SELECT se.subject_id FROM {stack} st JOIN {series} se ON se.id = st.series_id WHERE st.id = {sealed}"),
                &[],
            )
            .unwrap()[0]
            .int(0)
            .unwrap();
        store
            .execute(
                &format!(
                    "INSERT INTO {sealed_stack} (sample, stack_id, subject_id, sealed_by, sealed_at) \
                     VALUES ('s@1', {sealed}, {subject}, 'anna', '2026-10-09T10:00:00Z')"
                ),
                &[],
            )
            .unwrap();
    }
    let (status, after_seal) = ask("/api/datasets/incoming/scans", reviewer);
    assert_eq!(status, 200, "{after_seal}");
    assert_eq!(after_seal["total"], 2, "{after_seal}");
    assert!(!order(&after_seal).contains(&sealed), "{after_seal}");

    // the door is listed and has its policy row
    let (status, caps) = ask("/api/capabilities", reader);
    assert_eq!(status, 200, "{caps}");
    assert!(
        caps["doors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d == "GET /api/datasets/{name}/scans"),
        "{caps}"
    );
    assert!(
        caps["policy"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["door"] == "GET /api/datasets/{name}/scans" && p["grant"] == "data:see"),
        "{caps}"
    );
    assert_eq!(used.get(), LIMIT);
    server.finish();
}

/// A dataset whose anonymised tree, or whose own folder, is a symbolic link
/// lists its scans and counts its stacks: the digest keeps the tree's
/// resolved root, and the place is matched to it through its trees resolved
/// the same way.
#[test]
fn a_dataset_behind_a_symbolic_link_lists_its_scans() {
    let home = TempDir::new("symlink-home");
    let elsewhere = TempDir::new("symlink-anon");
    let linked_tree = TempDir::new("symlink-tree-ds");
    let real_ds = TempDir::new("symlink-real-ds");
    let links = TempDir::new("symlink-links");
    let write = |dir: &TempDir, rel: &str, study: &str, patient: &str| {
        let sop = format!("{study}.1.1");
        let mut e = synth::minimal_mr(study, &format!("{study}.1"), &sop);
        e.push(synth::text(tags::PATIENT_ID, VR::LO, patient));
        e.push(synth::text(tags::STUDY_DATE, VR::DA, "20260102"));
        e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, "t1 mprage"));
        dir.file(
            &format!("{rel}{study}/{sop}"),
            &synth::part10(&MetaFields::mr(&sop), &e, true),
        );
    };
    // one: derivatives/dcm-anon is a link to a tree elsewhere
    write(&elsewhere, "", "1.2.3.L", "P1");
    std::fs::create_dir_all(linked_tree.path().join("derivatives")).unwrap();
    std::os::unix::fs::symlink(
        elsewhere.path(),
        linked_tree.path().join("derivatives/dcm-anon"),
    )
    .unwrap();
    // two: the dataset's folder is itself a link
    write(&real_ds, "derivatives/dcm-anon/", "1.2.3.M", "P2");
    let linked_ds = links.path().join("ds-two");
    std::os::unix::fs::symlink(real_ds.path(), &linked_ds).unwrap();

    run(&home, &["key", "add", "k"], Some("a serve test key\n"));
    run(&home, &["init", "--key", "k"], None);
    let map = home.file(
        "map.csv",
        b"PatientID,subject_code\nP1,mapped-0001\nP2,mapped-0002\n",
    );
    for (name, path) in [
        ("one", linked_tree.path().to_str().unwrap()),
        ("two", linked_ds.to_str().unwrap()),
    ] {
        run(
            &home,
            &[
                "place",
                "add",
                name,
                path,
                "--role",
                "source",
                "--patient-id",
                "id-type:patient-id",
                "--subjects",
                "map",
            ],
            None,
        );
    }
    run(
        &home,
        &[
            "linkage",
            "import",
            map.to_str().unwrap(),
            "--id-column",
            "PatientID",
            "--code-column",
            "subject_code",
        ],
        None,
    );
    for name in ["one", "two"] {
        run(
            &home,
            &[
                "digest",
                "--name",
                &format!("d-{name}"),
                "--no-private",
                &format!("@{name}"),
            ],
            None,
        );
    }
    let server = Server::start(
        &home,
        3,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
        ],
        &[],
    );
    let reader = Some("a-reader-token-of-length");
    for name in ["one", "two"] {
        let (status, doc) =
            server.request("GET", &format!("/api/datasets/{name}/scans"), None, reader);
        assert_eq!(status, 200, "{doc}");
        assert_eq!(doc["total"], 1, "{name}: {doc}");
    }
    let (status, doc) = server.request("GET", "/api/sources", None, reader);
    assert_eq!(status, 200, "{doc}");
    for source in doc["sources"].as_array().unwrap() {
        assert_eq!(source["totals"]["stacks"], 1, "{doc}");
    }
    assert_eq!(doc["sources"].as_array().unwrap().len(), 2, "{doc}");
    server.finish();
}

/// Wave 7a, 2026-10-09: a dataset added through the places door while the
/// engine runs is read by its name at once, with no restart; its anonymised
/// tree, a symbolic link to where the files are, is looked into and found
/// to hold DICOM; and an anonymised dataset is not read until it says what
/// PatientID holds and how its subjects are found.
#[cfg(unix)]
#[test]
fn a_dataset_added_while_the_engine_runs_is_read_by_its_name() {
    let home = registry();
    let root = TempDir::new("live-root");
    let real = TempDir::new("live-real");
    for (i, sop) in ["1.2.3.L.1.1", "1.2.3.L.1.2"].iter().enumerate() {
        let e = synth::minimal_mr("1.2.3.L", "1.2.3.L.1", sop);
        // a file named as scanners name them, without `.dcm`
        real.file(
            &format!("sub-1/ses-1/IM{i:04}"),
            &synth::part10(&MetaFields::mr(sop), &e, true),
        );
    }
    std::fs::create_dir_all(root.path().join("study-big/derivatives")).unwrap();
    std::os::unix::fs::symlink(
        real.path(),
        root.path().join("study-big/derivatives/dcm-anon"),
    )
    .unwrap();
    std::fs::create_dir_all(root.path().join("study-two/derivatives")).unwrap();
    std::os::unix::fs::symlink(
        real.path(),
        root.path().join("study-two/derivatives/dcm-anon"),
    )
    .unwrap();
    // the engine is started knowing the root alone, as an install's unit
    // names the places it had then
    let server = Server::start(
        &home,
        12,
        &[
            "--auth",
            "token",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
            "--ingest-root",
            &format!("data-test={}", root.path().display()),
        ],
        &[],
    );
    let ops = Some("an-operator-token-of-len");
    let (status, added) = server.request(
        "POST",
        "/api/places",
        Some(
            &serde_json::json!({
                "name": "data-test",
                "role": "source",
                "path": root.path().display().to_string(),
                "guarantees": {"backup": null, "snapshots": false, "protected": false, "fast": false},
            })
            .to_string(),
        ),
        ops,
    );
    assert_eq!(status, 201, "{added}");
    // the look follows the link into the tree and finds DICOM there
    let (status, look) =
        server.request("GET", "/api/places/data-test/folders/study-big", None, ops);
    assert_eq!(status, 200, "{look}");
    assert_eq!(look["holds_dicom"], "yes", "{look}");
    assert_eq!(look["layout"]["state"], "anonymised", "{look}");
    assert_eq!(
        look["layout"]["settings"]["patient_id"]["required"], true,
        "{look}"
    );
    assert_eq!(
        look["layout"]["settings"]["subjects"]["required"], true,
        "{look}"
    );

    // an ID type the registry lacks is refused when it is declared, never
    // at the dataset's first run, in words naming the types there are; the
    // generator's type is built in and read as an ID that is the same
    // everywhere (2026-10-10)
    for body in [
        r#"{"role": "source", "root": "data-test", "folder": "study-two", "identity": {"id_type": "study-id", "from": [{"field": "PatientID"}]}}"#,
        r#"{"role": "source", "root": "data-test", "folder": "study-two", "patient_id": "id-type:study-id", "subjects": "generated"}"#,
    ] {
        let (status, refused) = server.request("POST", "/api/places", Some(body), ops);
        assert_eq!(status, 400, "{refused}");
        let why = refused["error"].as_str().unwrap_or_default();
        assert!(why.contains("no ID type named study-id"), "{refused}");
        assert!(why.contains("ID that is the same everywhere"), "{refused}");
        assert!(why.contains("patient-id"), "{refused}");
        assert!(!why.contains("subject-code"), "{refused}");
    }
    let (status, types) = server.request("GET", "/api/linkage/types", None, ops);
    assert_eq!(status, 200, "{types}");
    let built_in = types
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "personnummer")
        .unwrap_or_else(|| panic!("the generator's type is built in: {types}"));
    assert_eq!(
        built_in["label"], "ID that is the same everywhere",
        "{types}"
    );

    // added without saying what PatientID holds: added, not read
    let (status, two) = server.request(
        "POST",
        "/api/places",
        Some(r#"{"role": "source", "root": "data-test", "folder": "study-two"}"#),
        ops,
    );
    assert_eq!(status, 201, "{two}");
    let not_read = two["not_read"].as_str().unwrap_or_default();
    assert!(not_read.contains("PatientID"), "{two}");
    assert!(not_read.contains("subjects"), "{two}");
    let (status, refused) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["digest", "@study-two"]}"#),
        ops,
    );
    assert_eq!(status, 409, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("not read"),
        "{refused}"
    );

    // added with both: read by its name at once, no restart
    let (status, big) = server.request(
        "POST",
        "/api/places",
        Some(
            r#"{"role": "source", "root": "data-test", "folder": "study-big", "patient_id": "subject-code", "subjects": "generated"}"#,
        ),
        ops,
    );
    assert_eq!(status, 201, "{big}");
    assert_eq!(big["not_read"], serde_json::Value::Null, "{big}");
    let (status, queued) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["digest", "@study-big", "--name", "big"]}"#),
        ops,
    );
    assert_eq!(status, 202, "{queued}");
    assert!(
        queued["command"][1]
            .as_str()
            .is_some_and(|c| c.ends_with("study-big/derivatives/dcm-anon")),
        "{queued}"
    );
    // a name that is no place is still refused, naming the new one
    let (status, refused) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["digest", "@nowhere"]}"#),
        ops,
    );
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("study-big"),
        "{refused}"
    );
    let (status, places) = server.request("GET", "/api/places", None, ops);
    assert_eq!(status, 200, "{places}");
    let (status, _) = server.request("GET", "/api/capabilities", None, ops);
    assert_eq!(status, 200);
    server.finish();
}

/// The dataset viewer (2026-10-09): a dataset's subjects as the Grid's
/// folders, one subject's visits, and one visit's scans, and the same over
/// a cohort's members across datasets. Counts, order, filters, the search,
/// the id type a person shows subjects by (clear only to a caller who may
/// read identifiers), K7's shapes at plain, the sealed rule, paging, and
/// every refusal.
#[test]
fn the_viewer_lists_subjects_visits_and_a_visit_s_scans() {
    viewer_sweep(None);
}

/// The same on Postgres, where the dates are read as text and the counts
/// come back as integers.
#[test]
fn the_viewer_lists_subjects_visits_and_a_visit_s_scans_on_postgres_too() {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
        return;
    };
    viewer_sweep(Some(&dsn));
    viewer_store(Some(&dsn))
        .batch(&format!(
            "DROP SCHEMA IF EXISTS {VIEWER_SCHEMA} CASCADE; DROP SCHEMA IF EXISTS {VIEWER_SCHEMA}_linkage CASCADE"
        ))
        .unwrap();
}

/// Review of 2026-10-10: a visit's scans are its subject's alone. Two
/// patients whose files name one study share it in the registry, which files
/// the study under whichever patient it read first; a visit of that one,
/// named by its session or by its studies, lists its scans and never the
/// other's.
#[test]
fn a_visit_s_scans_are_its_subject_s_alone() {
    let home = TempDir::new("viewer-shared-home");
    let tree = TempDir::new("viewer-shared");
    viewer_file(
        &tree,
        "S-0001",
        "1.2.9.S",
        "1.2.9.S.1",
        "20260102",
        "t1 mprage",
        "SIEMENS",
    );
    viewer_file(
        &tree,
        "S-0002",
        "1.2.9.S",
        "1.2.9.S.2",
        "20260102",
        "t2 tse",
        "SIEMENS",
    );
    run(&home, &["key", "add", "k"], Some("a serve test key\n"));
    run(&home, &["init", "--key", "k"], None);
    run(
        &home,
        &[
            "place",
            "add",
            "shared",
            tree.path().to_str().unwrap(),
            "--role",
            "source",
            "--patient-id",
            "id-type:patient-id",
            "--subjects",
            "map",
        ],
        None,
    );
    let map = home.file(
        "map.csv",
        b"PatientID,subject_code\nS-0001,mapped-0001\nS-0002,mapped-0002\n",
    );
    run(
        &home,
        &[
            "linkage",
            "import",
            map.to_str().unwrap(),
            "--id-column",
            "PatientID",
            "--code-column",
            "subject_code",
        ],
        None,
    );
    run(
        &home,
        &["digest", "--name", "shared", "--no-private", "@shared"],
        None,
    );
    run(&home, &["fingerprint"], None);
    run(&home, &["session", "rebuild"], None);
    // the digest reads in parallel, so either patient may own the study
    let (first, code) = {
        let mut store =
            nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap();
        let [study, subject] = ["study", "subject"].map(|t| store.qualified(t));
        let r = &store
            .query(
                &format!(
                    "SELECT s.id, s.code FROM {study} sy JOIN {subject} s ON s.id = sy.subject_id \
                     WHERE sy.study_instance_uid = '1.2.9.S'"
                ),
                &[],
            )
            .unwrap()[0];
        (r.int(0).unwrap(), r.text(1).unwrap().to_string())
    };
    let own = if code == "mapped-0001" {
        "t1 mprage"
    } else {
        "t2 tse"
    };
    let server = Server::start(
        &home,
        8,
        &[
            "--auth",
            "token",
            "--token",
            "a-reviewer-token-of-len=rev@lab:reader,reviewer",
        ],
        &[],
    );
    let reviewer = Some("a-reviewer-token-of-len");
    let (status, v) = server.request(
        "GET",
        &format!("/api/datasets/shared/subjects/{first}/visits"),
        None,
        reviewer,
    );
    assert_eq!(status, 200, "{v}");
    let visit = &v["visits"][0];
    let session = visit["session"]
        .as_i64()
        .unwrap_or_else(|| panic!("the visit's session: {v}"));
    let study = visit["studies"][0]
        .as_i64()
        .unwrap_or_else(|| panic!("the visit's study: {v}"));
    for path in [
        format!("/api/datasets/shared/scans?session={session}"),
        format!("/api/datasets/shared/scans?studies={study}"),
    ] {
        let (status, scans) = server.request("GET", &path, None, reviewer);
        assert_eq!(status, 200, "{path}: {scans}");
        let named: Vec<&str> = scans["scans"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["series_description"].as_str())
            .collect();
        assert_eq!(named, [own], "{path}: {scans}");
        assert_eq!(scans["total"], 1, "{path}: {scans}");
    }
}

const VIEWER_SCHEMA: &str = "nils_viewer_doors";

fn viewer_store(dsn: Option<&str>) -> nils_registry::Store {
    match dsn {
        Some(dsn) => nils_registry::Store::connect_postgres(dsn, VIEWER_SCHEMA).unwrap(),
        None => unreachable!(),
    }
}

/// One synthetic MR file of a series: its patient, study and date, what
/// the scanner called it, who made the scanner and its physics.
fn viewer_file(
    tree: &TempDir,
    patient: &str,
    study: &str,
    series: &str,
    date: &str,
    description: &str,
    maker: &str,
) {
    let sop = format!("{series}.1");
    let mut e = synth::minimal_mr(study, series, &sop);
    e.push(synth::text(tags::PATIENT_ID, VR::LO, patient));
    e.push(synth::text(tags::STUDY_DATE, VR::DA, date));
    e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, description));
    e.push(synth::text(tags::MANUFACTURER, VR::LO, maker));
    e.push(synth::text(tags::ECHO_TIME, VR::DS, "2.3"));
    e.push(synth::text(tags::REPETITION_TIME, VR::DS, "2300"));
    e.push(synth::text(tags::FLIP_ANGLE, VR::DS, "8"));
    tree.file(
        &format!("derivatives/dcm-anon/{study}/{sop}"),
        &synth::part10(&MetaFields::mr(&sop), &e, true),
    );
}

fn viewer_sweep(dsn: Option<&str>) {
    let home = TempDir::new("viewer-home");
    let trees = [
        ("first", TempDir::new("viewer-first")),
        ("second", TempDir::new("viewer-second")),
        ("third", TempDir::new("viewer-third")),
    ];
    // three subjects in one dataset; the first comes back in a second one,
    // where a fourth turns out to be the first and is merged into it; the
    // third comes back in a third one, read after the sessions were built.
    // A file a line: dataset, patient, study, series, date, description,
    // maker.
    const FILES: &str = "\
first|S-0001|1.2.9.A|1.2.9.A.1|20260102|t1 mprage|SIEMENS
first|S-0001|1.2.9.A|1.2.9.A.2|20260102|sc t2|SIEMENS
first|S-0001|1.2.9.B|1.2.9.B.1|20260305|flair|SIEMENS
first|S-0002|1.2.9.C|1.2.9.C.1|20260407|dwi|GE MEDICAL SYSTEMS
first|S-0003|1.2.9.D|1.2.9.D.1|20260510|t1 post|Philips Medical Systems
first|S-0003|1.2.9.D|1.2.9.D.2|20260510|symri|Philips Medical Systems
second|S-0001|1.2.9.E|1.2.9.E.1|20260601|t2 tse|SIEMENS
second|S-0004|1.2.9.F|1.2.9.F.1|20260601|pd tse|SIEMENS
third|S-0003|1.2.9.G|1.2.9.G.1|20260701|t1 late|Philips";
    for line in FILES.lines() {
        let f: Vec<&str> = line.split('|').collect();
        let tree = &trees.iter().find(|(n, _)| *n == f[0]).unwrap().1;
        viewer_file(tree, f[1], f[2], f[3], f[4], f[5], f[6]);
    }
    run(&home, &["key", "add", "k"], Some("a serve test key\n"));
    match dsn {
        Some(dsn) => {
            viewer_store(Some(dsn))
                .batch(&format!(
                    "DROP SCHEMA IF EXISTS {VIEWER_SCHEMA} CASCADE; DROP SCHEMA IF EXISTS {VIEWER_SCHEMA}_linkage CASCADE"
                ))
                .unwrap();
            run(
                &home,
                &[
                    "init",
                    "--backend",
                    "postgres",
                    "--dsn",
                    dsn,
                    "--schema",
                    VIEWER_SCHEMA,
                    "--key",
                    "k",
                ],
                None,
            );
        }
        None => {
            run(&home, &["init", "--key", "k"], None);
        }
    }
    let open = || match dsn {
        Some(_) => viewer_store(dsn),
        None => nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap(),
    };
    for (name, tree) in &trees {
        run(
            &home,
            &[
                "place",
                "add",
                name,
                tree.path().to_str().unwrap(),
                "--role",
                "source",
                "--patient-id",
                "id-type:patient-id",
                "--subjects",
                "map",
            ],
            None,
        );
    }
    let map = home.file(
        "map.csv",
        b"PatientID,subject_code\nS-0001,mapped-0001\nS-0002,mapped-0002\nS-0003,mapped-0003\nS-0004,mapped-0004\n",
    );
    run(
        &home,
        &[
            "linkage",
            "import",
            map.to_str().unwrap(),
            "--id-column",
            "PatientID",
            "--code-column",
            "subject_code",
        ],
        None,
    );
    for name in ["first", "second"] {
        let at = format!("@{name}");
        run(
            &home,
            &["digest", "--name", name, "--no-private", &at],
            None,
        );
    }
    run(&home, &["fingerprint"], None);
    // the fourth is the first: its code becomes the first's alias
    run(
        &home,
        &[
            "linkage",
            "merge",
            "mapped-0001",
            "mapped-0004",
            "--why",
            "one person",
        ],
        None,
    );
    run(&home, &["session", "rebuild"], None);
    // the third dataset is read after the sessions were built: its study
    // is a visit the cache does not hold yet
    run(
        &home,
        &["digest", "--name", "third", "--no-private", "@third"],
        None,
    );
    run(&home, &["fingerprint"], None);

    // the registry's ids, read here; the doors are asked for the rest
    let (stack_of, subject_of, study_of) = {
        let mut store = open();
        let [stack, fp, subject, study] =
            ["stack", "stack_fingerprint", "subject", "study"].map(|t| store.qualified(t));
        let pairs = |store: &mut nils_registry::Store, sql: &str| {
            store
                .query(sql, &[])
                .unwrap()
                .iter()
                .map(|r| (r.text(1).unwrap().to_string(), r.int(0).unwrap()))
                .collect::<std::collections::HashMap<String, i64>>()
        };
        (
            pairs(
                &mut store,
                &format!(
                    "SELECT st.id, f.text_series_description FROM {stack} st \
                     JOIN {fp} f ON f.stack_id = st.id"
                ),
            ),
            pairs(&mut store, &format!("SELECT id, code FROM {subject}")),
            pairs(
                &mut store,
                &format!("SELECT id, study_instance_uid FROM {study}"),
            ),
        )
    };
    assert_eq!(stack_of.len(), 9, "{stack_of:?}");
    let st = |d: &str| stack_of[d];
    let (s1, s2, s3) = (
        subject_of["mapped-0001"],
        subject_of["mapped-0002"],
        subject_of["mapped-0003"],
    );
    // 2026-11-11: the second subject also has an ID of a site's own type
    // that is shaped like a personnummer, filed as its lookup alone, and its
    // own code as a pseudonymised tree holds it, which no merge filed. The
    // list offers neither: a type is offered by the values it keeps, and
    // subject-code by the aliases alone
    {
        use nils_registry::linkage::{self, NewIdentity, Subkeys};
        let mut store = match dsn {
            Some(dsn) => {
                nils_registry::Store::connect_postgres(dsn, &format!("{VIEWER_SCHEMA}_linkage"))
                    .unwrap()
            }
            None => nils_registry::Store::open_sqlite(&home.path().join("linkage.db")).unwrap(),
        };
        let keys = Subkeys::derive(b"a serve test key");
        let (site, _) = linkage::ensure_id_type(&mut store, "site-id", None).unwrap();
        let code = linkage::id_type_id(&mut store, "subject-code")
            .unwrap()
            .unwrap();
        let row = |id_type_id, t: &str, value: &str, source| NewIdentity {
            subject_id: s2,
            id_type_id,
            lookup: keys.lookup(t, value),
            ciphertext: keys.seal_kept(t, value),
            source,
            first_batch_id: None,
        };
        let rows = [
            row(site.id, "site-id", "198501012382", "csv"),
            row(code, "subject-code", "mapped-0002", "dicom"),
        ];
        assert!(rows[0].ciphertext.is_empty() && !rows[1].ciphertext.is_empty());
        linkage::insert_identities(&mut store, &rows).unwrap();
    }

    // what NILS says each scan is, the questions, the picks and a cohort
    {
        let mut store = open();
        let [axis, item, member, pick, pick_stack, cohort, cohort_member] = [
            "classification_axis",
            "review_item",
            "review_member",
            "pick",
            "pick_stack",
            "cohort",
            "cohort_member",
        ]
        .map(|t| store.qualified(t));
        for (series, name, value) in [
            ("t1 mprage", "directory_type", "anat"),
            ("t1 mprage", "base", "T1w"),
            ("t1 mprage", "body_part", "brain"),
            ("sc t2", "directory_type", "anat"),
            ("sc t2", "base", "T2w"),
            ("sc t2", "body_part", "spine"),
            ("flair", "directory_type", "anat"),
            ("flair", "base", "T2w"),
            ("flair", "modifier", "FLAIR"),
            ("flair", "body_part", "brain"),
            ("flair", "post_contrast", "1"),
            ("dwi", "directory_type", "dwi"),
            ("dwi", "base", "DWI"),
            ("dwi", "body_part", "brain"),
            ("t1 post", "directory_type", "anat"),
            ("t1 post", "base", "T1w"),
            ("t1 post", "body_part", "brain-neck"),
            ("symri", "directory_type", "anat"),
            ("symri", "provenance", "SyMRI"),
            ("symri", "body_part", "brain"),
            ("t2 tse", "directory_type", "anat"),
            ("t2 tse", "base", "T2w"),
            ("t2 tse", "body_part", "brain"),
            ("pd tse", "directory_type", "anat"),
            ("pd tse", "base", "PDw"),
            ("pd tse", "body_part", "brain"),
            ("t1 late", "directory_type", "anat"),
            ("t1 late", "base", "T1w"),
            ("t1 late", "body_part", "brain"),
        ] {
            store
                .execute(
                    &format!(
                        "INSERT INTO {axis} (stack_id, axis, value, confidence, tier) \
                         VALUES ({}, '{name}', '{value}', 1.0, 'rule')",
                        st(series)
                    ),
                    &[],
                )
                .unwrap();
        }
        // an open grouped question on the first T1, a staged question of
        // System 1's about the SyMRI scan alone, and an accepted one that
        // waits for nobody: the sort's questions, a look wherever counted
        let mut question = |kind: &str, scope: &str, reference: &str, status: &str| {
            store
                .execute(
                    &format!(
                        "INSERT INTO {item} (kind, scope, ref, status, created_at) \
                         VALUES ('{kind}', '{scope}', '{reference}', '{status}', '2026-10-09T10:00:00Z')"
                    ),
                    &[],
                )
                .unwrap();
            store
                .query(&format!("SELECT MAX(id) FROM {item}"), &[])
                .unwrap()[0]
                .int(0)
                .unwrap()
        };
        let grouped = question("base:low_confidence", "rule", "{}", "open");
        let _ = question(
            "classify.asked",
            "stack",
            &format!("{{\"stack_id\": {}}}", st("symri")),
            "staged",
        );
        let accepted = question("body_part:low_confidence", "rule", "{}", "accepted");
        for (item_id, series) in [(grouped, "t1 mprage"), (accepted, "dwi")] {
            store
                .execute(
                    &format!(
                        "INSERT INTO {member} (item_id, stack_id) VALUES ({item_id}, {})",
                        st(series)
                    ),
                    &[],
                )
                .unwrap();
        }
        // a live T1w and FLAIR of the first subject, and a withdrawn T1w of
        // the third
        for (role, series, subject, day, withdrawn) in [
            ("t1w", "t1 mprage", s1, "2026-01-02", "NULL"),
            ("flair", "flair", s1, "2026-03-05", "NULL"),
            ("t1w", "t1 post", s3, "2026-05-10", "'2026-10-09T11:00:00Z'"),
        ] {
            store
                .execute(
                    &format!(
                        "INSERT INTO {pick} (model, role, subject_id, session_day, scheme, reference, \
                         pack, pack_version, actor, author_kind, decided_at, withdrawn_at) \
                         VALUES ('main', '{role}', {subject}, '{day}', 'default', 'site', 'mri', \
                         '1.0.0', 'nils', 'agent', '2026-10-09T10:00:00Z', {withdrawn})"
                    ),
                    &[],
                )
                .unwrap();
            let id = store
                .query(&format!("SELECT MAX(id) FROM {pick}"), &[])
                .unwrap()[0]
                .int(0)
                .unwrap();
            store
                .execute(
                    &format!(
                        "INSERT INTO {pick_stack} (pick_id, stack_id) VALUES ({id}, {})",
                        st(series)
                    ),
                    &[],
                )
                .unwrap();
        }
        // a cohort of the first and the third; the second joined and left
        store
            .execute(
                &format!(
                    "INSERT INTO {cohort} (name, owner, created_at) \
                     VALUES ('c1', 'anna', '2026-10-09T10:00:00Z')"
                ),
                &[],
            )
            .unwrap();
        let c1 = store
            .query(&format!("SELECT id FROM {cohort} WHERE name = 'c1'"), &[])
            .unwrap()[0]
            .int(0)
            .unwrap();
        for (subject, left) in [(s1, "NULL"), (s3, "NULL"), (s2, "'2026-10-09T10:30:00Z'")] {
            store
                .execute(
                    &format!(
                        "INSERT INTO {cohort_member} (cohort_id, subject_id, joined_at, left_at, source) \
                         VALUES ({c1}, {subject}, '2026-10-09T10:00:00Z', {left}, 'manual')"
                    ),
                    &[],
                )
                .unwrap();
        }
    }

    const LIMIT: usize = 76;
    // the asks that wait for the subjects door to read its facts again
    // (2026-11-12), outside the sweep's count: as many as it takes, this
    // many at most
    const WAITS: usize = 200;
    let used = std::cell::Cell::new(0usize);
    let waited = std::cell::Cell::new(0usize);
    let server = Server::start(
        &home,
        LIMIT + WAITS,
        &[
            "--auth",
            "token",
            "--token",
            "a-reader-token-of-length=reader@lab:reader",
            "--token",
            "a-reviewer-token-of-len=rev@lab:reader,reviewer",
            "--token",
            "a-reviewer-who-works-tok=work@lab:reviewer,data:work",
            "--token",
            "an-operator-token-of-len=op@lab:operator",
            "--token",
            "a-places-token-of-length=pl@lab:places:see",
            "--token",
            "an-auditor-token-of-len=aud@lab:audit:see",
        ],
        &[],
    );
    let auditor = Some("an-auditor-token-of-len");
    let reader = Some("a-reader-token-of-length");
    let reviewer = Some("a-reviewer-token-of-len");
    let works = Some("a-reviewer-who-works-tok");
    let operator = Some("an-operator-token-of-len");
    let places_only = Some("a-places-token-of-length");
    let ask = |path: &str, token: Option<&str>| {
        used.set(used.get() + 1);
        server.request("GET", path, None, token)
    };
    let ids = |d: &serde_json::Value| -> Vec<i64> {
        d["subjects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_i64().unwrap())
            .collect()
    };
    let names = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|x| x["name"].as_str().unwrap().to_string())
            .collect()
    };

    // ---- the subjects of a dataset, at detail quasi
    let (status, doc) = ask("/api/datasets/first/subjects", reviewer);
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["scope"]["kind"], "dataset", "{doc}");
    assert_eq!(doc["scope"]["name"], "first", "{doc}");
    assert_eq!(doc["detail"], "quasi", "{doc}");
    assert_eq!(doc["show"], "code", "{doc}");
    assert_eq!(doc["order"], "look", "{doc}");
    assert_eq!(
        doc["totals"],
        serde_json::json!({"subjects": 3, "visits": 4, "scans": 6, "look": 2}),
        "{doc}"
    );
    assert_eq!(doc["matched"], 3, "{doc}");
    assert_eq!(doc["count"], 3, "{doc}");
    assert_eq!(doc["next"], serde_json::Value::Null, "{doc}");
    // most to look at first, then by code
    assert_eq!(ids(&doc), vec![s1, s3, s2], "{doc}");
    let one = &doc["subjects"][0];
    assert_eq!(one["code"], "mapped-0001", "{doc}");
    assert_eq!(one["label"], "mapped-0001", "{doc}");
    assert_eq!(one["visits"], 2, "{doc}");
    assert_eq!(one["scans"], 3, "{doc}");
    assert_eq!(one["look"], 1, "{doc}");
    assert_eq!(
        one["regions"],
        serde_json::json!(["brain", "spine"]),
        "{doc}"
    );
    assert_eq!(one["makers"], serde_json::json!(["Siemens"]), "{doc}");
    assert_eq!(one["main"], serde_json::json!(["flair", "t1w"]), "{doc}");
    let three = &doc["subjects"][1];
    // the staged question about one stack counts; the withdrawn pick does not
    assert_eq!(three["look"], 1, "{doc}");
    assert_eq!(three["main"], serde_json::json!([]), "{doc}");
    assert_eq!(
        three["regions"],
        serde_json::json!(["brain", "neck"]),
        "{doc}"
    );
    assert_eq!(three["makers"], serde_json::json!(["Philips"]), "{doc}");
    // the accepted question waits for nobody
    assert_eq!(doc["subjects"][2]["look"], 0, "{doc}");
    assert_eq!(
        doc["subjects"][2]["makers"],
        serde_json::json!(["GE"]),
        "{doc}"
    );
    assert_eq!(
        names(&doc["facets"]["makers"]),
        vec!["GE", "Philips", "Siemens"],
        "{doc}"
    );
    assert_eq!(
        doc["facets"]["regions"][0],
        serde_json::json!({"name": "brain", "subjects": 3}),
        "{doc}"
    );
    assert_eq!(
        names(&doc["facets"]["roles"]),
        vec!["flair", "t1w"],
        "{doc}"
    );
    // by kept values: site-id keeps none and is not offered, and
    // subject-code counts the one subject a merge gave an alias
    assert_eq!(
        doc["facets"]["id_types"],
        serde_json::json!([
            {"name": "patient-id", "subjects": 3},
            {"name": "subject-code", "subjects": 1},
        ]),
        "{doc}"
    );

    // every order, the ties by code
    for (order, want) in [
        ("code", vec![s1, s2, s3]),
        ("visits", vec![s1, s2, s3]),
        ("scans", vec![s1, s3, s2]),
    ] {
        let (status, d) = ask(
            &format!("/api/datasets/first/subjects?order={order}"),
            reviewer,
        );
        assert_eq!(status, 200, "{d}");
        assert_eq!(ids(&d), want, "{order}: {d}");
    }
    // the filters: kinds all hold, values of one kind any
    for (filter, want) in [
        ("look", vec![s1, s3]),
        ("visits2", vec![s1]),
        ("main:t1w", vec![s1]),
        ("main:flair,main:t1w", vec![s1]),
        ("region:spine", vec![s1]),
        ("region:neck,region:spine", vec![s1, s3]),
        ("maker:ge", vec![s2]),
        ("maker:Siemens,maker:philips", vec![s1, s3]),
        ("look,maker:siemens", vec![s1]),
    ] {
        let (status, d) = ask(
            &format!("/api/datasets/first/subjects?filter={filter}"),
            reviewer,
        );
        assert_eq!(status, 200, "{d}");
        assert_eq!(ids(&d), want, "{filter}: {d}");
        assert_eq!(d["matched"], want.len(), "{filter}: {d}");
        // the totals stay the whole dataset's
        assert_eq!(d["totals"]["subjects"], 3, "{filter}: {d}");
    }
    // the search finds a code as the caller is shown it
    let (status, d) = ask("/api/datasets/first/subjects?q=0002", reviewer);
    assert_eq!(status, 200, "{d}");
    assert_eq!(ids(&d), vec![s2], "{d}");
    // an identifier given whole finds its subject only for a caller who may
    // read identifiers, and nothing is opened to find it
    let (status, d) = ask("/api/datasets/first/subjects?q=S-0003", reviewer);
    assert_eq!(status, 200, "{d}");
    assert_eq!(ids(&d), Vec::<i64>::new(), "{d}");
    let (status, d) = ask("/api/datasets/first/subjects?q=S-0003", operator);
    assert_eq!(status, 200, "{d}");
    assert_eq!(ids(&d), vec![s3], "{d}");
    // the merged subject's identifier is the first's now
    let (status, d) = ask("/api/datasets/first/subjects?q=S-0004", operator);
    assert_eq!(status, 200, "{d}");
    assert_eq!(ids(&d), vec![s1], "{d}");

    // shown by an id type: clear only to data:work at detail sensitive
    let label_of = |d: &serde_json::Value, id: i64| -> serde_json::Value {
        d["subjects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()["label"]
            .clone()
    };
    let (status, d) = ask("/api/datasets/first/subjects?show=patient-id", operator);
    assert_eq!(status, 200, "{d}");
    assert_eq!(d["show"], "patient-id", "{d}");
    assert_eq!(label_of(&d, s1), "S-0001", "{d}");
    assert_eq!(label_of(&d, s3), "S-0003", "{d}");
    for token in [reviewer, works, reader] {
        let (status, d) = ask("/api/datasets/first/subjects?show=patient-id", token);
        assert_eq!(status, 200, "{d}");
        assert_eq!(label_of(&d, s1), "A-9999", "{d}");
        assert!(!d.to_string().contains("S-000"), "{d}");
    }
    // the alias a merge files is a code, shown as codes are: as it is at
    // detail quasi, as its shape below
    let (status, d) = ask("/api/datasets/first/subjects?show=subject-code", reviewer);
    assert_eq!(status, 200, "{d}");
    assert_eq!(label_of(&d, s1), "mapped-0004", "{d}");
    // the second's own code is no alias
    assert_eq!(label_of(&d, s2), serde_json::Value::Null, "{d}");
    // a type that keeps no value has nothing to show
    let (status, d) = ask("/api/datasets/first/subjects?show=site-id", operator);
    assert_eq!(status, 200, "{d}");
    assert_eq!(label_of(&d, s2), serde_json::Value::Null, "{d}");
    assert!(!d.to_string().contains("198501012382"), "{d}");
    let (status, d) = ask("/api/datasets/first/subjects?show=subject-code", reader);
    assert_eq!(status, 200, "{d}");
    assert_eq!(label_of(&d, s1), "aaaaaa-9999", "{d}");
    let (status, refused) = ask("/api/datasets/first/subjects?show=no-such-type", reviewer);
    assert_eq!(status, 400, "{refused}");

    // 2026-11-12, the order of what the subjects are shown by: asked for by
    // name it is not the default's (the third has more to look at than the
    // second), and an order the door does not know is refused with the list
    let (status, d) = ask(
        "/api/datasets/first/subjects?order=id&show=patient-id",
        operator,
    );
    assert_eq!(status, 200, "{d}");
    assert_eq!(d["order"], "id", "{d}");
    assert_eq!(ids(&d), vec![s1, s2, s3], "{d}");
    assert_ne!(ids(&d), ids(&doc), "{d}");
    let (status, refused) = ask("/api/datasets/first/subjects?order=nonsense", reviewer);
    assert_eq!(status, 400, "{refused}");
    assert_eq!(
        refused["error"], "order: nonsense is not look, code, id, visits or scans",
        "{refused}"
    );
    // every request above that was answered in an order by values left one
    // audit row, with how many values it opened and none of them: the
    // operator's by patient-id (the default order breaks its ties by it),
    // the reviewer's by the alias, the operator's by a type whose values
    // here keep nothing, and the operator's again, served by the kept order
    let (status, audit) = ask("/api/audit?action=linkage.sort", auditor);
    assert_eq!(status, 200, "{audit}");
    let mut sorts: Vec<(String, String, i64, i64)> = audit["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["principal"].as_str().unwrap().to_string(),
                r["scope"]["id_type"].as_str().unwrap().to_string(),
                r["details"]["subjects"].as_i64().unwrap(),
                r["details"]["opened"].as_i64().unwrap(),
            )
        })
        .collect();
    sorts.sort();
    assert_eq!(
        sorts,
        vec![
            ("op@lab".to_string(), "patient-id".to_string(), 3, 0),
            ("op@lab".to_string(), "patient-id".to_string(), 3, 3),
            ("op@lab".to_string(), "site-id".to_string(), 3, 0),
            ("rev@lab".to_string(), "subject-code".to_string(), 3, 1),
        ],
        "{audit}"
    );
    assert!(!audit.to_string().contains("S-000"), "{audit}");

    // at plain the code is its shape, so its value is not found by it
    let (status, plain) = ask("/api/datasets/first/subjects", reader);
    assert_eq!(status, 200, "{plain}");
    assert_eq!(plain["detail"], "plain", "{plain}");
    assert!(!plain.to_string().contains("mapped-"), "{plain}");
    assert_eq!(plain["subjects"][0]["code"], "aaaaaa-9999", "{plain}");
    assert_eq!(ids(&plain), ids(&doc), "{plain}");
    let (status, d) = ask("/api/datasets/first/subjects?q=0002", reader);
    assert_eq!(status, 200, "{d}");
    assert_eq!(d["matched"], 0, "{d}");

    // a page at a time, the cursor a subject's id
    let (status, page) = ask("/api/datasets/first/subjects?limit=2", reviewer);
    assert_eq!(status, 200, "{page}");
    assert_eq!(ids(&page), vec![s1, s3], "{page}");
    assert_eq!(page["next"], s3, "{page}");
    let (status, rest) = ask(
        &format!("/api/datasets/first/subjects?limit=2&after={s3}"),
        reviewer,
    );
    assert_eq!(status, 200, "{rest}");
    assert_eq!(ids(&rest), vec![s2], "{rest}");
    assert_eq!(rest["next"], serde_json::Value::Null, "{rest}");
    for bad in [
        "limit=0",
        "limit=201",
        "after=x",
        "after=999999",
        "order=newest",
        "filter=visits3",
        "filter=region",
    ] {
        let (status, refused) = ask(&format!("/api/datasets/first/subjects?{bad}"), reviewer);
        assert_eq!(status, 400, "{bad}: {refused}");
    }
    let (status, refused) = ask("/api/datasets/nowhere/subjects", reviewer);
    assert_eq!(status, 404, "{refused}");
    let (status, refused) = ask("/api/datasets/first/subjects", places_only);
    assert_eq!(status, 403, "{refused}");

    // ---- one subject's visits, by date, number and days from the first
    let (status, v) = ask(
        &format!("/api/datasets/first/subjects/{s1}/visits"),
        reviewer,
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["name"], "date", "{v}");
    assert_eq!(v["subject"]["id"], s1, "{v}");
    assert_eq!(v["subject"]["code"], "mapped-0001", "{v}");
    assert_eq!(
        v["totals"],
        serde_json::json!({"visits": 2, "scans": 3, "look": 1, "span": "62"}),
        "{v}"
    );
    let visits = v["visits"].as_array().unwrap();
    assert_eq!(visits.len(), 2, "{v}");
    let (a, b) = (&visits[0], &visits[1]);
    assert_eq!(a["label"], "ses-20260102", "{v}");
    assert_eq!(a["first"], "2026-01-02", "{v}");
    assert_eq!(a["day"], "0", "{v}");
    assert_eq!(a["number"], 1, "{v}");
    assert_eq!(a["scans"], 2, "{v}");
    assert_eq!(a["look"], 1, "{v}");
    assert_eq!(a["regions"], serde_json::json!(["brain", "spine"]), "{v}");
    assert_eq!(
        a["kinds"],
        serde_json::json!([{"kind": "T1w", "scans": 1}, {"kind": "T2w", "scans": 1}]),
        "{v}"
    );
    assert_eq!(a["contrast"], false, "{v}");
    assert_eq!(a["symri"], 0, "{v}");
    assert_eq!(a["main"][0]["role"], "t1w", "{v}");
    assert_eq!(a["main"][0]["stack"], st("t1 mprage"), "{v}");
    assert!(
        a["main"][0]["name"].as_str().unwrap().contains("T1w"),
        "{v}"
    );
    assert!(a["session"].as_i64().is_some(), "{v}");
    assert_eq!(
        a["studies"],
        serde_json::json!([study_of["1.2.9.A"]]),
        "{v}"
    );
    assert_eq!(b["label"], "ses-20260305", "{v}");
    assert_eq!(b["day"], "62", "{v}");
    assert_eq!(
        b["kinds"],
        serde_json::json!([{"kind": "FLAIR", "scans": 1}]),
        "{v}"
    );
    assert_eq!(b["contrast"], true, "{v}");
    assert_eq!(b["main"][0]["role"], "flair", "{v}");
    let session_a = a["session"].as_i64().unwrap();
    let (status, v) = ask(
        &format!("/api/datasets/first/subjects/{s1}/visits?name=number"),
        reviewer,
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["visits"][0]["label"], "ses-01", "{v}");
    assert_eq!(v["visits"][1]["label"], "ses-02", "{v}");
    let (status, v) = ask(
        &format!("/api/datasets/first/subjects/{s1}/visits?name=days"),
        reviewer,
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["visits"][0]["label"], "ses-d0", "{v}");
    assert_eq!(v["visits"][1]["label"], "ses-d62", "{v}");
    // the filters
    for (filter, want) in [
        ("look", vec!["ses-20260102"]),
        ("contrast", vec!["ses-20260305"]),
        ("region:spine", vec!["ses-20260102"]),
        ("symri", vec![]),
        ("look,contrast", vec![]),
    ] {
        let (status, v) = ask(
            &format!("/api/datasets/first/subjects/{s1}/visits?filter={filter}"),
            reviewer,
        );
        assert_eq!(status, 200, "{v}");
        let labels: Vec<&str> = v["visits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["label"].as_str().unwrap())
            .collect();
        assert_eq!(labels, want, "{filter}: {v}");
        assert_eq!(v["totals"]["visits"], 2, "{filter}: {v}");
    }
    // at plain the dates and the days are shapes; the numbers are not
    let (status, v) = ask(&format!("/api/datasets/first/subjects/{s1}/visits"), reader);
    assert_eq!(status, 200, "{v}");
    assert!(!v.to_string().contains("2026"), "{v}");
    assert!(!v.to_string().contains("mapped-"), "{v}");
    assert_eq!(v["visits"][0]["label"], "ses-99999999", "{v}");
    assert_eq!(v["visits"][0]["first"], "9999-99-99", "{v}");
    assert_eq!(v["visits"][1]["day"], "99", "{v}");
    assert_eq!(v["visits"][1]["number"], 2, "{v}");
    assert_eq!(v["totals"]["span"], "99", "{v}");
    let (status, v) = ask(
        &format!("/api/datasets/first/subjects/{s1}/visits?name=days"),
        reader,
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["visits"][1]["label"], "ses-d99", "{v}");
    // refusals: a subject outside the dataset, one that is no subject, and
    // what the door does not know
    for (path, code) in [
        (format!("/api/datasets/second/subjects/{s2}/visits"), 404),
        (
            "/api/datasets/first/subjects/999999/visits".to_string(),
            404,
        ),
        ("/api/datasets/first/subjects/x/visits".to_string(), 400),
        (
            format!("/api/datasets/first/subjects/{s1}/visits?name=month"),
            400,
        ),
        (
            format!("/api/datasets/first/subjects/{s1}/visits?filter=maker:ge"),
            400,
        ),
    ] {
        let (status, refused) = ask(&path, reviewer);
        assert_eq!(status, code, "{path}: {refused}");
    }

    // ---- one visit's scans: a session, or the studies of a visit
    let (status, scans) = ask(
        &format!("/api/datasets/first/scans?session={session_a}"),
        reviewer,
    );
    assert_eq!(status, 200, "{scans}");
    assert_eq!(scans["scope"]["kind"], "dataset", "{scans}");
    assert_eq!(scans["dataset"], "first", "{scans}");
    assert_eq!(scans["total"], 2, "{scans}");
    let scan = |d: &serde_json::Value, series: &str| -> serde_json::Value {
        d["scans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["series_description"] == series)
            .unwrap()
            .clone()
    };
    let t1 = scan(&scans, "t1 mprage");
    assert_eq!(t1["family"], "plain", "{scans}");
    assert_eq!(t1["te"], 2.3, "{scans}");
    assert_eq!(t1["tr"], 2300.0, "{scans}");
    assert_eq!(t1["ti"], serde_json::Value::Null, "{scans}");
    assert_eq!(t1["fa"], 8.0, "{scans}");
    assert_eq!(t1["main"], serde_json::json!(["t1w"]), "{scans}");
    assert_eq!(t1["study"], study_of["1.2.9.A"], "{scans}");
    assert_eq!(
        t1["questions"],
        serde_json::json!(["base:low_confidence"]),
        "{scans}"
    );
    let spine = scan(&scans, "sc t2");
    assert_eq!(spine["family"], "body", "{scans}");
    assert_eq!(spine["main"], serde_json::json!([]), "{scans}");
    let (status, scans) = ask(
        &format!("/api/datasets/first/scans?studies={}", study_of["1.2.9.D"]),
        reviewer,
    );
    assert_eq!(status, 200, "{scans}");
    assert_eq!(scans["total"], 2, "{scans}");
    let symri = scan(&scans, "symri");
    assert_eq!(symri["family"], "symri", "{scans}");
    // a staged question about one stack is a question too
    assert_eq!(
        symri["questions"],
        serde_json::json!(["classify.asked"]),
        "{scans}"
    );
    let too_many = (0..101)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    for bad in [
        "session=x".to_string(),
        "studies=1,x".to_string(),
        format!("studies={too_many}"),
        format!("session={session_a}&studies=1"),
    ] {
        let (status, refused) = ask(&format!("/api/datasets/first/scans?{bad}"), reviewer);
        assert_eq!(status, 400, "{bad}: {refused}");
    }

    // ---- a cohort: its current members, across datasets
    let (status, c) = ask("/api/cohorts/c1/subjects", reviewer);
    assert_eq!(status, 200, "{c}");
    assert_eq!(c["scope"]["kind"], "cohort", "{c}");
    assert_eq!(c["scope"]["name"], "c1", "{c}");
    assert_eq!(
        c["totals"],
        serde_json::json!({"subjects": 2, "visits": 5, "scans": 8, "look": 2}),
        "{c}"
    );
    let member = |id: i64| -> serde_json::Value {
        c["subjects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(member(s1)["visits"], 3, "{c}");
    assert_eq!(member(s1)["scans"], 5, "{c}");
    assert_eq!(member(s3)["visits"], 2, "{c}");
    let (status, v) = ask(&format!("/api/cohorts/c1/subjects/{s1}/visits"), reviewer);
    assert_eq!(status, 200, "{v}");
    let visits = v["visits"].as_array().unwrap();
    assert_eq!(visits.len(), 3, "{v}");
    // the merged subject's study of the same day is the same visit
    let merged = &visits[2];
    assert!(merged["session"].as_i64().is_some(), "{v}");
    let mut both = vec![study_of["1.2.9.E"], study_of["1.2.9.F"]];
    both.sort_unstable();
    assert_eq!(merged["studies"], serde_json::json!(both), "{v}");
    assert_eq!(merged["scans"], 2, "{v}");
    assert_eq!(merged["day"], "150", "{v}");
    let session_ef = merged["session"].as_i64().unwrap();
    // the second dataset's view numbers that subject's visits the same way
    let (status, v) = ask(
        &format!("/api/datasets/second/subjects/{s1}/visits"),
        reviewer,
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["visits"][0]["number"], 3, "{v}");
    assert_eq!(v["totals"]["visits"], 1, "{v}");
    // the third dataset's study is a visit the cache does not hold yet
    let (status, v) = ask(&format!("/api/cohorts/c1/subjects/{s3}/visits"), reviewer);
    assert_eq!(status, 200, "{v}");
    let late = &v["visits"][1];
    assert_eq!(late["session"], serde_json::Value::Null, "{v}");
    assert_eq!(
        late["studies"],
        serde_json::json!([study_of["1.2.9.G"]]),
        "{v}"
    );
    assert_eq!(late["label"], "ses-20260701", "{v}");
    assert_eq!(late["number"], 2, "{v}");
    assert_eq!(late["day"], "52", "{v}");
    let (status, scans) = ask(
        &format!("/api/cohorts/c1/scans?studies={}", study_of["1.2.9.G"]),
        reviewer,
    );
    assert_eq!(status, 200, "{scans}");
    assert_eq!(scans["cohort"], "c1", "{scans}");
    assert_eq!(scans["scope"]["kind"], "cohort", "{scans}");
    assert_eq!(scans["total"], 1, "{scans}");
    assert_eq!(
        scans["scans"][0]["series_description"], "t1 late",
        "{scans}"
    );
    let (status, scans) = ask(
        &format!("/api/cohorts/c1/scans?session={session_ef}"),
        reviewer,
    );
    assert_eq!(status, 200, "{scans}");
    assert_eq!(scans["total"], 2, "{scans}");
    let (status, all) = ask("/api/cohorts/c1/scans", reviewer);
    assert_eq!(status, 200, "{all}");
    assert_eq!(all["total"], 8, "{all}");
    // a member who left is no member
    let (status, refused) = ask(&format!("/api/cohorts/c1/subjects/{s2}/visits"), reviewer);
    assert_eq!(status, 404, "{refused}");
    let (status, refused) = ask("/api/cohorts/nowhere/subjects", reviewer);
    assert_eq!(status, 404, "{refused}");
    let (status, refused) = ask("/api/cohorts/nowhere/scans", reviewer);
    assert_eq!(status, 404, "{refused}");
    let (status, refused) = ask("/api/cohorts/c1/subjects", places_only);
    assert_eq!(status, 403, "{refused}");

    // ---- a stack of a sample sealed now is in no scope and no count
    {
        let mut store = open();
        let sealed_stack = store.qualified("sealed_stack");
        store
            .execute(
                &format!(
                    "INSERT INTO {sealed_stack} (sample, stack_id, subject_id, sealed_by, sealed_at) \
                     VALUES ('s@1', {}, {s3}, 'anna', '2026-10-09T10:00:00Z')",
                    st("symri")
                ),
                &[],
            )
            .unwrap();
    }
    // (2026-11-12: the door answers the facts it kept at once and says
    // `counting` while it reads again what the sealing moved; the facts
    // read here are the settled ones)
    let (mut status, mut d) = ask("/api/datasets/first/subjects", reviewer);
    while d["counting"] == true && waited.get() < WAITS {
        std::thread::sleep(std::time::Duration::from_millis(50));
        waited.set(waited.get() + 1);
        (status, d) = server.request("GET", "/api/datasets/first/subjects", None, reviewer);
    }
    assert_eq!(status, 200, "{d}");
    assert_ne!(d["counting"], true, "{d}");
    assert_eq!(
        d["totals"],
        serde_json::json!({"subjects": 3, "visits": 4, "scans": 5, "look": 1}),
        "{d}"
    );
    let (status, v) = ask(
        &format!("/api/datasets/first/subjects/{s3}/visits"),
        reviewer,
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["totals"]["scans"], 1, "{v}");
    assert_eq!(v["visits"][0]["symri"], 0, "{v}");

    // ---- the doors are listed and have their policy rows
    let (status, caps) = ask("/api/capabilities", reader);
    assert_eq!(status, 200, "{caps}");
    for door in [
        "GET /api/datasets/{name}/subjects",
        "GET /api/datasets/{name}/subjects/{subject}/visits",
        "GET /api/cohorts/{name}/scans",
        "GET /api/cohorts/{name}/subjects",
        "GET /api/cohorts/{name}/subjects/{subject}/visits",
    ] {
        assert!(
            caps["doors"].as_array().unwrap().iter().any(|d| d == door),
            "{door}: {caps}"
        );
        assert!(
            caps["policy"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["door"] == door && p["grant"] == "data:see"),
            "{door}: {caps}"
        );
    }
    // whatever was asked, the server ends: a miscount fails after it does
    let made = used.get();
    while used.get() + waited.get() < LIMIT + WAITS {
        let _ = ask("/api/status", reader);
    }
    server.finish();
    assert_eq!(made, LIMIT, "the sweep made {made} requests");
}

/// Each stack's acquisition family as a question reads it (the stack
/// field `acquisition_family`), by stack, null where the stack is of none.
fn families_asked(
    server: &Server,
    token: Option<&str>,
) -> std::collections::BTreeMap<i64, serde_json::Value> {
    let ask = r#"{"document": {"ast_version": 1, "sets": {"all": {"grain": "stack"}}, "out": {"set": "all", "level": "record", "columns": [["field", {}, "id"], ["field", {}, "acquisition_family"]]}}}"#;
    let (status, ran) = server.request("POST", "/api/ask/run", Some(ask), token);
    assert_eq!(status, 200, "{ran}");
    ran["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("rows: {ran}"))
        .iter()
        .map(|r| {
            let r = r.as_array().unwrap();
            (
                r[r.len() - 2].as_i64().unwrap_or_else(|| panic!("{ran}")),
                r[r.len() - 1].clone(),
            )
        })
        .collect()
}

/// Each stack's acquisition family as a scans door says it, by stack.
fn families_said(doc: &serde_json::Value) -> std::collections::BTreeMap<i64, serde_json::Value> {
    doc["scans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["stack"].as_i64().unwrap(),
                // the doors give no value for a scan of no family, which a
                // question reads as `none` (engine 1.0.0-beta.27)
                match &s["acquisition_family"] {
                    serde_json::Value::Null => serde_json::Value::String("none".into()),
                    v => v.clone(),
                },
            )
        })
        .collect()
}

/// Families (2026-10-14): each scan of the scans doors, a dataset's and
/// Browse's, carries the acquisition family the pack's routes recognised in
/// it, from the rule set its evidence cites, so an acquisition's own images
/// are grouped with what was made of them: SyMRI's multi-dynamic multi-echo
/// acquisition (RawRecon, a working scan) with its synthetic contrast, and
/// an SWI's magnitude and phase (RawRecon) and minIP (ProjectionDerived, a
/// reformat) with its processed image. SyMRI's acquisition is shown in
/// `anat`, in `anat/SyMRI`, never under other (record 55 C4). Classified by
/// the MRI pack itself, on SQLite and on Postgres where a test DSN is set.
#[test]
fn an_acquisition_s_own_images_are_in_its_family_on_every_scans_door() {
    families_sweep(None);
}

#[test]
fn an_acquisition_s_own_images_are_in_its_family_on_postgres_too() {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
        return;
    };
    families_sweep(Some(&dsn));
    nils_registry::Store::connect_postgres(&dsn, FAMILIES_SCHEMA)
        .unwrap()
        .batch(&format!(
            "DROP SCHEMA IF EXISTS {FAMILIES_SCHEMA} CASCADE; DROP SCHEMA IF EXISTS {FAMILIES_SCHEMA}_linkage CASCADE"
        ))
        .unwrap();
}

const FAMILIES_SCHEMA: &str = "nils_families_door";

fn families_sweep(dsn: Option<&str>) {
    let home = TempDir::new("families-home");
    let tree = TempDir::new("families-exam");
    // one visit: an MPRAGE; SyMRI's acquisition and a synthetic contrast
    // made from it; an SWI's magnitude, phase, processed image and minIP.
    // Description, image type, sequence name.
    let series: [(&str, &str, &str, Option<&str>); 7] = [
        (
            "t1 mprage",
            "MPRAGE",
            "ORIGINAL\\PRIMARY\\M\\ND",
            Some("*tfl3d1_16ns"),
        ),
        (
            "symri mdme",
            "SyMRI",
            "ORIGINAL\\PRIMARY\\M\\ND",
            Some("*mdme2d"),
        ),
        (
            "symri t1w synthetic",
            "SyMRI",
            "DERIVED\\PRIMARY\\T1W_SYNTHETIC",
            None,
        ),
        ("swi mag", "SWI", "ORIGINAL\\PRIMARY\\M\\ND", None),
        ("swi pha", "SWI", "ORIGINAL\\PRIMARY\\P\\ND", None),
        ("swi", "SWI", "DERIVED\\PRIMARY\\SWI\\ND", None),
        ("swi minip", "SWI", "DERIVED\\PRIMARY\\MNIP\\ND", None),
    ];
    for (i, (description, protocol, image_type, sequence)) in series.iter().enumerate() {
        let study = "1.2.14.A";
        let uid = format!("{study}.{}", i + 1);
        let sop = format!("{uid}.1");
        let mut e = synth::minimal_mr(study, &uid, &sop);
        e.extend([
            synth::text(tags::PATIENT_ID, VR::LO, "S-0001"),
            synth::text(tags::STUDY_DATE, VR::DA, "20261014"),
            synth::text(tags::SERIES_DESCRIPTION, VR::LO, description),
            synth::text(tags::PROTOCOL_NAME, VR::LO, protocol),
            synth::text(tags::IMAGE_TYPE, VR::CS, image_type),
            synth::text(tags::MANUFACTURER, VR::LO, "SIEMENS"),
            synth::text(tags::MR_ACQUISITION_TYPE, VR::CS, "2D"),
        ]);
        if let Some(name) = sequence {
            e.push(synth::text(tags::SEQUENCE_NAME, VR::SH, name));
        }
        tree.file(
            &format!("derivatives/dcm-anon/{study}/{sop}"),
            &synth::part10(&MetaFields::mr(&sop), &e, true),
        );
    }
    run(&home, &["key", "add", "k"], Some("a serve test key\n"));
    match dsn {
        Some(dsn) => {
            nils_registry::Store::connect_postgres(dsn, FAMILIES_SCHEMA)
                .unwrap()
                .batch(&format!(
                    "DROP SCHEMA IF EXISTS {FAMILIES_SCHEMA} CASCADE; DROP SCHEMA IF EXISTS {FAMILIES_SCHEMA}_linkage CASCADE"
                ))
                .unwrap();
            run(
                &home,
                &[
                    "init",
                    "--backend",
                    "postgres",
                    "--dsn",
                    dsn,
                    "--schema",
                    FAMILIES_SCHEMA,
                    "--key",
                    "k",
                ],
                None,
            );
        }
        None => {
            run(&home, &["init", "--key", "k"], None);
        }
    }
    run(
        &home,
        &[
            "place",
            "add",
            "exam",
            tree.path().to_str().unwrap(),
            "--role",
            "source",
            "--patient-id",
            "id-type:patient-id",
            "--subjects",
            "map",
        ],
        None,
    );
    let map = home.file("map.csv", b"PatientID,subject_code\nS-0001,fam-0001\n");
    run(
        &home,
        &[
            "linkage",
            "import",
            map.to_str().unwrap(),
            "--id-column",
            "PatientID",
            "--code-column",
            "subject_code",
        ],
        None,
    );
    run(
        &home,
        &["digest", "--name", "exam", "--no-private", "@exam"],
        None,
    );
    run(&home, &["fingerprint"], None);
    run(
        &home,
        &["classify", "--pack-dir", packs().to_str().unwrap()],
        None,
    );
    run(&home, &["session", "rebuild"], None);

    // five requests: the dataset's scans, Browse's, a visit's stacks, the
    // subject's visits and the question; with four, the last was answered
    // only when the other worker was still up
    let server = Server::start(
        &home,
        5,
        &[
            "--auth",
            "token",
            "--token",
            "a-reviewer-token-of-len=rev@lab:reader,reviewer",
        ],
        &[],
    );
    let reviewer = Some("a-reviewer-token-of-len");
    let by_series =
        |doc: &serde_json::Value| -> std::collections::BTreeMap<String, serde_json::Value> {
            doc["scans"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| {
                    (
                        s["series_description"].as_str().unwrap().to_string(),
                        s.clone(),
                    )
                })
                .collect()
        };
    // the dataset's door and Browse's, every scan of the registry
    let (status, dataset) = server.request("GET", "/api/datasets/exam/scans", None, reviewer);
    assert_eq!(status, 200, "{dataset}");
    let (status, browse) = server.request("GET", "/api/scans", None, reviewer);
    assert_eq!(status, 200, "{browse}");
    // and Browse's door of one session's stacks
    let session = dataset["scans"][0]["session"]["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("a session: {dataset}"));
    let (status, visit) = server.request(
        "GET",
        &format!("/api/sessions/{session}/stacks"),
        None,
        reviewer,
    );
    assert_eq!(status, 200, "{visit}");
    // and the subject's visits, whose kinds line counts SyMRI's acquisition
    // with SyMRI, as its folder holds it, and an SWI's phase with the SWI, as
    // its box holds it, never as Other (2026-10-14)
    let subject = dataset["scans"][0]["subject"]["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("a subject: {dataset}"));
    let (status, visits) = server.request(
        "GET",
        &format!("/api/datasets/exam/subjects/{subject}/visits"),
        None,
        reviewer,
    );
    assert_eq!(status, 200, "{visits}");
    // a question reads of every stack the family the doors say (the stack
    // field `acquisition_family`, engine 1.0.0-beta.26)
    let asked = families_asked(&server, reviewer);
    server.finish();
    assert_eq!(asked, families_said(&dataset), "{dataset}");
    assert_eq!(asked.len(), 7, "{asked:?}");
    let one = &visits["visits"][0];
    let kinds: std::collections::BTreeMap<String, i64> = one["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| {
            (
                k["kind"].as_str().unwrap().to_string(),
                k["scans"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(kinds.get("SyMRI"), Some(&2), "{visits}");
    assert_eq!(one["symri"], 2, "{visits}");
    // and an SWI's phase, which has no weighting, with the SWI, as its box
    // holds it: the SWI's phase, processed image and minIP; its magnitude
    // is told by its T2*w
    assert_eq!(kinds.get("SWI"), Some(&3), "{visits}");
    assert_eq!(kinds.get("T2*w"), Some(&1), "{visits}");
    // every scan once, and none of them Other
    assert_eq!(kinds.values().sum::<i64>(), 7, "{visits}");
    assert_eq!(kinds.get("Other"), None, "{visits}");

    for doc in [&dataset, &browse, &visit] {
        let scans = by_series(doc);
        assert_eq!(scans.len(), 7, "{doc}");
        let said = |series: &str, key: &str| scans[series][key].clone();
        // what the pack made of each, as the release reads it
        assert_eq!(
            said("symri mdme", "axes")["disposition"],
            "working_scan",
            "{doc}"
        );
        assert_eq!(
            said("symri mdme", "axes")["provenance"],
            "RawRecon",
            "{doc}"
        );
        assert_eq!(
            said("swi minip", "axes")["provenance"],
            "ProjectionDerived",
            "{doc}"
        );
        assert_eq!(said("swi mag", "axes")["provenance"], "RawRecon", "{doc}");
        for (series, family) in [
            ("symri mdme", "symri"),
            ("symri t1w synthetic", "symri"),
            ("swi mag", "swi"),
            ("swi pha", "swi"),
            ("swi", "swi"),
            ("swi minip", "swi"),
        ] {
            assert_eq!(
                said(series, "acquisition_family"),
                family,
                "{series}: {doc}"
            );
            assert_eq!(said(series, "family"), family, "{series}: {doc}");
        }
        assert_eq!(
            said("t1 mprage", "acquisition_family"),
            serde_json::Value::Null,
            "{doc}"
        );
        assert_eq!(said("t1 mprage", "family"), "plain", "{doc}");
        // SyMRI's acquisition is anatomical, in SyMRI's folder, as its
        // synthetic contrast is (record 55 C4); never under other
        for series in ["symri mdme", "symri t1w synthetic"] {
            assert_eq!(said(series, "datatype"), "anat", "{series}: {doc}");
            assert_eq!(said(series, "folder"), "anat/SyMRI", "{series}: {doc}");
        }
        assert_eq!(said("swi minip", "datatype"), "anat", "{doc}");
    }

    // the review of 2026-10-15: a person corrects the SWI's phase on an axis
    // its route decided (its construct is the magnitude's, say); the route
    // no longer makes it the SWI's, in the kinds line and the boxes alike,
    // as the classification stands with the decision in force
    let phase = by_series(&dataset)["swi pha"]["stack"]
        .as_i64()
        .unwrap_or_else(|| panic!("the phase's stack: {dataset}"));
    let mut store = match dsn {
        Some(dsn) => nils_registry::Store::connect_postgres(dsn, FAMILIES_SCHEMA).unwrap(),
        None => nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap(),
    };
    store
        .batch(&format!(
            "INSERT INTO {} (scope, ref, axis, value, actor, author_kind, decided_at) \
             VALUES ('stack', '{phase}', 'construct', 'Magnitude', 'a person', 'person', \
             '2026-10-15T00:00:00Z')",
            store.qualified("decision")
        ))
        .unwrap();
    // a door that writes a decision advances the epoch with its audit row,
    // which is what tells an answer kept before it from one asked after
    // it; the row written by hand here says so the same way
    nils_registry::home::next_epoch_in(&mut store).unwrap();
    drop(store);
    let server = Server::start(
        &home,
        2,
        &[
            "--auth",
            "token",
            "--token",
            "a-reviewer-token-of-len=rev@lab:reader,reviewer",
        ],
        &[],
    );
    let (status, visits) = server.request(
        "GET",
        &format!("/api/datasets/exam/subjects/{subject}/visits"),
        None,
        reviewer,
    );
    assert_eq!(status, 200, "{visits}");
    let (status, dataset) = server.request("GET", "/api/datasets/exam/scans", None, reviewer);
    assert_eq!(status, 200, "{dataset}");
    // and a question asked after the decision reads the phase as the
    // doors now say it: of no family
    let asked = families_asked(&server, reviewer);
    server.finish();
    assert_eq!(asked, families_said(&dataset), "{dataset}");
    assert_eq!(
        asked[&phase],
        serde_json::Value::String("none".into()),
        "{asked:?}"
    );
    let kinds: std::collections::BTreeMap<String, i64> = visits["visits"][0]["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| {
            (
                k["kind"].as_str().unwrap().to_string(),
                k["scans"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(kinds.get("SWI"), Some(&2), "{visits}");
    assert_eq!(kinds.get("Other"), Some(&1), "{visits}");
    let scans = by_series(&dataset);
    assert_eq!(
        scans["swi pha"]["acquisition_family"],
        serde_json::Value::Null,
        "{dataset}"
    );
    assert_eq!(scans["swi pha"]["family"], "plain", "{dataset}");
    // its siblings no person corrected stay the SWI's
    assert_eq!(scans["swi mag"]["acquisition_family"], "swi", "{dataset}");
}

/// Record 55 H3 (Nima's ruling of 2026-10-09): what the pack decided without
/// asking is kept on the stack and shown at the explain and why doors; what
/// the pack cannot rank has a door of its own for whoever tunes the pack;
/// and the pack door says which axes matter and where a missing answer is
/// asked.
#[test]
fn the_pack_decides_and_its_doors_show_what_it_decided_over() {
    let home = TempDir::new("serve-h3-home");
    let dir = TempDir::new("serve-h3-src");
    let sop = "1.2.3.H.1.1";
    let mut e = synth::minimal_mr("1.2.3.H", "1.2.3.H.1", sop);
    e.extend([
        synth::text(tags::PATIENT_ID, VR::LO, "P1"),
        synth::text(tags::SERIES_DESCRIPTION, VR::LO, "sag t1 cervical cerebral"),
        synth::text(tags::BODY_PART_EXAMINED, VR::CS, "SPINE"),
        synth::text(tags::SCANNING_SEQUENCE, VR::CS, "SE"),
        synth::text(tags::REPETITION_TIME, VR::DS, "600"),
        synth::text(tags::ECHO_TIME, VR::DS, "12"),
        synth::text(tags::IMAGE_TYPE, VR::CS, "ORIGINAL\\PRIMARY\\M\\ND"),
    ]);
    dir.file(
        &format!("h/{sop}"),
        &synth::part10(&MetaFields::mr(sop), &e, true),
    );
    run(&home, &["key", "add", "k"], Some("a serve test key\n"));
    run(&home, &["init", "--key", "k"], None);
    run(
        &home,
        &[
            "digest",
            "--name",
            "h",
            "--no-private",
            dir.path().to_str().unwrap(),
        ],
        None,
    );
    run(&home, &["fingerprint"], None);
    let said = run(
        &home,
        &["classify", "--pack-dir", packs().to_str().unwrap()],
        None,
    );
    assert!(said.contains("overrides"), "{said}");
    let text = run(
        &home,
        &["explain", "1", "--pack-dir", packs().to_str().unwrap()],
        None,
    );
    assert!(
        text.contains(
            "body_part spine by body_part/spine over body_part/brain (brain), by rule order"
        ),
        "{text}"
    );

    let server = Server::start(&home, 5, &[], &[]);
    // nothing the pack decided is a question
    let (status, doc) = server.request("GET", "/api/explain/1", None, None);
    assert_eq!(status, 200, "{doc}");
    assert!(
        doc["review"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| !i["kind"].as_str().unwrap().ends_with(":conflict")),
        "{doc}"
    );
    let o = doc["notes"]["overrides"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["axis"] == "body_part")
        .cloned()
        .unwrap_or_else(|| panic!("{doc}"));
    assert_eq!(o["value"], "spine", "{o}");
    assert_eq!(o["other"], "brain", "{o}");
    assert_eq!(o["rank"], "rule_order", "{o}");
    assert_eq!(o["by"]["rule"], "spine", "{o}");
    assert_eq!(o["over"]["tier"], "keywords", "{o}");
    // the auth is off, so detail is sensitive and the words show
    assert!(!o["over"]["matched"].as_str().unwrap().is_empty(), "{o}");

    // the why door gives the axis the rule it was decided over
    let (status, why) = server.request("GET", "/api/stacks/1/why", None, None);
    assert_eq!(status, 200, "{why}");
    let body_part = why["axes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["axis"] == "body_part")
        .cloned()
        .unwrap_or_else(|| panic!("{why}"));
    assert!(
        body_part["overridden"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["rule"] == "brain" && v["value"] == "brain" && v["rank"] == "rule_order"),
        "{body_part}"
    );
    assert!(why["unresolved"].is_array(), "{why}");

    // what the pack cannot rank: nothing here
    let (status, d) = server.request("GET", "/api/packs/mri/disagreements", None, None);
    assert_eq!(status, 200, "{d}");
    assert_eq!(d["pack"], "mri", "{d}");
    assert_eq!(d["stacks"], 0, "{d}");
    assert_eq!(d["pairs"], serde_json::json!([]), "{d}");

    // the axes that matter, and where a missing answer is asked
    let (status, pack) = server.request("GET", "/api/packs/mri", None, None);
    assert_eq!(status, 200, "{pack}");
    assert_eq!(
        pack["review"]["asks_missing"],
        serde_json::json!(["base"]),
        "{pack}"
    );
    assert_eq!(
        pack["review"]["by_model"],
        serde_json::json!(["body_part", "body_region", "post_contrast"]),
        "{pack}"
    );
    assert!(pack["review"]["matters"]["base"].is_array(), "{pack}");
    assert!(
        pack["review"]["matters"]["contrast_mix"].is_null(),
        "{pack}"
    );
    let (status, review) = server.request("GET", "/api/review?status=open", None, None);
    assert_eq!(status, 200, "{review}");
    assert!(
        review["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| !i["kind"].as_str().unwrap().starts_with("body_part:")),
        "{review}"
    );
    server.finish();
}

/// Record 55 H3: the split note is information. A series a split left as
/// stacks of one image each (here six echoes of one slice, each stating its
/// echo time, which no fold joins) is noted on those stacks, shown on each
/// scan of its dataset and counted on the sources door, and is never part of
/// what needs a look.
#[test]
fn the_split_note_is_shown_on_the_scans_and_counted_beside_the_questions() {
    let home = TempDir::new("serve-split-home");
    let dir = TempDir::new("serve-split-src");
    let write = |series: &str, echo: u32, instance: &str| {
        let sop = format!("1.2.3.F.{series}.{echo}.{instance}");
        let mut e = synth::minimal_mr("1.2.3.F", &format!("1.2.3.F.{series}"), &sop);
        e.extend([
            synth::text(tags::PATIENT_ID, VR::LO, "P1"),
            synth::text(tags::SERIES_DESCRIPTION, VR::LO, "ax flow"),
            synth::text(tags::SCANNING_SEQUENCE, VR::CS, "GR"),
            synth::text(tags::SEQUENCE_NAME, VR::SH, "*pc2d1"),
            synth::text(tags::IMAGE_TYPE, VR::CS, "ORIGINAL\\PRIMARY\\M\\ND"),
            synth::text(tags::ECHO_TIME, VR::DS, &(2 * echo).to_string()),
            synth::text(tags::REPETITION_TIME, VR::DS, "30.0"),
            synth::text(tags::ECHO_NUMBERS, VR::IS, &echo.to_string()),
        ]);
        dir.file(
            &format!("derivatives/dcm-anon/{series}/{echo}-{instance}"),
            &synth::part10(&MetaFields::mr(&sop), &e, true),
        );
    };
    for echo in 1..=6 {
        write("1", echo, "1");
        write("2", echo, "1");
        write("2", echo, "2");
    }
    run(&home, &["key", "add", "k"], Some("a serve test key\n"));
    run(&home, &["init", "--key", "k"], None);
    run(
        &home,
        &[
            "place",
            "add",
            "flow",
            dir.path().to_str().unwrap(),
            "--role",
            "source",
            "--patient-id",
            "id-type:patient-id",
            "--subjects",
            "map",
        ],
        None,
    );
    let map = home.file("map.csv", b"PatientID,subject_code\nP1,mapped-0001\n");
    run(
        &home,
        &[
            "linkage",
            "import",
            map.to_str().unwrap(),
            "--id-column",
            "PatientID",
            "--code-column",
            "subject_code",
        ],
        None,
    );
    run(
        &home,
        &["digest", "--name", "flow", "--no-private", "@flow"],
        None,
    );
    run(&home, &["fingerprint"], None);
    run(
        &home,
        &["classify", "--pack-dir", packs().to_str().unwrap()],
        None,
    );

    let server = Server::start(&home, 2, &[], &[]);
    let (status, doc) = server.request("GET", "/api/sources", None, None);
    assert_eq!(status, 200, "{doc}");
    let flow = doc["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "flow")
        .cloned()
        .unwrap_or_else(|| panic!("{doc}"));
    let totals = &flow["totals"];
    assert_eq!(totals["stacks"], 12, "{totals}");
    assert_eq!(
        totals["noted"],
        serde_json::json!({"split:one_image_per_stack": 6}),
        "{totals}"
    );
    assert!(
        totals["need_a_look"]
            .get("split:one_image_per_stack")
            .is_none(),
        "{totals}"
    );
    let (status, page) = server.request("GET", "/api/datasets/flow/scans", None, None);
    assert_eq!(status, 200, "{page}");
    let noted: Vec<&serde_json::Value> = page["scans"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| !s["notes"].as_array().unwrap().is_empty())
        .collect();
    assert_eq!(noted.len(), 6, "{page}");
    for s in &noted {
        assert_eq!(s["notes"][0]["kind"], "split:one_image_per_stack", "{s}");
        assert_eq!(s["notes"][0]["value"], "multi_echo", "{s}");
        assert_eq!(s["images"], 1, "{s}");
        assert!(
            s["questions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|q| !q.as_str().unwrap().starts_with("split")),
            "{s}"
        );
    }
    server.finish();
}

/// #451: a rehearsal over more stacks than the door answers at once is a
/// job whose result is the report the door would have answered; a scope
/// over the cap is refused, naming it; and a queued rehearsal is cancelled
/// like any job.
#[test]
fn a_large_rehearsal_is_a_job_and_one_over_the_cap_is_refused() {
    let home = registry();
    let ops = r#"{"operations": [
        {"op": "add_words", "axis": "post_contrast", "value": "given", "words": ["mprage"],
         "reason": "a test word", "evidence": "this test"}
    ], "examples": 3}"#;
    let server = Server::start(&home, 1, &[], &[]);
    let (status, at_once) = server.request("POST", "/api/packs/mri/rehearse", Some(ops), None);
    assert_eq!(status, 200, "{at_once}");
    server.finish();

    let server = Server::start(&home, 1, &[], &[("NILS_REHEARSE_CAP", "1")]);
    let (status, refused) = server.request("POST", "/api/packs/mri/rehearse", Some(ops), None);
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["cap"], 1, "{refused}");
    assert_eq!(refused["stacks"], 2, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("the 1 one rehearsal replays"),
        "{refused}"
    );
    server.finish();

    let server = Server::start(&home, 2, &[], &[("NILS_REHEARSE_AT_ONCE", "1")]);
    let (status, queued) = server.request("POST", "/api/packs/mri/rehearse", Some(ops), None);
    assert_eq!(status, 202, "{queued}");
    assert_eq!(queued["state"], "queued", "{queued}");
    assert_eq!(queued["stacks"], 2, "{queued}");
    let job = queued["job"].as_i64().unwrap();
    let (status, dropped) = server.request("POST", "/api/packs/mri/rehearse", Some(ops), None);
    assert_eq!(status, 202, "{dropped}");
    let dropped = dropped["job"].as_i64().unwrap();
    server.finish();
    run(&home, &["jobs", "cancel", &dropped.to_string()], None);
    let packs = packs();
    let mut worker = nils();
    let out = worker
        .arg("--registry")
        .arg(home.path())
        .args(["jobs", "work", "--once"])
        .env("USER", "anna")
        .env("HOSTNAME", "ward-3")
        .env("NILS_PACK_DIR", &packs)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut store = nils_registry::Store::open_sqlite(&home.path().join("registry.db")).unwrap();
    let row = |store: &mut nils_registry::Store, id: i64| -> (String, serde_json::Value) {
        let r = &store
            .query(
                &format!("SELECT state, result FROM job WHERE id = {id}"),
                &[],
            )
            .unwrap()[0];
        (
            r.text(0).unwrap().to_string(),
            r.opt_text(1)
                .unwrap()
                .map(|t| serde_json::from_str(t).unwrap())
                .unwrap_or(serde_json::Value::Null),
        )
    };
    let (state, result) = row(&mut store, job);
    assert_eq!(state, "done", "{result}");
    for key in [
        "pack", "patch", "ships", "scope", "moved", "axes", "names", "picks", "review", "answers",
    ] {
        assert_eq!(result[key], at_once[key], "{key}");
    }
    assert_eq!(row(&mut store, dropped).0, "cancelled");
}

/// Record 56 §5.4, §5.5: a rule change's effect on the sorting, at the door
/// and at the keyboard. The operations are applied to a copy of the pack and
/// the registry is sorted both ways; nothing is written, and an operation
/// that cannot apply is refused with why.
#[test]
fn a_rule_change_is_rehearsed_over_the_registry_and_nothing_is_written() {
    let home = registry();
    let server = Server::start(&home, 5, &[], &[]);
    let ops = r#"{"operations": [
        {"op": "add_words", "axis": "post_contrast", "value": "given", "words": ["mprage"],
         "reason": "a test word", "evidence": "this test"},
        {"op": "silence", "when": {"axis": "technique", "is": "MRS"},
         "reason": "a spectrum is nobody's question", "evidence": "this test"}
    ], "examples": 3}"#;
    let (status, doc) = server.request("POST", "/api/packs/mri/rehearse", Some(ops), None);
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["scope"]["stacks"], 2, "{doc}");
    assert_eq!(doc["moved"]["stacks"], 2, "{doc}");
    let pc = doc["axes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["axis"] == "post_contrast")
        .unwrap_or_else(|| panic!("{doc}"));
    assert_eq!(pc["transitions"][0]["from"], "", "{doc}");
    assert_eq!(pc["transitions"][0]["to"], "given", "{doc}");
    assert_eq!(pc["transitions"][0]["stacks"], 2, "{doc}");
    // the registry's stacks name no maker and no dataset, and say so
    assert_eq!(pc["transitions"][0]["makes"]["(none)"], 2, "{doc}");
    assert_eq!(pc["transitions"][0]["datasets"]["(none)"], 2, "{doc}");
    assert_eq!(
        pc["transitions"][0]["examples"].as_array().unwrap().len(),
        2,
        "{doc}"
    );
    assert_eq!(doc["names"]["descriptive"]["changed"], 2, "{doc}");
    assert_eq!(doc["ships"]["as"], "rules release", "{doc}");
    assert_eq!(doc["patch"]["cases"]["held"], true, "{doc}");
    assert!(doc["review"]["by_kind"].is_array(), "{doc}");
    assert_eq!(
        doc["patch"]["applied"].as_array().unwrap().len(),
        2,
        "{doc}"
    );
    assert!(doc["seconds"]["total"].is_number(), "{doc}");
    // nothing was written: the stacks are as they were
    let (status, explain) = server.request("GET", "/api/explain/1", None, None);
    assert_eq!(status, 200, "{explain}");
    assert!(
        explain["axes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["axis"] != "post_contrast" || a["value"] != "given"),
        "{explain}"
    );
    // an operation that cannot apply says why, and a patch of another pack
    // or a pack the engine does not serve is refused
    let bad = r#"{"operations": [{"op": "move_set", "set": "symri", "after": "swi", "reason": "r", "evidence": "e"}]}"#;
    let (status, doc) = server.request("POST", "/api/packs/mri/rehearse", Some(bad), None);
    assert_eq!(status, 400, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap()
            .contains("already runs after swi"),
        "{doc}"
    );
    let other = r#"{"patch": {"patch": 1, "pack": "ct", "reason": "r", "evidence": "e", "operations": [{"op": "by_model", "axis": "base"}]}}"#;
    let (status, doc) = server.request("POST", "/api/packs/mri/rehearse", Some(other), None);
    assert_eq!(status, 400, "{doc}");
    let (status, doc) = server.request("POST", "/api/packs/ct/rehearse", Some(ops), None);
    assert_eq!(status, 404, "{doc}");
    server.finish();

    // the keyboard says the same, and a pack edit is written as a diff
    let dir = TempDir::new("rehearse-ops");
    let file = dir.path().join("ops.yml");
    std::fs::write(
        &file,
        "patch: 1\npack: mri\nreason: a test word\nevidence: this test\noperations:\n  - {op: add_words, axis: post_contrast, value: given, words: [mprage]}\n",
    )
    .unwrap();
    let packs = packs();
    let out = run(
        &home,
        &[
            "pack",
            "rehearse",
            "--ops",
            file.to_str().unwrap(),
            "--pack-dir",
            packs.to_str().unwrap(),
        ],
        None,
    );
    assert!(out.contains("moved: 2 stacks"), "{out}");
    assert!(out.contains("post_contrast: 2 moved"), "{out}");
    assert!(out.contains("ships as a rules release: mri"), "{out}");
    let written = dir.path().join("mri-next");
    let out = run(
        &home,
        &[
            "pack",
            "apply",
            packs.join("mri").to_str().unwrap(),
            "--ops",
            file.to_str().unwrap(),
            "--out",
            written.to_str().unwrap(),
        ],
        None,
    );
    assert!(out.contains("written to"), "{out}");
    assert!(out.contains("pack.yml"), "{out}");
    let manifest = std::fs::read_to_string(written.join("pack.yml")).unwrap();
    assert!(
        manifest.contains("'mprage'") || manifest.contains("mprage"),
        "the word is in"
    );
    assert!(
        manifest.contains("# The order the rule sets run in."),
        "the manifest kept its comments"
    );
}

const JOBS_PACKS_SCHEMA: &str = "nils_jobs_packs";

/// A job the worker runs reads packs from the deployment's pack directory
/// when its own command line names none, whoever queued it: a person's
/// `nils jobs enqueue`, which the door never sees, or the door itself. The
/// server is started with `--pack-dir` and finds no packs anywhere else
/// (an empty home, no `NILS_PACK_DIR`); a command line that names its own
/// pack directory keeps it.
#[test]
fn a_queued_job_reads_the_deployments_packs_when_it_names_none() {
    jobs_pack_dir_sweep(None);
}

/// The same on Postgres.
#[test]
fn a_queued_job_reads_the_deployments_packs_on_postgres_too() {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
        return;
    };
    jobs_pack_dir_sweep(Some(&dsn));
    nils_registry::Store::connect_postgres(&dsn, JOBS_PACKS_SCHEMA)
        .unwrap()
        .batch(&format!(
            "DROP SCHEMA IF EXISTS {JOBS_PACKS_SCHEMA} CASCADE; DROP SCHEMA IF EXISTS {JOBS_PACKS_SCHEMA}_linkage CASCADE"
        ))
        .unwrap();
}

fn jobs_pack_dir_sweep(dsn: Option<&str>) {
    let home = TempDir::new("jobs-packs-home");
    let tree = TempDir::new("jobs-packs-src");
    // the server's HOME and data home: no pack in either
    let bare = TempDir::new("jobs-packs-bare");
    let sop = "1.2.3.A.1.1";
    let mut e = synth::minimal_mr("1.2.3.A", "1.2.3.A.1", sop);
    e.push(synth::text(tags::PATIENT_ID, VR::LO, "P1"));
    e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, "t1 mprage"));
    tree.file(
        &format!("1.2.3.A/{sop}"),
        &synth::part10(&MetaFields::mr(sop), &e, true),
    );
    run(&home, &["key", "add", "k"], Some("a serve test key\n"));
    match dsn {
        Some(dsn) => {
            nils_registry::Store::connect_postgres(dsn, JOBS_PACKS_SCHEMA)
                .unwrap()
                .batch(&format!(
                    "DROP SCHEMA IF EXISTS {JOBS_PACKS_SCHEMA} CASCADE; DROP SCHEMA IF EXISTS {JOBS_PACKS_SCHEMA}_linkage CASCADE"
                ))
                .unwrap();
            run(
                &home,
                &[
                    "init",
                    "--backend",
                    "postgres",
                    "--dsn",
                    dsn,
                    "--schema",
                    JOBS_PACKS_SCHEMA,
                    "--key",
                    "k",
                ],
                None,
            );
        }
        None => {
            run(&home, &["init", "--key", "k"], None);
        }
    }
    run(
        &home,
        &[
            "digest",
            "--name",
            "a",
            "--no-private",
            tree.path().to_str().unwrap(),
        ],
        None,
    );
    run(&home, &["fingerprint"], None);
    let share = bare.path().join("share");
    let server = Server::start(
        &home,
        1000,
        &[
            "--worker",
            "--auth",
            "token",
            "--token",
            "an-operator-token-of-len=ops@lab:operator",
        ],
        &[
            ("HOME", bare.path().to_str().unwrap()),
            ("XDG_DATA_HOME", share.to_str().unwrap()),
            ("XDG_CONFIG_HOME", bare.path().to_str().unwrap()),
        ],
    );
    let ops = Some("an-operator-token-of-len");
    // until a job is over, two minutes at most; the job as the registry has it
    let wait = |job: i64| -> serde_json::Value {
        let since = std::time::Instant::now();
        loop {
            let shown: serde_json::Value = serde_json::from_str(&run(
                &home,
                &["jobs", "show", &job.to_string(), "--json"],
                None,
            ))
            .unwrap();
            if matches!(
                shown["state"].as_str(),
                Some("done" | "failed" | "cancelled")
            ) || since.elapsed().as_secs() >= 120
            {
                return shown;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    };
    let enqueue = |words: &[&str]| -> i64 {
        let mut args = vec!["jobs", "enqueue", "--"];
        args.extend_from_slice(words);
        let out = run(&home, &args, None);
        out.split(|c: char| !c.is_ascii_digit())
            .find(|w| !w.is_empty())
            .unwrap_or_else(|| panic!("no job id in {out:?}"))
            .parse()
            .unwrap()
    };

    // a person's queued sort: the command line names no packs, the server's
    // are used
    let by_hand = wait(enqueue(&["classify", "--pack", "mri"]));
    assert_eq!(by_hand["state"], "done", "{by_hand}");
    // the sort the desk queues at the door
    let (status, queued) = server.request(
        "POST",
        "/api/jobs",
        Some(r#"{"command": ["classify", "--pack", "mri", "--name", "again"]}"#),
        ops,
    );
    assert_eq!(status, 202, "{queued}");
    let door = wait(queued["job"].as_i64().unwrap());
    assert_eq!(door["state"], "done", "{door}");
    // the pick run reads packs as well
    let picks = wait(enqueue(&["pick", "run", "--pack", "mri"]));
    assert!(
        !picks["error"]
            .as_str()
            .unwrap_or_default()
            .contains("no pack directory"),
        "{picks}"
    );
    // a command line that names its own packs keeps them: this directory has
    // none, and the job says so instead of reading the server's
    let own = wait(enqueue(&[
        "classify",
        "--pack",
        "mri",
        "--pack-dir",
        bare.path().to_str().unwrap(),
    ]));
    assert_eq!(own["state"], "failed", "{own}");
}

/// 7b, decision 8 of 2026-10-30: the stored header facts of a stack, at the
/// keyboard (`nils explain <stack> --header`) and at the door
/// (`GET /api/stacks/{stack}/header`), the same document, from a header that
/// carries a patient's name, birth date, identifiers and address, none of
/// which is in either answer.
#[test]
fn the_header_facts_of_a_stack_are_told_without_what_names_a_person() {
    let home = TempDir::new("serve-header-home");
    let dir = TempDir::new("serve-header-src");
    let sop = "1.2.3.HF.1.1";
    let mut e = synth::minimal_mr("1.2.3.HF", "1.2.3.HF.1", sop);
    e.extend([
        synth::text(tags::PATIENT_ID, VR::LO, "197001011234"),
        synth::text(tags::PATIENT_NAME, VR::PN, "Doeberg^Janette"),
        synth::text(tags::PATIENT_BIRTH_DATE, VR::DA, "19700101"),
        synth::text(tags::PATIENT_ADDRESS, VR::LO, "Hemvagen 12 Stockholm"),
        synth::text(dicom_core::Tag(0x0010, 0x1000), VR::LO, "19700101-1234"),
        synth::text(tags::INSTITUTION_NAME, VR::LO, "Nordsjukhuset"),
        synth::text(tags::SERIES_DESCRIPTION, VR::LO, "sag t1 cervical"),
        synth::text(tags::SCANNING_SEQUENCE, VR::CS, "SE"),
        synth::text(tags::REPETITION_TIME, VR::DS, "600"),
        synth::text(tags::ECHO_TIME, VR::DS, "12"),
        synth::text(tags::ECHO_NUMBERS, VR::IS, "1"),
        synth::text(tags::IMAGE_TYPE, VR::CS, "ORIGINAL\\PRIMARY\\M\\ND"),
    ]);
    dir.file(
        &format!("h/{sop}"),
        &synth::part10(&MetaFields::mr(sop), &e, true),
    );
    run(&home, &["key", "add", "k"], Some("a serve test key\n"));
    run(&home, &["init", "--key", "k"], None);
    run(
        &home,
        &[
            "digest",
            "--name",
            "h",
            "--no-private",
            dir.path().to_str().unwrap(),
        ],
        None,
    );
    // before the stack is fingerprinted its file count is still told
    let early = run(&home, &["explain", "1", "--header", "--json"], None);
    let early: serde_json::Value = serde_json::from_str(&early).unwrap();
    assert_eq!(early["files"], 1, "{early}");
    run(&home, &["fingerprint"], None);

    let pack_dir = packs();
    let pack_dir = pack_dir.to_str().unwrap();
    let json_text = run(
        &home,
        &["explain", "1", "--header", "--json", "--pack-dir", pack_dir],
        None,
    );
    let cli: serde_json::Value = serde_json::from_str(&json_text).unwrap();
    let words = run(
        &home,
        &["explain", "1", "--header", "--pack-dir", pack_dir],
        None,
    );
    assert!(words.contains("echo_time"), "{words}");
    assert!(words.contains("image_type"), "{words}");

    let server = Server::start(&home, 5, &[], &[]);
    let (status, door) = server.request("GET", "/api/stacks/1/header", None, None);
    assert_eq!(status, 200, "{door}");
    // the keyboard and the door answer one document
    assert_eq!(cli, door);
    assert_eq!(door["stack"], 1, "{door}");
    assert_eq!(door["files"], 1, "{door}");
    assert_eq!(door["fingerprint"]["echo_numbers"], 1, "{door}");
    assert_eq!(door["fingerprint"]["echo_time"], 12.0, "{door}");
    assert_eq!(
        door["fingerprint"]["image_type"], "ORIGINAL\\PRIMARY\\M\\ND",
        "{door}"
    );
    assert_eq!(
        door["texts"]["series_description"], "sag t1 cervical",
        "{door}"
    );

    // no name, birth date, identifier, address or institution, anywhere
    for text in [&door.to_string(), &json_text, &words] {
        for secret in [
            "Doeberg",
            "Janette",
            "19700101",
            "197001011234",
            "1234",
            "Hemvagen",
            "Nordsjukhuset",
        ] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }

    // a stack that is not in the registry
    let (status, _) = server.request("GET", "/api/stacks/999/header", None, None);
    assert_eq!(status, 404);
}
