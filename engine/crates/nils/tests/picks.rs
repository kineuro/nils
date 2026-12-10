// SPDX-License-Identifier: AGPL-3.0-only
//! Record 42 S3, a person's pick: it survives `nils pick run`, the ask sees
//! it, withdrawing it lets the run's pick apply again, and a session whose
//! pick is ambiguous is a `pick.border` item in `nils review list`. On
//! SQLite always, and on Postgres where a test DSN is set.

use std::io::Write as _;
use std::process::{Command, Stdio};

use nils_dicom::synth::TempDir;
use nils_registry::Store;

fn nils() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nils"))
}

fn packs() -> String {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../packs")
        .to_str()
        .unwrap()
        .to_string()
}

struct Home {
    dir: TempDir,
    /// The Postgres DSN and schema, when the registry lives there.
    pg: Option<(String, String)>,
}

impl Home {
    fn run(&self, args: &[&str], stdin: Option<&str>) -> (bool, String, String) {
        let mut child = nils()
            .arg("--registry")
            .arg(self.dir.path())
            .args(args)
            .env("USER", "anna")
            .env("HOSTNAME", "ward-3")
            .env_remove("NILS_DSN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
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

    fn ok(&self, args: &[&str]) -> String {
        let (good, out, err) = self.run(args, None);
        assert!(good, "nils {args:?} failed: {err}\n{out}");
        out
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let out = self.ok(args);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{args:?}: {e}: {out}"))
    }

    fn store(&self) -> Store {
        match &self.pg {
            Some((dsn, schema)) => Store::connect_postgres(dsn, schema).unwrap(),
            None => Store::open_sqlite(&self.dir.path().join("registry.db")).unwrap(),
        }
    }
}

/// A synthetic registry with its sessions built, and `role t1w` on every
/// T1w stack, which is what a classify under the pack would say and the
/// generator does not write.
fn registry(pg: Option<(String, String)>) -> Home {
    let home = Home {
        dir: TempDir::new("picks-home"),
        pg,
    };
    let (good, _, err) = home.run(&["key", "add", "k"], Some("a picks test key\n"));
    assert!(good, "{err}");
    match &home.pg {
        Some((dsn, schema)) => {
            home.ok(&[
                "init",
                "--backend",
                "postgres",
                "--dsn",
                dsn,
                "--schema",
                schema,
                "--key",
                "k",
            ]);
        }
        None => {
            home.ok(&["init", "--key", "k"]);
        }
    }
    home.ok(&["synth", "--seed", "11", "--subjects", "12"]);
    home.ok(&["session", "rebuild"]);
    let mut store = home.store();
    let axis = store.qualified("classification_axis");
    store
        .execute(
            &format!(
                "INSERT INTO {axis} (stack_id, axis, value, confidence, tier) \
                 SELECT stack_id, 'role', 't1w', 1.0, 'rule' FROM {axis} \
                 WHERE axis = 'base' AND value = 'T1w'"
            ),
            &[],
        )
        .unwrap();
    home
}

/// The stacks an ask over the picked T1w answers.
fn picked(home: &Home) -> Vec<i64> {
    let doc = home.dir.path().join("picked.ask.yml");
    std::fs::write(
        &doc,
        "ast_version: 1\nname: the picked t1w\nscheme: default\n\
         sets:\n  t1: {grain: stack, from: \"role:t1w\"}\n\
         keep: [t1]\nout: {set: t1, level: record}\n",
    )
    .unwrap();
    let out = home.ok(&[
        "ask",
        "run",
        "--file",
        doc.to_str().unwrap(),
        "--pack-dir",
        &packs(),
    ]);
    let fields: Vec<&str> = out.split_whitespace().collect();
    let at = fields.iter().position(|f| *f == "handle").unwrap();
    let rows = home.ok(&["ask", "handles", "export", "--handle", fields[at + 1]]);
    rows.lines()
        .skip(1)
        .map(|l| l.split(',').next().unwrap().parse().unwrap())
        .collect()
}

/// A run's pick (the pack's, applying) on an occasion with more than one
/// candidate.
fn ambiguous(home: &Home) -> i64 {
    let mut store = home.store();
    let rows = store
        .query(
            &format!(
                "SELECT id, CAST(considered AS TEXT) FROM {} WHERE author_kind = 'agent' \
                 AND withdrawn_at IS NULL AND rules_scope_kind IS NULL AND role = 't1w' ORDER BY id",
                store.qualified("pick")
            ),
            &[],
        )
        .unwrap();
    rows.iter()
        .find(|r| {
            serde_json::from_str::<serde_json::Value>(r.text(1).unwrap())
                .unwrap()
                .as_array()
                .is_some_and(|c| c.len() >= 2)
        })
        .expect("the synthetic registry has an occasion of two candidates")
        .int(0)
        .unwrap()
}

/// An open `pick.border` item on the occasion of run pick `pick`, as a run
/// before record 55's rules raised one: a run under the rules raises none
/// and settles those open on what it decides.
fn plant_border(home: &Home, pick: i64, borders: &[&str], names_pick: bool) -> i64 {
    let mut store = home.store();
    let r = store
        .query(
            &format!(
                "SELECT model, role, subject_id, CAST(session_day AS TEXT), scheme, scheme_digest, \
                        pack, pack_version, CAST(considered AS TEXT) FROM {} WHERE id = {pick}",
                store.qualified("pick")
            ),
            &[],
        )
        .unwrap()
        .remove(0);
    let considered: serde_json::Value = serde_json::from_str(r.text(8).unwrap()).unwrap();
    let scheme = serde_json::json!({
        "name": r.text(4).unwrap(), "digest": r.text(5).unwrap(),
        "definition": nils_registry::session::Scheme::default(),
    });
    nils_registry::review::raise_pick_border(
        &mut store,
        &nils_registry::review::PickBorder {
            model: r.text(0).unwrap(),
            role: r.text(1).unwrap(),
            subject_id: r.int(2).unwrap(),
            day: &r.text(3).unwrap()[..10],
            borders,
            pick_id: names_pick.then_some(pick),
            score: None,
            margin: None,
            runner_up_score: None,
            considered: &considered,
            notes: &serde_json::json!({}),
            job_id: None,
            scheme: &scheme,
            pack: r.text(6).unwrap(),
            pack_version: r.text(7).unwrap(),
        },
        "2026-10-10T00:00:00Z",
    )
    .unwrap()
}

fn round(home: &Home) {
    let p = packs();
    let first = home.json(&["pick", "run", "--pack-dir", &p, "--json"]);
    // Record 55, decision 6: a run under the rules asks nothing.
    let raised = first["raised"].as_i64().unwrap();
    assert_eq!(raised, 0, "{first}");
    assert_eq!(first["standing"], 0, "{first}");

    // An ambiguous session a run before the rules asked about: an open
    // pick.border item in the review queue.
    plant_border(home, ambiguous(home), &["too_close"], true);
    let items = home.json(&["review", "list", "--kind", "pick.border", "--json"]);
    let open: Vec<&serde_json::Value> = items["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["status"] == "open")
        .collect();
    assert_eq!(open.len(), 1, "{items}");
    let item = open[0];
    assert_eq!(item["scope"], "subject", "{item}");
    assert_eq!(item["ref"]["role"], "t1w", "{item}");
    let text = home.ok(&["review", "list"]);
    assert!(text.contains("pick.border"), "{text}");

    // The run's winner, and the candidate a person prefers.
    let considered = item["evidence"]["considered"].as_array().unwrap();
    assert!(considered.len() >= 2, "{item}");
    let run_pick = item["evidence"]["pick_id"].as_i64().unwrap();
    let mut store = home.store();
    let winner = store
        .query(
            &format!(
                "SELECT stack_id FROM {} WHERE pick_id = {run_pick}",
                store.qualified("pick_stack")
            ),
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap();
    let other = considered
        .iter()
        .map(|c| c["stacks"][0].as_i64().unwrap())
        .find(|s| *s != winner)
        .unwrap();
    let before = picked(home);
    assert!(before.contains(&winner), "the run's pick applies: {winner}");
    assert!(!before.contains(&other));

    // A person picks the other one.
    let set = home.json(&[
        "pick",
        "set",
        "--pack-dir",
        &p,
        "--role",
        "t1w",
        "--stack",
        &other.to_string(),
        "--why",
        "the sharper of the two",
        "--json",
    ]);
    let person = set["id"].as_i64().unwrap();
    assert_eq!(set["overruled"].as_array().unwrap().len(), 1, "{set}");
    assert_eq!(set["answered"], 1, "{set}");
    assert_eq!(set["session_day"], item["ref"]["session_day"], "{set}");

    // It survives a run, which asks nothing more about that session.
    let again = home.json(&["pick", "run", "--pack-dir", &p, "--json"]);
    assert_eq!(again["standing"], 1, "{again}");
    assert_eq!(again["raised"].as_i64().unwrap(), 0, "{again}");
    let listed = home.json(&["pick", "list", "--json"]);
    let row = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == person)
        .unwrap_or_else(|| panic!("the person's pick stands: {listed}"));
    assert_eq!(row["author_kind"], "person");

    // The ask sees the person's pick, and not the run's.
    let after = picked(home);
    assert!(after.contains(&other), "the person's pick applies");
    assert!(!after.contains(&winner), "the run's pick does not");
    assert_eq!(after.len(), before.len());

    // A run's pick is not withdrawn; a person's is, and the run's applies again.
    let agent = store
        .query(
            &format!(
                "SELECT id FROM {} WHERE overruled_by = {person}",
                store.qualified("pick")
            ),
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap();
    let (good, _, err) = home.run(&["pick", "withdraw", &agent.to_string()], None);
    assert!(!good);
    assert!(
        err.contains("overrules it with a pick of their own"),
        "{err}"
    );
    let done = home.json(&["pick", "withdraw", &person.to_string(), "--json"]);
    assert_eq!(done["restored"], serde_json::json!([agent]), "{done}");
    let restored = picked(home);
    assert!(restored.contains(&winner));
    assert!(!restored.contains(&other));
    let (good, _, err) = home.run(&["pick", "withdraw", &person.to_string()], None);
    assert!(!good);
    assert!(err.contains("already withdrawn"), "{err}");

    // With the person's pick gone, the next run picks the session again,
    // asking nothing.
    let third = home.json(&["pick", "run", "--pack-dir", &p, "--json"]);
    assert_eq!(third["standing"], 0, "{third}");
    assert_eq!(third["raised"].as_i64().unwrap(), 0, "{third}");

    // Both acts are in the audit log.
    let audit = store
        .query(
            &format!(
                "SELECT action FROM {} WHERE action LIKE 'pick.%' ORDER BY id",
                store.qualified("audit")
            ),
            &[],
        )
        .unwrap();
    let actions: Vec<&str> = audit.iter().map(|r| r.text(0).unwrap()).collect();
    assert_eq!(actions, ["pick.set", "pick.withdraw"]);
}

#[test]
fn a_person_s_pick_survives_a_run_and_the_ask_sees_it() {
    round(&registry(None));
}

#[test]
fn a_person_s_pick_is_refused_what_it_cannot_name() {
    let home = registry(None);
    let p = packs();
    let (good, _, err) = home.run(
        &[
            "pick",
            "set",
            "--pack-dir",
            &p,
            "--role",
            "dwi",
            "--stack",
            "1",
            "--why",
            "x",
        ],
        None,
    );
    assert!(!good);
    assert!(err.contains("declares no pick for the role dwi"), "{err}");
    let (good, _, err) = home.run(
        &[
            "pick",
            "set",
            "--pack-dir",
            &p,
            "--role",
            "t1w",
            "--stack",
            "99999",
            "--why",
            "x",
        ],
        None,
    );
    assert!(!good);
    assert!(err.contains("no fingerprinted stack 99999"), "{err}");
    let (good, _, err) = home.run(
        &[
            "pick",
            "set",
            "--pack-dir",
            &p,
            "--role",
            "t1w",
            "--stack",
            "1",
            "--why",
            " ",
        ],
        None,
    );
    assert!(!good);
    assert!(err.contains("says why"), "{err}");
}

#[test]
fn a_person_s_pick_survives_a_run_on_postgres_too() {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        return;
    };
    let schema = "nils_picks_round";
    let drop = || {
        let mut store = Store::connect_postgres(&dsn, schema).expect("connect");
        store
            .batch(&format!(
                "DROP SCHEMA IF EXISTS {schema} CASCADE; DROP SCHEMA IF EXISTS {schema}_linkage CASCADE"
            ))
            .expect("drop");
    };
    drop();
    round(&registry(Some((dsn.clone(), schema.to_string()))));
    drop();
}

/// Record 42 S6 on S3: a pick campaign closes through the person's pick
/// writer. A rater answers an occasion's stacks, the close writes a
/// person's pick naming the campaign, the run's pick on the occasion stops
/// applying and points at it, and the next `nils pick run` leaves it
/// standing. A pick of stacks on another occasion than the item's is
/// refused and the item stays unresolved.
#[test]
fn a_pick_campaign_closes_through_the_person_s_pick_writer() {
    let home = registry(None);
    let p = packs();
    home.ok(&["pick", "run", "--pack-dir", &p, "--json"]);
    let doc = home.dir.path().join("visits.json");
    std::fs::write(
        &doc,
        serde_json::json!({
            "ast_version": 1,
            "sets": {"visits": {"grain": "session"}},
            "out": {"set": "visits", "level": "record"},
        })
        .to_string(),
    )
    .unwrap();
    home.ok(&[
        "ask",
        "selections",
        "save",
        "--name",
        "visits",
        "--file",
        doc.to_str().unwrap(),
        "--pack-dir",
        &p,
    ]);
    let made = home.json(&[
        "campaign",
        "create",
        "visits",
        "--pick-role",
        "t1w",
        "--select",
        "selection:visits@1",
        "--closes-into",
        "pick",
        "--pack-dir",
        &p,
        "--json",
    ]);
    let campaign = made["id"].as_i64().unwrap();
    let items = made["items"].as_array().unwrap();
    assert!(items.len() >= 2, "{made}");

    // The run's standing pick on an occasion, by its subject and day.
    let mut store = home.store();
    let run_pick = |store: &mut Store, subject: i64, day: &str| -> Option<(i64, Vec<i64>)> {
        let rows = store
            .query(
                &format!(
                    "SELECT id FROM {} WHERE role = 't1w' AND subject_id = {subject} \
                     AND session_day = '{day}' AND withdrawn_at IS NULL",
                    store.qualified("pick")
                ),
                &[],
            )
            .unwrap();
        let id = rows.first()?.int(0).unwrap();
        let stacks = store
            .query(
                &format!(
                    "SELECT stack_id FROM {} WHERE pick_id = {id} ORDER BY stack_id",
                    store.qualified("pick_stack")
                ),
                &[],
            )
            .unwrap()
            .iter()
            .map(|r| r.int(0).unwrap())
            .collect();
        Some((id, stacks))
    };

    // The first item: the rater picks the stacks the run picked, which is a
    // person's judgement all the same. The second: stacks of the first
    // item's occasion, which are not the second's.
    let mut answered: Vec<(i64, i64, String, i64, Vec<i64>)> = Vec::new();
    for _ in 0..2 {
        let claimed = home.json(&["campaign", "claim", "visits", "--json"]);
        let item = &claimed["item"];
        let subject = item["subject_id"].as_i64().unwrap();
        let day = item["session_day"].as_str().unwrap()[..10].to_string();
        let a = claimed["assignment"]["id"].as_i64().unwrap();
        let stacks = match answered.first() {
            None => {
                let (id, stacks) = run_pick(&mut store, subject, &day)
                    .unwrap_or_else(|| panic!("a run's pick on {subject} {day}"));
                answered.push((a, subject, day.clone(), id, stacks.clone()));
                stacks
            }
            Some((_, first_subject, first_day, _, stacks)) => {
                assert!(
                    (*first_subject, first_day.as_str()) != (subject, day.as_str()),
                    "two items of one occasion"
                );
                stacks.clone()
            }
        };
        let value = stacks
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        home.ok(&["campaign", "answer", &a.to_string(), "--value", &value]);
    }
    let closed = home.json(&["campaign", "close", "visits", "--pack-dir", &p, "--json"]);
    let picks = closed["picks"].as_array().unwrap();
    assert_eq!(picks.len(), 1, "{closed}");
    let person = picks[0].as_i64().unwrap();
    let refused = closed["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1, "{closed}");
    assert!(
        refused[0]["why"]
            .as_str()
            .unwrap()
            .contains("the pick was asked of subject"),
        "{closed}"
    );

    // The pick is a person's, of the closer, naming its campaign, and the
    // run's pick it overruled points at it.
    let (_, subject, day, run, stacks) = &answered[0];
    let row = store
        .query(
            &format!(
                "SELECT author_kind, actor, campaign_id, why, subject_id FROM {} WHERE id = {person}",
                store.qualified("pick")
            ),
            &[],
        )
        .unwrap();
    assert_eq!(row[0].text(0).unwrap(), "person");
    assert_eq!(row[0].text(1).unwrap(), "anna@ward-3");
    assert_eq!(row[0].opt_int(2).unwrap(), Some(campaign));
    assert!(row[0].text(3).unwrap().contains("campaign visits"));
    assert_eq!(row[0].int(4).unwrap(), *subject);
    let over = store
        .query(
            &format!(
                "SELECT overruled_by, withdrawn_at IS NOT NULL FROM {} WHERE id = {run}",
                store.qualified("pick")
            ),
            &[],
        )
        .unwrap();
    assert_eq!(over[0].opt_int(0).unwrap(), Some(person));
    assert_eq!(over[0].int(1).unwrap(), 1);
    assert_eq!(run_pick(&mut store, *subject, day).unwrap().1, *stacks);

    // A run leaves it standing.
    let again = home.json(&["pick", "run", "--pack-dir", &p, "--json"]);
    assert_eq!(again["standing"], 1, "{again}");
    let still = run_pick(&mut store, *subject, day).unwrap();
    assert_eq!(still.0, person, "the person's pick still applies");
}

/// A server on a home, its first line read for the port.
struct Served {
    child: std::process::Child,
    port: u16,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const CURATOR: &str = "a-curator-token-of-its-length";
const PLAIN: &str = "a-plain-campaigns-token-long";
const RATER: &str = "a-rater-of-campaigns-token";

impl Served {
    fn start(home: &Home) -> Served {
        use std::io::BufRead as _;
        let tokens = [
            format!("{CURATOR}=cleo@lab:reviewer,campaigns:work"),
            format!("{PLAIN}=pat@lab:campaigns:see"),
            format!("{RATER}=rae@lab:campaigns:work"),
        ]
        .join(",");
        let child = nils()
            .arg("--registry")
            .arg(home.dir.path())
            .args(["serve", "--bind", "127.0.0.1:0", "--auth", "token"])
            .args(["--pack-dir", &packs()])
            .env("NILS_TOKENS", tokens)
            .env("USER", "anna")
            .env("HOSTNAME", "ward-3")
            .env_remove("NILS_DSN")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // held from here, so that a panic below kills it too
        let mut held = Served { child, port: 0 };
        let stdout = held.child.stdout.take().unwrap();
        let mut lines = std::io::BufReader::new(stdout).lines();
        let Some(Ok(first)) = lines.next() else {
            panic!("nils serve did not listen");
        };
        let addr = first.split_whitespace().nth(2).unwrap();
        held.port = addr.rsplit(':').next().unwrap().parse().unwrap();
        held
    }

    fn post(&self, path: &str, body: serde_json::Value, token: &str) -> (u16, serde_json::Value) {
        self.post_as(path, body, token, "")
    }

    /// `post` with extra header lines, each ending in `\r\n`.
    fn post_as(
        &self,
        path: &str,
        body: serde_json::Value,
        token: &str,
        headers: &str,
    ) -> (u16, serde_json::Value) {
        use std::io::Read as _;
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let body = body.to_string();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {token}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (headers, text) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
        let status: u16 = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        (
            status,
            serde_json::from_str(text).unwrap_or(serde_json::Value::String(text.to_string())),
        )
    }

    fn get(&self, path: &str, token: &str) -> (u16, serde_json::Value) {
        use std::io::Read as _;
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let head = format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {token}\r\n\r\n"
        );
        stream.write_all(head.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (headers, text) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
        let status: u16 = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        (
            status,
            serde_json::from_str(text).unwrap_or(serde_json::Value::String(text.to_string())),
        )
    }
}

/// Record 45: a pick campaign's session item names its candidates at the
/// door, the session's stacks with what the classifier says of each and the
/// run's pick among them, at detail quasi, since a session is named by its
/// subject and its day. On SQLite, and on Postgres where a test DSN is set.
fn candidates_round(home: &Home) {
    let p = packs();
    home.ok(&["pick", "run", "--pack-dir", &p, "--json"]);
    let doc = home.dir.path().join("visits.json");
    std::fs::write(
        &doc,
        serde_json::json!({
            "ast_version": 1,
            "sets": {"visits": {"grain": "session"}},
            "out": {"set": "visits", "level": "record"},
        })
        .to_string(),
    )
    .unwrap();
    home.ok(&[
        "ask",
        "selections",
        "save",
        "--name",
        "visits",
        "--file",
        doc.to_str().unwrap(),
        "--pack-dir",
        &p,
    ]);
    let made = home.json(&[
        "campaign",
        "create",
        "visits",
        "--pick-role",
        "t1w",
        "--select",
        "selection:visits@1",
        "--closes-into",
        "pick",
        "--rater",
        "rae@lab",
        "--rater",
        "pat@lab",
        "--pack-dir",
        &p,
        "--json",
    ]);
    let campaign = made["id"].as_i64().unwrap();
    let items = made["items"].as_array().unwrap();
    let server = Served::start(home);
    let mut with_a_pick = 0;
    for it in items {
        let item = it["id"].as_i64().unwrap();
        let path = format!("/api/campaigns/{campaign}/items/{item}/candidates");
        let (status, doc) = server.get(&path, PLAIN);
        assert_eq!(status, 403, "a session opens at quasi: {doc}");
        let (status, doc) = server.get(&path, CURATOR);
        assert_eq!(status, 200, "{doc}");
        assert_eq!(doc["role"], "t1w", "{doc}");
        let candidates = doc["candidates"].as_array().unwrap();
        assert!(!candidates.is_empty(), "every session holds a stack: {doc}");
        for c in candidates {
            assert!(c["stack_id"].is_i64(), "{doc}");
            assert!(c["axes"].is_object(), "{doc}");
        }
        // the run's pick names stacks among the candidates
        for pick in doc["picks"].as_array().unwrap() {
            with_a_pick += 1;
            for s in pick["stacks"].as_array().unwrap() {
                let c = candidates
                    .iter()
                    .find(|c| c["stack_id"] == *s)
                    .unwrap_or_else(|| panic!("a picked stack is a candidate: {doc}"));
                assert!(
                    c["picked_by"].as_array().unwrap().contains(&pick["id"]),
                    "{doc}"
                );
            }
        }
    }
    assert!(with_a_pick > 0, "the run picked on some occasion");
    // record 48: a rater without query:see reaches the pictures of a
    // session's stacks through the open campaign that names them and asks
    // the session (here
    // as far as the working place, which this registry has none of), and of
    // no other stack
    let item = items[0]["id"].as_i64().unwrap();
    let (_, doc) = server.get(
        &format!("/api/campaigns/{campaign}/items/{item}/candidates"),
        CURATOR,
    );
    let stack = doc["candidates"][0]["stack_id"].as_i64().unwrap();
    let (status, doc) = server.get(&format!("/api/instances/{stack}/manifest"), RATER);
    assert_eq!(status, 409, "{doc}");
    let (status, doc) = server.get("/api/instances/999999/manifest", RATER);
    assert_eq!(status, 403, "{doc}");
    let (status, doc) = server.get(&format!("/api/instances/{stack}/manifest"), PLAIN);
    assert_eq!(status, 403, "{doc}");
}

#[test]
fn a_pick_campaign_s_item_names_its_candidates_at_the_door() {
    candidates_round(&registry(None));
}

#[test]
fn a_pick_campaign_s_item_names_its_candidates_on_postgres_too() {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        return;
    };
    let schema = "nils_picks_candidates";
    let drop = || {
        let mut store = Store::connect_postgres(&dsn, schema).expect("connect");
        store
            .batch(&format!(
                "DROP SCHEMA IF EXISTS {schema} CASCADE; DROP SCHEMA IF EXISTS {schema}_linkage CASCADE"
            ))
            .expect("drop");
    };
    drop();
    candidates_round(&registry(Some((dsn.clone(), schema.to_string()))));
    drop();
}

// ------------------------------------------------------------ record 51 R1

/// The open `pick.border` items, by the occasion they are about.
fn open_borders(home: &Home) -> Vec<serde_json::Value> {
    let items = home.json(&["review", "list", "--kind", "pick.border", "--json"]);
    items["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["status"] == "open")
        .cloned()
        .collect()
}

/// Whether an open border is about the same occasion as `item`.
fn same_occasion(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    a["ref"] == b["ref"]
}

/// The stacks a pick names.
fn stacks_of(store: &mut Store, pick: i64) -> Vec<i64> {
    store
        .query(
            &format!(
                "SELECT stack_id FROM {} WHERE pick_id = {pick} ORDER BY stack_id",
                store.qualified("pick_stack")
            ),
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.int(0).unwrap())
        .collect()
}

/// How many audit rows of this action.
fn audited(store: &mut Store, action: &str) -> i64 {
    store
        .query(
            &format!(
                "SELECT COUNT(*) FROM {} WHERE action = '{action}'",
                store.qualified("audit")
            ),
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap()
}

/// How a border is kept: at the keyboard, or at the door.
enum Keeper<'a> {
    Keyboard,
    Door(&'a Served),
}

impl Keeper<'_> {
    /// Keep review item `id`, having seen the run's pick `seen`: the
    /// person's pick it wrote, or the words it was refused in.
    fn keep(&self, home: &Home, id: i64, seen: i64) -> Result<serde_json::Value, String> {
        match self {
            Keeper::Keyboard => {
                let (good, out, err) = home.run(
                    &[
                        "review",
                        "accept",
                        &id.to_string(),
                        "--pick",
                        &seen.to_string(),
                        "--json",
                    ],
                    None,
                );
                if good {
                    Ok(serde_json::from_str(&out).unwrap())
                } else {
                    Err(err)
                }
            }
            Keeper::Door(server) => {
                let (status, doc) = server.post(
                    &format!("/api/review/{id}/accept"),
                    serde_json::json!({"pick_id": seen}),
                    CURATOR,
                );
                if status == 200 {
                    Ok(doc)
                } else {
                    assert_eq!(status, 409, "{doc}");
                    Err(doc.to_string())
                }
            }
        }
    }

    fn who(&self) -> &'static str {
        match self {
            Keeper::Keyboard => "anna@ward-3",
            Keeper::Door(_) => "cleo@lab",
        }
    }
}

/// Record 51's proof of A: Keep on a `pick.border` item is a person's pick
/// of the run's stacks, which the next run leaves standing and asks nothing
/// more about, and Withdraw lets the border come back. A keep of a pick a
/// run has replaced since it was read is refused and writes nothing.
fn keep_round(home: &Home, keeper: &Keeper<'_>) {
    let p = packs();
    let first = home.json(&["pick", "run", "--pack-dir", &p, "--json"]);
    assert_eq!(first["raised"], 0, "{first}");
    let read = ambiguous(home);
    let id = plant_border(home, read, &["too_close"], true);
    let item = open_borders(home)
        .into_iter()
        .find(|i| i["id"] == id)
        .expect("the planted border is open");
    let mut store = home.store();
    let run_stacks = stacks_of(&mut store, read);
    assert!(!run_stacks.is_empty());
    // the border names where the run looked, for a keep of nothing
    assert!(item["evidence"]["scheme"]["digest"].is_string(), "{item}");
    assert!(item["evidence"]["pack_version"].is_string(), "{item}");

    // a run between reading and keeping settles the border by the rules, so
    // the keep is refused and writes nothing
    let between = home.json(&["pick", "run", "--pack-dir", &p, "--json"]);
    assert_eq!(between["settled"], 1, "{between}");
    let persons = |store: &mut Store| -> i64 {
        store
            .query(
                &format!(
                    "SELECT COUNT(*) FROM {} WHERE author_kind = 'person'",
                    store.qualified("pick")
                ),
                &[],
            )
            .unwrap()[0]
            .int(0)
            .unwrap()
    };
    let before = (
        persons(&mut store),
        audited(&mut store, "review.accept"),
        audited(&mut store, "pick.set"),
    );
    let err = keeper.keep(home, id, read).unwrap_err();
    assert!(err.contains("already"), "{err}");
    assert_eq!(
        (
            persons(&mut store),
            audited(&mut store, "review.accept"),
            audited(&mut store, "pick.set"),
        ),
        before,
        "a stale keep writes nothing"
    );
    let shown = home.json(&["review", "show", &id.to_string(), "--json"]);
    assert_eq!(shown["status"], "superseded", "{shown}");
    assert!(
        shown["decision"]["why"]
            .as_str()
            .unwrap()
            .contains("settled by the pack's rules, version 1"),
        "{shown}"
    );

    // a border open again on the occasion, naming the run's pick now
    let current = ambiguous(home);
    assert_ne!(current, read);
    assert_eq!(stacks_of(&mut store, current), run_stacks);
    let id = plant_border(home, current, &["too_close"], true);

    // kept, with the pick the person read now
    let kept = keeper.keep(home, id, current).unwrap();
    assert_eq!(kept["review_item"], id, "{kept}");
    assert_eq!(kept["accepted_by"], keeper.who(), "{kept}");
    let pick = &kept["pick"];
    let person = pick["id"].as_i64().unwrap();
    assert_eq!(pick["stacks"], serde_json::json!(run_stacks), "{kept}");
    assert_eq!(pick["overruled"], serde_json::json!([current]), "{kept}");
    assert_eq!(pick["answered"], 1, "{kept}");
    assert_eq!(audited(&mut store, "review.accept"), before.1 + 1);
    assert_eq!(audited(&mut store, "pick.set"), before.2 + 1);
    let shown = home.json(&["review", "show", &id.to_string(), "--json"]);
    assert_eq!(shown["status"], "accepted", "{shown}");
    assert_eq!(shown["accepted_by"], keeper.who(), "{shown}");
    assert_eq!(shown["decision"]["pick_id"], person, "{shown}");

    // the next run leaves it standing and raises nothing on the occasion
    let second = home.json(&["pick", "run", "--pack-dir", &p, "--json"]);
    assert_eq!(second["standing"], 1, "{second}");
    assert_eq!(second["raised"].as_i64().unwrap(), 0, "{second}");
    assert!(
        !open_borders(home).iter().any(|i| same_occasion(i, &item)),
        "no open pick.border on the kept occasion"
    );
    let listed = home.json(&["pick", "list", "--json"]);
    let row = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == person)
        .unwrap_or_else(|| panic!("the kept pick stands: {listed}"));
    assert_eq!(row["author_kind"], "person", "{row}");
    assert_eq!(row["actor"], keeper.who(), "{row}");
    assert_eq!(row["stacks"], run_stacks.len() as i64, "{row}");
    let why = row["why"].as_str().unwrap();
    assert!(why.starts_with("kept the run's pick ("), "{why}");
    assert!(why.contains("too_close"), "{why}");
    // the ask reads the stacks the person kept
    let seen = picked(home);
    assert!(run_stacks.iter().all(|s| seen.contains(s)), "{seen:?}");

    // withdrawn, the run's pick applies again, and no border comes back
    let done = home.json(&["pick", "withdraw", &person.to_string(), "--json"]);
    assert_eq!(done["restored"].as_array().unwrap().len(), 1, "{done}");
    let third = home.json(&["pick", "run", "--pack-dir", &p, "--json"]);
    assert_eq!(third["standing"], 0, "{third}");
    assert_eq!(third["raised"].as_i64().unwrap(), 0, "{third}");
    assert!(
        !open_borders(home).iter().any(|i| same_occasion(i, &item)),
        "under the rules the border is not raised again"
    );
}

#[test]
fn a_kept_border_stands_through_the_next_pick_run() {
    keep_round(&registry(None), &Keeper::Keyboard);
}

#[test]
fn a_kept_border_stands_through_the_next_pick_run_on_postgres_too() {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        return;
    };
    let schema = "nils_picks_kept";
    let drop = || {
        let mut store = Store::connect_postgres(&dsn, schema).expect("connect");
        store
            .batch(&format!(
                "DROP SCHEMA IF EXISTS {schema} CASCADE; DROP SCHEMA IF EXISTS {schema}_linkage CASCADE"
            ))
            .expect("drop");
    };
    drop();
    keep_round(
        &registry(Some((dsn.clone(), schema.to_string()))),
        &Keeper::Keyboard,
    );
    drop();
}

#[test]
fn a_border_kept_at_the_door_stands_through_the_next_pick_run() {
    let home = registry(None);
    let server = Served::start(&home);
    keep_round(&home, &Keeper::Door(&server));
    // no such item
    let (status, doc) = server.post(
        "/api/review/999999/accept",
        serde_json::json!({"pick_id": 1}),
        CURATOR,
    );
    assert_eq!(status, 404, "{doc}");

    // a border open again on an occasion the run picked on
    plant_border(&home, ambiguous(&home), &["too_close"], true);
    let item = open_borders(&home)
        .into_iter()
        .find(|i| i["evidence"]["pick_id"].is_i64())
        .expect("a border the run picked on");
    let id = item["id"].as_i64().unwrap();
    let path = format!("/api/review/{id}/accept");
    let mut store = home.store();
    let before = (
        audited(&mut store, "review.accept"),
        audited(&mut store, "pick.set"),
    );
    // a pick is a person's: an agent acting does not keep one
    let (status, doc) = server.post_as(
        &path,
        serde_json::json!({"pick_id": item["evidence"]["pick_id"]}),
        CURATOR,
        "X-Nils-Actor: {\"kind\": \"agent\", \"name\": \"ask-help\"}\r\n",
    );
    assert_eq!(status, 403, "{doc}");
    // a caller who read a border with no run's pick (pick_id null) does
    // not keep the pick a run has made there since
    let (status, doc) = server.post(&path, serde_json::json!({"pick_id": null}), CURATOR);
    assert_eq!(status, 409, "{doc}");
    assert!(
        doc.to_string().contains("the run changed its pick"),
        "{doc}"
    );
    assert_eq!(
        (
            audited(&mut store, "review.accept"),
            audited(&mut store, "pick.set"),
        ),
        before,
        "neither wrote anything"
    );
    let shown = home.json(&["review", "show", &id.to_string(), "--json"]);
    assert_eq!(shown["status"], "open", "{shown}");
}

/// Every stack of one occasion made an output of one Dixon acquisition that
/// is neither its in-phase nor its water image, which the pack does not
/// measure on: the occasion has nothing eligible for `t1w`.
fn nothing_eligible_on(home: &Home, stacks: &[i64]) {
    assert!(
        stacks.len() >= 2,
        "a family of one is a candidate either way"
    );
    let mut store = home.store();
    let axis = store.qualified("classification_axis");
    let fp = store.qualified("stack_fingerprint");
    let list = stacks
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    store
        .execute(
            &format!("DELETE FROM {axis} WHERE axis <> 'role' AND stack_id IN ({list})"),
            &[],
        )
        .unwrap();
    for (n, s) in stacks.iter().enumerate() {
        let construct = if n % 2 == 0 { "Fat" } else { "OutPhase" };
        store
            .execute(
                &format!(
                    "INSERT INTO {axis} (stack_id, axis, value, confidence, tier) VALUES \
                     ({s}, 'modifier', 'Dixon', 1.0, 'rule'), ({s}, 'construct', '{construct}', 1.0, 'rule')"
                ),
                &[],
            )
            .unwrap();
    }
    store
        .execute(
            &format!(
                "UPDATE {fp} SET mr_acquisition_type = '3D', orientation = 'Axial' WHERE stack_id IN ({list})"
            ),
            &[],
        )
        .unwrap();
}

/// Record 51 R2: Keep on a border where the run picked nothing writes a
/// person's pick of no stack. It stands through runs, overrules what an
/// earlier run picked there, and the ask reads it as no pick.
fn nothing_round(home: &Home) {
    let p = packs();
    home.json(&["pick", "run", "--pack-dir", &p, "--json"]);
    // a subject whose first occasion the run picked on
    let mut store = home.store();
    let (subject, day, earlier, occasion) = {
        let r = &store
            .query(
                &format!(
                    "SELECT subject_id, CAST(session_day AS TEXT), id, CAST(considered AS TEXT) FROM {} \
                     WHERE role = 't1w' AND withdrawn_at IS NULL ORDER BY subject_id, session_day LIMIT 1",
                    store.qualified("pick")
                ),
                &[],
            )
            .unwrap()[0];
        let considered: serde_json::Value = serde_json::from_str(r.text(3).unwrap()).unwrap();
        let mut occasion: Vec<i64> = considered
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|c| c["stacks"].as_array().unwrap().iter())
            .map(|s| s.as_i64().unwrap())
            .collect();
        occasion.sort_unstable();
        (
            r.int(0).unwrap(),
            r.text(1).unwrap()[..10].to_string(),
            r.int(2).unwrap(),
            occasion,
        )
    };
    let earlier_stacks = stacks_of(&mut store, earlier);
    // every T1w stack of the subject: under the rules a run's considered
    // names the candidates of the kind it took, and the occasion may hold
    // others
    let occasion: Vec<i64> = {
        let mut all: Vec<i64> = store
            .query(
                &format!(
                    "SELECT f.stack_id FROM {} f JOIN {} a ON a.stack_id = f.stack_id \
                     WHERE f.subject_id = {subject} AND a.axis = 'role' AND a.value = 't1w'",
                    store.qualified("stack_fingerprint"),
                    store.qualified("classification_axis")
                ),
                &[],
            )
            .unwrap()
            .iter()
            .map(|r| r.int(0).unwrap())
            .collect();
        all.extend(occasion);
        all.sort_unstable();
        all.dedup();
        all
    };
    let _ = &day;
    // a border on the occasion, as a run before the rules raised one, once
    // nothing on it was eligible
    let id = plant_border(home, earlier, &["nothing_eligible"], false);
    nothing_eligible_on(home, &occasion);
    // Record 55, decision 6: where the rules allow nothing, a run removes
    // what an earlier run picked there, and asks nothing; the border open
    // before stays open until it is kept, as the run that settles it reads
    // the occasions it decides
    let item = open_borders(home)
        .into_iter()
        .find(|i| i["id"] == id)
        .expect("the planted border");
    assert_eq!(
        item["evidence"]["borders"],
        serde_json::json!(["nothing_eligible"]),
        "{item}"
    );
    assert!(item["evidence"]["pick_id"].is_null(), "{item}");
    let seen = picked(home);
    assert!(earlier_stacks.iter().all(|s| seen.contains(s)), "{seen:?}");

    let kept = home.json(&["review", "accept", &id.to_string(), "--json"]);
    let pick = &kept["pick"];
    let person = pick["id"].as_i64().unwrap();
    assert_eq!(pick["stacks"], serde_json::json!([]), "{kept}");
    assert_eq!(pick["overruled"], serde_json::json!([earlier]), "{kept}");
    let text = home.ok(&["pick", "explain", &person.to_string()]);
    assert!(text.contains("no stack stands for the role here"), "{text}");
    let listed = home.ok(&["pick", "list", "--role", "t1w"]);
    assert!(
        listed
            .lines()
            .any(|l| l.contains(&format!("{person} ")) && l.contains("no stack stands here")),
        "{listed}"
    );

    // it stands through the next run, which asks nothing and picks nothing
    // there
    let third = home.json(&["pick", "run", "--pack-dir", &p, "--json"]);
    assert!(third["empty"].as_i64().unwrap() >= 1, "{third}");
    assert_eq!(third["raised"], 0, "{third}");
    assert!(
        !open_borders(home).iter().any(|i| same_occasion(i, &item)),
        "no open border on the kept occasion"
    );
    let still = home.json(&["pick", "list", "--json"]);
    assert!(
        still
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == person && r["author_kind"] == "person"),
        "{still}"
    );
    // and the ask reads no pick there, where the earlier run's was
    let seen = picked(home);
    assert!(earlier_stacks.iter().all(|s| !seen.contains(s)), "{seen:?}");
}

#[test]
fn keeping_nothing_eligible_is_a_person_s_pick_of_no_stack() {
    nothing_round(&registry(None));
}

#[test]
fn keeping_nothing_eligible_is_a_person_s_pick_of_no_stack_on_postgres_too() {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        return;
    };
    let schema = "nils_picks_nothing";
    let drop = || {
        let mut store = Store::connect_postgres(&dsn, schema).expect("connect");
        store
            .batch(&format!(
                "DROP SCHEMA IF EXISTS {schema} CASCADE; DROP SCHEMA IF EXISTS {schema}_linkage CASCADE"
            ))
            .expect("drop");
    };
    drop();
    nothing_round(&registry(Some((dsn.clone(), schema.to_string()))));
    drop();
}

/// Record 55 H2: a pick run for a cohort decides its members' occasions
/// alone, scored against the whole registry, so each of its picks is the
/// pick a run over everyone makes; a cohort or a dataset that is not there
/// is refused before anything is written.
#[test]
fn a_pick_run_for_a_cohort_decides_its_members_against_the_whole_registry() {
    let home = registry(None);
    let p = packs();
    // three subjects who have a candidate for the role
    let mut store = home.store();
    let sql = format!(
        "SELECT DISTINCT su.code FROM {} ca JOIN {} f ON f.stack_id = ca.stack_id \
         JOIN {} su ON su.id = f.subject_id WHERE ca.axis = 'role' ORDER BY su.code",
        store.qualified("classification_axis"),
        store.qualified("stack_fingerprint"),
        store.qualified("subject"),
    );
    let codes: Vec<String> = store
        .query(&sql, &[])
        .unwrap()
        .iter()
        .map(|r| r.text(0).unwrap().to_string())
        .collect();
    drop(store);
    assert!(codes.len() > 4, "{codes:?}");
    let members: Vec<&str> = codes.iter().take(3).map(String::as_str).collect();
    home.ok(&["clinical", "cohort", "make", "trio"]);
    let mut add = vec!["clinical", "cohort", "add", "trio"];
    add.extend(members.iter().copied());
    add.extend(["--why", "a pick run's test"]);
    home.ok(&add);
    let report = home.json(&[
        "pick",
        "run",
        "--pack-dir",
        &p,
        "--cohort",
        "trio",
        "--json",
    ]);
    assert_eq!(report["only"], "cohort:trio", "{report}");
    assert_eq!(report["subjects"], 3, "{report}");
    assert_eq!(report["reference"], "registry", "{report}");
    assert!(report["written"].as_i64().unwrap() > 0, "{report}");
    let key = |p: &serde_json::Value| {
        (
            p["subject"].as_str().unwrap().to_string(),
            p["session"].as_str().unwrap().to_string(),
            p["role"].as_str().unwrap().to_string(),
            format!("{:.9}", p["score"].as_f64().unwrap()),
        )
    };
    let mine: std::collections::BTreeSet<_> = home
        .json(&["pick", "list", "--json"])
        .as_array()
        .unwrap()
        .iter()
        .map(key)
        .collect();
    assert!(!mine.is_empty());
    assert!(
        mine.iter().all(|(s, ..)| members.contains(&s.as_str())),
        "only the cohort's members are decided: {mine:?}"
    );
    // a run over everyone decides more, and the same for the members
    let all = home.json(&["pick", "run", "--pack-dir", &p, "--json"]);
    assert!(
        all["sessions"].as_i64() > report["sessions"].as_i64(),
        "{all}"
    );
    assert!(all.get("only").is_none(), "{all}");
    let theirs: std::collections::BTreeSet<_> = home
        .json(&["pick", "list", "--json"])
        .as_array()
        .unwrap()
        .iter()
        .map(key)
        .filter(|(s, ..)| members.contains(&s.as_str()))
        .collect();
    assert_eq!(mine, theirs, "the population is the registry's either way");
    // what is not there is refused
    let (good, _, err) = home.run(
        &["pick", "run", "--pack-dir", &p, "--cohort", "nobody"],
        None,
    );
    assert!(!good);
    assert!(err.contains("no cohort named nobody"), "{err}");
    let (good, _, err) = home.run(
        &["pick", "run", "--pack-dir", &p, "--dataset", "nowhere"],
        None,
    );
    assert!(!good);
    assert!(err.contains("not a dataset"), "{err}");
    let (good, _, _) = home.run(
        &[
            "pick",
            "run",
            "--pack-dir",
            &p,
            "--cohort",
            "trio",
            "--dataset",
            "x",
        ],
        None,
    );
    assert!(!good, "a cohort or a dataset, not both");
}

/// A `nils serve` with its worker, killed when dropped, for the doors.
struct Worked {
    child: std::process::Child,
    port: u16,
}

impl Drop for Worked {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const OPS: &str = "an-operator-token-of-length";
const READS: &str = "a-reader-token-of-its-length";

impl Worked {
    fn start(home: &Home, ingest: &std::path::Path) -> Worked {
        Worked::start_with(home, ingest, true)
    }

    /// With `packs_in_env` false, the engine and its worker know the packs
    /// only from `--pack-dir`: an install whose packs are not where the
    /// engine looks by itself, as the T33 pipe test's was.
    fn start_with(home: &Home, ingest: &std::path::Path, packs_in_env: bool) -> Worked {
        use std::io::BufRead as _;
        let tokens = [
            format!("{OPS}=ops@lab:operator"),
            format!("{READS}=lou@lab:reader"),
        ]
        .join(",");
        let mut command = nils();
        command
            .arg("--registry")
            .arg(home.dir.path())
            .args([
                "serve",
                "--bind",
                "127.0.0.1:0",
                "--workers",
                "2",
                "--worker",
            ])
            .args(["--auth", "token", "--pack-dir", &packs()])
            .arg("--ingest-root")
            .arg(format!("ds={}", ingest.display()));
        if packs_in_env {
            command.env("NILS_PACK_DIR", packs());
        } else {
            command.env_remove("NILS_PACK_DIR");
        }
        let child = command
            .env("NILS_TOKENS", tokens)
            .env("USER", "anna")
            .env("HOSTNAME", "ward-3")
            .env_remove("NILS_JOB_ID")
            .env_remove("NILS_JOB_DETAIL")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // held from here, so that a panic below kills it too
        let mut held = Worked { child, port: 0 };
        let stdout = held.child.stdout.take().unwrap();
        let mut lines = std::io::BufReader::new(stdout).lines();
        let Some(Ok(first)) = lines.next() else {
            panic!("nils serve did not listen");
        };
        let addr = first.split_whitespace().nth(2).unwrap();
        held.port = addr.rsplit(':').next().unwrap().parse().unwrap();
        std::thread::spawn(move || for _ in lines {});
        held
    }

    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
        token: &str,
    ) -> (u16, serde_json::Value) {
        use std::io::{Read as _, Write as _};
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).unwrap();
        let response = String::from_utf8_lossy(&bytes).to_string();
        let (headers, text) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
        let status: u16 = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        (
            status,
            serde_json::from_str(text).unwrap_or(serde_json::Value::String(text.to_string())),
        )
    }

    /// A job once it is over, two minutes at most.
    fn over(&self, job: i64) -> serde_json::Value {
        for _ in 0..1200 {
            let (_, j) = self.call("GET", &format!("/api/jobs/{job}"), None, OPS);
            if matches!(j["state"].as_str(), Some("done" | "failed" | "cancelled")) {
                return j;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("job {job} did not end");
    }
}

/// Record 55 H2 through the doors: the bring-in of a dataset that feeds a
/// cohort ends with a pick run for the dataset, and `POST /api/picks/run`
/// starts one for a cohort or a dataset as a job, the button the desk
/// carries; what is not there, both at once and a caller without
/// pipelines:work are refused.
#[test]
fn a_pick_run_is_part_of_the_bring_in_and_has_a_door() {
    use dicom_core::VR;
    use dicom_dictionary_std::tags;
    use nils_dicom::synth::{self, MetaFields};
    let home = Home {
        dir: TempDir::new("picks-door-home"),
        pg: None,
    };
    let (good, _, err) = home.run(&["key", "add", "k"], Some("a picks door test key\n"));
    assert!(good, "{err}");
    home.ok(&["init", "--key", "k"]);
    let dir = TempDir::new("picks-door-ds");
    for (p, patient) in ["S-ONE", "S-TWO"].iter().enumerate() {
        let study = format!("1.2.826.0.1.3680043.8.498.{}.1", p + 1);
        let series = format!("{study}.1");
        for instance in 1..=3u32 {
            let sop = format!("{series}.{instance}");
            let mut e = synth::minimal_mr(&study, &series, &sop);
            e.push(synth::text(tags::PATIENT_ID, VR::LO, patient));
            e.push(synth::text(tags::STUDY_DATE, VR::DA, "20240131"));
            e.push(synth::text(tags::SERIES_NUMBER, VR::IS, "1"));
            e.push(synth::text(
                tags::INSTANCE_NUMBER,
                VR::IS,
                &instance.to_string(),
            ));
            e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, "t1 mprage"));
            // a dataset is read from its structure: its anonymised tree
            dir.file(
                &format!("derivatives/dcm-anon/sub-{p}/IM_{instance:04}"),
                &synth::part10(&MetaFields::mr(&sop), &e, true),
            );
        }
    }
    home.ok(&[
        "place",
        "add",
        "ds",
        dir.path().to_str().unwrap(),
        "--role",
        "source",
        "--patient-id",
        "id-type:patient-id",
        "--subjects",
        "map",
        "--cohort",
        "fed",
    ]);
    let map = home.dir.file(
        "map.csv",
        b"PatientID,subject_code\nS-ONE,mapped-0001\nS-TWO,mapped-0002\n",
    );
    home.ok(&[
        "linkage",
        "import",
        map.to_str().unwrap(),
        "--id-column",
        "PatientID",
        "--code-column",
        "subject_code",
    ]);
    let server = Worked::start(&home, dir.path());
    // the bring-in: digest, fingerprint, classify and the pick run
    let (status, queued) = server.call(
        "POST",
        "/api/jobs",
        Some(serde_json::json!({"command": ["bring-in", "@ds", "--name", "first"]})),
        OPS,
    );
    assert_eq!(status, 202, "{queued}");
    assert_eq!(queued["command"][0], "digest", "{queued}");
    let then = queued["then"].as_array().unwrap();
    // record 55 E5: the score after the pick run, last
    assert_eq!(then.len(), 4, "{queued}");
    assert_eq!(then[3][0], "score", "{queued}");
    let pick: Vec<&str> = then[2]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w.as_str().unwrap())
        .collect();
    assert_eq!(pick[..4], ["pick", "run", "--dataset", "ds"], "{queued}");
    assert!(
        pick.contains(&"--pack-dir"),
        "the deployment's packs: {queued}"
    );
    let mut job = server.over(queued["job"].as_i64().unwrap());
    for expected in ["fingerprint", "classify", "pick"] {
        assert_eq!(job["state"], "done", "{job}");
        let mut next = job["chain"]["after"].as_i64();
        for _ in 0..600 {
            if next.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            let (_, j) = server.call("GET", &format!("/api/jobs/{}", job["id"]), None, OPS);
            next = j["chain"]["after"].as_i64();
        }
        job = server.over(next.unwrap_or_else(|| panic!("no job after {job}")));
        assert_eq!(job["kind"], expected, "{job}");
    }
    assert_eq!(job["state"], "done", "{job}");
    assert_eq!(job["name"], "dataset:ds", "{job}");
    // the cohort the digest fed holds both subjects, and the bring-in
    // picked each one's T1w
    let (status, cohort) = server.call("GET", "/api/cohorts/fed", None, OPS);
    assert_eq!(status, 200, "{cohort}");
    assert_eq!(cohort["subjects"], 2, "{cohort}");
    let picked = home.json(&["pick", "list", "--json"]);
    let picked = picked.as_array().unwrap();
    assert_eq!(picked.len(), 2, "{picked:?}");
    assert!(
        picked
            .iter()
            .all(|p| p["role"] == "t1w" && p["author_kind"] == "agent")
    );
    // the door: a cohort, then a dataset
    for (body, target) in [
        (serde_json::json!({"cohort": "fed"}), "cohort:fed"),
        (serde_json::json!({"dataset": "@ds"}), "dataset:ds"),
        (serde_json::json!({}), "registry"),
    ] {
        let (status, started) = server.call("POST", "/api/picks/run", Some(body), OPS);
        assert_eq!(status, 202, "{started}");
        assert_eq!(started["for"], target, "{started}");
        assert_eq!(started["command"][0], "pick", "{started}");
        let done = server.over(started["job"].as_i64().unwrap());
        assert_eq!(done["state"], "done", "{done}");
        assert_eq!(done["kind"], "pick", "{done}");
    }
    // refused: what is not there, both at once, no pipelines:work, a pack
    // that is not served
    for (body, token, want) in [
        (serde_json::json!({"cohort": "nobody"}), OPS, 404),
        (serde_json::json!({"dataset": "nowhere"}), OPS, 404),
        (
            serde_json::json!({"cohort": "fed", "dataset": "ds"}),
            OPS,
            400,
        ),
        (
            serde_json::json!({"cohort": "fed", "pack": "nothing"}),
            OPS,
            409,
        ),
        (serde_json::json!({"cohort": "fed"}), READS, 403),
    ] {
        let (status, refused) = server.call("POST", "/api/picks/run", Some(body.clone()), token);
        assert_eq!(status, want, "{body}: {refused}");
    }
    // the runs since decided the same occasions again, and nothing more
    let listed = home.json(&["pick", "list", "--json"]);
    assert_eq!(listed.as_array().unwrap().len(), 2, "{listed}");
}

/// Record 55 H2, round 4: picking main scans is a pipeline step after the
/// sort, and the Data card says how sure the sort is. A dataset that feeds
/// no cohort is brought in; its sort ends with `pick run --after-sort`
/// for the subjects it judged, whose job keeps its report per role; the
/// sources door counts the dataset's scans as sure, needing a look (by
/// kind) or not sorted; the review doors take `dataset=`; the picks
/// summary door answers per role; and a dataset whose picks are off is
/// left out of the step.
fn after_sort_round(pg: Option<(String, String)>) {
    use dicom_core::VR;
    use dicom_dictionary_std::tags;
    use nils_dicom::synth::{self, MetaFields};
    let home = Home {
        dir: TempDir::new("picks-after-sort-home"),
        pg,
    };
    let (good, _, err) = home.run(&["key", "add", "k"], Some("an after-sort test key\n"));
    assert!(good, "{err}");
    match &home.pg {
        Some((dsn, schema)) => {
            home.ok(&[
                "init",
                "--backend",
                "postgres",
                "--dsn",
                dsn,
                "--schema",
                schema,
                "--key",
                "k",
            ]);
        }
        None => {
            home.ok(&["init", "--key", "k"]);
        }
    }
    let dir = TempDir::new("picks-after-sort-ds");
    // two subjects with a T1 each, and on the first a series no rule
    // reads, which a sort cannot be sure of
    for (p, patient) in ["S-ONE", "S-TWO"].iter().enumerate() {
        let study = format!("1.2.826.0.1.3680043.8.499.{}.1", p + 1);
        for (n, description) in ["t1 mprage", "zzqx"].iter().enumerate() {
            if p == 1 && n == 1 {
                continue;
            }
            let series = format!("{study}.{}", n + 1);
            for instance in 1..=3u32 {
                let sop = format!("{series}.{instance}");
                let mut e = synth::minimal_mr(&study, &series, &sop);
                e.push(synth::text(tags::PATIENT_ID, VR::LO, patient));
                e.push(synth::text(tags::STUDY_DATE, VR::DA, "20240131"));
                e.push(synth::text(
                    tags::SERIES_NUMBER,
                    VR::IS,
                    &(n + 1).to_string(),
                ));
                e.push(synth::text(
                    tags::INSTANCE_NUMBER,
                    VR::IS,
                    &instance.to_string(),
                ));
                e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, description));
                dir.file(
                    &format!("sub-{p}/s{n}/IM_{instance:04}"),
                    &synth::part10(&MetaFields::mr(&sop), &e, true),
                );
            }
        }
    }
    home.ok(&[
        "place",
        "add",
        "ds",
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
    ]);
    // another dataset, which holds nothing yet
    let other = TempDir::new("picks-after-sort-other");
    std::fs::create_dir_all(other.path().join("derivatives/dcm-anon")).unwrap();
    home.ok(&[
        "place",
        "add",
        "other",
        other.path().to_str().unwrap(),
        "--role",
        "source",
        "--patient-id",
        "id-type:patient-id",
        "--subjects",
        "generated",
    ]);
    // the packs only where the engine is told: the bring-in's sort and the
    // pick run after it read them all the same (the T33 pipe test)
    let server = Worked::start_with(&home, dir.path(), false);
    let (status, queued) = server.call(
        "POST",
        "/api/jobs",
        Some(serde_json::json!({"command": ["bring-in", "@ds", "--name", "first"]})),
        OPS,
    );
    assert_eq!(status, 202, "{queued}");
    // no cohort: the bring-in names no pick run of its own; record 55
    // E5: the score, last
    assert_eq!(queued["then"].as_array().unwrap().len(), 3, "{queued}");
    assert_eq!(queued["then"][2][0], "score", "{queued}");
    assert_eq!(
        queued["then"][1],
        serde_json::json!(["classify", "--pack-dir", packs()]),
        "the deployment's packs: {queued}"
    );
    let mut job = server.over(queued["job"].as_i64().unwrap());
    let mut sort = 0;
    for expected in ["fingerprint", "classify", "pick"] {
        assert_eq!(job["state"], "done", "{job}");
        if job["kind"] == "classify" {
            sort = job["id"].as_i64().unwrap();
        }
        let mut next = job["chain"]["after"].as_i64();
        for _ in 0..600 {
            if next.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            let (_, j) = server.call("GET", &format!("/api/jobs/{}", job["id"]), None, OPS);
            next = j["chain"]["after"].as_i64();
        }
        job = server.over(next.unwrap_or_else(|| panic!("no job after {job}")));
        assert_eq!(job["kind"], expected, "{job}");
    }
    // the step after the sort: the subjects it judged, its report kept
    assert_eq!(job["state"], "done", "{job}");
    assert_eq!(job["name"], format!("sort:{sort}"), "{job}");
    let report = &job["result"];
    assert_eq!(report["only"], format!("sort:{sort}"), "{job}");
    assert_eq!(report["subjects"], 2, "{job}");
    assert_eq!(report["datasets"], serde_json::json!(["ds"]), "{job}");
    assert_eq!(report["roles"]["t1w"]["picked"], 2, "{job}");
    assert_eq!(report["job"], job["id"], "{job}");
    let pick_job = job["id"].as_i64().unwrap();
    // a sort that doubts every answer, so there are questions to count
    let packs = packs();
    home.ok(&[
        "classify",
        "--review-below",
        "1.0",
        "--name",
        "doubt",
        "--pack-dir",
        &packs,
    ]);

    // the card: N scans, N sure, N need a look, N not sorted (2026-11-12:
    // the door answers the counts it kept at once and says `counting`
    // while it counts again what the runs moved; the card read here is the
    // settled one)
    let (mut status, mut sources) = server.call("GET", "/api/sources", None, OPS);
    for _ in 0..400 {
        if sources["counting"] != true {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        (status, sources) = server.call("GET", "/api/sources", None, OPS);
    }
    assert_eq!(status, 200, "{sources}");
    assert_ne!(sources["counting"], true, "{sources}");
    let ds = sources["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "ds")
        .unwrap();
    let totals = &ds["totals"];
    assert_eq!(ds["picks"], "after_sort", "{sources}");
    let n = |k: &str| {
        totals[k]
            .as_i64()
            .unwrap_or_else(|| panic!("{k}: {totals}"))
    };
    assert_eq!(n("stacks"), 3, "{totals}");
    assert_eq!(n("unsorted"), 0, "{totals}");
    assert_eq!(n("sure") + n("to_sort"), n("stacks"), "{totals}");
    assert!(n("to_sort") >= 1, "the series no rule reads: {totals}");
    let kinds = totals["need_a_look"].as_object().unwrap();
    assert!(!kinds.is_empty(), "{totals}");
    assert!(
        kinds.values().all(|v| v.as_i64().unwrap() <= n("to_sort")),
        "{totals}"
    );
    // the Review button: the dataset's open items, and only a dataset's
    let (status, listed) = server.call("GET", "/api/review?dataset=ds&status=open", None, OPS);
    assert_eq!(status, 200, "{listed}");
    let (_, all) = server.call("GET", "/api/review?status=open", None, OPS);
    assert!(listed["count"].as_i64().unwrap() >= 1, "{listed}");
    assert_eq!(listed["count"], all["count"], "one dataset: {listed} {all}");
    let (status, summary) = server.call("GET", "/api/review/summary?dataset=ds", None, OPS);
    assert_eq!(status, 200, "{summary}");
    assert_eq!(summary["dataset"], "ds", "{summary}");
    let open: i64 = summary["by_kind"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_i64().unwrap())
        .sum();
    assert!(open >= 1, "{summary}");
    let (status, other) = server.call("GET", "/api/review?dataset=other&status=open", None, OPS);
    assert_eq!(status, 200, "{other}");
    assert_eq!(
        other["count"], 0,
        "another dataset's items are not this one's: {other}"
    );
    let (_, other) = server.call("GET", "/api/review/summary?dataset=other", None, OPS);
    assert_eq!(other["by_kind"], serde_json::json!({}), "{other}");
    let (status, _) = server.call("GET", "/api/review?dataset=nowhere", None, OPS);
    assert_eq!(status, 404);
    let (status, _) = server.call("GET", "/api/review/summary?dataset=nowhere", None, OPS);
    assert_eq!(status, 404);

    // the picks summary: per role, with the last run and its report
    let (status, picks) = server.call("GET", "/api/picks/summary?dataset=ds", None, OPS);
    assert_eq!(status, 200, "{picks}");
    assert_eq!(picks["dataset"], "ds", "{picks}");
    let picks_id = picks["dataset_id"].as_i64().unwrap();
    assert_eq!(picks["picks"], "after_sort", "{picks}");
    assert_eq!(picks["subjects"], 2, "{picks}");
    let t1 = &picks["roles"]["t1w"];
    assert_eq!(t1["picked"], 2, "{picks}");
    let n1 = |k: &str| t1[k].as_i64().unwrap();
    assert!(n1("clear") <= n1("picked"), "{picks}");
    assert!(
        n1("clear") + n1("review_items") + n1("tied") >= 2,
        "{picks}"
    );
    assert!(t1["borders"].is_object(), "{picks}");
    assert_eq!(picks["last_run"]["job"], pick_job, "{picks}");
    assert_eq!(
        picks["last_run"]["report"]["roles"]["t1w"]["picked"], 2,
        "{picks}"
    );
    let (status, _) = server.call("GET", "/api/picks/summary", None, OPS);
    assert_eq!(status, 400);
    let (status, _) = server.call("GET", "/api/picks/summary?dataset=nowhere", None, OPS);
    assert_eq!(status, 404);
    drop(server);

    // a dataset whose picks are off is left out of the step after a sort
    // the doubting sort judged the stacks last, so its job is the one
    let mut store = home.store();
    let last = store
        .query(
            &format!(
                "SELECT MAX(job_id) FROM {}",
                store.qualified("classification")
            ),
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap();
    assert!(last > sort, "{last} {sort}");
    let sort = last.to_string();
    let after = |home: &Home| {
        home.json(&[
            "pick",
            "run",
            "--after-sort",
            &sort,
            "--pack-dir",
            &packs,
            "--json",
        ])
    };
    let on = after(&home);
    assert_eq!(on["subjects"], 2, "{on}");
    let id = picks_id.to_string();
    home.ok(&["place", "set", &id, "--picks", "off"]);
    let off = after(&home);
    assert_eq!(off["subjects"], 0, "{off}");
    assert_eq!(off["sessions"], 0, "{off}");
    let (good, _, err) = home.run(&["place", "set", &id, "--picks", "sometimes"], None);
    assert!(!good, "a value that is no choice is refused");
    assert!(err.contains("after_sort"), "{err}");
}

#[test]
fn a_sort_ends_with_picking_and_the_card_says_how_sure() {
    after_sort_round(None);
}

#[test]
fn a_sort_ends_with_picking_and_the_card_says_how_sure_on_postgres_too() {
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        return;
    };
    let schema = "nils_picks_after_sort";
    let drop = || {
        let mut store = Store::connect_postgres(&dsn, schema).expect("connect");
        store
            .batch(&format!(
                "DROP SCHEMA IF EXISTS {schema} CASCADE; DROP SCHEMA IF EXISTS {schema}_linkage CASCADE"
            ))
            .expect("drop");
    };
    drop();
    after_sort_round(Some((dsn.clone(), schema.to_string())));
    drop();
}

/// The T33 pipe test: on an install whose packs are not where the engine
/// looks by itself, a sort the jobs door queues, alone or as a step of a
/// chain the desk composes, reads the packs the engine serves, as the
/// bring-in's does; one that names its own pack directory keeps it.
#[test]
fn a_sort_the_doors_queue_reads_the_served_packs() {
    let home = Home {
        dir: TempDir::new("picks-served-packs-home"),
        pg: None,
    };
    let (good, _, err) = home.run(&["key", "add", "k"], Some("a served packs test key\n"));
    assert!(good, "{err}");
    home.ok(&["init", "--key", "k"]);
    let ingest = TempDir::new("picks-served-packs-ds");
    let server = Worked::start_with(&home, ingest.path(), false);
    let served = packs();
    let (status, queued) = server.call(
        "POST",
        "/api/jobs",
        Some(serde_json::json!({"command": ["classify", "--pack", "mri"]})),
        OPS,
    );
    assert_eq!(status, 202, "{queued}");
    assert_eq!(
        queued["command"],
        serde_json::json!(["classify", "--pack", "mri", "--pack-dir", served]),
        "{queued}"
    );
    let done = server.over(queued["job"].as_i64().unwrap());
    assert_eq!(done["state"], "done", "{done}");
    let (status, queued) = server.call(
        "POST",
        "/api/jobs",
        Some(serde_json::json!({"command": ["fingerprint"], "then": [["classify", "--pack", "mri"]]})),
        OPS,
    );
    assert_eq!(status, 202, "{queued}");
    assert_eq!(
        queued["then"][0],
        serde_json::json!(["classify", "--pack", "mri", "--pack-dir", served]),
        "{queued}"
    );
    let first = server.over(queued["job"].as_i64().unwrap());
    assert_eq!(first["state"], "done", "{first}");
    let mut next = first["chain"]["after"].as_i64();
    for _ in 0..600 {
        if next.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        let (_, j) = server.call("GET", &format!("/api/jobs/{}", first["id"]), None, OPS);
        next = j["chain"]["after"].as_i64();
    }
    let sort = server.over(next.expect("the chain's sort"));
    assert_eq!(sort["kind"], "classify", "{sort}");
    assert_eq!(sort["state"], "done", "{sort}");
    // a sort that names a pack directory keeps the one it names
    let (status, queued) = server.call(
        "POST",
        "/api/jobs",
        Some(serde_json::json!({"command": ["classify", "--pack-dir", served]})),
        OPS,
    );
    assert_eq!(status, 202, "{queued}");
    assert_eq!(
        queued["command"],
        serde_json::json!(["classify", "--pack-dir", served]),
        "{queued}"
    );
    assert_eq!(
        server.over(queued["job"].as_i64().unwrap())["state"],
        "done"
    );
}

/// Two subjects with one T1 each and a study date, read into a dataset
/// `ds`, sorted and picked at the keyboard, and a model whose answers say
/// the first subject's T1 is the neck, staged for a person to commit.
/// Answers the home, the dataset's place id and the stack of the first
/// subject.
fn re_sort_fixture(name: &str) -> (Home, i64, i64) {
    use dicom_core::VR;
    use dicom_dictionary_std::tags;
    use nils_dicom::synth::{self, MetaFields};
    let home = Home {
        dir: TempDir::new(&format!("{name}-home")),
        pg: None,
    };
    let (good, _, err) = home.run(&["key", "add", "k"], Some("a re-sort test key\n"));
    assert!(good, "{err}");
    home.ok(&["init", "--key", "k"]);
    let dir = TempDir::new(&format!("{name}-ds"));
    for (p, patient) in ["S-ONE", "S-TWO"].iter().enumerate() {
        let study = format!("1.2.826.0.1.3680043.8.498.{}.1", p + 1);
        let series = format!("{study}.1");
        for instance in 1..=3u32 {
            let sop = format!("{series}.{instance}");
            let mut e = synth::minimal_mr(&study, &series, &sop);
            e.push(synth::text(tags::PATIENT_ID, VR::LO, patient));
            e.push(synth::text(tags::STUDY_DATE, VR::DA, "20240131"));
            e.push(synth::text(tags::SERIES_NUMBER, VR::IS, "1"));
            e.push(synth::text(
                tags::INSTANCE_NUMBER,
                VR::IS,
                &instance.to_string(),
            ));
            e.push(synth::text(tags::SERIES_DESCRIPTION, VR::LO, "t1 mprage"));
            dir.file(
                &format!("sub-{p}/s0/IM_{instance:04}"),
                &synth::part10(&MetaFields::mr(&sop), &e, true),
            );
        }
    }
    home.ok(&[
        "place",
        "add",
        "ds",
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
    ]);
    let packs = packs();
    home.ok(&["digest", "@ds", "--name", "first"]);
    home.ok(&["fingerprint"]);
    home.ok(&["classify", "--pack-dir", &packs]);
    home.ok(&["pick", "run", "--pack-dir", &packs]);
    std::mem::forget(dir);
    let mut store = home.store();
    let place: i64 = store
        .query(
            &format!(
                "SELECT id FROM {} WHERE name = 'ds'",
                store.qualified("place")
            ),
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap();
    // the first subject's stack
    let stack: i64 = store
        .query(
            &format!(
                "SELECT x.id FROM {} x JOIN {} se ON se.id = x.series_id \
                 JOIN {} s ON s.id = se.subject_id ORDER BY s.id, x.id",
                store.qualified("stack"),
                store.qualified("series"),
                store.qualified("subject"),
            ),
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap();
    let mut reg = nils_registry::home::Home::new(home.dir.path())
        .open()
        .unwrap();
    let enc = nils_registry::embedding::register_encoder(
        &mut reg,
        &nils_registry::embedding::Encoder {
            name: "biomedclip",
            version: "9f2c1e",
            weights_digest: &format!("sha256:{}", "b".repeat(64)),
            image_digest: None,
        },
        "runner@lab",
    )
    .unwrap();
    let card = serde_json::json!({"name": "bp-head", "version": "1", "kind": "head",
        "digest": format!("sha256:{}", "1".repeat(64)), "task": "axis:body_part",
        "encoder": {"digest": enc.digest}, "threshold": 0.9});
    let m = nils_registry::model::register(&mut reg, &card, "anna@lab").unwrap();
    let passed = serde_json::json!({"suite": "heldout", "passed": true, "checks": [{"name": "ece", "passed": true}]});
    let m = nils_registry::model::admit(&mut reg, m.id, &passed, "anna@lab").unwrap();
    nils_registry::proposals::ingest(
        &mut reg,
        &nils_registry::proposals::Run {
            id: 41,
            job_id: None,
            principal: "runner@lab",
            stacks: None,
            models: None,
        },
        &[nils_registry::proposals::Proposal {
            stack_id: stack,
            axis: "body_part".into(),
            value: "neck".into(),
            probabilities: [("neck".to_string(), 0.97), ("brain".to_string(), 0.03)]
                .into_iter()
                .collect(),
            model_id: Some(m.id),
            model_digest: None,
            note: None,
        }],
        None,
    )
    .unwrap();
    (home, place, stack)
}

/// The pick jobs of a registry, oldest first: `(name, state, command)`.
fn pick_jobs(home: &Home) -> Vec<(String, String, Vec<String>)> {
    home.json(&["jobs", "list", "--all", "--json"])
        .as_array()
        .unwrap()
        .iter()
        .filter(|j| j["kind"] == "pick")
        .map(|j| {
            (
                j["name"].as_str().unwrap_or_default().to_string(),
                j["state"].as_str().unwrap_or_default().to_string(),
                j["args"]["queued"]
                    .as_array()
                    .map(|a| a.iter().map(|w| w.as_str().unwrap().to_string()).collect())
                    .unwrap_or_default(),
            )
        })
        .rev()
        .collect()
}

/// How many picks that apply now name this stack.
fn picks_naming(home: &Home, stack: i64) -> i64 {
    let mut store = home.store();
    store
        .query(
            &format!(
                "SELECT COUNT(*) FROM {} p JOIN {} ps ON ps.pick_id = p.id \
                 WHERE ps.stack_id = {stack} AND p.withdrawn_at IS NULL",
                store.qualified("pick"),
                store.qualified("pick_stack")
            ),
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap()
}

/// 2026-12-10: a decision is put in force by a re-sort, and a main scan
/// whose body part a person moved off the brain must stop being one, so a
/// re-sort that ends done is followed by a pick run for its subjects.
#[test]
fn a_re_sort_that_ends_done_is_followed_by_a_pick_run_for_its_subjects() {
    let (home, _, stack) = re_sort_fixture("picks-after-resort");
    let packs = packs();
    assert_eq!(
        picks_naming(&home, stack),
        1,
        "the scan is the main one while its body part says brain"
    );
    let before = pick_jobs(&home).len();
    home.ok(&[
        "review",
        "commit",
        "--model",
        "bp-head@1",
        "--axis",
        "body_part",
        "--anyway",
        "--no-wait",
        "--pack-dir",
        &packs,
    ]);
    home.ok(&["jobs", "work", "--once"]);
    let after = pick_jobs(&home);
    assert_eq!(after.len(), before + 1, "{after:?}");
    let (name, state, command) = after.last().unwrap();
    let resort = home
        .json(&["jobs", "list", "--all", "--json"])
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["kind"] == "resort")
        .expect("the re-sort job")["id"]
        .as_i64()
        .unwrap();
    assert_eq!(name, &format!("pick after re-sort, job {resort}"));
    assert_eq!(state, "done");
    assert_eq!(
        command[..4],
        ["pick", "run", "--after-resort", &resort.to_string()]
    );
    assert!(command.contains(&"--pack".to_string()), "{command:?}");
    // the stack a decision moved to the neck is no longer the main scan,
    // and the other subject's still is
    assert_eq!(picks_naming(&home, stack), 0, "{command:?}");
    let mut store = home.store();
    let others: i64 = store
        .query(
            &format!(
                "SELECT COUNT(*) FROM {} WHERE withdrawn_at IS NULL",
                store.qualified("pick")
            ),
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap();
    assert_eq!(others, 1, "the other subject's pick stands");
}

/// 2026-12-10: a campaign's close puts its decisions in force with an
/// inline re-sort, so the close job is followed by a pick run as a re-sort
/// job is: a scan the close decided is the neck is no longer a main scan.
#[test]
fn a_campaign_close_is_followed_by_a_pick_run_for_the_scans_it_decided() {
    let (home, _, stack) = re_sort_fixture("picks-after-close");
    let packs = packs();
    assert_eq!(
        picks_naming(&home, stack),
        1,
        "the main scan before the close"
    );
    let work = TempDir::new("picks-after-close-sel");
    let doc = work.path().join("every.json");
    std::fs::write(
        &doc,
        serde_json::json!({"ast_version": 1, "sets": {"every": {"grain": "stack"}},
            "out": {"set": "every", "level": "record"}})
        .to_string(),
    )
    .unwrap();
    home.ok(&[
        "ask",
        "selections",
        "save",
        "--name",
        "every",
        "--file",
        doc.to_str().unwrap(),
        "--pack-dir",
        &packs,
    ]);
    let made = home.json(&[
        "campaign",
        "create",
        "curate",
        "--axis",
        "body_part",
        "--select",
        "selection:every@1",
        "--closes-into",
        "decision",
        "--pack-dir",
        &packs,
        "--json",
    ]);
    let items = made["items"].as_array().unwrap().len();
    assert_eq!(items, 2, "{made}");
    for _ in 0..items {
        let claimed = home.json(&["campaign", "claim", "curate", "--json"]);
        let item = claimed["item"]["stack_id"]
            .as_i64()
            .or_else(|| claimed["assignment"]["stack_id"].as_i64())
            .unwrap_or_else(|| panic!("no stack in {claimed}"));
        let value = if item == stack { "neck" } else { "brain" };
        let a = claimed["assignment"]["id"].as_i64().unwrap().to_string();
        home.ok(&["campaign", "answer", &a, "--value", value]);
    }
    let before = pick_jobs(&home).len();
    let closed = home.json(&[
        "campaign",
        "close",
        "curate",
        "--pack-dir",
        &packs,
        "--json",
    ]);
    assert_eq!(closed["staged"], false, "{closed}");
    assert_eq!(closed["resort"]["state"], "done", "{closed}");
    home.ok(&["jobs", "work", "--once"]);
    let after = pick_jobs(&home);
    assert_eq!(after.len(), before + 1, "{after:?}");
    let close_job = home
        .json(&["jobs", "list", "--all", "--json"])
        .as_array()
        .unwrap()
        .iter()
        .find(|j| {
            j["kind"] == "campaign" || j["name"].as_str().is_some_and(|n| n.contains("close"))
        })
        .expect("the close job")["id"]
        .as_i64()
        .unwrap();
    let (name, state, command) = after.last().unwrap();
    assert_eq!(name, &format!("pick after re-sort, job {close_job}"));
    assert_eq!(state, "done");
    assert_eq!(
        command[..4],
        ["pick", "run", "--after-resort", &close_job.to_string()]
    );
    assert_eq!(picks_naming(&home, stack), 0, "{command:?}");
}

#[test]
fn a_dataset_whose_picks_are_off_is_left_out_of_the_pick_run_after_a_re_sort() {
    let (home, place, stack) = re_sort_fixture("picks-after-resort-off");
    let packs = packs();
    home.ok(&["place", "set", &place.to_string(), "--picks", "off"]);
    let before = pick_jobs(&home).len();
    home.ok(&[
        "review",
        "commit",
        "--model",
        "bp-head@1",
        "--axis",
        "body_part",
        "--anyway",
        "--no-wait",
        "--pack-dir",
        &packs,
    ]);
    home.ok(&["jobs", "work", "--once"]);
    assert_eq!(pick_jobs(&home).len(), before, "no pick run follows");
    // the pick that was there is not decided again
    assert_eq!(picks_naming(&home, stack), 1);
}

#[test]
fn a_re_sort_that_sorted_nothing_queues_no_pick_run() {
    let (home, _, _) = re_sort_fixture("picks-after-resort-none");
    let before = pick_jobs(&home).len();
    // a decision no scan answers to: the job ends done with nothing sorted
    home.ok(&[
        "jobs",
        "enqueue",
        "--",
        "review",
        "resort",
        "--decisions",
        "9999",
    ]);
    home.ok(&["jobs", "work", "--once"]);
    let jobs = home.json(&["jobs", "list", "--all", "--json"]);
    let resort = jobs
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["kind"] == "resort")
        .expect("the re-sort job");
    assert_eq!(resort["state"], "done", "{resort}");
    assert_eq!(resort["result"]["sorted"], 0, "{resort}");
    assert_eq!(pick_jobs(&home).len(), before);
}
