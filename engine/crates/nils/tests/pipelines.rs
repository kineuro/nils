// SPDX-License-Identifier: AGPL-3.0-only

//! Record 43 S1 to S3, pipelines make derivatives, through the binary.
//!
//! No container runtime is needed: a stand-in for podman on the search
//! path answers the runner's questions and runs a pipeline's command on the
//! host with every container path written as its host folder, and it keeps
//! the words it was given, so the flags every run carries are checked. The
//! whole flow runs on it: the catalog and its refusals, the selection frozen
//! and pinned, both input layouts (the bids one where dcm2niix is
//! installed), results.json and its absence, derivatives with the engine's
//! own digests, `pipeline:qc` review items, the same digests on a re-run,
//! the queue through the door at detail quasi, and the two transports of
//! the derivative door. A machine with no runtime reports the capability
//! off, with no error.
//!
//! One test runs real containers: the N4 descriptor of this repository on
//! a synthetic release, and a probe of the uid a container's process has on
//! the host. It runs where rootless podman is installed (the CI's runners),
//! or with `NILS_TEST_PIPELINE_RUNTIME=docker` on a machine an operator lets
//! run docker, and says so and passes elsewhere.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use dicom_core::VR;
use dicom_dictionary_std::tags;
use nils_dicom::synth::{self, MetaFields, TempDir};
use serde_json::{Value, json};

/// UX round 3: a job's life beside the engine's service.
#[path = "pipelines/jobs_lifecycle.rs"]
mod jobs_lifecycle;

fn nils() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nils"))
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn packs() -> PathBuf {
    repo().join("packs")
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

fn have(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// A stand-in for podman: it answers `--version` and `info` as a rootless
/// podman does, keeps the words of a `run`, and runs the command after the
/// image on the host, every container path in it written as the host
/// folder mounted there, in one pass.
const FAKE_PODMAN: &str = r#"#!/usr/bin/env python3
import json, os, re, subprocess, sys
a = sys.argv[1:]
if not a or a[0] == "--version":
    print("podman version 9.9.9-test"); sys.exit(0)
if a[0] == "info":
    print("/fake/containers/storage" if "GraphRoot" in a[-1] else "true"); sys.exit(0)
if a[0] != "run":
    sys.exit(0)
with open(os.environ["FAKE_PODMAN_ARGS"], "a") as log:
    log.write(json.dumps(a) + "\n")
if os.environ.get("FAKE_PODMAN_EXIT"):
    print("Error: the image is not known here", file=sys.stderr)
    sys.exit(int(os.environ["FAKE_PODMAN_EXIT"]))
mounts, env, i = {}, {}, 1
while i < len(a):
    w = a[i]
    if w == "--volume":
        host, ctr = a[i + 1].split(":")[:2]; mounts[ctr] = host; i += 2
    elif w == "--env":
        k, v = a[i + 1].split("=", 1); env[k] = v; i += 2
    elif w in ("--name", "--network", "--pull", "--userns", "--cap-drop", "--security-opt", "--device", "--user", "--gpus"):
        i += 2
    elif "@sha256:" in w:
        i += 1; break
    else:
        i += 1
keys = sorted(mounts, key=len, reverse=True)
pattern = re.compile("(" + "|".join(re.escape(k) for k in keys) + r")(?=/|$|[^A-Za-z0-9_])")
argv = [pattern.sub(lambda m: mounts[m.group(1)], w) for w in a[i:]]
env = {k: pattern.sub(lambda m: mounts[m.group(1)], v) for k, v in env.items()}
sys.exit(subprocess.call(argv, env=dict(os.environ, **env)))
"#;

/// A test pipeline of the stacks layout: for each stack it writes one file
/// and says so in results.json, as `mode` asks.
fn stack_echo(image: &str) -> String {
    format!(
        r#"# SPDX-License-Identifier: AGPL-3.0-only
name: stack-echo
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "{image}"
inputs:
  - id: mode
    name: What to do
    type: String
    value-key: "[MODE]"
    default-value: all
    value-choices: [all, fail-last, partial, silent, crash]
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]; mode = sys.argv[4]
  man = json.load(open(sys.argv[3] + "/manifest.json"))
  assert man["contract"] == "job/v1" and len(man["units"]) == len(m["stacks"])
  units = []
  st = m["stacks"]
  for i, s in enumerate(st):
      u = s["unit"]; d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
      if mode == "fail-last" and i == len(st) - 1:
          units.append({{"unit_id": u, "status": "failed", "error": "refused on purpose", "metrics": {{"files": len(s["files"])}}}})
          continue
      open(os.path.join(d, "out.txt"), "w").write("stack %d holds %d files\n" % (s["stack_id"], len(s["files"])))
      units.append({{"unit_id": u, "status": "succeeded", "derivatives": [u + "/out.txt"]}})
  if mode == "crash":
      sys.exit(3)
  if mode == "partial":
      units = units[:1]
  if mode != "silent":
      proposals = [{{"axis": "body_part", "value": "brain", "stack_id": st[0]["stack_id"]}}, {{"axis": "elsewhere", "value": "x"}}]
      json.dump({{"schema_version": "1", "units": units, "proposals": proposals}}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation] [Inputs] [MODE]
x-nils:
  analysis-level: stack
  input: {{layout: stacks}}
  outputs:
    - id: echo
      kind: output
      path-template: "stack-{{stack}}/out.txt"
      media-type: text/plain
  needs: {{gpu: optional}}
  proposals: [{{axis: body_part}}]
"#
    )
}

/// A test pipeline of the bids layout: it copies each session's T1w where
/// N4 would write its output, as N4's descriptor finds it, and writes no
/// results.json.
const BIDS_COPY: &str = r#"name: bids-copy
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/bids-copy@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
command-line: |
  python3 -c '
  import glob, os, shutil, sys
  src, out = sys.argv[1], sys.argv[2]
  for f in sorted(glob.glob(src + "/sub-*/ses-*/anat/*_T1w.nii.gz")):
      rel = os.path.relpath(f, src)
      d = os.path.join(out, os.path.dirname(rel)); os.makedirs(d, exist_ok=True)
      shutil.copy(f, os.path.join(d, os.path.basename(rel).replace("_T1w", "_desc-n4_T1w")))
  ' [InputDataset] [OutputLocation] [ParticipantLabels]
x-nils:
  analysis-level: session
  input: {layout: bids}
  outputs:
    - id: n4_image
      kind: output
      path-template: "sub-{subject}/ses-{session}/anat/*_desc-n4_T1w.nii.gz"
"#;

/// Two people, one session each, a 3D T1 and a FLAIR with real pixels, so
/// a converter reads them and a pick chooses among them.
fn tree() -> TempDir {
    tree_at(|patient, n, slice| format!("{patient}/{n}/{slice}"))
}

/// [`tree`] with each file where `at` puts it.
fn tree_at(at: impl Fn(&str, &str, u32) -> String) -> TempDir {
    const BOTH: &[(&str, &str, &str)] = &[
        ("1", "t1_mprage_sag", "MPRAGE"),
        ("2", "t2_flair_sag", "FLAIR"),
    ];
    tree_of(
        at,
        &[
            ("P1", "20220115", "1.2.826.0.1.3680043.8.498.71", BOTH),
            ("P2", "20230310", "1.2.826.0.1.3680043.8.498.72", BOTH),
        ],
    )
}

/// One person's session: the patient, the study's day, the UID root and
/// each series as its number, description and protocol.
type Person<'a> = (&'a str, &'a str, &'a str, &'a [(&'a str, &'a str, &'a str)]);

/// The files of these people's sessions, each file where `at` puts it.
fn tree_of(at: impl Fn(&str, &str, u32) -> String, people: &[Person<'_>]) -> TempDir {
    let dir = TempDir::new("pipelines-src");
    for &(patient, day, root, series) in people {
        for &(n, description, protocol) in series {
            let study = format!("{root}.1");
            let series = format!("{root}.1.{n}");
            for slice in 1..=12u32 {
                let sop = format!("{series}.{slice}");
                let mut e = synth::minimal_mr(&study, &series, &sop);
                let pixels: Vec<u8> = (0..32u32 * 32)
                    .flat_map(|i| {
                        let (x, y) = (i % 32, i / 32);
                        let v: u16 = 200
                            + (x * 7 + y * 3 + slice * 11) as u16
                            + if (8..24).contains(&x) && (8..24).contains(&y) {
                                600
                            } else {
                                0
                            };
                        v.to_le_bytes()
                    })
                    .collect();
                e.extend([
                    synth::text(tags::PATIENT_ID, VR::LO, patient),
                    synth::text(tags::STUDY_DATE, VR::DA, day),
                    synth::text(tags::SERIES_TIME, VR::TM, &format!("0{n}1415")),
                    synth::text(tags::SERIES_DESCRIPTION, VR::LO, description),
                    synth::text(tags::PROTOCOL_NAME, VR::LO, protocol),
                    synth::text(tags::MR_ACQUISITION_TYPE, VR::CS, "3D"),
                    synth::text(tags::IMAGE_TYPE, VR::CS, "ORIGINAL\\PRIMARY\\M\\ND"),
                    synth::text(tags::MANUFACTURER, VR::LO, "SYNTHETIC"),
                    synth::text(tags::BURNED_IN_ANNOTATION, VR::CS, "NO"),
                    synth::us(tags::ROWS, 32),
                    synth::us(tags::COLUMNS, 32),
                    synth::us(tags::BITS_ALLOCATED, 16),
                    synth::us(tags::BITS_STORED, 12),
                    synth::us(tags::HIGH_BIT, 11),
                    synth::us(tags::PIXEL_REPRESENTATION, 0),
                    synth::us(tags::SAMPLES_PER_PIXEL, 1),
                    synth::text(tags::PHOTOMETRIC_INTERPRETATION, VR::CS, "MONOCHROME2"),
                    // 32 pixels of 8 mm: a brain's 256 mm across, since the
                    // MRI pack gives no role to a slab under 175 mm both ways
                    synth::text(tags::PIXEL_SPACING, VR::DS, "8.0\\8.0"),
                    synth::text(tags::SLICE_THICKNESS, VR::DS, "1.0"),
                    synth::text(tags::IMAGE_ORIENTATION_PATIENT, VR::DS, "0\\1\\0\\0\\0\\-1"),
                    synth::text(
                        tags::IMAGE_POSITION_PATIENT,
                        VR::DS,
                        &format!("{slice}\\0\\0"),
                    ),
                    synth::text(tags::INSTANCE_NUMBER, VR::IS, &slice.to_string()),
                    synth::bytes(tags::PIXEL_DATA, VR::OW, pixels),
                ]);
                dir.file(
                    &at(patient, n, slice),
                    &synth::part10(&MetaFields::mr(&sop), &e, true),
                );
            }
        }
    }
    dir
}

/// A registry of those four stacks, fingerprinted, classified and picked,
/// a working place, the selection of every stack, and a search path whose
/// first folder holds the stand-in podman.
struct Lab {
    home: TempDir,
    work: TempDir,
    bin: TempDir,
    _src: TempDir,
    path: OsString,
    /// A Postgres registry's DSN and schema, where the lab is one.
    pg: Option<(String, String)>,
}

impl Lab {
    fn new(name: &str) -> Lab {
        Lab::with_tree(name, tree())
    }

    fn with_tree(name: &str, src: TempDir) -> Lab {
        Lab::with_backend(name, src, None)
    }

    /// [`Lab::with_tree`] over a SQLite registry, or over a Postgres one in
    /// `pg`'s schema.
    fn with_backend(name: &str, src: TempDir, pg: Option<(String, String)>) -> Lab {
        let lab = Lab {
            home: TempDir::new(&format!("{name}-home")),
            work: TempDir::new(&format!("{name}-work")),
            bin: TempDir::new(&format!("{name}-bin")),
            _src: src,
            path: OsString::new(),
            pg,
        };
        let fake = lab.bin.file("podman", FAKE_PODMAN.as_bytes());
        // no GPU in the lab, whatever the host has: a machine with one would
        // otherwise pass it to an optional need
        let no_gpu = lab.bin.file("nvidia-smi", b"#!/bin/sh\nexit 1\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for f in [&fake, &no_gpu] {
                std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let mut path = lab.bin.path().as_os_str().to_owned();
        if let Some(p) = std::env::var_os("PATH") {
            path.push(":");
            path.push(p);
        }
        let lab = Lab { path, ..lab };
        lab.ok(&["key", "add", "k"], Some("a pipelines test key\n"));
        match &lab.pg {
            Some((dsn, schema)) => {
                lab.ok(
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
                lab.ok(&["init", "--key", "k"], None);
            }
        }
        let src = lab._src.path().to_str().unwrap().to_string();
        lab.ok(&["digest", "--name", "a", "--no-private", &src], None);
        lab.ok(&["fingerprint"], None);
        let packs = packs();
        let packs = packs.to_str().unwrap();
        lab.ok(&["classify", "--pack-dir", packs], None);
        lab.ok(&["pick", "run", "--pack-dir", packs], None);
        let work = lab.work.path().to_str().unwrap().to_string();
        lab.ok(
            &[
                "place", "add", "scratch", &work, "--role", "working", "--fast",
            ],
            None,
        );
        let doc = lab.work.path().join("every.json");
        std::fs::write(
            &doc,
            json!({"ast_version": 1, "sets": {"every": {"grain": "stack"}}, "out": {"set": "every", "level": "record"}}).to_string(),
        )
        .unwrap();
        lab.ok(
            &[
                "ask",
                "selections",
                "save",
                "--name",
                "every",
                "--file",
                doc.to_str().unwrap(),
                "--pack-dir",
                packs,
            ],
            None,
        );
        std::fs::remove_file(&doc).unwrap();
        lab
    }

    fn command(&self, path: &OsString) -> Command {
        let mut c = nils();
        c.arg("--registry")
            .arg(self.home.path())
            .env("USER", "anna")
            .env("HOSTNAME", "ward-3")
            .env("PATH", path)
            .env("NILS_PACK_DIR", packs())
            .env("FAKE_PODMAN_ARGS", self.bin.path().join("args.log"))
            // UX round 3: whatever this machine's cgroups and session, the
            // stand-in apptainer needs no session bus
            .env("NILS_TEST_APPTAINER_LIMITS", "0")
            .env_remove("NILS_DSN")
            .env_remove("NILS_JOB_ID")
            .env_remove("NILS_JOB_DETAIL");
        c
    }

    fn run_on(
        &self,
        path: &OsString,
        args: &[&str],
        stdin: Option<&str>,
    ) -> (bool, String, String) {
        let mut child = self
            .command(path)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        if let Some(text) = stdin {
            input.write_all(text.as_bytes()).unwrap();
        }
        drop(input);
        let out = child.wait_with_output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    fn run(&self, args: &[&str], stdin: Option<&str>) -> (bool, String, String) {
        self.run_on(&self.path, args, stdin)
    }

    fn ok(&self, args: &[&str], stdin: Option<&str>) -> String {
        let (good, out, err) = self.run(args, stdin);
        if !good {
            // the containers' own words, where a run got that far
            let logs: Vec<String> = std::fs::read_dir(self.work.path().join("runs"))
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| std::fs::read_to_string(e.path().join("log.txt")).ok())
                .collect();
            panic!("nils {}: {err}\n{}", args.join(" "), logs.join("\n"));
        }
        out
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.ok(args, None);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"))
    }

    /// The words the stand-in podman was given, one run after another.
    fn podman_runs(&self) -> Vec<Vec<String>> {
        let text = std::fs::read_to_string(self.bin.path().join("args.log")).unwrap_or_default();
        text.lines()
            .filter(|r| !r.trim().is_empty())
            .map(|r| serde_json::from_str(r).unwrap())
            .collect()
    }

    fn store(&self) -> nils_registry::Store {
        match &self.pg {
            Some((dsn, schema)) => nils_registry::Store::connect_postgres(dsn, schema).unwrap(),
            None => {
                nils_registry::Store::open_sqlite(&self.home.path().join("registry.db")).unwrap()
            }
        }
    }

    fn add_descriptor(&self, name: &str, text: &str) -> Value {
        let file = self.work.path().join(format!("{name}.yml"));
        std::fs::write(&file, text).unwrap();
        let v = self.json(&["pipeline", "add", file.to_str().unwrap(), "--json"]);
        std::fs::remove_file(&file).unwrap();
        v
    }
}

/// This process's own uid and gid, which podman's `--user` names.
fn this_account() -> (u32, u32) {
    let id = |flag: &str| -> u32 {
        let out = Command::new("id").arg(flag).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
    };
    (id("-u"), id("-g"))
}

/// Make a folder setgid to a group this account belongs to that is not its
/// own, as a shared working place is, so what is made in it takes that
/// group; answers the group, or none where the account has no other.
fn shared_group(dir: &Path) -> Option<u32> {
    let own = this_account().1;
    let out = Command::new("id").arg("-G").output().ok()?;
    let other: u32 = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .filter_map(|g| g.parse().ok())
        .find(|g| *g != own)?;
    let done = Command::new("chgrp")
        .arg(other.to_string())
        .arg(dir)
        .status()
        .ok()?
        .success()
        && Command::new("chmod")
            .arg("g+s")
            .arg(dir)
            .status()
            .ok()?
            .success();
    done.then_some(other)
}

fn pair(words: &[String], a: &str, b: &str) -> bool {
    words.windows(2).any(|w| w[0] == a && w[1] == b)
}

#[test]
fn the_catalog_refuses_an_unpinned_image_and_takes_v0_s_n4_re_pinned() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-catalog");
    // an image named by a tag is refused, and so is v0's config id
    let file = lab.work.path().join("tagged.yml");
    for image in [
        "ghcr.io/nima-ch/bids-prep-wrapper:v1".to_string(),
        format!("antsx/ants@sha256:{}", "9ab4cff8"),
    ] {
        std::fs::write(&file, stack_echo(&image)).unwrap();
        let (good, _, err) = lab.run(&["pipeline", "add", file.to_str().unwrap()], None);
        assert!(!good);
        assert!(
            err.contains("not pinned by its registry manifest digest"),
            "{err}"
        );
    }
    // the repository's N4 descriptor, v0's re-pinned, checks
    let n4 = repo().join("pipelines/n4-bias-correction/nils.job.yml");
    let v = lab.json(&["pipeline", "add", n4.to_str().unwrap(), "--json"]);
    assert_eq!(v["label"], "n4-bias-correction@1", "{v}");
    assert_eq!(v["added"], true);
    assert_eq!(v["layout"], "bids");
    assert_eq!(v["level"], "session");
    assert!(
        v["image"]
            .as_str()
            .unwrap()
            .starts_with("docker.io/antsx/ants@sha256:"),
        "{v}"
    );
    assert!(
        v["descriptor_digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    // the same descriptor again is the version it is
    let again = lab.json(&["pipeline", "add", n4.to_str().unwrap(), "--json"]);
    assert_eq!(again["id"], v["id"]);
    assert_eq!(again["added"], false);
    let listed = lab.json(&["pipeline", "list", "--json"]);
    assert_eq!(listed["pipelines"].as_array().unwrap().len(), 1);
    assert_eq!(listed["capability"]["enabled"], true, "{listed}");
    assert_eq!(listed["capability"]["runtime"]["name"], "podman");
    let shown = lab.ok(&["pipeline", "show", "n4-bias-correction"], None);
    assert!(shown.contains("shrink_factor"), "{shown}");
    // an audit row for the add, none for the second
    let mut store = lab.store();
    let n = store
        .query(
            "SELECT COUNT(*) FROM audit WHERE action = 'pipeline.add'",
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn a_machine_with_no_runtime_reports_pipelines_off_and_no_error() {
    let lab_home = TempDir::new("pipelines-none-home");
    let empty = TempDir::new("pipelines-none-path");
    let path = empty.path().as_os_str().to_owned();
    let run = |args: &[&str], stdin: Option<&str>| {
        let mut c = nils();
        let mut child = c
            .arg("--registry")
            .arg(lab_home.path())
            .args(args)
            .env("PATH", &path)
            .env_remove("NILS_DSN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        if let Some(t) = stdin {
            input.write_all(t.as_bytes()).unwrap();
        }
        drop(input);
        let out = child.wait_with_output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    };
    assert!(run(&["key", "add", "k"], Some("a none test key\n")).0);
    assert!(run(&["init", "--key", "k"], None).0);
    let work = TempDir::new("pipelines-none-work");
    assert!(
        run(
            &[
                "place",
                "add",
                "w",
                work.path().to_str().unwrap(),
                "--role",
                "working"
            ],
            None
        )
        .0
    );
    let (good, out, err) = run(&["pipeline", "list", "--json"], None);
    assert!(good, "{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["capability"]["enabled"], false, "{v}");
    assert!(
        v["capability"]["reason"]
            .as_str()
            .unwrap()
            .contains("no container runtime here"),
        "{v}"
    );
    assert_eq!(v["capability"]["runtime"], Value::Null);
    // docker is never taken unless an operator chooses it
    let (good, out, _) = run(&["pipeline", "runtime", "--json"], None);
    assert!(good);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["choice"], "auto");
    assert!(
        v["looked"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| l["runtime"] != "docker"),
        "{v}"
    );
    let (good, _, err) = run(&["pipeline", "runtime", "--set", "lxc"], None);
    assert!(!good && err.contains("--set is one of"), "{err}");
    // a run says why and stops before anything is written
    let n4 = repo().join("pipelines/n4-bias-correction/nils.job.yml");
    assert!(run(&["pipeline", "add", n4.to_str().unwrap()], None).0);
    let (good, _, err) = run(&["run", "n4-bias-correction", "--handle", "1"], None);
    assert!(!good);
    assert!(err.contains("pipelines are off"), "{err}");
    assert!(
        std::fs::read_dir(work.path()).unwrap().next().is_none(),
        "nothing written"
    );
}

#[test]
fn a_stacks_run_registers_its_outputs_raises_its_failures_and_repeats_its_digests() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-stacks");
    // a working place shared by a group, setgid: its folders take the
    // group, and the container must still run as this account's own
    let shared = shared_group(lab.work.path());
    if shared.is_none() {
        eprintln!("this account has one group; the setgid working place is not tried");
    }
    lab.add_descriptor(
        "stack-echo",
        &stack_echo(&format!("example.org/stack-echo@sha256:{}", "a".repeat(64))),
    );

    // a run over every stack, with results.json
    let first = lab.json(&[
        "run",
        "stack-echo",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(first["status"], "done", "{first}");
    assert_eq!(first["pipeline"], "stack-echo@1");
    assert_eq!(first["runtime"], "podman");
    assert_eq!(first["runtime_version"], "9.9.9-test");
    assert_eq!(
        first["device"], "cpu",
        "no GPU here, and the need is optional"
    );
    assert_eq!(
        first["params"],
        json!({"mode": "all"}),
        "every parameter, the default filled"
    );
    assert_eq!(first["summary"]["units"]["succeeded"], 4, "{first}");
    assert_eq!(first["summary"]["derivatives"], 4);
    let proposed = &first["summary"]["proposals"];
    assert_eq!(
        (
            &proposed["given"],
            &proposed["declared"],
            &proposed["undeclared"],
            &proposed["taken"]
        ),
        (&json!(2), &json!(1), &json!(1), &json!(0)),
        "{proposed}"
    );
    // a proposal the contract does not admit (no probabilities, no model)
    // is refused whole, and says why; it is never a fact
    assert!(
        proposed["refused"]
            .as_str()
            .unwrap()
            .contains("probabilities"),
        "{proposed}"
    );
    assert_eq!(first["derivatives"].as_array().unwrap().len(), 4);
    let run1 = first["id"].as_i64().unwrap();
    let handle = first["handle_id"].as_i64().unwrap();

    // the flags every run carries, as podman was given them
    let runs = lab.podman_runs();
    assert_eq!(runs.len(), 1);
    let words = &runs[0];
    assert!(pair(words, "--network", "none"), "{words:?}");
    assert!(pair(words, "--userns", "keep-id"), "{words:?}");
    // wave 43's proof: an image's own USER beat keep-id; --user names the
    // engine's own account, which keep-id maps to itself, and never the
    // group of a shared (setgid) working place, which it does not map
    let (uid, gid) = this_account();
    assert!(pair(words, "--user", &format!("{uid}:{gid}")), "{words:?}");
    if let Some(g) = shared {
        use std::os::unix::fs::MetadataExt;
        let out = lab
            .work
            .path()
            .join(format!("derivatives/stack-echo/{run1}"));
        assert_eq!(
            std::fs::metadata(&out).unwrap().gid(),
            g,
            "the place is shared"
        );
    }
    assert!(pair(words, "--cap-drop", "all"), "{words:?}");
    let input = format!("{}/runs/{run1}/input:/input:ro", lab.work.path().display());
    assert!(pair(words, "--volume", &input), "{words:?}");
    let output = format!(
        "{}/derivatives/stack-echo/{run1}:/output",
        lab.work.path().display()
    );
    assert!(pair(words, "--volume", &output), "{words:?}");
    assert!(
        words.iter().any(|w| w.ends_with(":/source/0:ro")),
        "{words:?}"
    );
    assert!(!words.iter().any(|w| w.contains("nvidia")), "{words:?}");

    // the manifest names each stack's files under the source mounted
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(
            lab.work
                .path()
                .join(format!("runs/{run1}/input/stacks.json")),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["contract"], "job/v1");
    // record 43 review: one bind per folder that holds the selection's
    // files, never the whole source place
    assert_eq!(
        manifest["sources"],
        json!([
            {"id": 0, "mount": "/source/0"}, {"id": 1, "mount": "/source/1"},
            {"id": 2, "mount": "/source/2"}, {"id": 3, "mount": "/source/3"},
        ])
    );
    assert_eq!(first["summary"]["scope"]["sources"], "folders", "{first}");
    let src = lab._src.path().display().to_string();
    assert!(
        !words.iter().any(|w| w == &format!("{src}:/source/0:ro")),
        "the source root is not bound: {words:?}"
    );
    assert!(
        words
            .iter()
            .any(|w| w == &format!("{src}/P1/1:/source/0:ro")),
        "{words:?}"
    );
    let stacks = manifest["stacks"].as_array().unwrap();
    assert_eq!(stacks.len(), 4);
    assert!(
        stacks
            .iter()
            .all(|s| s["files"].as_array().unwrap().len() == 12),
        "{manifest}"
    );
    // record 43: each stack's orientation, its axes as held now and its
    // slice count, for an image that seeds and picks slices
    for s in stacks {
        assert_eq!(s["slices"], 12, "{s}");
        assert!(s["orientation"].is_string(), "{s}");
        for key in ["body_part", "technique"] {
            assert!(s.get(key).is_some(), "{key}: {s}");
        }
    }
    assert!(
        stacks.iter().any(|s| s["technique"] == "MPRAGE"),
        "the classifier's technique: {manifest}"
    );

    // each output a derivative of its stack, hashed by the engine, naming the run
    let listed = lab.json(&["derivative", "list", "--run", &run1.to_string(), "--json"]);
    let rows = listed.as_array().unwrap();
    assert_eq!(rows.len(), 4);
    for d in rows {
        assert_eq!(d["kind"], "output");
        assert_eq!(d["scope"], "stack");
        assert_eq!(d["run_id"], run1);
        assert_eq!(d["media_type"], "text/plain");
        let file = lab.work.path().join(d["path"].as_str().unwrap());
        assert_eq!(d["sha256"], sha256(&std::fs::read(&file).unwrap()));
        assert!(
            d["path"]
                .as_str()
                .unwrap()
                .starts_with(&format!("derivatives/stack-echo/{run1}/stack-"))
        );
    }

    // the run pins its handle
    let mut store = lab.store();
    let pins = nils_ask::handle::pinned_by(&mut store, handle).unwrap();
    assert!(pins.contains(&format!("pipeline run {run1}")), "{pins:?}");

    // the same run again: the same digests, in a folder of its own
    let second = lab.json(&[
        "run",
        "stack-echo",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(second["status"], "done");
    assert_eq!(second["results_digest"], first["results_digest"]);
    let digests = |run: &Value| -> Vec<String> {
        let rows = lab.json(&[
            "derivative",
            "list",
            "--run",
            &run["id"].to_string(),
            "--json",
        ]);
        let mut d: Vec<String> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["sha256"].as_str().unwrap().to_string())
            .collect();
        d.sort();
        d
    };
    assert_eq!(digests(&first), digests(&second));

    // a unit that failed, and units the results did not name, are review items
    let failed = lab.json(&[
        "run",
        "stack-echo",
        "--select",
        "selection:every@1",
        "--param",
        "mode=fail-last",
        "--json",
    ]);
    // record 43: the container exited 0 and a unit failed, so the run is
    // partial, not done, and the failed unit is a review item
    assert_eq!(failed["status"], "partial", "{failed}");
    assert_eq!(failed["summary"]["units"]["failed"], 1);
    assert_eq!(failed["summary"]["derivatives"], 3);
    let items = failed["summary"]["review_items"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(items.len(), 1);
    let partial = lab.json(&[
        "run",
        "stack-echo",
        "--select",
        "selection:every@1",
        "--param",
        "mode=partial",
        "--json",
    ]);
    assert_eq!(partial["summary"]["units"]["unreported"], 3, "{partial}");
    assert_eq!(partial["status"], "partial", "{partial}");
    let listed = lab.json(&["review", "list", "--kind", "pipeline:qc", "--json"]);
    let open: Vec<&Value> = listed["items"].as_array().unwrap().iter().collect();
    assert_eq!(open.len(), 4, "{listed}");
    let one = open.iter().find(|i| i["id"] == items[0]).unwrap();
    assert_eq!(one["scope"], "run");
    assert_eq!(one["ref"]["run_id"], failed["id"]);
    assert_eq!(one["evidence"]["error"], "refused on purpose");
    assert_eq!(one["evidence"]["metrics"]["files"], 12);
    // the kind is one the review-item contract admits
    let schema: Value = serde_json::from_str(
        &std::fs::read_to_string(repo().join("contracts/review-item/v4/review-item.schema.json"))
            .unwrap(),
    )
    .unwrap();
    let pattern =
        regex::Regex::new(schema["properties"]["kind"]["pattern"].as_str().unwrap()).unwrap();
    assert!(pattern.is_match(one["kind"].as_str().unwrap()), "{one}");

    // without results.json a unit's files are the ones its template finds
    let silent = lab.json(&[
        "run",
        "stack-echo",
        "--select",
        "selection:every@1",
        "--param",
        "mode=silent",
        "--json",
    ]);
    assert_eq!(silent["summary"]["units"]["succeeded"], 4, "{silent}");
    assert_eq!(
        silent["summary"]["results"],
        "none: found by the declared templates"
    );

    // a container that fails registers nothing and says where its log is
    let (good, out, err) = lab.run(
        &[
            "run",
            "stack-echo",
            "--select",
            "selection:every@1",
            "--param",
            "mode=crash",
            "--json",
        ],
        None,
    );
    assert!(!good, "{out}");
    assert!(err.contains("the container exited 3"), "{err}");
    let crashed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(crashed["status"], "failed");
    assert_eq!(crashed["exit_code"], 3);
    assert_eq!(crashed["summary"]["derivatives"], 0);
    assert_eq!(crashed["summary"]["units"]["failed"], 4);
    // wave 43's proof: a container that fails as a whole is one review
    // item of the run, not one per unit
    let raised = crashed["summary"]["review_items"].as_array().unwrap();
    assert_eq!(raised.len(), 1, "{crashed}");
    let listed = lab.json(&["review", "list", "--kind", "pipeline:qc", "--json"]);
    let of_run: Vec<&Value> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["ref"]["run_id"] == crashed["id"])
        .collect();
    assert_eq!(of_run.len(), 1, "{listed}");
    assert_eq!(of_run[0]["ref"]["unit"], "run", "{listed}");
    assert_eq!(of_run[0]["evidence"]["metrics"]["units"], 4, "{listed}");
    assert!(
        of_run[0]["evidence"]["error"]
            .as_str()
            .unwrap()
            .contains("exited 3"),
        "{listed}"
    );

    // wave 43's proof: podman's own failure (125, an image it cannot find)
    // names the image store it looked in
    let failed125 = lab
        .command(&lab.path)
        .args([
            "run",
            "stack-echo",
            "--select",
            "selection:every@1",
            "--json",
        ])
        .env("FAKE_PODMAN_EXIT", "125")
        .output()
        .unwrap();
    assert!(!failed125.status.success());
    let err = String::from_utf8_lossy(&failed125.stderr);
    assert!(err.contains("the container exited 125"), "{err}");
    assert!(
        err.contains("image store /fake/containers/storage"),
        "{err}"
    );
    assert!(err.contains("HOME is"), "{err}");

    // a parameter out of its choices, and one not declared, are refused
    let (good, _, err) = lab.run(
        &[
            "run",
            "stack-echo",
            "--select",
            "selection:every@1",
            "--param",
            "mode=loud",
        ],
        None,
    );
    assert!(!good && err.contains("mode is one of"), "{err}");
    let (good, _, err) = lab.run(
        &[
            "run",
            "stack-echo",
            "--select",
            "selection:every@1",
            "--param",
            "speed=1",
        ],
        None,
    );
    assert!(!good && err.contains("no parameter speed"), "{err}");

    // every run is a job of kind pipeline, and an audit row
    let jobs: i64 = store
        .query("SELECT COUNT(*) FROM job WHERE kind = 'pipeline'", &[])
        .unwrap()[0]
        .int(0)
        .unwrap();
    assert_eq!(jobs, 7);
    let audited: i64 = store
        .query(
            "SELECT COUNT(*) FROM audit WHERE action = 'pipeline.run'",
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap();
    assert_eq!(audited, 7);
    let shown = lab.ok(&["pipeline", "runs", &run1.to_string()], None);
    assert!(shown.contains("4 succeeded, 0 failed"), "{shown}");
}

/// 2026-11-08 (UX round 3): the failures runs left on stacks a later run
/// of the same pipeline then did are retired as review items, by that run,
/// and nothing is deleted; a run that failed after its containers ended is
/// refused when taken up again, with the later run that did its units and
/// the command that starts a new run over the same stacks.
#[test]
fn a_later_run_retires_the_failures_earlier_runs_left_on_its_stacks() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-retire");
    lab.add_descriptor(
        "stack-echo",
        &stack_echo(&format!("example.org/stack-echo@sha256:{}", "a".repeat(64))),
    );
    let run = |mode: &str| -> Value {
        let (_, out, err) = lab.run(
            &[
                "run",
                "stack-echo",
                "--select",
                "selection:every@1",
                "--param",
                &format!("mode={mode}"),
                "--json",
            ],
            None,
        );
        serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out} {err}"))
    };
    // a container that failed as a whole (one item of the run), a unit that
    // failed (one item) and units the results did not name (three)
    let crashed = run("crash");
    assert_eq!(crashed["status"], "failed", "{crashed}");
    let failed = run("fail-last");
    assert_eq!(failed["status"], "partial", "{failed}");
    let partial = run("partial");
    assert_eq!(partial["status"], "partial", "{partial}");
    let open = |lab: &Lab| -> Vec<Value> {
        lab.json(&[
            "review",
            "list",
            "--kind",
            "pipeline:qc",
            "--status",
            "open",
            "--json",
        ])["items"]
            .as_array()
            .unwrap()
            .clone()
    };
    assert_eq!(open(&lab).len(), 5);
    let crashed_id = crashed["id"].as_i64().unwrap();

    // taken up again, the failed run is refused with the command for a new run
    let (ok, _, err) = lab.run(&["run", "--resume", &crashed_id.to_string()], None);
    assert!(!ok);
    assert!(
        err.contains(&format!(
            "start a new run over the same stacks: nils run stack-echo@1 --handle {} --param mode=crash",
            crashed["handle_id"]
        )),
        "{err}"
    );
    assert!(
        err.contains("1 of its review items stay open until a run succeeds on those units"),
        "{err}"
    );

    // a run that does every stack retires all five, each by that run
    let done = run("all");
    assert_eq!(done["status"], "done", "{done}");
    let done_id = done["id"].as_i64().unwrap();
    assert_eq!(done["summary"]["retired"]["items"], 5, "{done}");
    assert_eq!(
        done["summary"]["retired"]["runs"],
        json!([crashed_id, failed["id"], partial["id"]]),
        "{done}"
    );
    assert!(open(&lab).is_empty(), "{:?}", open(&lab));
    let mut store = lab.store();
    let rows = store
        .query(
            "SELECT status, actor, decision FROM review_item WHERE kind = 'pipeline:qc' ORDER BY id",
            &[],
        )
        .unwrap();
    assert_eq!(rows.len(), 5, "nothing is deleted");
    for r in &rows {
        assert_eq!(r.text(0).unwrap(), "superseded");
        assert_eq!(r.text(1).unwrap(), format!("run:{done_id}"));
        let decision: Value = serde_json::from_str(r.text(2).unwrap()).unwrap();
        assert_eq!(decision["retired_by_run"], done_id, "{decision}");
    }
    drop(store);
    // the old run keeps its record
    let again = lab.json(&["pipeline", "runs", &crashed_id.to_string(), "--json"]);
    assert_eq!(again["status"], "failed", "{again}");

    // and its refusal names the run that did its units
    let (ok, _, err) = lab.run(&["run", "--resume", &crashed_id.to_string()], None);
    assert!(!ok);
    assert!(
        err.contains(&format!(
            "run {done_id} succeeded on its units since and retired 1 of its review items"
        )),
        "{err}"
    );
    assert!(!err.contains("stay open"), "{err}");

    // nothing is left to retire, and a later run's own failure is open
    let late = run("fail-last");
    assert_eq!(late["summary"]["retired"]["items"], 0, "{late}");
    assert_eq!(open(&lab).len(), 1);
}

#[test]
fn a_bids_run_meets_one_t1w_per_session_and_registers_one_output_per_session() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-bids");
    lab.add_descriptor("bids-copy", BIDS_COPY);
    let v = lab.json(&[
        "run",
        "bids-copy",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(v["status"], "done", "{v}");
    assert_eq!(
        v["summary"]["units"]["total"], 2,
        "one unit per session: {v}"
    );
    assert_eq!(v["summary"]["units"]["succeeded"], 2, "{v}");
    assert_eq!(
        v["summary"]["derivatives"], 2,
        "one T1w per session, the picks applied: {v}"
    );
    assert!(v["input_release_id"].is_i64(), "{v}");
    let run = v["id"].as_i64().unwrap();
    // the participants were named on the command line
    let words = &lab.podman_runs()[0];
    let image_at = words.iter().position(|w| w.contains("@sha256:")).unwrap();
    // python3 -c <code> /input /output, then one label per participant
    assert_eq!(
        &words[image_at + 4..image_at + 6],
        ["/input", "/output"],
        "{words:?}"
    );
    assert_eq!(words[image_at + 6..].len(), 2, "{words:?}");
    let rows = lab.json(&["derivative", "list", "--run", &run.to_string(), "--json"]);
    for d in rows.as_array().unwrap() {
        assert_eq!(d["scope"], "session", "{d}");
        assert!(d["session_day"].is_string(), "{d}");
        assert!(
            d["path"].as_str().unwrap().ends_with("_desc-n4_T1w.nii.gz"),
            "{d}"
        );
    }
    let days: std::collections::BTreeSet<&str> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["session_day"].as_str().unwrap())
        .collect();
    assert_eq!(
        days.into_iter().collect::<Vec<_>>(),
        ["2022-01-15", "2023-03-10"]
    );
    // the release a run's input was is the run's, in its own folder
    let (good, _, err) = lab.run(
        &[
            "release",
            "--out",
            lab.work.path().join("elsewhere").to_str().unwrap(),
            "--into-run",
            &run.to_string(),
            "--layout",
            "bids",
        ],
        None,
    );
    assert!(!good, "a finished run's folder is not a release target");
    assert!(err.contains("--into-run"), "{err}");
    // record 43: the release of the run's input says so, and the history
    // leaves it out unless asked for it
    let history = lab.json(&["release", "--history", "--json"]);
    assert_eq!(history["count"], 0, "{history}");
    let all = lab.json(&["release", "--history", "--runs", "--json"]);
    let rows = all["releases"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{all}");
    assert_eq!(rows[0]["purpose"], "run_input", "{all}");
    assert_eq!(rows[0]["id"], v["input_release_id"], "{all}");
    let text = lab.ok(&["release", "--history"], None);
    assert!(!text.contains("pipeline-run-"), "{text}");

    // record 49 A1: units apart, each session in a container of its own
    // that sees its own subject's session alone and is named its subject
    let apart = BIDS_COPY
        .replace("name: bids-copy", "name: bids-apart")
        .replace(
            "  src, out = sys.argv[1], sys.argv[2]\n",
            "  src, out = sys.argv[1], sys.argv[2]\n  assert len(glob.glob(src + \"/sub-*/ses-*\")) == 1 and len(sys.argv) == 4, sys.argv\n",
        )
        .replace("  input: {layout: bids}\n", "  input: {layout: bids}\n  units: apart\n");
    assert!(
        apart.contains("units: apart") && apart.contains("assert len"),
        "{apart}"
    );
    lab.add_descriptor("bids-apart", &apart);
    let before = lab.podman_runs().len();
    let v = lab.json(&[
        "run",
        "bids-apart",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(v["status"], "done", "{v}");
    assert_eq!(v["summary"]["units"]["succeeded"], 2, "{v}");
    assert_eq!(v["summary"]["derivatives"], 2, "{v}");
    let runs = lab.podman_runs();
    assert_eq!(runs.len() - before, 2, "a container per session");
    let id = v["id"].as_i64().unwrap();
    for u in v["units_run"].as_array().unwrap() {
        let unit = u["unit"].as_str().unwrap();
        let input = lab
            .work
            .path()
            .join(format!("runs/{id}/units/{unit}/input"));
        let subjects: Vec<String> = std::fs::read_dir(&input)
            .unwrap()
            .flatten()
            .filter(|e| e.file_type().unwrap().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(subjects.len(), 1, "{unit}: {subjects:?}");
        assert!(unit.starts_with(&subjects[0]), "{unit}: {subjects:?}");
        assert!(input.join("dataset_description.json").is_file());
    }
}

/// A reader of what an earlier bids run made, as segcsvd reads SynthSeg's
/// label map: each session writes the names of the files its derivative
/// input holds.
const BIDS_READER: &str = r#"name: bids-reader
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/bids-reader@sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
command-line: |
  python3 -c '
  import glob, os, sys
  src, out, prev = sys.argv[1], sys.argv[2], sys.argv[3]
  seen = sorted(os.path.basename(f) for f in glob.glob(prev + "/**/*_desc-n4_T1w.nii.gz", recursive=True))
  for s in sorted(glob.glob(src + "/sub-*/ses-*")):
      d = os.path.join(out, os.path.relpath(s, src), "anat"); os.makedirs(d, exist_ok=True)
      open(os.path.join(d, "seen.txt"), "w").write("\n".join(seen) + "\n")
  ' [InputDataset] [OutputLocation] [Inputs]/prev
x-nils:
  analysis-level: session
  input: {layout: bids}
  units: apart
  inputs:
    - {id: prev, type: "derivative:output"}
  outputs:
    - id: seen
      kind: output
      path-template: "sub-{subject}/ses-{session}/anat/seen.txt"
"#;

#[test]
fn a_bids_run_takes_what_an_earlier_bids_run_made_of_its_sessions() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-bids-chain");
    lab.add_descriptor("bids-reader", BIDS_READER);
    // nothing made yet: the input it needs is named, and nothing runs;
    // since 2026-10-12 its pre-flight refuses it, before a run is made
    let (good, _, err) = lab.run(
        &["run", "bids-reader", "--select", "selection:every@1"],
        None,
    );
    assert!(!good, "a run without its derivative input is refused");
    assert!(
        err.contains(
            "refused before it started: no session can run: 2 of 2 lack an input (no output yet)"
        ),
        "{err}"
    );
    assert_eq!(
        lab.count("SELECT COUNT(*) FROM pipeline_run"),
        0,
        "no run is made"
    );
    lab.add_descriptor("bids-copy", BIDS_COPY);
    let first = lab.json(&[
        "run",
        "bids-copy",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(first["summary"]["derivatives"], 2, "{first}");
    let v = lab.json(&[
        "run",
        "bids-reader",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(v["status"], "done", "{v}");
    assert_eq!(v["summary"]["units"]["succeeded"], 2, "{v}");
    let run = v["id"].as_i64().unwrap();
    // the manifest names the two session files the first run registered
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(
            lab.work
                .path()
                .join(format!("runs/{run}/inputs/manifest.json")),
        )
        .unwrap(),
    )
    .unwrap();
    let prev = manifest["derivatives"]["prev"].as_array().unwrap();
    assert_eq!(prev.len(), 2, "{manifest}");
    for p in prev {
        assert!(
            p["stack_id"].is_null(),
            "a session's file names no stack: {p}"
        );
        assert!(
            p["path"].as_str().unwrap().ends_with("_desc-n4_T1w.nii.gz"),
            "{p}"
        );
    }
    // and each session's container met both
    let rows = lab.json(&["derivative", "list", "--run", &run.to_string(), "--json"]);
    assert_eq!(rows.as_array().unwrap().len(), 2, "{rows}");
    for d in rows.as_array().unwrap() {
        let text =
            std::fs::read_to_string(lab.work.path().join(d["path"].as_str().unwrap())).unwrap();
        assert_eq!(text.lines().count(), 2, "{d}: {text}");
    }
    // after review (the second review, finding 1): a subject's provenance
    // lists under each session's step the files of that session alone,
    // never the other session's file of the same run
    for p in prev {
        let subject = p["subject_id"].as_i64().unwrap();
        let prov = lab.json(&["provenance", "subject", &subject.to_string(), "--json"]);
        let steps = prov["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 2, "two runs touched the subject: {prov}");
        for s in steps {
            let unit = s["unit"].as_str().unwrap();
            let files = s["results"]["derivatives"].as_array().unwrap();
            assert_eq!(files.len(), 1, "one file a session: {s}");
            // the file is under derivatives/<pipeline>/<run>/<the unit's folder>
            assert!(
                files[0]["path"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("/{}/", unit.replace("_ses-", "/ses-"))),
                "another session's file: {s}"
            );
        }
    }

    // 2026-10-25: every unit names its provenance target by the subject
    // code, and the command and the door take that name
    let shown = lab.json(&["pipeline", "runs", &run.to_string(), "--json"]);
    let served = lab.serve();
    for u in shown["units_run"].as_array().unwrap() {
        let name = u["unit"].as_str().unwrap();
        let (code, label) = name
            .strip_prefix("sub-")
            .unwrap()
            .split_once("_ses-")
            .unwrap();
        assert_eq!(u["provenance"]["kind"], "session", "{u}");
        let target = format!("{code}@{label}");
        assert_eq!(u["provenance"]["id"], target, "{u}");
        let at_command = lab.json(&["provenance", "session", &target, "--json"]);
        assert!(
            at_command["steps"].as_array().unwrap().len() >= 2,
            "{at_command}"
        );
        let (status, door) = served.call(
            "GET",
            &format!("/api/provenance/session/{code}%40{label}"),
            None,
            "a-token-that-sees",
        );
        assert_eq!(status, 200, "{door}");
        assert_eq!(
            door["steps"].as_array().unwrap().len(),
            at_command["steps"].as_array().unwrap().len(),
            "{door}"
        );
    }
    let (status, door) = served.call(
        "GET",
        "/api/provenance/subject/ffffffffffffffff",
        None,
        "a-token-that-sees",
    );
    assert_eq!(status, 404, "{door}");
    assert!(
        door.to_string().contains("no subject has the code"),
        "{door}"
    );

    // only the selection's own sessions and subjects: a file of another
    // day of one of its subjects is never taken, a file of the whole
    // subject is, and a run over one subject's stacks takes nothing of the
    // other subject's (a run of one stack each: a T1w or a FLAIR of one
    // session)
    let subject = prev[0]["subject_id"].as_i64().unwrap();
    let file = lab.work.path().join("x_desc-n4_T1w.nii.gz");
    let add = |bytes: &[u8], day: Option<&str>| -> i64 {
        std::fs::write(&file, bytes).unwrap();
        let s = subject.to_string();
        let mut args = vec![
            "derivative",
            "add",
            file.to_str().unwrap(),
            "--kind",
            "output",
            "--subject",
            &s,
        ];
        if let Some(d) = day {
            args.extend(["--day", d]);
        }
        args.push("--json");
        let v = lab.json(&args);
        v["id"].as_i64().unwrap_or_else(|| panic!("{v}"))
    };
    let other_day = add(b"another occasion", Some("1999-01-01"));
    let whole = add(b"the whole subject", None);
    std::fs::remove_file(&file).unwrap();
    let before: BTreeSet<i64> = lab
        .json(&["pipeline", "runs", "--limit", "100", "--json"])
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    let (good, _, err) = lab.run(
        &[
            "run",
            "bids-reader",
            "--select",
            "selection:every@1",
            "--chunk",
            "1",
            "--json",
        ],
        None,
    );
    assert!(good, "{err}");
    let parts: Vec<i64> = lab
        .json(&["pipeline", "runs", "--limit", "100", "--json"])
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .filter(|id| !before.contains(id))
        .collect();
    assert_eq!(parts.len(), 4, "{parts:?}");
    let mut n4 = 0;
    let mut wholes = 0;
    for part in parts {
        let manifest: Value = serde_json::from_str(
            &std::fs::read_to_string(
                lab.work
                    .path()
                    .join(format!("runs/{part}/inputs/manifest.json")),
            )
            .unwrap(),
        )
        .unwrap();
        let units: BTreeSet<i64> = manifest["units"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["subject_id"].as_i64().unwrap())
            .collect();
        for p in manifest["derivatives"]["prev"].as_array().unwrap() {
            let id = p["id"].as_i64().unwrap();
            assert_ne!(id, other_day, "another day's file was taken: {manifest}");
            assert!(
                units.contains(&p["subject_id"].as_i64().unwrap()),
                "a file of a subject outside the run was taken: {manifest}"
            );
            if id == whole {
                wholes += 1;
            } else if p["path"].as_str().unwrap().ends_with("_desc-n4_T1w.nii.gz") {
                n4 += 1;
            }
        }
    }
    assert_eq!(
        (n4, wholes),
        (4, 2),
        "each run its session's file, and the subject's two runs its file"
    );
}

/// A server with the worker beside the doors, on the lab's search path.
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

const OPERATOR: &str = "an-operator-token-of-length";
const PLAIN: &str = "a-plain-pipelines-token-long";
const READER: &str = "a-reader-token-of-its-length";
/// Record 49 R4's review: a reader of runs and of review items at plain.
const PLAIN_REVIEW: &str = "a-plain-review-token-of-lens";
/// Record 48, D1 of the move: the certificate's computation, an operator
/// with the one grant no ladder set holds.
const CERT: &str = "a-certificate-token-of-length";
/// Record 55 H2: an admin, who adds a pipeline, sets the lane and a secret.
const ADMIN: &str = "an-admin-token-of-its-length";

impl Server {
    fn start(lab: &Lab) -> Server {
        Server::start_with(lab, &[])
    }

    fn start_with(lab: &Lab, extra: &[&str]) -> Server {
        Server::start_env(lab, extra, &[])
    }

    /// [`Server::start_with`], with variables for the server and the runs
    /// it starts.
    fn start_env(lab: &Lab, extra: &[&str], env: &[(&str, &Path)]) -> Server {
        let tokens = [
            format!("{OPERATOR}=ops@lab:operator"),
            format!("{PLAIN}=pat@lab:pipelines:work,pipelines:see"),
            format!("{READER}=lou@lab:reader"),
            format!("{PLAIN_REVIEW}=rae@lab:pipelines:see,review:see"),
            format!("{CERT}=cert@lab:operator,sealed:see"),
            format!("{ADMIN}=ada@lab:admin"),
        ]
        .join(",");
        let child = lab
            .command(&lab.path)
            .args([
                "serve",
                "--bind",
                "127.0.0.1:0",
                "--workers",
                "1",
                "--worker",
                "--auth",
                "token",
            ])
            .args(["--pack-dir", packs().to_str().unwrap()])
            .args(extra)
            .envs(env.iter().copied())
            .env("NILS_TOKENS", tokens)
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
        // the worker prints a line a job; nobody need read them
        std::thread::spawn(move || for _ in lines {});
        held.runtime_looked();
        held
    }

    /// Wait until the engine has finished its first look for a container
    /// runtime: until then its doors say pipelines are off for a moment,
    /// and the jobs door refuses a run, which a test would read as its own
    /// failure on a slow machine. The capabilities say it: `pipelines.reason`
    /// is the moment's sentence while the engine looks.
    fn runtime_looked(&self) {
        const LOOKING: &str = "the engine is still looking for a container runtime";
        let started = std::time::Instant::now();
        loop {
            let (status, caps) = self.call("GET", "/api/capabilities", None, OPERATOR);
            let reason = caps["pipelines"]["reason"].as_str().unwrap_or_default();
            if status == 200 && !reason.contains(LOOKING) {
                return;
            }
            assert!(
                started.elapsed().as_secs() < 60,
                "nils serve was still looking for a container runtime after 60 s ({status}): {caps}"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    fn raw(&self, method: &str, path: &str, body: Option<Value>, token: &str) -> (u16, Vec<u8>) {
        let (status, _, bytes) = self.fetch(method, path, body, token);
        (status, bytes)
    }

    /// One request: its status, its headers by their lower-case names, and
    /// the body's bytes.
    fn fetch(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        token: &str,
    ) -> (u16, BTreeMap<String, String>, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&response[..split]).to_string();
        let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        let headers = head
            .lines()
            .skip(1)
            .filter_map(|l| {
                l.split_once(':')
                    .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string()))
            })
            .collect();
        (status, headers, response[split + 4..].to_vec())
    }

    fn call(&self, method: &str, path: &str, body: Option<Value>, token: &str) -> (u16, Value) {
        let (status, bytes) = self.raw(method, path, body, token);
        let text = String::from_utf8_lossy(&bytes).to_string();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }
}

#[test]
fn a_run_queued_at_the_door_is_served_by_bytes_and_by_a_shared_path() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-door");
    lab.add_descriptor(
        "stack-echo",
        &stack_echo(&format!("example.org/stack-echo@sha256:{}", "a".repeat(64))),
    );
    let server = Server::start(&lab);

    let (status, caps) = server.call("GET", "/api/capabilities", None, OPERATOR);
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["pipelines"]["enabled"], true, "{caps}");
    assert_eq!(caps["pipelines"]["grants"]["run_detail"], "quasi");
    for door in ["GET /api/pipelines", "GET /api/pipeline-runs/{id}"] {
        assert!(
            caps["doors"].as_array().unwrap().iter().any(|d| d == door),
            "{door}"
        );
    }
    let (status, cat) = server.call("GET", "/api/pipelines", None, OPERATOR);
    assert_eq!(status, 200);
    // record 49 A4: beside it, the starters the engine seeded at its start
    let echo = cat["pipelines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "stack-echo")
        .unwrap_or_else(|| panic!("{cat}"));
    assert_eq!(echo["label"], "stack-echo@1", "{cat}");
    assert_eq!(echo["starter"], false, "{echo}");
    let (status, _) = server.call("GET", "/api/pipelines", None, READER);
    assert_eq!(status, 403, "a reader holds no pipelines:see");

    // a run reads pixels: pipelines:work at plain detail is refused
    let command = json!({"command": ["run", "stack-echo", "--select", "selection:every@1"]});
    let (status, doc) = server.call("POST", "/api/jobs", Some(command.clone()), PLAIN);
    assert_eq!(status, 403, "{doc}");
    // a path a caller composes never reaches the runner
    let (status, doc) = server.call(
        "POST",
        "/api/jobs",
        Some(json!({"command": ["run", "stack-echo", "--select", "selection:every@1", "--pack-dir", "/tmp"]})),
        OPERATOR,
    );
    assert_eq!(status, 400, "{doc}");
    let (status, doc) = server.call("POST", "/api/jobs", Some(command), OPERATOR);
    assert_eq!(status, 202, "{doc}");
    let job = doc["job"].as_i64().unwrap();
    let mut state = Value::Null;
    for _ in 0..600 {
        let (_, j) = server.call("GET", &format!("/api/jobs/{job}"), None, OPERATOR);
        state = j;
        if matches!(
            state["state"].as_str(),
            Some("done" | "failed" | "cancelled")
        ) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(state["state"], "done", "{state}");
    assert_eq!(state["kind"], "pipeline", "{state}");
    let (status, runs) = server.call("GET", "/api/pipeline-runs", None, OPERATOR);
    assert_eq!(status, 200);
    let run = &runs["runs"][0];
    assert_eq!(run["status"], "done", "{runs}");
    assert_eq!(run["job_id"], job);
    assert_eq!(run["principal"], "ops@lab");
    let derivative = run["derivatives"][0].as_i64().unwrap();

    // by the door: the bytes, with their digest
    let (status, bytes) = server.raw(
        "GET",
        &format!("/api/derivatives/{derivative}/content"),
        None,
        OPERATOR,
    );
    assert_eq!(status, 200);
    let (_, d) = server.call(
        "GET",
        &format!("/api/derivatives/{derivative}"),
        None,
        OPERATOR,
    );
    assert_eq!(d["sha256"], sha256(&bytes), "{d}");
    assert_eq!(d["transports"], json!(["door"]));
    // no share declared: the door says so
    let (status, doc) = server.call(
        "GET",
        &format!("/api/derivatives/{derivative}/content?transport=share"),
        None,
        OPERATOR,
    );
    assert_eq!(status, 409, "{doc}");
    assert!(
        doc["error"]
            .as_str()
            .unwrap()
            .contains("declares no share path"),
        "{doc}"
    );

    // the place declares where its clients reach it, and the door answers
    // with a path there; this client shares the volume at the same path
    let places = lab.ok(&["place", "list", "--json"], None);
    let places: Value = serde_json::from_str(&places).unwrap();
    let id = places
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["role"] == "working")
        .unwrap()["id"]
        .to_string();
    let work = lab.work.path().canonicalize().unwrap();
    lab.ok(
        &["place", "set", &id, "--share", work.to_str().unwrap()],
        None,
    );
    let (_, d) = server.call(
        "GET",
        &format!("/api/derivatives/{derivative}"),
        None,
        OPERATOR,
    );
    assert_eq!(d["transports"], json!(["door", "share"]), "{d}");
    let (status, shared) = server.call(
        "GET",
        &format!("/api/derivatives/{derivative}/content?transport=share"),
        None,
        OPERATOR,
    );
    assert_eq!(status, 200, "{shared}");
    assert_eq!(shared["transport"], "share");
    let path = shared["path"].as_str().unwrap();
    assert_eq!(
        sha256(&std::fs::read(path).unwrap()),
        shared["sha256"].as_str().unwrap()
    );
    assert_eq!(shared["sha256"], d["sha256"], "the two transports agree");
    let (status, _) = server.call(
        "GET",
        &format!("/api/derivatives/{derivative}/content?transport=pigeon"),
        None,
        OPERATOR,
    );
    assert_eq!(status, 400);
    // the path is quasi, as the bytes are
    let (status, _) = server.call(
        "GET",
        &format!("/api/derivatives/{derivative}/content?transport=share"),
        None,
        PLAIN,
    );
    assert_eq!(status, 403);
    drop(server);
    let mut store = lab.store();
    let reads = store
        .query(
            "SELECT COUNT(*) FROM audit WHERE action = 'derivative.read'",
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap();
    assert_eq!(reads, 2, "the bytes and the path, each audited");
}

/// Which real runtime this machine offers a test, if any.
fn real_runtime() -> Option<&'static str> {
    if std::env::var("NILS_TEST_PIPELINE_RUNTIME").as_deref() == Ok("docker") && have("docker") {
        return Some("docker");
    }
    if have("podman") {
        let rootless = Command::new("podman")
            .args(["info", "--format", "{{.Host.Security.Rootless}}"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "true");
        if rootless == Some(true) {
            return Some("podman");
        }
    }
    None
}

/// A reader of the probe's files as a derivative input, beside a label
/// set, in the stacks layout: it counts what it was given.
const UID_READER: &str = r#"name: uid-reader
schema-version: "0.5"
tool-version: "1.37.0"
container-image:
  type: docker
  image: "docker.io/library/busybox@sha256:bdf57e528e45e4433820e045b29b4597825a1c9e38353532d90a01445013f82e"
command-line: >-
  sh -c 'n=$(find [Inputs]/prev -name uid.txt | wc -l);
  l=no; if [ -f [Inputs]/labels/labels.tsv ]; then l=yes; fi;
  echo "$n $l" > [OutputLocation]/stack-seen.txt;
  for u in $(sed -n "s/.*\"unit\": *\"\(stack-[0-9]*\)\".*/\1/p" [Manifest]); do
  mkdir -p [OutputLocation]/$u; echo read > [OutputLocation]/$u/read.txt; done'
x-nils:
  analysis-level: stack
  input: {layout: stacks}
  inputs:
    - {id: prev, type: "derivative:output"}
    - {id: labels, type: label_set}
  outputs:
    - id: read
      kind: output
      path-template: "stack-{stack}/read.txt"
"#;

/// A probe of who a container's process is on the host, in the stacks
/// layout, on a small public image pinned by its index digest.
const UID_PROBE: &str = r#"name: uid-probe
schema-version: "0.5"
tool-version: "1.37.0"
container-image:
  type: docker
  image: "docker.io/library/busybox@sha256:bdf57e528e45e4433820e045b29b4597825a1c9e38353532d90a01445013f82e"
command-line: >-
  sh -c 'for u in $(sed -n "s/.*\"unit\": *\"\(stack-[0-9]*\)\".*/\1/p" [Manifest]); do
  mkdir -p [OutputLocation]/$u; id -u > [OutputLocation]/$u/uid.txt; id -g > [OutputLocation]/$u/gid.txt;
  if wget -q -T 2 -O /dev/null http://example.com 2>/dev/null; then echo net > [OutputLocation]/$u/net.txt; fi;
  done'
x-nils:
  analysis-level: stack
  input: {layout: stacks}
  outputs:
    - id: uid
      kind: output
      path-template: "stack-{stack}/uid.txt"
"#;

/// An image that names a `USER` of its own, as the body-part image does:
/// busybox run as nobody unless the runner says otherwise.
const NOBODY_IMAGE: &str = "FROM docker.io/library/busybox@sha256:bdf57e528e45e4433820e045b29b4597825a1c9e38353532d90a01445013f82e\nUSER 65534:65534\n";

/// An embedder on [`NOBODY_IMAGE`], as `bodypart-embed` is one: it takes
/// the embeddings the cache holds as an optional input, skips a stack it
/// has one for, and writes a one-value embedding for each other stack, with
/// its encoder's card. `kept.txt` says how many it was given.
fn emb_nobody(image: &str) -> String {
    let enc = format!("sha256:{}", "d".repeat(64));
    format!(
        r#"name: emb-nobody
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "{image}"
command-line: >-
  sh -c 'e={enc}; o=[OutputLocation]; mkdir -p $o/emb; us=""; k=0;
  for s in $(sed -n "s/.*\"unit\": *\"stack-\([0-9]*\)\".*/\1/p" [Manifest]); do
  if [ -n "$(find [Inputs]/embeddings -name $s.emb 2>/dev/null)" ]; then k=$((k+1)); st=skipped; d="";
  else h="{{\"format\":\"nils-embedding\",\"dtype\":\"<f4\",\"stack_id\":$s,\"encoder\":\"$e\",\"preprocess_version\":\"v1\",\"rows\":1,\"dim\":1,\"slices\":[ 0 ]}}";
  n=${{#h}}; p=$(( (12+n+63)/64*64-12-n ));
  {{ printf NILSEMB1; printf "\\$(printf %03o $((n%256)))\\$(printf %03o $((n/256)))\\000\\000"; printf %s "$h"; head -c $p /dev/zero; head -c 4 /dev/zero; }} > $o/emb/$s.emb;
  st=succeeded; d="\"emb/$s.emb\""; fi;
  us="$us${{us:+,}}{{\"unit_id\":\"stack-$s\",\"status\":\"$st\",\"derivatives\":[ $d ]}}"; done;
  echo $k > $o/kept.txt;
  echo "{{\"schema_version\":\"1\",\"units\":[ $us ],\"models\":[ {{\"name\":\"nobody-encoder\",\"version\":\"1\",\"kind\":\"encoder\",\"digest\":\"$e\",\"task\":\"encoder\"}} ]}}" > $o/results.json'
x-nils:
  analysis-level: stack
  input: {{layout: stacks}}
  inputs:
    - {{id: embeddings, type: "derivative:embedding", optional: true}}
  outputs:
    - {{id: emb, kind: embedding, path-template: "emb/{{stack}}.emb", media-type: application/vnd.nils.embedding, encoders: ["{enc}"]}}
"#
    )
}

#[test]
fn real_containers_run_n4_rootless_with_no_network() {
    let Some(runtime) = real_runtime() else {
        eprintln!(
            "no rootless podman here, and NILS_TEST_PIPELINE_RUNTIME is not docker; the real containers are not run"
        );
        return;
    };
    if !have("dcm2niix") {
        eprintln!(
            "dcm2niix is not installed; the bids input of N4 cannot be released, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-real");
    // a working place shared by a group, setgid, as a site's often is
    let shared = shared_group(lab.work.path());
    // the stand-in is not on this search path
    let path = std::env::var_os("PATH").unwrap_or_default();
    // rootless podman maps the user it runs as by name, so the real
    // containers run as the user this test is, not the lab's anna
    let me = std::env::var("USER").unwrap_or_default();
    let ok = |args: &[&str]| -> Value {
        let done = lab
            .command(&path)
            .env("USER", &me)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let (good, out, err) = (
            done.status.success(),
            String::from_utf8_lossy(&done.stdout).to_string(),
            String::from_utf8_lossy(&done.stderr).to_string(),
        );
        if !good {
            // the container's own words, when it ran
            let logs: Vec<String> = std::fs::read_dir(lab.work.path().join("runs"))
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| std::fs::read_to_string(e.path().join("log.txt")).ok())
                .collect();
            panic!("nils {}: {err}\n{}", args.join(" "), logs.join("\n"));
        }
        serde_json::from_str(&out).unwrap_or(Value::Null)
    };
    if runtime == "docker" {
        ok(&["pipeline", "runtime", "--set", "docker", "--json"]);
    }
    let cap = ok(&["pipeline", "runtime", "--json"]);
    assert_eq!(cap["runtime"]["name"], runtime, "{cap}");

    // who the container's process is on the host, and that it has no network
    let file = lab.work.path().join("probe.yml");
    std::fs::write(&file, UID_PROBE).unwrap();
    ok(&["pipeline", "add", file.to_str().unwrap()]);
    let probe = ok(&[
        "run",
        "uid-probe",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(probe["status"], "done", "{probe}");
    assert_eq!(probe["summary"]["units"]["succeeded"], 4, "{probe}");
    let me = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(lab.work.path()).unwrap().uid()
    };
    let out = lab.work.path().join(probe["output"].as_str().unwrap());
    for entry in std::fs::read_dir(&out).unwrap() {
        let dir = entry.unwrap().path();
        let uid: u32 = std::fs::read_to_string(dir.join("uid.txt"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(uid, me, "the container's process is this user, not root");
        assert_ne!(uid, 0);
        // and in this account's own group, whatever group the place has
        if runtime == "podman" {
            let gid: u32 = std::fs::read_to_string(dir.join("gid.txt"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert_eq!(gid, this_account().1, "shared group {shared:?}");
        }
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(dir.join("uid.txt")).unwrap().uid(), me);
        assert!(
            !dir.join("net.txt").exists(),
            "the container reached the network"
        );
    }

    // the typed inputs: the probe's files as a derivative input, linked
    // into the run's own inputs, and a label set bound at /inputs/labels
    // inside the read-only /inputs, whose mountpoint the engine makes first
    let exp = lab.work.path().join("export");
    std::fs::create_dir_all(&exp).unwrap();
    ok(&[
        "place",
        "add",
        "exp",
        exp.to_str().unwrap(),
        "--role",
        "export",
    ]);
    let tsv = lab.work.path().join("v0.tsv");
    std::fs::write(
        &tsv,
        "SeriesInstanceUID\tbody_part\tdate\n1.2.826.0.1.3680043.8.498.71.1.1\tBrain\t2024-05-06\n",
    )
    .unwrap();
    let imported = ok(&[
        "labels",
        "import-v0",
        "--tsv",
        tsv.to_str().unwrap(),
        "--to",
        exp.join("v0").to_str().unwrap(),
        "--json",
    ]);
    let set = imported["label_set"]["id"].to_string();
    let file = lab.work.path().join("reader.yml");
    std::fs::write(&file, UID_READER).unwrap();
    ok(&["pipeline", "add", file.to_str().unwrap()]);
    let read = ok(&[
        "run",
        "uid-reader",
        "--select",
        "selection:every@1",
        "--labels",
        &set,
        "--json",
    ]);
    assert_eq!(read["status"], "done", "{read}");
    let out = lab.work.path().join(read["output"].as_str().unwrap());
    let seen = std::fs::read_to_string(out.join("stack-seen.txt"))
        .unwrap_or_default()
        .trim()
        .to_string();
    assert_eq!(
        seen, "4 yes",
        "four probe files and the label set's labels.tsv"
    );

    // wave 43's proof: an image with a USER of its own ran as that user
    // despite keep-id, its outputs belonged to a sub-uid, and the next run
    // could not hard-link the cached embeddings (EPERM). Built here from
    // busybox with USER 65534, run twice: the second run is given the
    // first's embeddings, and every file is this user's.
    if runtime == "podman" {
        let ctx = lab.work.path().join("nobody-image");
        std::fs::create_dir_all(&ctx).unwrap();
        std::fs::write(ctx.join("Containerfile"), NOBODY_IMAGE).unwrap();
        let built = Command::new("podman")
            .args(["build", "-q", "-t", "localhost/nils-test-nobody", "-f"])
            .arg(ctx.join("Containerfile"))
            .arg(&ctx)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let digest = Command::new("podman")
            .args([
                "image",
                "inspect",
                "--format",
                "{{.Digest}}",
                "localhost/nils-test-nobody",
            ])
            .output()
            .unwrap();
        let digest = String::from_utf8_lossy(&digest.stdout).trim().to_string();
        assert!(digest.starts_with("sha256:"), "{digest}");
        let file = lab.work.path().join("emb-nobody.yml");
        std::fs::write(
            &file,
            emb_nobody(&format!("localhost/nils-test-nobody@{digest}")),
        )
        .unwrap();
        ok(&["pipeline", "add", file.to_str().unwrap()]);
        let owner = |p: &Path| {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(p).unwrap().uid()
        };
        let first = ok(&[
            "run",
            "emb-nobody",
            "--select",
            "selection:every@1",
            "--json",
        ]);
        assert_eq!(first["status"], "done", "{first}");
        assert_eq!(first["summary"]["embeddings"]["registered"], 4, "{first}");
        let out = lab.work.path().join(first["output"].as_str().unwrap());
        for e in std::fs::read_dir(out.join("emb")).unwrap() {
            let e = e.unwrap().path();
            assert_eq!(owner(&e), me, "{} is this user's", e.display());
        }
        let second = ok(&[
            "run",
            "emb-nobody",
            "--select",
            "selection:every@1",
            "--json",
        ]);
        assert_eq!(second["status"], "done", "{second}");
        assert_eq!(second["summary"]["units"]["skipped"], 4, "{second}");
        let out = lab.work.path().join(second["output"].as_str().unwrap());
        assert_eq!(
            std::fs::read_to_string(out.join("kept.txt"))
                .unwrap()
                .trim(),
            "4",
            "the second run was given the first's four embeddings"
        );
        assert_eq!(owner(&out.join("kept.txt")), me);
    }

    // N4 over the frozen selection: the corrected image and the bias field
    // of each session, and the same digests again; the shrink factor is the
    // pack's rule's choice from the scan's facts, never a value given by hand
    let n4 = repo().join("pipelines/n4-bias-correction/nils.job.yml");
    ok(&["pipeline", "add", n4.to_str().unwrap()]);
    let first = ok(&[
        "run",
        "n4-bias-correction",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(first["status"], "done", "{first}");
    assert_eq!(first["summary"]["units"]["succeeded"], 2, "{first}");
    assert_eq!(
        first["summary"]["derivatives"], 6,
        "three per session, the corrected image, the bias field and its range: {first}"
    );
    let rows = ok(&[
        "derivative",
        "list",
        "--run",
        &first["id"].to_string(),
        "--json",
    ]);
    let mut names: Vec<&str> = rows
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["path"].as_str()?.rsplit_once("_desc-n4_").map(|(_, n)| n))
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "T1w.nii.gz",
            "T1w.nii.gz",
            "biasfield.nii.gz",
            "biasfield.nii.gz",
            "field.json",
            "field.json"
        ],
        "{rows}"
    );
    let second = ok(&[
        "run",
        "n4-bias-correction",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(
        second["results_digest"], first["results_digest"],
        "a re-run gives the same digests"
    );
}

/// The four stand-ins of the body-part loop's runner half (record 43): an
/// embedding per stack under one encoder its results carry the card of,
/// seeds and a selection, a head fitted as a run-level model output with
/// its card, and proposals by that head. Each checks what stacks.json
/// carries and writes only under the output folder.
const LOOP: &str = r#"
- name: bp-embed
  command: |
    python3 -c '
    import json, os, struct, sys
    m = json.load(open(sys.argv[1])); out = sys.argv[2]
    enc = "sha256:" + "e" * 64
    units = []
    for s in m["stacks"]:
        h = json.dumps({"format": "nils-embedding", "dtype": "<f4", "stack_id": s["stack_id"], "encoder": enc, "preprocess_version": "v1", "rows": 3, "dim": 4, "slices": [0, 1, 2]}).encode()
        start = (12 + len(h) + 63) // 64 * 64
        b = b"NILSEMB1" + struct.pack("<I", len(h)) + h
        b += bytes(start - len(b)) + struct.pack("<12f", *[float(i) for i in range(12)])
        rel = "emb/%d.emb" % s["stack_id"]
        os.makedirs(os.path.join(out, "emb"), exist_ok=True)
        open(os.path.join(out, rel), "wb").write(b)
        units.append({"unit_id": s["unit"], "status": "succeeded", "derivatives": [rel]})
    card = {"name": "stand-in-encoder", "version": "1", "kind": "encoder", "digest": enc, "task": "encoder"}
    json.dump({"schema_version": "1", "units": units, "models": [card]}, open(os.path.join(out, "results.json"), "w"))
    ' [Manifest] [OutputLocation]
  outputs:
    - {id: enc, kind: embedding, path-template: "emb/{stack}.emb", media-type: application/vnd.nils.embedding, encoders: ["sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"]}
- name: bp-seed
  command: |
    python3 -c '
    import json, os, sys
    m = json.load(open(sys.argv[1])); out = sys.argv[2]
    st = m["stacks"]
    assert all(s["slices"] == 12 and s["orientation"] for s in st), st
    units = [{"unit_id": s["unit"], "status": "succeeded"} for s in st]
    seeds = [{"stack_id": s["stack_id"], "axis": "body_part", "value": "brain", "margin": 0.3, "source": "zero_shot"} for s in st[:3]]
    seeds.append({"stack_id": 999999, "axis": "body_part", "value": "spine", "margin": 0.1})
    sel = {"stacks": [st[0]["stack_id"], st[1]["stack_id"], 999999]}
    json.dump({"schema_version": "1", "units": units, "seeds": seeds, "selection": sel}, open(os.path.join(out, "results.json"), "w"))
    ' [Manifest] [OutputLocation]
  outputs:
    - {id: note, kind: output, path-template: "notes/{stack}.txt"}
- name: bp-train
  params: |
    - {id: enc, name: Encoder, type: String, value-key: "[ENC]", default-value: "sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"}
    - {id: lie, name: Lie, type: String, value-key: "[LIE]", default-value: "no"}
  command: |
    python3 -c '
    import hashlib, json, os, sys
    m = json.load(open(sys.argv[1])); out = sys.argv[2]; enc = sys.argv[3]; lie = sys.argv[4]; seen = sys.argv[5]
    embs = [f for r, _, fs in os.walk(seen) for f in fs if f.endswith(".emb")]
    assert len(embs) == len(m["stacks"]), embs
    os.makedirs(os.path.join(out, "head"), exist_ok=True)
    body = json.dumps({"format": "stand-in-head", "classes": ["brain", "spine"], "lie": lie}, sort_keys=True).encode()
    open(os.path.join(out, "head/head.json"), "wb").write(body)
    d = "sha256:" + (hashlib.sha256(body).hexdigest() if lie == "no" else "0" * 64)
    card = {"name": "bp-head", "version": "h" + lie, "kind": "head", "digest": d, "task": "axis:body_part", "encoders": [{"digest": enc}], "threshold": 0.8}
    json.dump(card, open(os.path.join(out, "head/card.json"), "w"))
    units = [{"unit_id": s["unit"], "status": "succeeded"} for s in m["stacks"]]
    json.dump({"schema_version": "1", "units": units, "models": [card]}, open(os.path.join(out, "results.json"), "w"))
    ' [Manifest] [OutputLocation] [ENC] [LIE] [Inputs]/embeddings
  inputs:
    - {id: labels, type: label_set, optional: true}
    - {id: embeddings, type: "derivative:embedding"}
  outputs:
    - {id: head, kind: model, level: run, path-template: "head/head.json", card: head/card.json, media-type: application/json}
- name: bp-infer
  params: |
    - {id: p, name: Confidence, type: Number, value-key: "[P]", default-value: 0.95}
    - {id: extra, name: A stack outside, type: Number, value-key: "[EXTRA]", default-value: 0}
  command: |
    python3 -c '
    import hashlib, json, os, sys
    m = json.load(open(sys.argv[1])); out = sys.argv[2]; head = sys.argv[3]; p = float(sys.argv[4]); extra = int(float(sys.argv[5]))
    d = "sha256:" + hashlib.sha256(open(head, "rb").read()).hexdigest()
    props, units = [], []
    for i, s in enumerate(m["stacks"]):
        v, w = ("brain", "spine") if s["files"][0]["source"] % 2 == 0 else ("spine", "brain")
        q = p
        props.append({"stack_id": s["stack_id"], "axis": "body_part", "value": v, "probabilities": {v: q, w: round(1 - q, 6)}, "model_digest": d})
        units.append({"unit_id": s["unit"], "status": "succeeded"})
    if extra:
        props.append({"stack_id": extra, "axis": "body_part", "value": "brain", "probabilities": {"brain": 0.99, "spine": 0.01}, "model_digest": d})
        props.append({"stack_id": m["stacks"][0]["stack_id"], "axis": "body_part", "value": "brain", "probabilities": {"brain": 0.99, "spine": 0.01}, "model_digest": "sha256:" + "e" * 64})
    json.dump({"schema_version": "1", "units": units, "proposals": props}, open(os.path.join(out, "results.json"), "w"))
    ' [Manifest] [OutputLocation] [Inputs]/head/head.json [P] [EXTRA]
  inputs:
    - {id: head, type: model}
  outputs:
    - {id: note, kind: output, path-template: "notes/{stack}.txt"}
  proposals: [{axis: body_part}]
"#;

/// One of [`LOOP`]'s stand-ins as a descriptor of the stacks layout.
fn stand_in(name: &str) -> String {
    let all: Value =
        serde_json::to_value(serde_saphyr::from_str::<serde_json::Value>(LOOP).unwrap()).unwrap();
    let e = all
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == name)
        .unwrap();
    let indent = |text: &str, n: usize| -> String {
        text.lines()
            .map(|l| format!("{}{l}\n", " ".repeat(n)))
            .collect()
    };
    let yaml = |v: &Value| serde_json::to_string(v).unwrap();
    let mut doc = format!(
        "name: {name}\nschema-version: \"0.5\"\ntool-version: \"1\"\ncontainer-image:\n  type: docker\n  image: \"example.org/{name}@sha256:{}\"\n",
        "c".repeat(64)
    );
    if let Some(p) = e["params"].as_str() {
        doc.push_str("inputs:\n");
        doc.push_str(&indent(p, 2));
    }
    doc.push_str("command-line: |\n");
    doc.push_str(&indent(e["command"].as_str().unwrap(), 2));
    doc.push_str("x-nils:\n  analysis-level: stack\n  input: {layout: stacks}\n");
    for key in ["inputs", "outputs", "proposals"] {
        if !e[key].is_null() {
            doc.push_str(&format!("  {key}: {}\n", yaml(&e[key])));
        }
    }
    doc
}

/// Record 43's rulings at the runner, over the body-part loop's shape:
/// embeddings kept under the cache's key, seeds apart from proposals and
/// saved as a selection, a head registered as a model from a run-level
/// output (its card, the label set it was given, its encoders), mounted
/// for the run that reads it, proposals staged at the card's threshold,
/// which a run may raise and not lower, and a newer run superseding what
/// the older one left untaken.
#[test]
fn the_body_part_loop_embeds_seeds_trains_a_model_and_proposes_through_the_runner() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-loop");
    for name in ["bp-embed", "bp-seed", "bp-train", "bp-infer"] {
        lab.add_descriptor(name, &stand_in(name));
    }
    let run = |args: &[&str]| -> Value {
        let mut all = vec!["run"];
        all.extend_from_slice(args);
        all.extend_from_slice(&["--select", "selection:every@1", "--json"]);
        lab.json(&all)
    };

    // embed: each file under the key, the encoder registered from its card
    let first = run(&["bp-embed"]);
    assert_eq!(first["status"], "done", "{first}");
    assert_eq!(
        first["summary"]["embeddings"],
        json!({"registered": 4, "kept": 0}),
        "{first}"
    );
    let enc = lab.json(&[
        "model",
        "show",
        &format!("sha256:{}", "e".repeat(64)),
        "--json",
    ]);
    assert_eq!(enc["kind"], "encoder", "{enc}");
    let rows = lab.json(&[
        "derivative",
        "list",
        "--run",
        &first["id"].to_string(),
        "--json",
    ]);
    let rows_of_first = rows.as_array().unwrap().clone();
    for d in rows.as_array().unwrap() {
        assert_eq!(d["kind"], "embedding");
        assert_eq!(d["model_id"], enc["id"]);
        assert_eq!(d["preprocess_version"], "v1");
    }
    // a second run: the key holds every stack, nothing new is registered
    let again = run(&["bp-embed"]);
    assert_eq!(
        again["summary"]["embeddings"],
        json!({"registered": 0, "kept": 4}),
        "{again}"
    );

    // seeds: kept as the run's one derivative of kind seeds, never proposals
    let seeded = run(&["bp-seed"]);
    assert_eq!(seeded["status"], "done", "{seeded}");
    let seeds = &seeded["summary"]["seeds"];
    assert_eq!(
        (&seeds["seeds"], &seeds["outside"], &seeds["selection"]),
        (&json!(3), &json!(1), &json!(2)),
        "{seeded}"
    );
    assert_eq!(seeded["summary"]["proposals"]["given"], 0);
    let listed = lab.json(&[
        "derivative",
        "list",
        "--run",
        &seeded["id"].to_string(),
        "--json",
    ]);
    let row = &listed.as_array().unwrap()[0];
    assert_eq!(
        (&row["kind"], &row["scope"]),
        (&json!("seeds"), &json!("run"))
    );
    assert!(row["subject_id"].is_null(), "{row}");
    let saved = lab.json(&[
        "pipeline",
        "seeds",
        &seeded["id"].to_string(),
        "--save",
        "to-curate",
        "--json",
    ]);
    assert_eq!(saved["per_value"]["body_part=brain"], 3, "{saved}");
    assert_eq!(saved["saved"]["version"], 1, "{saved}");
    let campaign = lab.json(&[
        "campaign",
        "create",
        "curate-seeds",
        "--axis",
        "body_part",
        "--select",
        "selection:to-curate@1",
        "--json",
    ]);
    assert_eq!(
        campaign["items"].as_array().unwrap().len(),
        2,
        "the suggested stacks, and only those: {campaign}"
    );

    // train: the head a run-level output, registered as a model
    let labels = lab.work.path().join("export");
    std::fs::create_dir_all(&labels).unwrap();
    lab.ok(
        &[
            "place",
            "add",
            "exp",
            labels.to_str().unwrap(),
            "--role",
            "export",
        ],
        None,
    );
    let tsv = lab.work.path().join("v0.tsv");
    let mut text = String::from("SeriesInstanceUID\tbody_part\tdate\n");
    // a person's labels on the second subject's stacks, which are then not
    // asked again; the first subject's are the model's to propose
    for root in ["72"] {
        for n in ["1", "2"] {
            text.push_str(&format!(
                "1.2.826.0.1.3680043.8.498.{root}.1.{n}\t{}\t2024-05-06\n",
                if n == "1" { "Brain" } else { "Spine" }
            ));
        }
    }
    std::fs::write(&tsv, text).unwrap();
    let imported = lab.json(&[
        "labels",
        "import-v0",
        "--tsv",
        tsv.to_str().unwrap(),
        "--to",
        labels.join("v0").to_str().unwrap(),
        "--json",
    ]);
    let set = imported["label_set"]["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("{imported}"));
    let set_digest = format!(
        "sha256:{}",
        imported["label_set"]["digest"].as_str().unwrap()
    );
    let lied = run(&["bp-train", "--param", "lie=yes"]);
    assert_eq!(
        lied["status"], "partial",
        "a card that is not the artifact's: {lied}"
    );
    assert!(
        lied["summary"]["refused_files"][0]["why"]
            .as_str()
            .unwrap()
            .contains("the artifact is"),
        "{lied}"
    );
    let trained = run(&["bp-train", "--labels", &set.to_string()]);
    assert_eq!(trained["status"], "done", "{trained}");
    let made = &trained["summary"]["models"][0];
    assert_eq!(made["model"]["state"], "registered", "{trained}");
    assert_eq!(made["trained_on"], set_digest.as_str(), "{trained}");
    assert_eq!(made["encoders"], json!([enc["id"]]), "{trained}");
    let head = lab.json(&["model", "show", "bp-head@hno", "--json"]);
    assert_eq!(head["card"]["trained_on"]["label_set"], set_digest.as_str());
    assert_eq!(head["encoder_model_ids"], json!([enc["id"]]));
    assert_eq!(head["threshold"], 0.8);
    let rows = lab.json(&[
        "derivative",
        "list",
        "--run",
        &trained["id"].to_string(),
        "--json",
    ]);
    let artifact = &rows.as_array().unwrap()[0];
    assert_eq!(
        (&artifact["kind"], &artifact["scope"], &artifact["model_id"]),
        (&json!("model"), &json!("run"), &head["id"])
    );
    let check = lab.work.path().join("check.json");
    std::fs::write(
        &check,
        json!({"suite": "heldout", "passed": true, "checks": [{"name": "ece", "passed": true}]})
            .to_string(),
    )
    .unwrap();
    lab.ok(
        &[
            "model",
            "admit",
            "bp-head@hno",
            "--check",
            check.to_str().unwrap(),
        ],
        None,
    );

    // infer: the head mounted, its proposals staged at its card's threshold
    let (good, _, err) = lab.run(
        &[
            "run",
            "bp-infer",
            "--model",
            "bp-head@hno",
            "--threshold",
            "0.5",
            "--select",
            "selection:every@1",
        ],
        None,
    );
    assert!(!good && err.contains("not lower it"), "{err}");
    let one = run(&["bp-infer", "--model", "bp-head@hno"]);
    assert_eq!(one["status"], "done", "{one}");
    let ingested = &one["summary"]["proposals"]["ingested"];
    assert_eq!(ingested["staged_members"], 2, "{one}");
    assert_eq!(ingested["items"], 2, "{one}");
    assert_eq!(
        ingested["decided"], 2,
        "a person's label is not asked again: {one}"
    );
    let two = run(&["bp-infer", "--model", "bp-head@hno", "--param", "p=0.97"]);
    let ingested = &two["summary"]["proposals"]["ingested"];
    assert_eq!(
        (&ingested["superseded"], &ingested["withdrawn"]),
        (&json!(2), &json!(2)),
        "{two}"
    );
    let raised = run(&[
        "bp-infer",
        "--model",
        "bp-head@hno",
        "--param",
        "p=0.97",
        "--threshold",
        "0.99",
    ]);
    let ingested = &raised["summary"]["proposals"]["ingested"];
    assert_eq!(ingested["staged_members"], 0, "{raised}");
    // record 43 review: a run speaks only for its stacks and its models; a
    // proposal on a stack outside its selection, or by a model it was not
    // given, is dropped and counted
    let curated: Vec<i64> = saved["selection"]["stacks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_i64)
        .collect();
    let every: Vec<i64> = rows_of_first
        .iter()
        .filter_map(|d| d["stack_id"].as_i64())
        .collect();
    let extra = every.iter().find(|s| !curated.contains(s)).unwrap();
    let outside = lab.json(&[
        "run",
        "bp-infer",
        "--model",
        "bp-head@hno",
        "--select",
        "selection:to-curate@1",
        "--param",
        &format!("extra={extra}"),
        "--json",
    ]);
    let ingested = &outside["summary"]["proposals"]["ingested"];
    assert_eq!(ingested["out_of_run"], 2, "{outside}");
    // the words of the train run: no bind reaches the derivatives tree
    let tree = format!("{}/derivatives:", lab.work.path().display());
    assert!(
        !lab.podman_runs()
            .iter()
            .flatten()
            .any(|w| w.starts_with(&tree)),
        "the derivatives tree is not bound"
    );
    let open = lab.json(&["review", "list", "--kind", "body_part:model", "--json"]);
    let items = open["items"].as_array().unwrap();
    // what is live is the newest run's on each stack: the raised run's on
    // the stack the last run did not propose again, and the last run's
    let newest = [&raised["id"], &outside["id"]];
    let live: Vec<&Value> = items
        .iter()
        .filter(|i| i["status"] == "open" || i["status"] == "staged")
        .collect();
    assert_eq!(live.len(), 2, "{open}");
    assert!(
        live.iter().all(|i| newest.contains(&&i["ref"]["run_id"])),
        "{open}"
    );
    assert!(
        items
            .iter()
            .filter(|i| !newest.contains(&&i["ref"]["run_id"]))
            .all(|i| i["status"] == "superseded"),
        "{open}"
    );

    // gate T31, step 15.8: the seeds at their door, as the command read
    // them, for the desk to save as a selection
    lab.json(&["pipeline", "starter", "--off", "--json"]);
    let server = Server::start(&lab);
    let path = format!("/api/pipeline-runs/{}/seeds", seeded["id"]);
    let (status, door) = server.call("GET", &path, None, PLAIN);
    assert_eq!(status, 200, "{door}");
    assert_eq!(door["per_value"], saved["per_value"], "{door}");
    assert_eq!(door["selection"], saved["selection"], "{door}");
    assert_eq!(door["seeds"], saved["seeds"], "{door}");
    assert_eq!(door["withheld"], 0, "{door}");
    let (status, _) = server.call("GET", &path, None, READER);
    assert_eq!(status, 403, "a reader holds no pipelines:see");
    let (status, none) = server.call(
        "GET",
        &format!("/api/pipeline-runs/{}/seeds", first["id"]),
        None,
        PLAIN,
    );
    assert_eq!(status, 404, "a run that suggested none: {none}");
    let (status, _) = server.call("GET", "/api/pipeline-runs/999999/seeds", None, PLAIN);
    assert_eq!(status, 404);
    drop(server);
}

/// A pipeline that tries what a hostile container could: links planted in
/// its output folder, a unit claiming another unit's file, a run-level
/// file that is a link out, and an embedding that is not a number.
const HOSTILE: &str = r#"name: hostile
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/hostile@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
inputs:
  - {id: mode, name: Mode, type: String, value-key: "[MODE]", default-value: plain}
  - {id: victim, name: Victim, type: String, value-key: "[VICTIM]", default-value: none}
command-line: |
  python3 -c '
  import json, os, struct, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]; mode = sys.argv[3]; victim = sys.argv[4]
  st = m["stacks"]; units = []
  for s in st:
      u = s["unit"]; os.makedirs(os.path.join(out, u), exist_ok=True)
      open(os.path.join(out, u, "out.txt"), "w").write(u)
      units.append({"unit_id": u, "status": "succeeded", "derivatives": [u + "/out.txt"]})
  if mode == "steal":
      units[1]["derivatives"].append(units[0]["unit_id"] + "/out.txt")
  if mode == "alias":
      b = os.path.join(out, units[1]["unit_id"], "out.txt")
      os.remove(b)
      os.symlink(os.path.join("..", units[0]["unit_id"], "out.txt"), b)
  doc = {"schema_version": "1", "units": units, "seeds": [{"stack_id": st[0]["stack_id"], "axis": "body_part", "value": "brain"}]}
  if mode == "seeds-link":
      os.symlink(victim, os.path.join(out, "nils-seeds.json"))
  if mode == "run-link":
      os.makedirs(os.path.join(out, "extra"), exist_ok=True)
      os.symlink(victim, os.path.join(out, "extra", "leak.txt"))
  if mode in ("nan", "foreign"):
      enc = "sha256:" + "e" * 64
      for s in st:
          h = json.dumps({"format": "nils-embedding", "dtype": "<f4", "stack_id": s["stack_id"], "encoder": enc, "preprocess_version": "v1", "rows": 1, "dim": 2, "slices": [0]}).encode()
          start = (12 + len(h) + 63) // 64 * 64
          b = b"NILSEMB1" + struct.pack("<I", len(h)) + h
          b += bytes(start - len(b)) + struct.pack("<2f", float("nan") if mode == "nan" else 0.5, 1.0)
          rel = s["unit"] + "/x.emb"
          open(os.path.join(out, rel), "wb").write(b)
          next(u for u in units if u["unit_id"] == s["unit"])["derivatives"].append(rel)
      doc["models"] = [{"name": "e", "version": "1", "kind": "encoder", "digest": enc, "task": "encoder"}]
  if mode == "results-link":
      os.symlink(victim, os.path.join(out, "results.json"))
  else:
      json.dump(doc, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation] [MODE] [VICTIM]
x-nils:
  analysis-level: stack
  input: {layout: stacks}
  outputs:
    - {id: out, kind: output, path-template: "stack-{stack}/out.txt", media-type: text/plain}
    - {id: emb, kind: embedding, path-template: "stack-{stack}/x.emb"}
    - {id: extra, kind: output, level: run, path-template: "extra/*.txt"}
"#;

/// The review of record 43: the engine never reads or writes through a
/// link a container planted in its output folder, a unit takes only its
/// own files, a run-level file that leads out is refused as a review item
/// and the run goes on, and an embedding is read whole before it is kept.
#[test]
fn a_hostile_output_folder_is_refused_file_by_file_and_never_followed() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-hostile");
    lab.add_descriptor("hostile", HOSTILE);
    let victim = lab.work.path().join("victim.txt");
    std::fs::write(&victim, "the host's own file").unwrap();
    let v = victim.to_str().unwrap();
    let run = |mode: &str, victim: &str| -> Value {
        lab.json(&[
            "run",
            "hostile",
            "--select",
            "selection:every@1",
            "--param",
            &format!("mode={mode}"),
            "--param",
            &format!("victim={victim}"),
            "--json",
        ])
    };

    // a planted nils-seeds.json is never written through
    let seeded = run("seeds-link", v);
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "the host's own file"
    );
    assert_eq!(seeded["summary"]["seeds"]["seeds"], 1, "{seeded}");

    // results.json that is a link out of the folder is not read
    let fake = lab.work.path().join("fake-results.json");
    std::fs::write(&fake, r#"{"units": []}"#).unwrap();
    let linked = run("results-link", fake.to_str().unwrap());
    assert!(
        linked["summary"]["results"]
            .as_str()
            .unwrap()
            .starts_with("unreadable"),
        "{linked}"
    );
    assert_eq!(linked["summary"]["units"]["failed"], 4, "{linked}");
    assert_eq!(linked["status"], "partial", "{linked}");

    // a unit claims only its own files
    let stolen = run("steal", "none");
    assert_eq!(stolen["status"], "partial", "{stolen}");
    assert_eq!(
        stolen["summary"]["derivatives"], 5,
        "four outputs and the seeds: {stolen}"
    );
    let why = &stolen["summary"]["refused_files"][0];
    assert!(
        why["why"]
            .as_str()
            .unwrap()
            .contains("not a file this unit"),
        "{why}"
    );

    // a unit's file that is a link to another unit's is one file, one row
    let alias = run("alias", "none");
    assert_eq!(alias["status"], "partial", "{alias}");
    assert_eq!(
        alias["summary"]["derivatives"], 4,
        "three outputs and the seeds: {alias}"
    );
    assert!(
        alias["summary"]["refused_files"][0]["why"]
            .as_str()
            .unwrap()
            .contains("the same file"),
        "{alias}"
    );

    // a run-level link out is refused as a review item, and the run goes on
    let leaked = run("run-link", v);
    assert_eq!(leaked["status"], "partial", "{leaked}");
    assert_eq!(leaked["summary"]["derivatives"], 5, "{leaked}");
    assert_eq!(
        leaked["summary"]["refused_files"][0]["output"], "extra",
        "{leaked}"
    );
    let items = lab.json(&["review", "list", "--kind", "pipeline:qc", "--json"]);
    assert!(
        items["items"].as_array().unwrap().iter().any(|i| {
            i["ref"]["run_id"] == leaked["id"]
                && i["ref"]["unit"] == "run"
                && i["evidence"]["status"] == "refused"
        }),
        "{items}"
    );

    // an embedding holding a value that is not a number is refused whole
    let nan = run("nan", "none");
    assert_eq!(nan["summary"]["embeddings"]["registered"], 0, "{nan}");
    assert_eq!(nan["status"], "partial", "{nan}");

    // an embedding by an encoder the run was neither given nor declares
    let foreign = run("foreign", "none");
    assert_eq!(
        foreign["summary"]["embeddings"]["registered"], 0,
        "{foreign}"
    );
    assert!(
        foreign["summary"]["refused_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["why"]
                .as_str()
                .unwrap_or("")
                .contains("neither given nor declares")),
        "{foreign}"
    );

    // no registered path is a link: each row names the file where it is
    let rows = lab.json(&["derivative", "list", "--json"]);
    for d in rows.as_array().unwrap() {
        let file = lab.work.path().join(d["path"].as_str().unwrap());
        assert!(
            !std::fs::symlink_metadata(&file)
                .unwrap()
                .file_type()
                .is_symlink(),
            "{d}"
        );
    }
}

/// The second review of record 43: a folder whose name holds a ':' is
/// bound through its parent rather than failing the run, and files lying
/// directly in the source root bind that root, which the run's scope says.
#[test]
fn odd_folder_names_and_files_at_the_root_are_bound_and_said() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let src = tree_at(|patient, n, slice| match (patient, n) {
        ("P1", "1") => format!("P1/t1:mprage/{slice}"),
        ("P1", _) => format!("flair-{slice}"),
        _ => format!("{patient}/{n}/{slice}"),
    });
    let lab = Lab::with_tree("pipelines-odd", src);
    lab.add_descriptor(
        "stack-echo",
        &stack_echo(&format!("example.org/stack-echo@sha256:{}", "a".repeat(64))),
    );
    let v = lab.json(&[
        "run",
        "stack-echo",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(v["status"], "done", "{v}");
    let scope = &v["summary"]["scope"];
    assert_eq!(
        (&scope["widened"], &scope["roots"]),
        (&json!(1), &json!(1)),
        "{v}"
    );
    let words = lab.podman_runs().pop().unwrap();
    assert!(!words.iter().any(|w| w.contains("t1:mprage")), "{words:?}");
}

// ------------------------------------------------------------ record 49

/// A stand-in for apptainer, as the lane runs it (record 49 A2): it answers
/// `--version`, keeps the words of every call, makes the SIF file or the
/// sandbox folder a `build` names, and runs a `run`'s command on the host
/// with every container path written as its host folder, once it has
/// checked the local image it was given is there. It does not clear the
/// environment as `--cleanenv` does; the words say that it was asked to.
const FAKE_APPTAINER: &str = r#"#!/usr/bin/env python3
import json, os, re, subprocess, sys
a = sys.argv[1:]
if not a or a[0] == "--version":
    print("apptainer version 1.3.4"); sys.exit(0)
with open(os.environ["FAKE_APPTAINER_ARGS"], "a") as log:
    log.write(json.dumps(a) + "\n")
if a[0] == "build":
    target, source = a[-2], a[-1]
    if "--sandbox" in a:
        os.makedirs(target); open(os.path.join(target, "source"), "w").write(source)
    else:
        open(target, "w").write("SIF " + source)
    sys.exit(0)
if a[0] != "run":
    sys.exit(0)
mounts, env, i = {}, {}, 1
while i < len(a):
    w = a[i]
    if w == "--bind":
        host, ctr = a[i + 1].split(":")[:2]; mounts[ctr] = host; i += 2
    elif w == "--env":
        k, v = a[i + 1].split("=", 1); env[k] = v; i += 2
    elif w in ("--network", "--cpus", "--memory", "--pwd", "--workdir"):
        i += 2
    elif w.startswith("--"):
        i += 1
    else:
        break
image = a[i]; i += 1
if not os.path.exists(image):
    print("no image at " + image, file=sys.stderr); sys.exit(255)
keys = sorted(mounts, key=len, reverse=True)
pattern = re.compile("(" + "|".join(re.escape(k) for k in keys) + r")(?=/|$|[^A-Za-z0-9_])")
argv = [pattern.sub(lambda m: mounts[m.group(1)], w) for w in a[i:]]
env = {k: pattern.sub(lambda m: mounts[m.group(1)], v) for k, v in env.items()}
sys.exit(subprocess.call(argv, env=dict(os.environ, **env)))
"#;

/// A stand-in for `nvidia-smi` (no card is touched on a laptop that has
/// one): it names a card, answers a card's free memory from a file the test
/// writes, and its whole memory from the file `FAKE_GPU_TOTAL` names (not
/// known where none is named), and keeps each question it was asked.
const FAKE_SMI: &str = r#"#!/bin/sh
echo "$*" >> "$FAKE_GPU_ASKED"
case "$1" in
  --query-gpu=name) echo "Stand-in Card"; exit 0 ;;
  --query-gpu=memory.free) echo "$(cat "$FAKE_GPU_FREE") MiB"; exit 0 ;;
  --query-gpu=memory.total) [ -n "$FAKE_GPU_TOTAL" ] && { echo "$(cat "$FAKE_GPU_TOTAL") MiB"; exit 0; } ;;
esac
exit 1
"#;

/// A pipeline of the stacks layout whose units run apart (record 49 A1):
/// each unit sees its own stack alone, notes when it starts and ends in the
/// file `LANE_TRACE` names, waits while the file `SLOW_HOLD` names is there,
/// and, where `SLOW_GATE` names a gate, notes its process in
/// `<gate>-<unit>.pid` and waits until `<gate>-<unit>` is there; then
/// sleeps, and writes one file.
fn stack_slow(name: &str, needs: &str, extra: &str) -> String {
    format!(
        r#"name: {name}
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/{name}@sha256:{hex}"
inputs:
  - id: sleep
    name: Seconds a unit takes
    type: Number
    value-key: "[SLEEP]"
    default-value: 1
command-line: |
  python3 -c '
  import json, os, sys, time
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  assert len(m["stacks"]) == 1, "a unit that runs apart sees its own stack"
  man = json.load(open(sys.argv[4] + "/manifest.json"))
  assert len(man["units"]) == 1 and man["unit"] == m["stacks"][0]["unit"]
  def mark(w):
      if not os.environ.get("LANE_TRACE"):
          return
      with open(os.environ["LANE_TRACE"], "a") as f:
          f.write("%s %.6f %s %s %s\n" % (w, time.time(), os.environ["NILS_UNIT"], os.environ.get("CUDA_VISIBLE_DEVICES", "-"), os.environ["NILS_CORES"]))
  mark("start")
  hold = os.environ.get("SLOW_HOLD")
  while hold and os.path.exists(hold):
      time.sleep(0.05)
  gate = os.environ.get("SLOW_GATE")
  if gate:
      gate = gate + "-" + os.environ["NILS_UNIT"]
      open(gate + ".pid", "w").write(str(os.getpid()))
      while not os.path.exists(gate):
          time.sleep(0.05)
  time.sleep(float(sys.argv[3]))
  s = m["stacks"][0]; u = s["unit"]; d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
  open(os.path.join(d, "out.txt"), "w").write("stack %d\n" % s["stack_id"])
  json.dump({{"schema_version": "1", "units": [{{"unit_id": u, "status": "succeeded", "derivatives": [u + "/out.txt"]}}]}}, open(os.path.join(out, "results.json"), "w"))
  mark("end")
  ' [Manifest] [OutputLocation] [SLEEP] [Inputs]
x-nils:
  analysis-level: stack
  input: {{layout: stacks}}
  units: apart
  outputs:
    - id: slow
      kind: output
      path-template: "stack-{{stack}}/out.txt"
      media-type: text/plain
  needs: {needs}
{extra}"#,
        hex = "c".repeat(64),
    )
}

/// The trace a lane's units left: each start and end, in time order.
fn trace(path: &Path) -> Vec<(String, f64, String, String)> {
    let mut events: Vec<(String, f64, String, String)> = std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            Some((
                w[0].to_string(),
                w[1].parse().ok()?,
                w[2].to_string(),
                w[3].to_string(),
            ))
        })
        .collect();
    events.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
    events
}

/// The most units that ran at once, by the trace.
fn most_at_once(path: &Path) -> usize {
    let (mut now, mut most) = (0usize, 0usize);
    for (w, ..) in trace(path) {
        if w == "start" {
            now += 1;
            most = most.max(now);
        } else {
            now -= 1;
        }
    }
    most
}

impl Lab {
    fn traced(&self, trace: &Path, args: &[&str]) -> (bool, String, String) {
        let child = self
            .command(&self.path)
            .args(args)
            .env("LANE_TRACE", trace)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    fn count(&self, sql: &str) -> i64 {
        self.store().query(sql, &[]).unwrap()[0].int(0).unwrap()
    }
}

/// Record 49 A1: a run whose units run apart runs them side by side, each
/// in a container of its own that sees its own stack alone, as many at once
/// as the lane's cores and memory allow and never more; a unit that could
/// never fit is refused before anything runs.
#[test]
fn units_apart_fill_the_lane_s_budget_and_never_pass_it() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-lane-budget");
    lab.add_descriptor("slow", &stack_slow("slow", "{cores: 2, memory-gb: 1}", ""));
    let t = lab.work.path().join("trace-cores");
    // four cores: two units of two cores at once
    lab.ok(
        &["pipeline", "lane", "--cores", "4", "--memory-gb", "100"],
        None,
    );
    let (ok, out, err) = lab.traced(
        &t,
        &[
            "run",
            "slow",
            "--select",
            "selection:every@1",
            "--param",
            "sleep=1.2",
            "--json",
        ],
    );
    assert!(ok, "{err}");
    let run: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["units"], "apart");
    assert_eq!(run["summary"]["units"]["succeeded"], 4, "{run}");
    assert_eq!(run["derivatives"].as_array().unwrap().len(), 4, "{run}");
    assert_eq!(run["summary"]["lane"]["cores"], 4, "{run}");
    assert_eq!(run["unit_states"]["over"], 4, "{run}");
    assert_eq!(trace(&t).len(), 8);
    assert_eq!(most_at_once(&t), 2, "{:?}", trace(&t));
    // each unit had a container of its own, told its unit and its cores
    let runs = lab.podman_runs();
    assert_eq!(runs.len(), 4);
    for words in &runs {
        assert!(
            words.iter().any(|w| w.starts_with("NILS_UNIT=stack-")),
            "{words:?}"
        );
        assert!(words.iter().any(|w| w == "NILS_CORES=2"), "{words:?}");
    }

    // memory binds as cores do: three units of 1 GB in a lane of 3 GB,
    // each of one core, so the cores never bind first on a machine of 4
    // (the lane's cores are never more than the machine offers)
    lab.add_descriptor(
        "slow-one",
        &stack_slow("slow-one", "{cores: 1, memory-gb: 1}", ""),
    );
    let t = lab.work.path().join("trace-memory");
    lab.ok(
        &["pipeline", "lane", "--cores", "64", "--memory-gb", "3"],
        None,
    );
    let (ok, _, err) = lab.traced(
        &t,
        &[
            "run",
            "slow-one",
            "--select",
            "selection:every@1",
            "--param",
            "sleep=1.2",
        ],
    );
    assert!(ok, "{err}");
    assert_eq!(most_at_once(&t), 3, "{:?}", trace(&t));

    // a unit that could never fit is refused, and nothing runs
    lab.ok(&["pipeline", "lane", "--cores", "1"], None);
    let (ok, _, err) = lab.run(&["run", "slow", "--select", "selection:every@1"], None);
    assert!(!ok);
    assert!(
        err.contains("asks 2 cores") && err.contains("nils pipeline lane"),
        "{err}"
    );
    assert_eq!(lab.podman_runs().len(), 8);
    let lane: Value = serde_json::from_str(&lab.ok(&["pipeline", "lane", "--json"], None)).unwrap();
    assert_eq!(lane["cores"], 1, "{lane}");
    assert_eq!(lane["set"]["memory_gb"], 3, "{lane}");
}

/// Record 49 A1: a run whose engine is killed with units in flight is taken
/// up where it stopped. The units it finished are kept with their
/// derivatives and never run again; those in flight run again from a clean
/// folder. The pipeline lane's worker finds the run by itself and queues it
/// under what its job recorded; a run finished cannot be resumed.
#[test]
fn a_killed_run_is_taken_up_where_it_stopped() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-lane-resume");
    lab.add_descriptor("slow", &stack_slow("slow", "{cores: 1, memory-gb: 1}", ""));
    lab.ok(
        &["pipeline", "lane", "--cores", "2", "--memory-gb", "100"],
        None,
    );
    let t = lab.work.path().join("trace");
    // each unit of the run that is killed waits at a gate of its own: the
    // first two are let through and end; the two after them wait at theirs
    // until something stops them, however slow the machine, so only the
    // resume's stop of what the dead engine left can end them
    let gate = lab.work.path().join("gate");
    let gate_of = |unit: &str| PathBuf::from(format!("{}-{unit}", gate.display()));
    let pid_of = |unit: &str| -> Option<i32> {
        std::fs::read_to_string(format!("{}.pid", gate_of(unit).display()))
            .ok()
            .and_then(|p| p.trim().parse().ok())
    };
    let alive = |pid: i32| {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| s.rsplit(')').next().map(|r| r.trim_start().to_string()))
            .is_some_and(|state| !state.starts_with('Z'))
    };
    // whatever happens, nothing the run started outlives the test: every
    // gate is opened at the end, so a unit still waiting goes on and ends
    struct Reap(PathBuf);
    impl Drop for Reap {
        fn drop(&mut self) {
            let dir = self.0.parent().unwrap();
            let mut opened = Vec::new();
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some(gate) = name.strip_suffix(".pid").filter(|n| n.starts_with("gate-")) {
                    let _ = std::fs::write(dir.join(gate), "");
                    opened.push(e.path());
                }
            }
            // and waited for, before the lab's folder goes with the gates
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            for pid in opened
                .iter()
                .filter_map(|p| std::fs::read_to_string(p).ok())
            {
                let proc = format!("/proc/{}/stat", pid.trim());
                while std::fs::read_to_string(&proc).is_ok_and(|s| {
                    !s.rsplit(')')
                        .next()
                        .unwrap_or("")
                        .trim_start()
                        .starts_with('Z')
                }) && std::time::Instant::now() < until
                {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
    }
    let _reap = Reap(gate.clone());
    let mut child = {
        use std::os::unix::process::CommandExt;
        lab.command(&lab.path)
            .args([
                "run",
                "slow",
                "--select",
                "selection:every@1",
                "--param",
                "sleep=0.2",
            ])
            .env("LANE_TRACE", &t)
            .env("SLOW_GATE", &gate)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // a group of its own, so the kill takes the engine; each
            // unit's runtime leads a group of its own, which it leaves
            .process_group(0)
            .spawn()
            .unwrap()
    };
    // the first two units end; the next two start and wait at their gates;
    // then the engine dies
    let mut through: Vec<String> = Vec::new();
    let started = std::time::Instant::now();
    let waiting: Vec<String> = loop {
        let begun: Vec<String> = trace(&t)
            .into_iter()
            .filter(|e| e.0 == "start")
            .map(|e| e.2)
            .collect();
        for unit in begun.iter().take(2) {
            if !through.contains(unit) {
                std::fs::write(gate_of(unit), "").unwrap();
                through.push(unit.clone());
            }
        }
        let over = lab.count("SELECT COUNT(*) FROM pipeline_unit WHERE state = 'over'");
        let held: Vec<String> = begun
            .iter()
            .skip(2)
            .filter(|u| pid_of(u).is_some())
            .cloned()
            .collect();
        if over == 2 && held.len() == 2 {
            break held;
        }
        assert!(
            started.elapsed().as_secs() < 60,
            "the run never got half way: {begun:?}, {over} over"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let pgid = child.id();
    // `--` before the group: procps 4.0.4 (Ubuntu 24.04) reads a bare
    // `-<pgid>` after the signal as something else, kills nothing and says 0
    let killed = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pgid}")])
        .status()
        .unwrap();
    assert!(killed.success(), "the engine's group was not killed");
    let _ = child.wait();
    let over_before: Vec<String> = lab
        .store()
        .query(
            "SELECT unit FROM pipeline_unit WHERE state = 'over' ORDER BY unit",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.text(0).unwrap().to_string())
        .collect();
    let mut first = through.clone();
    first.sort();
    assert_eq!(over_before, first, "the two let through");
    // the two in flight outlive the engine, waiting at their gates
    let orphans: Vec<i32> = waiting.iter().map(|u| pid_of(u).unwrap()).collect();
    for (unit, pid) in waiting.iter().zip(&orphans) {
        assert!(
            alive(*pid),
            "{unit} went with the engine; the test proves nothing"
        );
    }
    assert_eq!(
        lab.count("SELECT COUNT(*) FROM pipeline_run WHERE status = 'running'"),
        1,
        "a killed engine leaves its run saying running"
    );
    let derivatives_before = lab.count("SELECT COUNT(*) FROM derivative");
    assert_eq!(derivatives_before, over_before.len() as i64);

    // the pipeline lane's worker takes it up again by itself
    // bounded: a worker that never ends fails here, not in the job's timeout
    let said = lab.work.path().join("worker-stderr");
    let mut worker = lab
        .command(&lab.path)
        .args(["jobs", "work", "--lane", "pipelines", "--once"])
        .env("LANE_TRACE", &t)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&said).unwrap())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = worker.try_wait().unwrap() {
            break status;
        }
        if started.elapsed().as_secs() >= 180 {
            let _ = worker.kill();
            let _ = worker.wait();
            panic!(
                "the lane's worker did not end within 180 s: {}",
                std::fs::read_to_string(&said).unwrap_or_default()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(
        status.success(),
        "{}",
        std::fs::read_to_string(&said).unwrap_or_default()
    );
    // the resume stopped what the dead engine left: the two at their gates,
    // which nothing else would have ended (their gates are shut still)
    for (unit, pid) in waiting.iter().zip(&orphans) {
        assert!(!gate_of(unit).exists());
        let stopping = std::time::Instant::now();
        while alive(*pid) && stopping.elapsed().as_secs() < 10 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!alive(*pid), "the resume left {unit} running");
    }
    let run: Value =
        serde_json::from_str(&lab.ok(&["pipeline", "runs", "1", "--json"], None)).unwrap();
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["resumes"], 1, "{run}");
    assert_eq!(run["summary"]["resumed"], true, "{run}");
    assert_eq!(run["summary"]["units"]["succeeded"], 4, "{run}");
    assert_eq!(lab.count("SELECT COUNT(*) FROM derivative"), 4);
    assert_eq!(
        lab.count("SELECT COUNT(DISTINCT path) FROM derivative"),
        4,
        "no unit registered twice"
    );
    // a unit over before the kill never started again
    let events = trace(&t);
    for unit in &over_before {
        let starts = events
            .iter()
            .filter(|e| e.0 == "start" && &e.2 == unit)
            .count();
        assert_eq!(starts, 1, "{unit} ran again: {events:?}");
    }
    // the two in flight started twice, and ended once, in the resume: the
    // stop ended their first start before it got anywhere
    for unit in &waiting {
        let of = |w: &str| events.iter().filter(|e| e.0 == w && &e.2 == unit).count();
        assert_eq!((of("start"), of("end")), (2, 1), "{unit}: {events:?}");
    }
    let starts = events.iter().filter(|e| e.0 == "start").count();
    assert_eq!(starts, 6, "{events:?}");
    let ends = events.iter().filter(|e| e.0 == "end").count();
    assert_eq!(ends, 4, "a stopped unit never ended: {events:?}");
    let attempts: i64 = lab.count("SELECT SUM(attempts) FROM pipeline_unit");
    assert_eq!(attempts as usize, starts, "{events:?}");
    // the job that took it up ran as the one the killed run recorded
    let jobs: Value =
        serde_json::from_str(&lab.ok(&["jobs", "list", "--all", "--json"], None)).unwrap();
    let resumed = jobs
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["args"]["resume"] == 1)
        .unwrap_or_else(|| panic!("{jobs}"));
    assert_eq!(resumed["state"], "done", "{resumed}");
    assert_eq!(resumed["kind"], "pipeline", "{resumed}");
    // a run that is done has nothing left to run
    let (ok, _, err) = lab.run(&["run", "--resume", "1"], None);
    assert!(!ok && err.contains("nothing is left to run"), "{err}");
}

/// Record 49 A1, the proof: a long run and a digest go on together. The
/// pipeline lane runs the run while the main lane runs a digest queued after
/// it, which ends first.
#[test]
fn a_long_run_and_a_digest_go_on_together() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-lane-digest");
    lab.add_descriptor("slow", &stack_slow("slow", "{cores: 1, memory-gb: 1}", ""));
    // one unit at a time, and the first held while the hold file is there:
    // the run is still going when the digest is done because the test says
    // so, not because the digest was quick enough to beat a timer
    lab.ok(&["pipeline", "lane", "--cores", "1"], None);
    let hold = lab.bin.path().join("hold");
    std::fs::write(&hold, b"").unwrap();
    let src = format!("src={}", lab._src.path().display());
    let server = Server::start_env(&lab, &["--ingest-root", &src], &[("SLOW_HOLD", &hold)]);
    let (status, doc) = server.call(
        "POST",
        "/api/jobs",
        Some(json!({"command": ["run", "slow", "--select", "selection:every@1", "--param", "sleep=0.2"]})),
        OPERATOR,
    );
    assert_eq!(status, 202, "{doc}");
    let run_job = doc["job"].as_i64().unwrap();
    let job = |id: i64| {
        server
            .call("GET", &format!("/api/jobs/{id}"), None, OPERATOR)
            .1
    };
    let started = std::time::Instant::now();
    while job(run_job)["progress"]["running"].as_u64() != Some(1) {
        assert!(started.elapsed().as_secs() < 60, "{}", job(run_job));
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let (status, doc) = server.call(
        "POST",
        "/api/jobs",
        Some(json!({"command": ["digest", "@src"]})),
        OPERATOR,
    );
    assert_eq!(status, 202, "{doc}");
    let digest_job = doc["job"].as_i64().unwrap();
    let mut digest = Value::Null;
    for _ in 0..600 {
        digest = job(digest_job);
        if matches!(
            digest["state"].as_str(),
            Some("done" | "failed" | "cancelled")
        ) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(digest["state"], "done", "{digest}");
    // the run is still going when the digest queued after it is done
    let during = job(run_job);
    assert_eq!(during["state"], "running", "{during}");
    assert!(during["progress"]["over"].as_u64().unwrap() < 4, "{during}");
    std::fs::remove_file(&hold).unwrap();
    let mut state = Value::Null;
    for _ in 0..900 {
        state = job(run_job);
        if matches!(
            state["state"].as_str(),
            Some("done" | "failed" | "cancelled")
        ) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(state["state"], "done", "{state}");
    // the two lanes' workers, each a row of its own kind
    let (_, all) = server.call("GET", "/api/jobs?all=1", None, OPERATOR);
    let text = all.to_string();
    assert!(text.contains("\"pipeline-worker\""), "{all}");
}

/// Record 49 A2: under apptainer the image is built once from its pinned
/// digest and kept by it; a GPU unit waits while the card's free memory is
/// below its need and each holds a lease on the named card, so two units
/// that would not fit together never run at once. No card is used: a
/// stand-in nvidia-smi answers.
#[test]
fn apptainer_runs_a_built_image_and_a_gpu_unit_waits_for_its_lease() {
    if !have("python3") {
        eprintln!("python3 is not installed; the stand-ins need it, so this test is skipped");
        return;
    }
    let lab = Lab::new("pipelines-lane-gpu");
    let fake = lab.bin.file("apptainer", FAKE_APPTAINER.as_bytes());
    let smi = lab.bin.file("nvidia-smi", FAKE_SMI.as_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for f in [&fake, &smi] {
            std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let free = lab.work.path().join("gpu-free");
    std::fs::write(&free, "2000").unwrap();
    let asked = lab.work.path().join("gpu-asked");
    let apptainer_args = lab.bin.path().join("apptainer.log");
    let t = lab.work.path().join("trace");
    lab.add_descriptor(
        "gpu-slow",
        &stack_slow(
            "gpu-slow",
            "{gpu: required, gpu-memory-gb: 4, cores: 1, memory-gb: 1}",
            "",
        ),
    );
    lab.ok(&["pipeline", "runtime", "--set", "apptainer"], None);
    lab.ok(
        &[
            "pipeline",
            "lane",
            "--cores",
            "8",
            "--memory-gb",
            "100",
            "--gpu-card",
            "1",
        ],
        None,
    );
    let child = lab
        .command(&lab.path)
        .args([
            "run",
            "gpu-slow",
            "--select",
            "selection:every@1",
            "--param",
            "sleep=0.5",
            "--json",
        ])
        .env("LANE_TRACE", &t)
        .env("FAKE_APPTAINER_ARGS", &apptainer_args)
        .env("FAKE_GPU_FREE", &free)
        .env("FAKE_GPU_ASKED", &asked)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // 2000 MiB free and 4096 needed: the units wait, and say why
    let started = std::time::Instant::now();
    loop {
        let progress: String = lab
            .store()
            .query("SELECT progress FROM job WHERE kind = 'pipeline'", &[])
            .unwrap()
            .first()
            .and_then(|r| r.opt_text(0).ok().flatten().map(str::to_string))
            .unwrap_or_default();
        if progress.contains("card 1: 2000 MiB free") {
            break;
        }
        assert!(started.elapsed().as_secs() < 60, "{progress}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(trace(&t).is_empty(), "a unit started without its lease");
    // room for one unit's need, not two: one lease at a time
    std::fs::write(&free, "6000").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run: Value = serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).unwrap();
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["runtime"], "apptainer");
    assert_eq!(run["device"], "cuda:Stand-in Card");
    assert_eq!(most_at_once(&t), 1, "{:?}", trace(&t));
    assert!(
        trace(&t).iter().all(|e| e.3 == "1"),
        "the leased card alone: {:?}",
        trace(&t)
    );
    for u in run["units_run"].as_array().unwrap() {
        assert_eq!(u["gpu_card"], 1, "{u}");
    }
    let questions = std::fs::read_to_string(&asked).unwrap();
    assert!(
        questions.contains("--query-gpu=memory.free --format=csv,noheader -i 1"),
        "{questions}"
    );
    // the image: built once from the pinned digest, run from where it is kept
    let calls: Vec<Vec<String>> = std::fs::read_to_string(&apptainer_args)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let builds: Vec<&Vec<String>> = calls.iter().filter(|c| c[0] == "build").collect();
    assert_eq!(builds.len(), 1, "{calls:?}");
    // record 57 P5: built into the software place as an install,
    // <working>/software/<app>/<version>/image, with its manifest
    let install = lab.work.path().join("software").join("gpu-slow").join("1");
    let sif = install.join("image");
    assert!(sif.is_file(), "{}", install.display());
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(install.join("manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["how"], "installed", "{manifest}");
    assert_eq!(manifest["kind"], "sif", "{manifest}");
    assert_eq!(
        manifest["digest"],
        format!("sha256:{}", "c".repeat(64)),
        "{manifest}"
    );
    assert!(
        manifest["fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("sha256:"),
        "{manifest}"
    );
    assert!(
        lab.work
            .path()
            .join("software/modules/gpu-slow/1.lua")
            .is_file()
    );
    assert_eq!(
        builds[0].last().unwrap(),
        &format!("docker://example.org/gpu-slow@sha256:{}", "c".repeat(64))
    );
    let execs: Vec<&Vec<String>> = calls.iter().filter(|c| c[0] == "run").collect();
    assert_eq!(execs.len(), 4);
    let work = lab.work.path().canonicalize().unwrap();
    for e in &execs {
        assert_eq!(
            &e[..10],
            [
                "run",
                "--containall",
                "--cleanenv",
                "--no-home",
                "--no-eval",
                "--pwd",
                "/",
                "--net",
                "--network",
                "none"
            ]
        );
        assert!(e.iter().any(|w| w == "--nv"), "{e:?}");
        assert!(pair(e, "--env", "CUDA_VISIBLE_DEVICES=1"), "{e:?}");
        assert!(e.iter().any(|w| w == sif.to_str().unwrap()), "{e:?}");
        // bound: the unit's own input, inputs and output, and the folders
        // of its stack's files, nothing wider
        let binds: Vec<&String> = e
            .windows(2)
            .filter(|w| w[0] == "--bind")
            .map(|w| &w[1])
            .collect();
        for b in &binds {
            let host = Path::new(b.split(':').next().unwrap());
            let host = host.canonicalize().unwrap_or(host.to_path_buf());
            let unit_side = host.starts_with(work.join("runs/1/units"))
                || host
                    .to_string_lossy()
                    .starts_with(&format!("{}/derivatives/gpu-slow/1/stack-", work.display()));
            let source = host.starts_with(lab._src.path().canonicalize().unwrap());
            assert!(unit_side || source, "{b} is wider than the unit");
        }
        assert!(binds.iter().any(|b| b.ends_with(":/input:ro")));
    }
    // a second run finds the image kept and builds nothing
    std::fs::write(&free, "99999").unwrap();
    let mut again = lab.command(&lab.path);
    again
        .args([
            "run",
            "gpu-slow",
            "--select",
            "selection:every@1",
            "--param",
            "sleep=0",
        ])
        .env("LANE_TRACE", &t)
        .env("FAKE_APPTAINER_ARGS", &apptainer_args)
        .env("FAKE_GPU_FREE", &free)
        .env("FAKE_GPU_ASKED", &asked);
    assert!(again.output().unwrap().status.success());
    let builds = std::fs::read_to_string(&apptainer_args)
        .unwrap()
        .lines()
        .filter(|l| l.starts_with("[\"build\""))
        .count();
    assert_eq!(builds, 1);
    // with no card named, a unit that needs one is refused before it runs
    lab.ok(&["pipeline", "lane", "--gpu-card", "none"], None);
    let mut refused = lab.command(&lab.path);
    refused
        .args(["run", "gpu-slow", "--select", "selection:every@1"])
        .env("FAKE_APPTAINER_ARGS", &apptainer_args)
        .env("FAKE_GPU_ASKED", &asked);
    let out = refused.output().unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("uses no card"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Review of the software place, fix 5: an install in the docker or podman
/// store is no image for apptainer. A run under apptainer builds its own
/// SIF and keeps it as a second entry beside the store's, and the next run
/// finds that one and builds nothing.
#[test]
fn an_image_in_another_runtime_s_store_is_not_the_apptainer_install() {
    if !have("python3") {
        eprintln!("python3 is not installed; the stand-ins need it, so this test is skipped");
        return;
    }
    let lab = Lab::new("pipelines-other-store");
    let fake = lab.bin.file("apptainer", FAKE_APPTAINER.as_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let apptainer_args = lab.bin.path().join("apptainer.log");
    let t = lab.work.path().join("trace");
    lab.add_descriptor(
        "cpu-slow",
        &stack_slow("cpu-slow", "{gpu: none, cores: 1, memory-gb: 1}", ""),
    );
    lab.ok(&["pipeline", "runtime", "--set", "apptainer"], None);
    let run = |lab: &Lab| {
        let mut c = lab.command(&lab.path);
        c.args([
            "run",
            "cpu-slow",
            "--select",
            "selection:every@1",
            "--param",
            "sleep=0",
        ])
        .env("LANE_TRACE", &t)
        .env("FAKE_APPTAINER_ARGS", &apptainer_args);
        let out = c.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let builds = || {
        std::fs::read_to_string(&apptainer_args)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("[\"build\""))
            .count()
    };
    run(&lab);
    assert_eq!(builds(), 1);
    // the first entry becomes an install in a docker store: no file for apptainer
    let entry = lab.work.path().join("software/cpu-slow/1");
    let manifest_path = entry.join("manifest.json");
    let mut manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["kind"] = json!("image");
    manifest["runtime"] = json!("docker");
    manifest["image"] = manifest["source"].clone();
    std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    std::fs::remove_file(entry.join("image")).unwrap();
    run(&lab);
    assert_eq!(builds(), 2, "the store's image is not the run's");
    let sif = lab.work.path().join("software/cpu-slow/1-apptainer");
    assert!(sif.join("image").is_file());
    let own: Value =
        serde_json::from_str(&std::fs::read_to_string(sif.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(own["kind"], "sif", "{own}");
    assert_eq!(own["digest"], manifest["digest"], "{own}");
    // the store's entry is as it was
    let kept: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    assert_eq!(kept["kind"], "image", "{kept}");
    // the next run finds the second entry
    run(&lab);
    assert_eq!(builds(), 2, "the second entry is found, not rebuilt");
}

/// 2026-12-09: the software place keeps one image under a version. A run
/// whose pinned image differs from the install kept under its name and
/// tool version (as on a site that installed an earlier build of the same
/// version) is refused before anything runs, and the refusal is told as
/// the software place's, a dependency, with the way out, not as the
/// pipeline's own failure. Once the old install is removed, the next run
/// installs its own image.
#[test]
fn another_image_under_the_version_is_refused_as_the_software_place_s() {
    if !have("python3") {
        eprintln!("python3 is not installed; the stand-ins need it, so this test is skipped");
        return;
    }
    let lab = Lab::new("pipelines-another-image");
    let fake = lab.bin.file("apptainer", FAKE_APPTAINER.as_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let apptainer_args = lab.bin.path().join("apptainer.log");
    let t = lab.work.path().join("trace");
    lab.add_descriptor(
        "cpu-slow",
        &stack_slow("cpu-slow", "{gpu: none, cores: 1, memory-gb: 1}", ""),
    );
    lab.ok(&["pipeline", "runtime", "--set", "apptainer"], None);
    let run = |lab: &Lab| {
        let mut c = lab.command(&lab.path);
        c.args([
            "run",
            "cpu-slow",
            "--select",
            "selection:every@1",
            "--param",
            "sleep=0",
        ])
        .env("LANE_TRACE", &t)
        .env("FAKE_APPTAINER_ARGS", &apptainer_args);
        c.output().unwrap()
    };
    let builds = || {
        std::fs::read_to_string(&apptainer_args)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("[\"build\""))
            .count()
    };
    let first = run(&lab);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(builds(), 1);
    // the install kept under cpu-slow@1 holds another image
    let manifest_path = lab.work.path().join("software/cpu-slow/1/manifest.json");
    let mut manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    assert_eq!(manifest["how"], "installed", "{manifest}");
    let other = format!("sha256:{}", "0".repeat(64));
    manifest["digest"] = json!(other);
    std::fs::write(&manifest_path, manifest.to_string()).unwrap();
    let refused = run(&lab);
    assert!(!refused.status.success());
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        said.contains("cpu-slow@1 is installed in the software place with another image"),
        "{said}"
    );
    assert!(
        said.contains("nils software remove cpu-slow@1 takes it away"),
        "{said}"
    );
    assert_eq!(builds(), 1, "nothing was built for the refused run");
    let failed = newest_run(&lab);
    assert_eq!(failed["failure"]["kind"], "dependency", "{failed}");
    assert_eq!(failed["failure"]["cause"], "software", "{failed}");
    assert_eq!(
        failed["failure"]["fix"]["command"], "nils software remove <app>@<version>",
        "{failed}"
    );
    let job = lab.json(&["jobs", "show", &failed["job_id"].to_string(), "--json"]);
    assert_eq!(job["failure"]["cause"], "software", "{job}");
    // the way out the refusal names: the old install goes, the next run
    // installs the pipeline's own image under the version
    lab.ok(&["software", "remove", "cpu-slow@1"], None);
    let again = run(&lab);
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    assert_eq!(builds(), 2);
    let now: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    assert_ne!(now["digest"], json!(other), "{now}");
}

/// Record 49 R3: a secret the site sets is mounted read-only into the
/// containers of the pipeline that declares it, and only those; it is never
/// in an output, a log, the run's record or its results, even when the
/// pipeline prints it, writes it into a file and reports it. A grep of every
/// file under the working place, the registry and what the engine printed
/// finds none of it.
/// Record 55 A5: one image runs a model on the CPU and on a card, so an
/// optional need takes the lane's card where the runtime offers one, and
/// the CPU otherwise. Under apptainer the leased card comes with `--nv` and
/// the card's number; with no card in the lane, no card on the machine, or
/// a card smaller than a unit's need (whose lease would never come), the
/// run is the CPU's and no `--nv` is given. A required need is refused on
/// a card that small.
#[test]
fn an_optional_gpu_need_takes_the_leased_card_under_apptainer_and_else_the_cpu() {
    if !have("python3") {
        eprintln!("python3 is not installed; the stand-ins need it, so this test is skipped");
        return;
    }
    let lab = Lab::new("pipelines-optional-gpu");
    let fake = lab.bin.file("apptainer", FAKE_APPTAINER.as_bytes());
    let smi = lab.bin.file("nvidia-smi", FAKE_SMI.as_bytes());
    #[cfg(unix)]
    let executable = |f: &Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    #[cfg(not(unix))]
    let executable = |_: &Path| {};
    executable(&fake);
    executable(&smi);
    let free = lab.work.path().join("gpu-free");
    std::fs::write(&free, "90000").unwrap();
    let total = lab.work.path().join("gpu-total");
    std::fs::write(&total, "98304").unwrap();
    let asked = lab.work.path().join("gpu-asked");
    let calls = lab.bin.path().join("apptainer.log");
    lab.add_descriptor(
        "gpu-optional",
        &stack_slow(
            "gpu-optional",
            "{gpu: optional, gpu-memory-gb: 4, cores: 1, memory-gb: 1}",
            "",
        ),
    );
    lab.ok(&["pipeline", "runtime", "--set", "apptainer"], None);
    let lane = |card: &str| {
        lab.ok(
            &[
                "pipeline",
                "lane",
                "--cores",
                "8",
                "--memory-gb",
                "100",
                "--gpu-card",
                card,
            ],
            None,
        );
    };
    let env: [(&str, &Path); 6] = [
        ("FAKE_APPTAINER_ARGS", &calls),
        ("FAKE_GPU_FREE", &free),
        ("FAKE_GPU_TOTAL", &total),
        ("FAKE_GPU_ASKED", &asked),
        // a full card gives way to the CPU after one second here, not 60,
        // and a run that must stay on it gives up after two, not 1,800
        ("NILS_CARD_GRACE_S", Path::new("1")),
        ("NILS_CARD_STALL_S", Path::new("2")),
    ];
    // a run, and the containers it started: the `run` calls since the last
    let seen = std::cell::Cell::new(0usize);
    let run = |name: &str, args: &[&str]| -> (bool, Value, String, Vec<Vec<String>>) {
        let mut c = lab.command(&lab.path);
        c.args(["run", name, "--select", "selection:every@1"])
            .args(args)
            .args(["--param", "sleep=0", "--json"]);
        for (k, v) in env {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        let all: Vec<Vec<String>> = std::fs::read_to_string(&calls)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .filter(|c: &Vec<String>| c[0] == "run")
            .collect();
        let new = all[seen.get()..].to_vec();
        seen.set(all.len());
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        (
            out.status.success(),
            serde_json::from_str(&stdout).unwrap_or(Value::Null),
            String::from_utf8_lossy(&out.stderr).to_string(),
            new,
        )
    };
    let preflight = |name: &str| -> Value {
        let mut c = lab.command(&lab.path);
        c.args([
            "run",
            name,
            "--select",
            "selection:every@1",
            "--preflight",
            "--json",
        ]);
        for (k, v) in env {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    };

    // the lane leases card 1, the card holds the need: the card, with --nv
    lane("1");
    assert_eq!(
        preflight("gpu-optional")["gpu"]["device"],
        "cuda:Stand-in Card"
    );
    let (ok, r, err, execs) = run("gpu-optional", &[]);
    assert!(ok, "{err}");
    assert_eq!(r["device"], "cuda:Stand-in Card", "{r}");
    assert_eq!(execs.len(), 4, "{execs:?}");
    let runs = lab.work.path().canonicalize().unwrap().join("runs");
    for e in &execs {
        assert!(e.iter().any(|w| w == "--nv"), "{e:?}");
        assert!(pair(e, "--env", "CUDA_VISIBLE_DEVICES=1"), "{e:?}");
        // the card memory it is leased, which the tool plans within
        assert!(pair(e, "--env", "NILS_GPU_MEMORY_GB=4"), "{e:?}");
        // the container's /tmp on disk in the unit's folder, gone after it
        let w = e
            .windows(2)
            .find(|w| w[0] == "--workdir")
            .map(|w| PathBuf::from(&w[1]));
        let w = w.unwrap_or_else(|| panic!("no --workdir: {e:?}"));
        assert!(
            (w.starts_with(&runs) || w.starts_with(lab.work.path().join("runs")))
                && w.ends_with("tmp"),
            "{w:?}"
        );
        assert!(!w.exists(), "{w:?} is left");
    }
    for u in r["units_run"].as_array().unwrap() {
        assert_eq!(u["gpu_card"], 1, "{u}");
    }

    // the lane names no card: the CPU, and no card is passed
    lane("none");
    assert_eq!(preflight("gpu-optional")["gpu"]["device"], "cpu");
    let (ok, r, err, execs) = run("gpu-optional", &[]);
    assert!(ok, "{err}");
    assert_eq!(r["device"], "cpu", "{r}");
    assert_eq!(execs.len(), 4, "{execs:?}");
    for e in &execs {
        assert!(!e.iter().any(|w| w == "--nv"), "{e:?}");
        assert!(
            !e.iter()
                .any(|w| w.starts_with("CUDA_VISIBLE_DEVICES")
                    || w.starts_with("NILS_GPU_MEMORY_GB")),
            "{e:?}"
        );
    }

    // a card smaller than a unit's need: the CPU, and the preflight says why
    lane("1");
    std::fs::write(&total, "2048").unwrap();
    let pre = preflight("gpu-optional");
    assert_eq!(pre["gpu"]["device"], "cpu", "{pre}");
    assert_eq!(
        pre["gpu"]["why"], "card 1 holds 2 GB, and a unit needs 4 GB of a card",
        "{pre}"
    );
    let (ok, r, err, execs) = run("gpu-optional", &[]);
    assert!(ok, "{err}");
    assert_eq!(r["device"], "cpu", "{r}");
    assert!(
        execs.iter().all(|e| !e.iter().any(|w| w == "--nv")),
        "{execs:?}"
    );
    // a required need on that card is refused, not left waiting
    lab.add_descriptor(
        "gpu-required",
        &stack_slow(
            "gpu-required",
            "{gpu: required, gpu-memory-gb: 4, cores: 1, memory-gb: 1}",
            "",
        ),
    );
    let (ok, _, err, execs) = run("gpu-required", &[]);
    assert!(!ok);
    assert!(
        err.contains("needs a GPU, and card 1 holds 2 GB, and a unit needs 4 GB of a card"),
        "{err}"
    );
    assert!(execs.is_empty(), "{execs:?}");
    let pre = preflight("gpu-required");
    assert!(
        pre["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b.as_str().unwrap().contains("card 1 holds 2 GB")),
        "{pre}"
    );

    // a card large enough whose room is the lane's own leases: the units
    // wait for one another and all run on it, whatever the grace
    std::fs::write(&total, "98304").unwrap();
    std::fs::write(&free, "6000").unwrap();
    let (ok, r, err, execs) = run("gpu-optional", &[]);
    assert!(ok, "{err}");
    assert_eq!(r["device"], "cuda:Stand-in Card", "{r}");
    assert_eq!(execs.len(), 4, "{execs:?}");
    assert!(
        execs.iter().all(|e| e.iter().any(|w| w == "--nv")),
        "{execs:?}"
    );

    // a card large enough but full, another tenant holding it: the whole
    // run waits the grace before its first unit, then runs on the CPU, its
    // recorded device the CPU's, and each unit's log and the pre-flight say
    // why; no unit runs on the card
    std::fs::write(&free, "1000").unwrap();
    let pre = preflight("gpu-optional");
    let why = pre["gpu"]["why"].as_str().unwrap_or_default();
    assert!(
        why.contains("card 1 has 1000 MiB free now") && why.contains("runs on the CPU"),
        "{pre}"
    );
    let (ok, r, err, execs) = run("gpu-optional", &[]);
    assert!(ok, "{err}");
    assert_eq!(r["device"], "cpu", "{r}");
    assert_eq!(execs.len(), 4, "{execs:?}");
    for e in &execs {
        assert!(!e.iter().any(|w| w == "--nv"), "{e:?}");
        assert!(
            !e.iter().any(|w| w.starts_with("NILS_GPU_MEMORY_GB")),
            "{e:?}"
        );
    }
    for u in r["units_run"].as_array().unwrap() {
        assert!(u["gpu_card"].is_null(), "{u}");
    }
    let run_id = r["id"].as_i64().unwrap();
    // its summary's needs and its audit say the CPU too
    assert!(
        r["summary"]["needs"].is_object() && r["summary"]["needs"]["gpu_memory_gb"].is_null(),
        "{r}"
    );
    assert_eq!(
        lab.count(&format!(
            "SELECT COUNT(*) FROM audit WHERE action = 'pipeline.run' AND scope LIKE '%\"run\":{run_id},%' AND details LIKE '%\"device\":\"cpu\"%'"
        )),
        1
    );
    let logs: Vec<String> = std::fs::read_dir(runs.join(run_id.to_string()).join("units"))
        .unwrap()
        .flatten()
        .filter_map(|u| std::fs::read_to_string(u.path().join("log.txt")).ok())
        .collect();
    assert_eq!(logs.len(), 4, "{logs:?}");
    for l in &logs {
        assert!(
            l.starts_with("nils: card 1: 1000 MiB free")
                && l.contains("another tenant or run holds the rest")
                && l.contains("the run runs on the CPU"),
            "{l}"
        );
    }

    // a run that must have the card, the card full of another tenant's: it
    // waits a bounded time, then fails and says why; it never waits forever
    let (ok, r, err, execs) = run("gpu-required", &[]);
    assert!(!ok, "{r}");
    assert!(execs.is_empty(), "{execs:?}");
    let why = format!("{err} {r}");
    assert!(
        why.contains("another tenant or run holds the rest")
            && why.contains("gives up on the card"),
        "{why}"
    );

    // no card on the machine: the CPU
    std::fs::write(&total, "98304").unwrap();
    std::fs::write(&smi, "#!/bin/sh\nexit 1\n").unwrap();
    let (ok, r, err, execs) = run("gpu-optional", &[]);
    assert!(ok, "{err}");
    assert_eq!(r["device"], "cpu", "{r}");
    assert!(
        execs.iter().all(|e| !e.iter().any(|w| w == "--nv")),
        "{execs:?}"
    );
}

/// Record 55 E5, after review: a pipeline that declares a slice cache is
/// given the files' identities and the cache's mount only on a run that
/// asks for the cache; a pass without it sees neither.
#[test]
fn the_cache_and_the_files_identities_only_for_a_run_that_asks() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-cache-ask");
    lab.add_descriptor(
        "cached",
        &format!(
            r#"name: cached
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/cached@sha256:{hex}"
inputs:
  - id: cache
    name: The slice cache
    type: String
    value-choices: ["/cache"]
    value-key: "[CACHE]"
    command-line-flag: --cache
    optional: true
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  units = []
  for s in m["stacks"]:
      u = s["unit"]; d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
      ident = "identity" in s or any("identity" in f for f in s.get("files", []))
      open(os.path.join(d, "out.txt"), "w").write("%s %s\n" % (ident, " ".join(sys.argv[3:])))
      units.append({{"unit_id": u, "status": "succeeded", "derivatives": [u + "/out.txt"]}})
  json.dump({{"schema_version": "1", "units": units}}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation] [CACHE]
x-nils:
  analysis-level: stack
  input: {{layout: stacks}}
  cache: {{inputs: [stand-in-planes:v1]}}
  outputs:
    - id: o
      kind: output
      path-template: "stack-{{stack}}/out.txt"
      media-type: text/plain
"#,
            hex = "f".repeat(64)
        ),
    );
    let calls = lab.bin.path().join("args.log");
    let mut seen = 0;
    for (asked, args) in [(false, vec![]), (true, vec!["--param", "cache=/cache"])] {
        let mut words = vec!["run", "cached", "--select", "selection:every@1", "--json"];
        words.extend(args);
        let r = lab.json(&words);
        assert_eq!(r["status"], "done", "{r}");
        let dir = lab
            .work
            .path()
            .join(format!("derivatives/cached/{}", r["id"]));
        let told: BTreeSet<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| std::fs::read_to_string(e.path().join("out.txt")).ok())
            .map(|s| s.trim().split(' ').next().unwrap_or_default().to_string())
            .collect();
        assert_eq!(
            told,
            BTreeSet::from([if asked { "True" } else { "False" }.to_string()])
        );
        let all: Vec<Vec<String>> = std::fs::read_to_string(&calls)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let new = &all[seen..];
        seen = all.len();
        assert!(!new.is_empty());
        for c in new {
            let mounted = c
                .windows(2)
                .any(|w| w[0] == "--volume" && w[1].contains(":/cache"));
            assert_eq!(mounted, asked, "{c:?}");
            // no apptainer, so no work folder
            assert!(!c.iter().any(|w| w == "--workdir"), "{c:?}");
        }
    }
}

/// Record 55 T24, after review: a unit that asks the lane's cores takes
/// those free at its start, at least one, so it never waits for the whole
/// lane while another run holds part of it; the container is told what it
/// took as NILS_CORES.
#[test]
fn a_lane_s_unit_takes_the_cores_free_at_its_start() {
    if !have("python3") {
        eprintln!("python3 is not installed; the stand-ins need it, so this test is skipped");
        return;
    }
    let lab = Lab::new("pipelines-lane-free");
    let t = lab.work.path().join("trace");
    let hold = lab.work.path().join("hold");
    std::fs::write(&hold, "").unwrap();
    lab.add_descriptor(
        "holder",
        &stack_slow("holder", "{cores: 2, memory-gb: 1}", ""),
    );
    lab.add_descriptor(
        "wide-slow",
        &stack_slow("wide-slow", "{cores: lane, memory-gb: 1}", ""),
    );
    lab.ok(
        &["pipeline", "lane", "--cores", "3", "--memory-gb", "100"],
        None,
    );
    // runs over the same stacks run one after another: two disjoint halves
    let s = stack_ids(&lab);
    select_stacks(&lab, "left", &s[..2]);
    select_stacks(&lab, "right", &s[2..]);
    let run = |name: &str, sel: &str| -> Vec<String> {
        vec![
            "run".into(),
            name.into(),
            "--select".into(),
            sel.into(),
            "--param".into(),
            "sleep=0".into(),
            "--json".into(),
        ]
    };
    let words = run("holder", "selection:left@1");
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let mut holder = lab.start(&t, &words, &[("SLOW_HOLD", &hold)]);
    lab.wait_count(
        "SELECT COUNT(*) FROM pipeline_unit WHERE state = 'running'",
        1,
        "the holder's first unit",
    );
    // 2 of the lane's 3 cores are held: each of the wide run's units takes
    // the 1 free, and the run ends while the holder still holds its 2
    let words = run("wide-slow", "selection:right@1");
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let (ok, out, err) = lab.traced(&t, &words);
    assert!(ok, "{err}");
    let r: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(r["status"], "done", "{r}");
    let starts: Vec<Vec<String>> = std::fs::read_to_string(&t)
        .unwrap()
        .lines()
        .map(|l| l.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .filter(|w| w[0] == "start")
        .collect();
    assert_eq!(starts[0][4], "2", "the holder: {starts:?}");
    let wide = &starts[1..];
    assert_eq!(
        wide.len(),
        r["units_run"].as_array().unwrap().len(),
        "{starts:?}"
    );
    assert!(wide.iter().all(|w| w[4] == "1"), "{starts:?}");
    std::fs::remove_file(&hold).unwrap();
    let (ok, _, err) = holder.finish(60);
    assert!(ok, "{err}");
}

/// Record 55 T24: a unit that asks every core of the lane (`cores: lane`)
/// is given the lane's cores: the lane counts that many, the container is
/// told them as NILS_CORES, and its threads parameter is set to them; a
/// run that asks for more threads than the lane has is refused.
#[test]
fn a_unit_that_asks_the_lane_s_cores_is_given_them() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-lane-cores");
    lab.add_descriptor(
        "wide",
        &format!(
            r#"name: wide
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/wide@sha256:{hex}"
inputs:
  - id: threads
    name: Threads
    type: Number
    integer: true
    minimum: 1
    maximum: 64
    value-key: "[THREADS]"
    optional: true
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  units = []
  for s in m["stacks"]:
      u = s["unit"]; d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
      open(os.path.join(d, "out.txt"), "w").write("%s %s\n" % (sys.argv[3], os.environ["NILS_CORES"]))
      units.append({{"unit_id": u, "status": "succeeded", "derivatives": [u + "/out.txt"]}})
  json.dump({{"schema_version": "1", "units": units}}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation] [THREADS]
x-nils:
  analysis-level: stack
  input: {{layout: stacks}}
  outputs:
    - id: o
      kind: output
      path-template: "stack-{{stack}}/out.txt"
      media-type: text/plain
  needs: {{cores: lane, memory-gb: 1, cores-input: threads}}
"#,
            hex = "e".repeat(64)
        ),
    );
    let told = |run: i64| -> BTreeSet<String> {
        let dir = lab.work.path().join(format!("derivatives/wide/{run}"));
        std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| std::fs::read_to_string(e.path().join("out.txt")).ok())
            .map(|s| s.trim().to_string())
            .collect()
    };
    for (cores, run) in [(2, 1), (1, 2)] {
        lab.ok(
            &[
                "pipeline",
                "lane",
                "--cores",
                &cores.to_string(),
                "--memory-gb",
                "4",
            ],
            None,
        );
        let pre = lab.json(&[
            "run",
            "wide",
            "--select",
            "selection:every@1",
            "--preflight",
            "--json",
        ]);
        assert_eq!(pre["needs"]["cores"], f64::from(cores), "{pre}");
        let r = lab.json(&["run", "wide", "--select", "selection:every@1", "--json"]);
        assert_eq!(r["status"], "done", "{r}");
        // the run records no threads of its own: each unit is told the
        // cores it took at its start, which its row keeps
        assert!(r["params"]["threads"].is_null(), "{r}");
        for u in r["units_run"].as_array().unwrap() {
            assert_eq!(u["cores"], cores, "{u}");
        }
        assert_eq!(
            told(run),
            BTreeSet::from([format!("{cores} {cores}")]),
            "the threads and NILS_CORES of every unit"
        );
    }
    // threads the caller sets win over the lane's cores, and the run
    // records what the container was given
    lab.ok(
        &["pipeline", "lane", "--cores", "4", "--memory-gb", "4"],
        None,
    );
    let r = lab.json(&[
        "run",
        "wide",
        "--select",
        "selection:every@1",
        "--param",
        "threads=2",
        "--json",
    ]);
    assert_eq!(r["status"], "done", "{r}");
    assert_eq!(r["params"]["threads"], 2, "{r}");
    assert_eq!(
        told(r["id"].as_i64().unwrap()),
        BTreeSet::from(["2 2".to_string()]),
        "the threads the caller set, and as many cores"
    );
    lab.ok(
        &["pipeline", "lane", "--cores", "1", "--memory-gb", "4"],
        None,
    );
    // more threads than the lane's one core: refused before anything runs
    let (ok, _, err) = lab.run(
        &[
            "run",
            "wide",
            "--select",
            "selection:every@1",
            "--param",
            "threads=2",
        ],
        None,
    );
    assert!(!ok);
    assert!(err.contains("above the 1 cores"), "{err}");
}

/// Record 55 A5: a release ships the descriptors of its model pipelines,
/// each naming the image that release built (`pipelines.tar.gz`, checked
/// by its SHA256SUMS), and `nils pipeline add --release <name>` takes one
/// from this engine's release, or `--release=<version>` from another.
#[test]
fn a_release_s_descriptor_is_added_by_name_and_checked_by_its_sums() {
    let lab = Lab::new("pipelines-release");
    let releases = TempDir::new("pipelines-release-channel");
    let version = env!("CARGO_PKG_VERSION");
    let image = format!("ghcr.io/kineuro/stack-echo@sha256:{}", "d".repeat(64));
    let misnamed = stack_echo(&image).replace("name: stack-echo", "name: other-echo");
    let tarball = {
        let src = releases.path().join("src");
        for (folder, text) in [
            ("stack-echo", stack_echo(&image)),
            ("named-wrong", misnamed),
        ] {
            let dir = src.join("pipelines").join("nils-echo").join(folder);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("nils.job.yml"), text).unwrap();
        }
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        tar.append_dir_all("pipelines", src.join("pipelines"))
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap()
    };
    let at = releases.path().join("download").join(format!("v{version}"));
    std::fs::create_dir_all(&at).unwrap();
    std::fs::write(at.join("pipelines.tar.gz"), &tarball).unwrap();
    std::fs::write(
        at.join("SHA256SUMS"),
        format!("{}  pipelines.tar.gz\n", sha256(&tarball)),
    )
    .unwrap();
    let channel = format!("file://{}", releases.path().display());
    let add = |args: &[&str]| -> (bool, String, String) {
        let mut c = lab.command(&lab.path);
        c.args(["pipeline", "add"]).args(args);
        c.env("NILS_RELEASES", &channel);
        let out = c.output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    };

    // by name, from this engine's own release
    let (ok, out, err) = add(&["--release", "stack-echo", "--json"]);
    assert!(ok, "{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["label"], "stack-echo@1", "{v}");
    assert_eq!(v["image"], image.as_str(), "{v}");
    assert_eq!(v["added"], true, "{v}");
    // the same descriptor from the release named, through --channel
    let (ok, out, err) = add(&[
        &format!("--release=v{version}"),
        "stack-echo",
        "--channel",
        &channel,
    ]);
    assert!(ok, "{err}");
    assert!(
        out.contains("the catalog already held this descriptor"),
        "{out}"
    );
    // a name the release does not ship, and one whose folder is not its name
    let (ok, _, err) = add(&["--release", "bodypart-embed"]);
    assert!(!ok);
    assert!(
        err.contains(&format!(
            "the release {version} ships no descriptor of bodypart-embed; it ships named-wrong, stack-echo"
        )),
        "{err}"
    );
    let (ok, _, err) = add(&["--release", "named-wrong"]);
    assert!(!ok);
    assert!(err.contains("names the pipeline other-echo"), "{err}");
    // a release that ships none, and a tarball that is not what its sums say
    let (ok, _, err) = add(&["--release=9.9.9", "stack-echo"]);
    assert!(!ok);
    assert!(
        err.contains("the release 9.9.9 ships no descriptors that can be read here"),
        "{err}"
    );
    std::fs::write(at.join("pipelines.tar.gz"), b"not what the sums say").unwrap();
    let (ok, _, err) = add(&["--release", "stack-echo"]);
    assert!(!ok);
    assert!(
        err.contains("failed their integrity check")
            && err.contains("does not match the release's checksum")
            && err.contains("nothing was added"),
        "{err}"
    );
    // no advice to take a descriptor from elsewhere
    assert!(!err.contains("nils pipeline add <nils.job.yml>"), "{err}");
    // --channel speaks of a release only
    let (ok, _, err) = add(&["--channel", &channel, "x.yml"]);
    assert!(!ok);
    assert!(err.contains("--release"), "{err}");
    assert_eq!(
        lab.count("SELECT COUNT(*) FROM pipeline WHERE name = 'stack-echo'"),
        1
    );
}

#[test]
fn a_secret_is_mounted_for_its_run_alone_and_found_nowhere_after() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-lane-secret");
    const TOKEN: &str = "NILS-PLANTED-SECRET-7f3a9c1e2b";
    const SECOND: &str = "Xk2vQ9pLm4sT8wZ1";
    let secret_dir = TempDir::new("pipelines-secret-home");
    let licence = secret_dir.file("license.txt", format!("{TOKEN}\n{SECOND}\n").as_bytes());
    let leak = format!(
        r#"name: leak
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/leak@sha256:{hex}"
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  lic = open(os.environ["FS_LICENSE"]).read()
  print("the licence reads: " + lic)
  print("a line of it: " + lic.splitlines()[1], file=sys.stderr)
  s = m["stacks"][0]; u = s["unit"]; d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
  open(os.path.join(d, "out.txt"), "w").write("stack %d\n" % s["stack_id"])
  open(os.path.join(d, "copy.txt"), "w").write(lic)
  json.dump({{"schema_version": "1", "units": [{{"unit_id": u, "status": "succeeded", "derivatives": [u + "/out.txt", u + "/copy.txt"], "metrics": {{"licence": lic.strip()}}}}]}}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation]
x-nils:
  analysis-level: stack
  input: {{layout: stacks}}
  units: apart
  secrets:
    - id: freesurfer_license
      env: FS_LICENSE
  outputs:
    - id: out
      kind: output
      path-template: "stack-{{stack}}/*.txt"
      media-type: text/plain
"#,
        hex = "d".repeat(64)
    );
    lab.add_descriptor("leak", &leak);
    // not set: the run is refused before anything runs, and says the cure
    let (ok, _, err) = lab.run(&["run", "leak", "--select", "selection:every@1"], None);
    assert!(!ok);
    assert!(
        err.contains("nils pipeline secret set freesurfer_license"),
        "{err}"
    );
    lab.ok(
        &[
            "pipeline",
            "secret",
            "set",
            "freesurfer_license",
            "--file",
            licence.to_str().unwrap(),
        ],
        None,
    );
    let listed: Value =
        serde_json::from_str(&lab.ok(&["pipeline", "secret", "list", "--json"], None)).unwrap();
    assert_eq!(
        listed,
        json!([{"id": "freesurfer_license", "readable": true}])
    );
    let (ok, out, err) = lab.run(
        &["run", "leak", "--select", "selection:every@1", "--json"],
        None,
    );
    assert!(ok, "{err}");
    let run: Value = serde_json::from_str(&out).unwrap();
    // each copy was removed and refused; the clean file of each unit stands
    assert_eq!(run["status"], "partial", "{run}");
    assert_eq!(run["derivatives"].as_array().unwrap().len(), 4, "{run}");
    assert_eq!(run["summary"]["secrets"], json!(["freesurfer_license"]));
    let refused = run["summary"]["refused_files"].as_array().unwrap();
    assert_eq!(
        refused
            .iter()
            .filter(|r| r["why"]
                .as_str()
                .unwrap_or("")
                .contains("held a secret input"))
            .count(),
        4,
        "{run}"
    );
    // mounted read-only for this pipeline's containers
    let mount = format!("{}:/secrets/freesurfer_license:ro", licence.display());
    let runs = lab.podman_runs();
    assert_eq!(runs.len(), 4);
    assert!(runs.iter().all(|w| pair(w, "--volume", &mount)), "{runs:?}");
    assert!(
        runs.iter()
            .all(|w| pair(w, "--env", "FS_LICENSE=/secrets/freesurfer_license"))
    );
    // and never for a pipeline that does not declare it
    lab.add_descriptor(
        "stack-echo",
        &stack_echo(&format!("example.org/stack-echo@sha256:{}", "a".repeat(64))),
    );
    lab.ok(
        &["run", "stack-echo", "--select", "selection:every@1"],
        None,
    );
    let runs = lab.podman_runs();
    assert!(
        !runs[4].iter().any(|w| w.contains("secrets")),
        "{:?}",
        runs[4]
    );
    // the logs say where it was, never what
    let log =
        std::fs::read_to_string(lab.work.path().join("runs/1/units/stack-1/log.txt")).unwrap();
    assert!(log.contains("[secret freesurfer_license]"), "{log}");

    // nothing anywhere holds a byte of it: every file the working place and
    // the registry hold, and what the engine printed
    let mut files = Vec::new();
    let mut stack = vec![lab.work.path().to_path_buf(), lab.home.path().to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let kind = e.file_type().unwrap();
            if kind.is_dir() {
                stack.push(e.path());
            } else if kind.is_file() {
                files.push(e.path());
            }
        }
    }
    assert!(files.len() > 20, "{}", files.len());
    for f in &files {
        let bytes = std::fs::read(f).unwrap();
        for needle in [TOKEN, SECOND] {
            assert!(
                !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
                "{} holds the secret",
                f.display()
            );
        }
    }
    for text in [&out, &err] {
        assert!(!text.contains(TOKEN) && !text.contains(SECOND));
    }
    // the rows say so too, read through the store
    let mut store = lab.store();
    for (table, cols) in [
        ("pipeline_run", "summary || COALESCE(error, '') || params"),
        ("pipeline_unit", "COALESCE(outcome, '')"),
        ("review_item", "*"),
        (
            "job",
            "COALESCE(args, '') || COALESCE(result, '') || COALESCE(progress, '') || COALESCE(error, '')",
        ),
        ("audit", "*"),
    ] {
        let sql = if cols == "*" {
            format!("SELECT * FROM {table}")
        } else {
            format!("SELECT {cols} FROM {table}")
        };
        let rows = store.query(&sql, &[]).unwrap();
        for r in rows {
            for cell in &r.0 {
                if let nils_registry::store::Cell::Text(t) = cell {
                    assert!(!t.contains(TOKEN) && !t.contains(SECOND), "{table}: {t}");
                }
            }
        }
    }
}

/// Wave 7b (P3, after review): a secret the descriptor declares `sweep:
/// false` is a site file, such as a calibration pair, whose contents the
/// outputs may echo. It is mounted and named as any secret, and nothing a
/// container leaves is swept for it, while a secret without the flag is
/// swept as before.
#[test]
fn a_site_file_declared_sweep_false_is_kept_where_the_outputs_echo_it() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-secret-site-file");
    const TOKEN: &str = "NILS-PLANTED-SECRET-5w33p-f4ls3";
    const DIGEST: &str = "\"fusion_digest\": \"sha256:7b3c9e1a5d2f\"";
    let dir = TempDir::new("pipelines-secret-site-file-home");
    let licence = dir.file("license.txt", format!("{TOKEN}\n").as_bytes());
    let pair_file = dir.file(
        "pair.json",
        format!("{{\"site\": \"cohort-x Maker\", \"a\": 1.0, \"b\": 0.0,\n  {DIGEST}}}\n")
            .as_bytes(),
    );
    let leak = format!(
        r#"name: echo-site-file
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/echo-site-file@sha256:{hex}"
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  lic = open(os.environ["FS_LICENSE"]).read()
  cal = open(os.environ["NILS_PC_CALIBRATION"]).read()
  s = m["stacks"][0]; u = s["unit"]; d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
  open(os.path.join(d, "table.txt"), "w").write("stack %d\n" % s["stack_id"] + cal.splitlines()[1] + "\n")
  open(os.path.join(d, "copy.txt"), "w").write(lic)
  json.dump({{"schema_version": "1", "units": [{{"unit_id": u, "status": "succeeded", "derivatives": [u + "/table.txt", u + "/copy.txt"]}}]}}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation]
x-nils:
  analysis-level: stack
  input: {{layout: stacks}}
  units: apart
  secrets:
    - id: freesurfer_license
      env: FS_LICENSE
    - id: post_contrast_calibration
      env: NILS_PC_CALIBRATION
      optional: true
      sweep: false
  outputs:
    - id: out
      kind: output
      path-template: "stack-{{stack}}/*.txt"
      media-type: text/plain
"#,
        hex = "f".repeat(64)
    );
    lab.add_descriptor("echo-site-file", &leak);
    for (id, file) in [
        ("freesurfer_license", &licence),
        ("post_contrast_calibration", &pair_file),
    ] {
        lab.ok(
            &[
                "pipeline",
                "secret",
                "set",
                id,
                "--file",
                file.to_str().unwrap(),
            ],
            None,
        );
    }
    let (ok, out, err) = lab.run(
        &[
            "run",
            "echo-site-file",
            "--select",
            "selection:every@1",
            "--json",
        ],
        None,
    );
    assert!(ok, "{err}");
    let run: Value = serde_json::from_str(&out).unwrap();
    // both were mounted and named
    let runs = lab.podman_runs();
    assert_eq!(runs.len(), 4);
    let mount = format!(
        "{}:/secrets/post_contrast_calibration:ro",
        pair_file.display()
    );
    assert!(runs.iter().all(|w| pair(w, "--volume", &mount)), "{runs:?}");
    assert!(runs.iter().all(|w| pair(
        w,
        "--env",
        "NILS_PC_CALIBRATION=/secrets/post_contrast_calibration"
    )));
    // the licence's copies were swept; the tables, which echo a line of the
    // site file, stand
    assert_eq!(run["status"], "partial", "{run}");
    assert_eq!(
        run["summary"]["secrets"],
        json!(["freesurfer_license", "post_contrast_calibration"])
    );
    let refused = run["summary"]["refused_files"].as_array().unwrap();
    assert_eq!(
        refused
            .iter()
            .filter(|r| r["why"]
                .as_str()
                .unwrap_or("")
                .contains("held a secret input"))
            .count(),
        4,
        "{run}"
    );
    assert!(
        refused
            .iter()
            .all(|r| r["file"].as_str().unwrap().ends_with("copy.txt")),
        "{run}"
    );
    assert_eq!(run["derivatives"].as_array().unwrap().len(), 4, "{run}");
    // on disk: four tables, each still holding the site file's line, and no
    // copy of the licence anywhere under the working place
    let mut tables = 0;
    let mut stack = vec![lab.work.path().to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let kind = e.file_type().unwrap();
            if kind.is_dir() {
                stack.push(e.path());
            } else if kind.is_file() {
                let name = e.file_name();
                assert_ne!(name, "copy.txt", "{}", e.path().display());
                let bytes = std::fs::read(e.path()).unwrap();
                assert!(
                    !bytes.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()),
                    "{} holds the licence",
                    e.path().display()
                );
                if name == "table.txt" {
                    tables += 1;
                    assert!(String::from_utf8_lossy(&bytes).contains(DIGEST));
                }
            }
        }
    }
    assert_eq!(tables, 4);
}

/// Record 49 R3, after review: a run cancelled while its units hold the
/// secret in their logs and outputs leaves none of it behind; the units in
/// flight are swept as the ones that ended are.
#[test]
fn a_cancelled_run_leaves_no_secret_behind() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-secret-cancel");
    const TOKEN: &str = "NILS-PLANTED-SECRET-c4nc3l-9d2e";
    let secret_dir = TempDir::new("pipelines-secret-cancel-home");
    let licence = secret_dir.file("license.txt", format!("{TOKEN}\n").as_bytes());
    let leak = format!(
        r#"name: leak-slow
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/leak-slow@sha256:{hex}"
command-line: |
  python3 -c '
  import json, os, sys, time
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  lic = open(os.environ["FS_LICENSE"]).read()
  print("the licence reads: " + lic, flush=True)
  s = m["stacks"][0]; u = s["unit"]; d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
  open(os.path.join(d, "copy.txt"), "w").write(lic)
  with open(os.environ["LANE_TRACE"], "a") as f:
      f.write("start %.6f %s - 1\n" % (time.time(), u))
  time.sleep(60)
  ' [Manifest] [OutputLocation]
x-nils:
  analysis-level: stack
  input: {{layout: stacks}}
  units: apart
  secrets:
    - id: freesurfer_license
      env: FS_LICENSE
  outputs:
    - id: out
      kind: output
      path-template: "stack-{{stack}}/*.txt"
      media-type: text/plain
  needs: {{cores: 1, memory-gb: 1}}
"#,
        hex = "e".repeat(64)
    );
    lab.add_descriptor("leak-slow", &leak);
    lab.ok(
        &[
            "pipeline",
            "secret",
            "set",
            "freesurfer_license",
            "--file",
            licence.to_str().unwrap(),
        ],
        None,
    );
    lab.ok(&["pipeline", "lane", "--cores", "2"], None);
    let t = lab.work.path().join("trace");
    let child = lab
        .command(&lab.path)
        .args(["run", "leak-slow", "--select", "selection:every@1"])
        .env("LANE_TRACE", &t)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    while trace(&t).len() < 2 {
        assert!(started.elapsed().as_secs() < 60, "{:?}", trace(&t));
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let job = lab.count("SELECT job_id FROM pipeline_run WHERE id = 1");
    lab.ok(&["jobs", "cancel", &job.to_string()], None);
    let _ = child.wait_with_output().unwrap();
    let mut stack = vec![lab.work.path().to_path_buf()];
    let mut seen = 0;
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let kind = e.file_type().unwrap();
            if kind.is_dir() {
                stack.push(e.path());
            } else if kind.is_file() && e.file_name() != "trace" {
                seen += 1;
                let bytes = std::fs::read(e.path()).unwrap();
                assert!(
                    !bytes.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()),
                    "{} holds the secret",
                    e.path().display()
                );
            }
        }
    }
    assert!(seen > 3, "{seen}");
}

/// Record 49 A1: a person's cancel stops the units in flight and closes the
/// run as cancelled, with the units it finished kept; `nils run --resume`
/// goes on from there. A unit whose container ended before the cancel was
/// heard is one it finished, taken in and kept, never stopped and run
/// again (E1, 2026-10-30: under load a unit that ended in the turn the
/// cancel was heard went back to the queue, and the resume ran it twice).
#[test]
fn a_cancelled_run_keeps_its_units_and_goes_on() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-lane-cancel");
    lab.add_descriptor("slow", &stack_slow("slow", "{cores: 1, memory-gb: 1}", ""));
    lab.ok(&["pipeline", "lane", "--cores", "1"], None);
    let t = lab.work.path().join("trace");
    // each unit waits at a gate of its own, and every gate is opened at the
    // end, so nothing the run started outlives the test
    let gate = lab.work.path().join("gate");
    let gate_of = |unit: &str| PathBuf::from(format!("{}-{unit}", gate.display()));
    let pid_of = |unit: &str| PathBuf::from(format!("{}.pid", gate_of(unit).display()));
    struct Open(PathBuf);
    impl Drop for Open {
        fn drop(&mut self) {
            let dir = self.0.parent().unwrap();
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some(g) = name.strip_suffix(".pid").filter(|n| n.starts_with("gate-")) {
                    let _ = std::fs::write(dir.join(g), "");
                }
            }
        }
    }
    let _open = Open(gate.clone());
    let child = lab
        .command(&lab.path)
        .args([
            "run",
            "slow",
            "--select",
            "selection:every@1",
            "--param",
            "sleep=1.5",
        ])
        .env("LANE_TRACE", &t)
        .env("SLOW_GATE", &gate)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let begun = |n: usize| -> Vec<String> {
        let started = std::time::Instant::now();
        loop {
            let b: Vec<String> = trace(&t)
                .into_iter()
                .filter(|e| e.0 == "start")
                .map(|e| e.2)
                .collect();
            if b.len() >= n && b.iter().take(n).all(|u| pid_of(u).exists()) {
                return b;
            }
            assert!(started.elapsed().as_secs() < 60, "{b:?}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    // the first unit is let through and ends; the second waits at its gate
    let first = begun(1)[0].clone();
    std::fs::write(gate_of(&first), "").unwrap();
    let second = begun(2)[1].clone();
    assert_eq!(
        lab.count("SELECT COUNT(*) FROM pipeline_unit WHERE state = 'over'"),
        1
    );
    // the registry is held while the second unit ends (a SQLite writer's
    // lock, which the run waits for up to five seconds), so the run's next
    // beat hears the cancel before it takes in a container that ended
    let job = lab.count("SELECT job_id FROM pipeline_run WHERE id = 1");
    let mut holder = lab.store();
    holder.begin().unwrap();
    // the run's child that holds the second unit: the stand-in podman
    let container = child_of(child.id(), read_pid(&pid_of(&second)))
        .expect("the second unit runs under the run");
    std::fs::write(gate_of(&second), "").unwrap();
    let started = std::time::Instant::now();
    // ended: the unit wrote its results and its container is a zombie the
    // run has not reaped yet (or gone)
    while trace(&t).iter().filter(|e| e.0 == "end").count() < 2
        || proc_stat(container).is_some_and(|(state, _)| state != 'Z')
    {
        assert!(started.elapsed().as_secs() < 4, "{:?}", trace(&t));
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    nils_registry::job::request_cancel(&mut holder, job).unwrap();
    holder.commit().unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("nils run --resume 1"), "{err}");
    let run: Value =
        serde_json::from_str(&lab.ok(&["pipeline", "runs", "1", "--json"], None)).unwrap();
    assert_eq!(run["status"], "cancelled", "{run}");
    // both units that ended are kept: the one taken in before the cancel
    // and the one whose container ended before the cancel was heard
    assert_eq!(run["unit_states"]["over"], 2, "{run}");
    assert!(
        run["unit_states"].get("running").is_none(),
        "none left in flight: {run}"
    );
    // taken up again by hand: the rest run, and nothing twice
    let (ok, out, err) = lab.traced(&t, &["run", "--resume", "1", "--json"]);
    assert!(ok, "{err}");
    let run: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["summary"]["units"]["succeeded"], 4, "{run}");
    assert_eq!(lab.count("SELECT COUNT(DISTINCT path) FROM derivative"), 4);
    assert_eq!(lab.count("SELECT COUNT(*) FROM derivative"), 4);
    let ends = trace(&t).iter().filter(|e| e.0 == "end").count();
    assert_eq!(ends, 4, "{:?}", trace(&t));
}

/// The pid a gated unit wrote at its gate.
fn read_pid(path: &Path) -> u32 {
    std::fs::read_to_string(path)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// A process's state letter and its parent, as `/proc` holds them; none
/// once it is gone.
fn proc_stat(pid: u32) -> Option<(char, u32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = stat.rsplit_once(") ")?;
    let mut words = rest.split(' ');
    let state = words.next()?.chars().next()?;
    let parent = words.next()?.parse().ok()?;
    Some((state, parent))
}

/// The child of `parent` that `pid` runs under (or is).
fn child_of(parent: u32, mut pid: u32) -> Option<u32> {
    loop {
        let (_, up) = proc_stat(pid)?;
        if up == parent {
            return Some(pid);
        }
        if up <= 1 {
            return None;
        }
        pid = up;
    }
}

/// 2026-10-17: a handle runs in parts (`--handle H --chunk N`), as the
/// arrival score and a step's door queue a large one: a part stopped stops
/// the parts after it and says so; its run taken up again (`--resume`)
/// ends and goes on with the parts after it that no run holds yet, each a
/// run of its own over its own handle, every stack once. A handle that
/// fits one part runs as it is. A new run whose folder holds another
/// run's files (a registry made again numbers its runs from 1) moves them
/// aside whole and says so; a run taken up again keeps its own.
#[test]
fn a_handle_runs_in_parts_and_a_part_taken_up_again_goes_on_with_the_rest() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-handle-parts");
    lab.add_descriptor("slow", &stack_slow("slow", "{cores: 1, memory-gb: 1}", ""));
    lab.ok(
        &["pipeline", "lane", "--cores", "1", "--memory-gb", "100"],
        None,
    );
    let packs = packs();
    let every = json!({"ast_version": 1, "sets": {"every": {"grain": "stack"}}, "out": {"set": "every", "level": "record"}});
    let file = ask_file(&lab, "every-stack", &every);
    let answer = lab.json(&[
        "ask",
        "run",
        "--file",
        &file,
        "--pack-dir",
        packs.to_str().unwrap(),
        "--json",
    ]);
    let handle = answer["handle"].as_i64().unwrap();
    let all: BTreeSet<i64> = lab
        .store()
        .query("SELECT id FROM stack", &[])
        .unwrap()
        .iter()
        .map(|r| r.int(0).unwrap())
        .collect();
    assert_eq!(all.len(), 4);
    // each unit waits at a gate of its own: the first is let through, the
    // second waits at its gate until its run is cancelled
    let t = lab.work.path().join("trace");
    let gate = lab.work.path().join("gate");
    let gate_of = |unit: &str| PathBuf::from(format!("{}-{unit}", gate.display()));
    // whatever happens, every gate is opened at the end, so nothing the
    // run started outlives the test
    struct Open(PathBuf);
    impl Drop for Open {
        fn drop(&mut self) {
            let dir = self.0.parent().unwrap();
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some(g) = name.strip_suffix(".pid").filter(|n| n.starts_with("gate-")) {
                    let _ = std::fs::write(dir.join(g), "");
                }
            }
        }
    }
    let _open = Open(gate.clone());
    // an older registry's runs 1 and 2 left their folders in the working
    // place
    let folders = lab.work.path().join("runs");
    for old in ["1", "2"] {
        std::fs::create_dir_all(folders.join(old).join("input")).unwrap();
        std::fs::write(
            folders.join(old).join("image.log"),
            format!("an older registry's run {old}"),
        )
        .unwrap();
        std::fs::write(folders.join(old).join("input/old.txt"), "old").unwrap();
    }
    // Wave 7b: and its run 1's output folder, under the output place
    let outputs = lab.work.path().join("derivatives/slow");
    std::fs::create_dir_all(outputs.join("1")).unwrap();
    std::fs::write(outputs.join("1/old.out"), "an older registry's output").unwrap();
    let aside = |id: &str| -> Vec<PathBuf> {
        std::fs::read_dir(&folders)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{id}.before-"))
            })
            .map(|e| e.path())
            .collect()
    };
    let child = lab
        .command(&lab.path)
        .args([
            "run",
            "slow",
            "--handle",
            &handle.to_string(),
            "--chunk",
            "2",
            "--param",
            "sleep=0",
        ])
        .env("LANE_TRACE", &t)
        .env("SLOW_GATE", &gate)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    let first = loop {
        let begun: Vec<String> = trace(&t)
            .into_iter()
            .filter(|e| e.0 == "start")
            .map(|e| e.2)
            .collect();
        if let Some(first) = begun.first() {
            std::fs::write(gate_of(first), "").unwrap();
        }
        let over = lab.count("SELECT COUNT(*) FROM pipeline_unit WHERE state = 'over'");
        let waiting = begun
            .get(1)
            .is_some_and(|u| PathBuf::from(format!("{}.pid", gate_of(u).display())).exists());
        if over == 1 && waiting {
            break begun[0].clone();
        }
        assert!(
            started.elapsed().as_secs() < 60,
            "the first part never got half way: {begun:?}, {over} over"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let job = lab.count("SELECT job_id FROM pipeline_run WHERE id = 1");
    lab.ok(&["jobs", "cancel", &job.to_string()], None);
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!(
            "handle {handle}: 4 stack(s) in 2 parts of at most 2"
        )),
        "{err}"
    );
    assert!(err.contains("(part 1 of 2, handle "), "{err}");
    assert!(
        err.contains("nils run --resume 1 takes this part up again and goes on with them"),
        "{err}"
    );
    assert_eq!(lab.count("SELECT COUNT(*) FROM pipeline_run"), 1, "{err}");
    // the new run 1 moved the older run 1's folder aside, whole, and said
    // so, on its own words and in its first container's log
    let moved = aside("1");
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert_eq!(
        std::fs::read_to_string(moved[0].join("image.log")).unwrap(),
        "an older registry's run 1"
    );
    assert!(moved[0].join("input/old.txt").is_file());
    assert!(!folders.join("1/image.log").exists());
    assert!(!folders.join("1/input/old.txt").exists());
    assert!(
        err.contains("nils: run 1: this run's folder") && err.contains("moved to"),
        "{err}"
    );
    // the output folder the older run 1 left is moved aside the same way
    let out_aside: Vec<PathBuf> = std::fs::read_dir(&outputs)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("1.before-"))
        .map(|e| e.path())
        .collect();
    assert_eq!(out_aside.len(), 1, "{out_aside:?}");
    assert_eq!(
        std::fs::read_to_string(out_aside[0].join("old.out")).unwrap(),
        "an older registry's output"
    );
    assert!(!outputs.join("1/old.out").exists());
    assert!(
        err.contains("derivatives/slow/1 held another run's files"),
        "{err}"
    );
    let log =
        std::fs::read_to_string(folders.join("1/units").join(&first).join("log.txt")).unwrap();
    assert!(
        log.starts_with("nils: this run's folder") && log.contains(".before-"),
        "{log}"
    );
    // the job of the part records every part, so its run taken up again
    // finds those after it
    let args: Value = serde_json::from_str(
        lab.store()
            .query(&format!("SELECT args FROM job WHERE id = {job}"), &[])
            .unwrap()[0]
            .text(0)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(args["part"]["part"], 1, "{args}");
    assert_eq!(args["part"]["of"], 2, "{args}");
    let handles: Vec<i64> = args["part"]["handles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h.as_i64().unwrap())
        .collect();
    assert_eq!(handles.len(), 2, "{args}");
    assert!(!handles.contains(&handle), "{args}");
    // taken up again with every gate open: the part ends, and the part
    // after it runs as a run of its own over its own handle
    let (ok, _, err) = lab.run(&["run", "--resume", "1"], None);
    assert!(ok, "{err}");
    assert!(
        err.contains(&format!(
            "run 1 was part 1 of 2: the parts after it go on, handles {}",
            handles[1]
        )),
        "{err}"
    );
    let runs = lab.json(&["pipeline", "runs", "--json"]);
    let runs = runs.as_array().unwrap();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(runs.iter().all(|r| r["status"] == "done"), "{runs:?}");
    assert_eq!(
        lab.count("SELECT handle_id FROM pipeline_run WHERE id = 2"),
        handles[1]
    );
    let mut seen = BTreeSet::new();
    for run in [1, 2] {
        for s in run_stacks_apart(&lab, run) {
            assert!(seen.insert(s), "stack {s} ran twice");
        }
    }
    assert_eq!(seen, all);
    assert_eq!(lab.count("SELECT COUNT(*) FROM derivative"), 4);
    // taken up again, run 1 went on in its own folder; the part after it, a
    // new run, moved the older run 2's folder aside
    assert_eq!(aside("1").len(), 1);
    assert_eq!(aside("2").len(), 1);
    assert!(!folders.join("2/input/old.txt").exists());
    // taken up again, nothing is left: the part after it is run 2 now
    let (ok, _, err) = lab.run(&["run", "--resume", "1"], None);
    assert!(!ok);
    assert!(err.contains("nothing is left to run"), "{err}");
    // a handle that fits one part runs as it is
    let (ok, _, err) = lab.run(
        &[
            "run",
            "slow",
            "--handle",
            &handle.to_string(),
            "--chunk",
            "4",
            "--param",
            "sleep=0",
        ],
        None,
    );
    assert!(ok, "{err}");
    assert_eq!(
        lab.count("SELECT handle_id FROM pipeline_run WHERE id = 3"),
        handle
    );
}

/// The stacks a run's units were given, where they ran apart.
fn run_stacks_apart(lab: &Lab, run: i64) -> BTreeSet<i64> {
    let units = lab
        .work
        .path()
        .join("runs")
        .join(run.to_string())
        .join("units");
    let mut out = BTreeSet::new();
    for e in std::fs::read_dir(&units).unwrap().flatten() {
        let doc = stacks_json(lab, run, Some(&e.file_name().to_string_lossy()));
        for s in doc["stacks"].as_array().unwrap() {
            out.insert(s["stack_id"].as_i64().unwrap());
        }
    }
    out
}

/// Record 49 A3: a pipeline of the stacks layout that writes one table a
/// stack, a volume and a site, and reports an SNR among its metrics, one
/// stack's (`low`) under the declared check.
const VOLUMES: &str = r#"name: volumes
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/volumes@sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
inputs:
  - id: low
    name: The stack whose SNR is low
    type: Number
    value-key: "[LOW]"
    default-value: 0
    integer: true
  - id: scale
    name: What each volume is multiplied by
    type: Number
    value-key: "[SCALE]"
    default-value: 1000
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]; low = int(sys.argv[3]); scale = float(sys.argv[4])
  units = []
  for s in m["stacks"]:
      u = s["unit"]; d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
      open(os.path.join(d, "volumes.csv"), "w").write("Brain Volume,Site\n%s,lab\n" % (scale * s["stack_id"]))
      snr = 3.5 if s["stack_id"] == low else 20
      units.append({"unit_id": u, "status": "succeeded", "derivatives": [u + "/volumes.csv"], "metrics": {"snr": snr}})
  json.dump({"schema_version": "1", "units": units}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation] [LOW] [SCALE]
x-nils:
  analysis-level: stack
  input: {layout: stacks}
  outputs:
    - id: volumes
      kind: table
      path-template: "stack-{stack}/volumes.csv"
      columns:
        - {name: brain_volume, unit: mm3}
        - {name: site, type: text}
  qc: ["snr >= 8", "brain_volume <= 100000000"]
  needs: {unit-minutes: 1}
"#;

/// The rows of an exported handle, each a map from its header, the columns
/// the document asked for under their paths.
fn exported(lab: &Lab, handle: &Value) -> Vec<std::collections::BTreeMap<String, String>> {
    let csv = lab.work.path().join(format!("handle-{handle}.csv"));
    lab.ok(
        &[
            "ask",
            "handles",
            "export",
            "--handle",
            &handle.to_string(),
            "--out",
            csv.to_str().unwrap(),
        ],
        None,
    );
    let text = std::fs::read_to_string(&csv).unwrap();
    let mut lines = text.lines();
    let header: Vec<String> = lines
        .next()
        .unwrap_or_default()
        .split(',')
        .map(|c| c.trim_matches('"').to_string())
        .collect();
    lines
        .map(|l| {
            header
                .iter()
                .cloned()
                .zip(l.split(',').map(|c| c.trim_matches('"').to_string()))
                .collect()
        })
        .collect()
}

/// A row's value under a column whose header is, or ends with, `name`.
fn cell<'a>(row: &'a std::collections::BTreeMap<String, String>, name: &str) -> &'a str {
    row.iter()
        .find(|(h, _)| *h == name || h.ends_with(&format!(".{name}")) || h.ends_with(name))
        .map(|(_, v)| v.as_str())
        .unwrap_or_else(|| panic!("no column {name} in {row:?}"))
}

fn ask_file(lab: &Lab, name: &str, doc: &Value) -> String {
    let f = lab.work.path().join(format!("{name}.json"));
    std::fs::write(&f, doc.to_string()).unwrap();
    f.to_str().unwrap().to_string()
}

/// Record 49 A3's proof, the first half: a run's table is answered in the
/// ask, each value traced to its run, per scan at detail quasi and as a
/// total below it; a planted breach of a declared check raises its
/// `pipeline:qc` item, which names the metric and the value.
#[test]
fn a_run_s_table_answers_in_the_ask_and_a_planted_breach_raises_its_item() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-numbers");
    lab.add_descriptor("volumes", VOLUMES);
    let mut store = lab.store();
    let stack_t = store.qualified("stack");
    let stacks: Vec<i64> = store
        .query(&format!("SELECT id FROM {stack_t} ORDER BY id"), &[])
        .unwrap()
        .iter()
        .map(|r| r.int(0).unwrap())
        .collect();
    assert_eq!(stacks.len(), 4);
    let low = stacks[0];
    let v = lab.json(&[
        "run",
        "volumes",
        "--select",
        "selection:every@1",
        "--param",
        &format!("low={low}"),
        "--json",
    ]);
    // a breach is not a failure: the run is done, the unit's item raised
    assert_eq!(v["status"], "done", "{v}");
    let numbers = &v["summary"]["numbers"];
    assert_eq!(numbers["tables"]["files"], 4, "{v}");
    assert_eq!(numbers["tables"]["rows"], 4, "{v}");
    // a volume and a site a stack, and the SNR a check read from results
    assert_eq!(numbers["measures"], 12, "{v}");
    assert_eq!(numbers["checks"]["declared"], 2, "{v}");
    assert_eq!(numbers["checks"]["breaches"], 1, "{v}");
    assert_eq!(numbers["checks"]["unchecked"], 0, "{v}");
    let run = v["id"].as_i64().unwrap();
    let rows = lab.json(&["derivative", "list", "--run", &run.to_string(), "--json"]);
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .all(|d| d["kind"] == "table"),
        "{rows}"
    );
    let mut store = lab.store();
    let items = store
        .query(
            "SELECT evidence FROM review_item WHERE kind = 'pipeline:qc' AND status = 'open'",
            &[],
        )
        .unwrap();
    assert_eq!(items.len(), 1, "one planted breach, one item");
    let evidence: Value = serde_json::from_str(items[0].text(0).unwrap()).unwrap();
    assert_eq!(evidence["status"], "breach", "{evidence}");
    assert_eq!(
        evidence["error"], "snr is 3.5, and the check is snr >= 8",
        "{evidence}"
    );
    assert_eq!(
        evidence["metrics"]["breaches"][0]["value"], 3.5,
        "{evidence}"
    );
    drop(store);

    // record 49 R4, after the assistant's review: below detail quasi every
    // door that shows the run says its checks as counts by check, a count
    // of fewer than 5 scans withheld, and no unit, value or tool's words
    let server = Server::start(&lab);
    let unit = format!("stack-{low}");
    let (status, full) = server.call("GET", &format!("/api/pipeline-runs/{run}"), None, OPERATOR);
    assert_eq!(status, 200, "{full}");
    assert_eq!(
        full["summary"]["breaches"][0]["unit"],
        unit.as_str(),
        "{full}"
    );
    assert_eq!(full["summary"]["breaches"][0]["breaches"][0]["value"], 3.5);
    let quiet = |doc: &Value| {
        let text = doc.to_string();
        assert!(!text.contains(&unit), "{unit} below quasi: {text}");
        assert!(!text.contains("3.5"), "a value below quasi: {text}");
        assert!(
            !text.contains("the check is"),
            "a breach's words below quasi: {text}"
        );
    };
    for token in [PLAIN, PLAIN_REVIEW] {
        let (status, doc) = server.call("GET", &format!("/api/pipeline-runs/{run}"), None, token);
        assert_eq!(status, 200, "{doc}");
        quiet(&doc);
        let s = &doc["summary"];
        assert_eq!(s["detail"], "totals", "{doc}");
        assert_eq!(s["breaches"], json!([]), "{doc}");
        assert_eq!(
            s["breaches_by_check"],
            json!([{"check": "snr >= 8", "metric": "snr", "units": null, "withheld": true}]),
            "one breach stands for one scan: {doc}"
        );
        assert!(s["numbers"]["checks"]["breaches"].is_null(), "{doc}");
        assert_eq!(s["numbers"]["checks"]["declared"], 2, "{doc}");
        assert_eq!(s["units"]["total"], 4, "{doc}");
        assert_eq!(doc["units_run"], json!([]), "{doc}");
        let (status, list) = server.call("GET", "/api/pipeline-runs", None, token);
        assert_eq!(status, 200, "{list}");
        quiet(&list);
        if let Some(job) = doc["job_id"].as_i64() {
            let (status, j) = server.call("GET", &format!("/api/jobs/{job}"), None, token);
            assert_eq!(status, 200, "{j}");
            quiet(&j);
            let (status, all) = server.call("GET", "/api/jobs?all=1", None, token);
            assert_eq!(status, 200, "{all}");
            quiet(&all);
        }
    }
    // the review list says the run's items one a check, a count of fewer
    // than 5 withheld, never one a unit, and an item is not read by its id
    let (status, items) = server.call("GET", "/api/review?kind=pipeline:qc", None, PLAIN_REVIEW);
    assert_eq!(status, 200, "{items}");
    quiet(&items);
    assert_eq!(items["count"], 1, "{items}");
    let group = &items["items"][0];
    assert_eq!(group["grouped"], true, "{group}");
    assert_eq!(group["evidence"]["status"], "breach", "{group}");
    assert_eq!(group["evidence"]["check"], "snr >= 8", "{group}");
    assert!(
        group["units"].is_null() && group["withheld"] == true,
        "{group}"
    );
    assert_eq!(
        group["ref"],
        json!({"run_id": run, "pipeline": "volumes@1"}),
        "{group}"
    );
    assert!(group.get("id").is_none(), "{group}");
    let (_, full_items) = server.call("GET", "/api/review?kind=pipeline:qc", None, OPERATOR);
    let id = full_items["items"][0]["id"].as_i64().unwrap();
    let (status, one) = server.call("GET", &format!("/api/review/{id}"), None, PLAIN_REVIEW);
    assert_eq!(status, 404, "{one}");
    quiet(&one);
    let (status, sum) = server.call("GET", "/api/review/summary", None, PLAIN_REVIEW);
    assert_eq!(status, 200, "{sum}");
    assert!(
        sum["by_kind"]["pipeline:qc"].is_null(),
        "one open item: {sum}"
    );
    let (_, sum) = server.call("GET", "/api/review/summary", None, OPERATOR);
    assert_eq!(sum["by_kind"]["pipeline:qc"], 1, "{sum}");
    let (_, doc) = server.call(
        "GET",
        &format!("/api/pipeline-runs/{run}"),
        None,
        PLAIN_REVIEW,
    );
    assert!(doc["summary"]["review_items"].is_null(), "{doc}");
    let (status, why) = server.call("GET", &format!("/api/explain/{low}"), None, PLAIN_REVIEW);
    assert!(status == 200 || status == 404, "{why}");
    quiet(&why);
    // at detail quasi the review item still names the unit and the value
    let (_, items) = server.call("GET", "/api/review?kind=pipeline:qc", None, OPERATOR);
    assert_eq!(items["items"][0]["ref"]["unit"], unit.as_str(), "{items}");
    assert_eq!(
        items["items"][0]["evidence"]["metrics"]["breaches"][0]["value"],
        3.5
    );
    // the pre-flight door reads its pipeline's name decoded, as a query
    // is: `volumes@1` sent as `volumes%401`
    for path in [
        "/api/pipelines/volumes%401/preflight",
        "/api/pipelines/volumes@1/preflight",
    ] {
        let (status, pre) = server.call(
            "POST",
            path,
            Some(json!({"select": "selection:every@1"})),
            PLAIN,
        );
        assert_eq!(status, 200, "{path}: {pre}");
        assert_eq!(pre["units"]["total"], 4, "{path}: {pre}");
    }
    drop(server);

    // the ask reads the run's numbers as fields of the stack, with the run
    let packs = packs();
    let p = packs.to_str().unwrap();
    let per_scan = json!({
        "ast_version": 1,
        "sets": {"s": {"grain": "stack"}},
        "out": {"set": "s", "level": "record", "columns": [
            ["field", {}, "id"],
            ["field", {}, "measure.volumes.brain_volume"],
            ["field", {}, "measure.volumes.site"],
            ["field", {}, "measure.volumes.snr"],
            ["field", {}, "measure.volumes.run"],
        ], "order": [[["field", {}, "id"], "asc"]]},
    });
    let file = ask_file(&lab, "per-scan", &per_scan);
    let answer = lab.json(&["ask", "run", "--file", &file, "--pack-dir", p, "--json"]);
    let rows = exported(&lab, &answer["handle"]);
    assert_eq!(rows.len(), 4, "{rows:?}");
    for r in &rows {
        let id: f64 = cell(r, "id").parse().unwrap();
        let volume: f64 = cell(r, "measure.volumes.brain_volume").parse().unwrap();
        assert_eq!(volume, 1000.0 * id, "{r:?}");
        assert_eq!(cell(r, "measure.volumes.site"), "lab", "{r:?}");
        let snr: f64 = cell(r, "measure.volumes.snr").parse().unwrap();
        assert_eq!(snr, if id as i64 == low { 3.5 } else { 20.0 }, "{r:?}");
        assert_eq!(
            cell(r, "measure.volumes.run"),
            run.to_string(),
            "each value traced to its run: {r:?}"
        );
    }

    // R4: below detail quasi a scan's value is refused, and its total is
    // answered over a group
    let (good, _, err) = lab.run_on(
        &lab.path,
        &["ask", "run", "--file", &file, "--pack-dir", p, "--json"],
        None,
    );
    assert!(good, "at the keyboard every class is held");
    let mut plain = lab.command(&lab.path);
    let out = plain
        .env("NILS_JOB_DETAIL", "plain")
        .args(["ask", "run", "--file", &file, "--pack-dir", p, "--json"])
        .output()
        .unwrap();
    let err_text = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err_text}");
    assert!(
        err_text.contains("read per row only at detail quasi"),
        "{err_text} {err}"
    );
    let totals = json!({
        "ast_version": 1,
        "sets": {
            "s": {"grain": "stack"},
            "g": {"grain": "group", "group": {"of": "s", "by": [["field", {}, "n_instances"]]},
                  "bind": {
                      "total": ["sum", {"set": "s"}, ["field", {}, "measure.volumes.brain_volume"]],
                      "mean": ["avg", {"set": "s"}, ["field", {}, "measure.volumes.brain_volume"]],
                      "scans": ["count", {"set": "s"}],
                  }},
        },
        "out": {"set": "g", "level": "aggregate", "columns": [
            ["field", {}, "n_instances"], ["field", {}, "total"], ["field", {}, "mean"], ["field", {}, "scans"],
        ]},
    });
    let file = ask_file(&lab, "totals", &totals);
    let mut plain = lab.command(&lab.path);
    let out = plain
        .env("NILS_JOB_DETAIL", "plain")
        .args(["ask", "run", "--file", &file, "--pack-dir", p, "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = exported(&lab, &answer["handle"]);
    assert_eq!(rows.len(), 1, "{rows:?}");
    // Nima's ruling after review: below detail quasi a group's totals of a
    // measure show only for 5 scans or more (D27's k, for measures alone);
    // this group holds 4, so its totals and its count are withheld
    for c in ["total", "mean", "scans", "_rows"] {
        if let Some(v) = rows[0].get(c) {
            assert_eq!(v, "", "{c} is withheld for a group of 4: {rows:?}");
        }
    }
    // at detail quasi the same group's totals are answered
    let answer = lab.json(&["ask", "run", "--file", &file, "--pack-dir", p, "--json"]);
    let rows = exported(&lab, &answer["handle"]);
    let sum: f64 = stacks.iter().map(|s| 1000.0 * *s as f64).sum();
    assert_eq!(
        cell(&rows[0], "total").parse::<f64>().unwrap(),
        sum,
        "{rows:?}"
    );
    assert_eq!(cell(&rows[0], "scans"), "4", "{rows:?}");
    // a filter on a measure counts toward the same rule: a count of the
    // scans it keeps is withheld below 5, and none is still none
    for (bound, shown) in [(0.0, false), (1.0e12, true)] {
        let filtered = json!({
            "ast_version": 1,
            "sets": {"s": {"grain": "stack", "where": [
                [">", {}, ["field", {}, "measure.volumes.brain_volume"], bound]]}},
            "out": {"set": "s", "level": "count"},
        });
        let file = ask_file(&lab, &format!("filtered-{bound}"), &filtered);
        let out = lab
            .command(&lab.path)
            .env("NILS_JOB_DETAIL", "plain")
            .args(["ask", "run", "--file", &file, "--pack-dir", p, "--json"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
        let rows = exported(&lab, &answer["handle"]);
        let want = if shown { "0" } else { "" };
        assert_eq!(cell(&rows[0], "rows"), want, "{rows:?}");
        assert_eq!(cell(&rows[0], "subjects"), want, "{rows:?}");
    }

    // a plain list of the scans a measure filter keeps is refused below
    // detail quasi: the list itself says each one's measure against the
    // bound (Nima's ruling after review)
    let listed = json!({
        "ast_version": 1,
        "sets": {"s": {"grain": "stack", "where": [
            [">", {}, ["field", {}, "measure.volumes.brain_volume"], 0.0]]}},
        "out": {"set": "s", "level": "record", "columns": [["field", {}, "id"]]},
    });
    let file = ask_file(&lab, "listed", &listed);
    let out = lab
        .command(&lab.path)
        .env("NILS_JOB_DETAIL", "plain")
        .args(["ask", "run", "--file", &file, "--pack-dir", p, "--json"])
        .output()
        .unwrap();
    let err_text = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a list over a measure filter is refused"
    );
    assert!(err_text.contains("filtered on a measure"), "{err_text}");
    // at detail quasi the same list is answered
    let answer = lab.json(&["ask", "run", "--file", &file, "--pack-dir", p, "--json"]);
    assert_eq!(exported(&lab, &answer["handle"]).len(), 4);

    // a newer run's value is the one the ask reads, and names that run
    let again = lab.json(&[
        "run",
        "volumes",
        "--select",
        "selection:every@1",
        "--param",
        "scale=2000",
        "--json",
    ]);
    assert_eq!(
        again["summary"]["numbers"]["checks"]["breaches"], 0,
        "{again}"
    );
    let file = ask_file(&lab, "per-scan-again", &per_scan);
    let answer = lab.json(&["ask", "run", "--file", &file, "--pack-dir", p, "--json"]);
    for r in exported(&lab, &answer["handle"]) {
        let id: f64 = cell(&r, "id").parse().unwrap();
        let volume: f64 = cell(&r, "measure.volumes.brain_volume").parse().unwrap();
        assert_eq!(volume, 2000.0 * id, "{r:?}");
        assert_eq!(
            cell(&r, "measure.volumes.run"),
            again["id"].to_string(),
            "{r:?}"
        );
    }

    // the newest run of the pipeline's current version is read, even where
    // an older version ran later, and names that run
    lab.add_descriptor(
        "volumes",
        &VOLUMES.replace("tool-version: \"1\"", "tool-version: \"2\""),
    );
    let current = lab.json(&[
        "run",
        "volumes",
        "--select",
        "selection:every@1",
        "--param",
        "scale=3000",
        "--json",
    ]);
    assert_eq!(current["pipeline"], "volumes@2", "{current}");
    let older = lab.json(&[
        "run",
        "volumes@1",
        "--select",
        "selection:every@1",
        "--param",
        "scale=5000",
        "--json",
    ]);
    assert_eq!(older["pipeline"], "volumes@1", "{older}");
    let file = ask_file(&lab, "per-scan-current", &per_scan);
    let answer = lab.json(&["ask", "run", "--file", &file, "--pack-dir", p, "--json"]);
    for r in exported(&lab, &answer["handle"]) {
        let id: f64 = cell(&r, "id").parse().unwrap();
        let volume: f64 = cell(&r, "measure.volumes.brain_volume").parse().unwrap();
        assert_eq!(volume, 3000.0 * id, "{r:?}");
        assert_eq!(
            cell(&r, "measure.volumes.run"),
            current["id"].to_string(),
            "{r:?}"
        );
    }
}

/// Record 49 A3: a pipeline of the bids layout that needs a T1w and a
/// FLAIR a session, and makes an output only where it has both. It finds
/// the FLAIR as the release names it since record 55 C4, a modifier in
/// `acq-` on the T2w suffix (`acq-Sag+2D+FLAIR+..._T2w`).
const NEEDS_FLAIR: &str = r#"name: needs-flair
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/needs-flair@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
command-line: |
  python3 -c '
  import glob, os, shutil, sys
  src, out = sys.argv[1], sys.argv[2]
  for t in sorted(glob.glob(src + "/sub-*/ses-*/anat/*_T1w.nii.gz")):
      a = os.path.dirname(t)
      if not glob.glob(a + "/*_acq-*FLAIR*_T2w.nii.gz"):
          continue
      rel = os.path.relpath(t, src)
      d = os.path.join(out, os.path.dirname(rel)); os.makedirs(d, exist_ok=True)
      shutil.copy(t, os.path.join(d, os.path.basename(rel).replace("_T1w", "_desc-both_T1w")))
      open(os.path.join(d, "stats.json"), "w").write("{\"Bytes\": %d}" % os.path.getsize(t))
  ' [InputDataset] [OutputLocation]
x-nils:
  analysis-level: session
  input: {layout: bids, roles: [t1w, flair]}
  outputs:
    - id: both
      kind: output
      path-template: "sub-{subject}/ses-{session}/anat/*_desc-both_T1w.nii.gz"
    - id: stats
      kind: table
      path-template: "sub-{subject}/ses-{session}/anat/stats.json"
      columns: [{name: bytes, type: integer}]
  needs: {cores: 2, memory-gb: 3, unit-minutes: 4}
"#;

/// Whether a file the release wrote is a T2 FLAIR's image, as the release
/// names one since record 55 C4: `FLAIR` among the `+` tokens of its
/// `acq-`, on the T2w suffix (`sub-a_ses-b_acq-Sag+2D+FLAIR_T2w.nii.gz`).
fn is_flair_image(name: &str) -> bool {
    name.strip_suffix("_T2w.nii.gz").is_some_and(|stem| {
        stem.split('_')
            .filter_map(|e| e.strip_prefix("acq-"))
            .any(|acq| acq.split('+').any(|t| t == "FLAIR"))
    })
}

/// A reader of masks an earlier run made, as segcsvd reads one: each
/// session writes the names of the masks its input holds. Its input takes
/// what a check left standing, as every derivative input does unless it
/// says otherwise: a mask a check rejected is none.
const MASK_READER: &str = r#"name: mask-reader
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/mask-reader@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
command-line: |
  python3 -c '
  import glob, os, sys
  src, out, masks = sys.argv[1], sys.argv[2], sys.argv[3]
  seen = sorted(os.path.basename(f) for f in glob.glob(masks + "/**/*", recursive=True) if os.path.isfile(f))
  for s in sorted(glob.glob(src + "/sub-*/ses-*")):
      d = os.path.join(out, os.path.relpath(s, src), "anat"); os.makedirs(d, exist_ok=True)
      open(os.path.join(d, "seen.txt"), "w").write("\n".join(seen) + "\n")
  ' [InputDataset] [OutputLocation] [Inputs]/mask
x-nils:
  analysis-level: session
  input: {layout: bids}
  units: apart
  inputs:
    - {id: mask, type: "derivative:mask"}
  outputs:
    - id: seen
      kind: output
      path-template: "sub-{subject}/ses-{session}/anat/seen.txt"
"#;

/// Record 55 H3, section 6.5, found by the T33 pipe test: a session whose
/// only mask a check rejected is not ready, and the pre-flight says why;
/// the run's inputs leave that mask out, and the run skips the session as
/// the pre-flight said and runs the other. Every mask rejected, the run is
/// refused before anything runs.
#[test]
fn a_session_whose_only_mask_was_rejected_is_neither_ready_nor_run() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-checked-mask");
    lab.add_descriptor("mask-reader", MASK_READER);
    let preflight = || {
        lab.json(&[
            "run",
            "mask-reader",
            "--select",
            "selection:every@1",
            "--preflight",
            "--json",
        ])
    };
    // no mask yet: neither session has its input
    let pre = preflight();
    assert_eq!(pre["units"]["missing"], 2, "{pre}");
    let sessions: Vec<(i64, String)> = pre["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            assert_eq!(
                m["why"],
                json!(["no mask derivative of it for the input mask"]),
                "{pre}"
            );
            (
                m["subject_id"].as_i64().unwrap(),
                m["session_day"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    // the first session's mask is the session's, as a run of the bids
    // layout registers one (SynthSeg's label map); the second's is of its
    // T1w
    let t1 = lab
        .store()
        .query(
            &format!(
                "SELECT ps.stack_id FROM pick_stack ps JOIN pick p ON p.id = ps.pick_id \
                 JOIN stack st ON st.id = ps.stack_id JOIN series se ON se.id = st.series_id \
                 WHERE p.role = 't1w' AND p.withdrawn_at IS NULL AND se.subject_id = {}",
                sessions[1].0
            ),
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap()
        .to_string();
    let add = |i: usize, of: &[&str]| -> i64 {
        let file = lab.work.path().join(format!("mask-{i}.nii.gz"));
        std::fs::write(&file, format!("the mask of session {i}")).unwrap();
        let mut args = vec![
            "derivative",
            "add",
            file.to_str().unwrap(),
            "--kind",
            "mask",
        ];
        args.extend(of);
        args.push("--json");
        let v = lab.json(&args);
        std::fs::remove_file(&file).unwrap();
        v["id"].as_i64().unwrap_or_else(|| panic!("{v}"))
    };
    let subject = sessions[0].0.to_string();
    let masks = [
        add(0, &["--subject", &subject, "--day", &sessions[0].1]),
        add(1, &["--stack", &t1]),
    ];
    let pre = preflight();
    assert_eq!(pre["units"]["missing"], 0, "both masks are inputs: {pre}");
    let reject = |ids: &[i64]| {
        let list = ids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        lab.store()
            .execute(
                &format!("UPDATE derivative SET check_status = 'rejected' WHERE id IN ({list})"),
                &[],
            )
            .unwrap();
    };
    // a check rejects the first session's mask
    reject(&masks[..1]);
    let pre = preflight();
    assert_eq!(pre["units"]["total"], 2, "{pre}");
    assert_eq!(pre["units"]["missing"], 1, "{pre}");
    assert_eq!(pre["missing"][0]["subject_id"], sessions[0].0, "{pre}");
    let why = pre["missing"][0]["why"].to_string();
    assert!(why.contains("rejected by a check"), "{pre}");
    assert_eq!(pre["ready"], true, "the other session runs: {pre}");
    let text = lab.ok(
        &[
            "run",
            "mask-reader",
            "--select",
            "selection:every@1",
            "--preflight",
        ],
        None,
    );
    assert!(text.contains("2 (1 ready, 1 missing an input)"), "{text}");
    assert!(lab.podman_runs().is_empty(), "nothing ran");

    // the run: the rejected mask is no input, and its session is not run
    let v = lab.json(&[
        "run",
        "mask-reader",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(v["summary"]["units"]["total"], 2, "{v}");
    assert_eq!(
        v["summary"]["units"]["skipped"], pre["units"]["missing"],
        "{v}"
    );
    assert_eq!(
        v["summary"]["units"]["succeeded"], pre["units"]["ready"],
        "{v}"
    );
    assert_eq!(v["summary"]["units"]["failed"], 0, "{v}");
    assert_eq!(
        lab.podman_runs().len(),
        1,
        "one container, the other session's"
    );
    let run = v["id"].as_i64().unwrap();
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(
            lab.work
                .path()
                .join(format!("runs/{run}/inputs/manifest.json")),
        )
        .unwrap(),
    )
    .unwrap();
    let taken: Vec<i64> = manifest["derivatives"]["mask"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_i64().unwrap())
        .collect();
    assert_eq!(taken, masks[1..], "{manifest}");
    let skipped: Vec<&Value> = v["units_run"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|u| u["status"] == "skipped")
        .collect();
    assert_eq!(skipped.len(), 1, "{v}");
    assert_eq!(skipped[0]["attempts"], 0, "no container: {v}");
    let outcome = lab
        .store()
        .query("SELECT outcome FROM pipeline_unit WHERE attempts = 0", &[])
        .unwrap()[0]
        .text(0)
        .unwrap()
        .to_string();
    assert!(
        outcome.contains("missing an input") && outcome.contains("rejected by a check"),
        "{outcome}"
    );

    // every mask rejected: refused before anything runs
    reject(&masks);
    let pre = preflight();
    assert_eq!(pre["units"]["missing"], 2, "{pre}");
    let (good, _, err) = lab.run(
        &["run", "mask-reader", "--select", "selection:every@1"],
        None,
    );
    assert!(!good, "a run with no mask it takes is refused");
    // since 2026-10-12 by its pre-flight, before a run is made
    assert!(
        err.contains("refused before it started: no session can run: 2 of 2 lack an input (its mask was rejected)"),
        "{err}"
    );
    assert_eq!(lab.podman_runs().len(), 1, "no container more");
}

/// Record 49 A3's proof, the second half: the pre-flight of a selection
/// whose one session lacks its FLAIR counts the units the run then has and
/// names the one it then fails, at the command line and at the door, and
/// estimates from the descriptor and then from the run.
#[test]
fn the_preflight_counts_what_the_run_then_does() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-preflight");
    lab.add_descriptor("needs-flair", NEEDS_FLAIR);
    // one session's FLAIR left out of the selection
    let flair = lab
        .store()
        .query(
            "SELECT ps.stack_id FROM pick_stack ps JOIN pick p ON p.id = ps.pick_id \
             WHERE p.role = 'flair' AND p.withdrawn_at IS NULL ORDER BY ps.stack_id LIMIT 1",
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap();
    let doc = lab.work.path().join("most.json");
    std::fs::write(
        &doc,
        json!({"ast_version": 1, "sets": {"most": {"grain": "stack",
            "where": [["<>", {}, ["field", {}, "id"], flair]]}},
            "out": {"set": "most", "level": "record"}})
        .to_string(),
    )
    .unwrap();
    let packs = packs();
    lab.ok(
        &[
            "ask",
            "selections",
            "save",
            "--name",
            "most",
            "--file",
            doc.to_str().unwrap(),
            "--pack-dir",
            packs.to_str().unwrap(),
        ],
        None,
    );
    let pre = lab.json(&[
        "run",
        "needs-flair",
        "--select",
        "selection:most@1",
        "--preflight",
        "--json",
    ]);
    assert_eq!(pre["stacks"], 3, "{pre}");
    assert_eq!(pre["units"]["total"], 2, "{pre}");
    assert_eq!(pre["units"]["missing"], 1, "{pre}");
    let why = pre["missing"][0]["why"][0].as_str().unwrap();
    assert!(why.contains("no flair is picked"), "{pre}");
    assert_eq!(pre["estimate"]["source"], "descriptor", "{pre}");
    assert_eq!(
        pre["estimate"]["seconds"], 480.0,
        "two units of four minutes, one at a time: {pre}"
    );
    assert_eq!(pre["gpu"]["need"], "none");
    assert_eq!(pre["gpu"]["device"], "cpu");
    assert_eq!(pre["needs"]["cores"], 2.0, "{pre}");
    assert_eq!(pre["budget"]["fits"], true, "{pre}");
    assert_eq!(pre["ready"], true, "{pre}");
    // nothing ran
    assert!(lab.podman_runs().is_empty());
    // the words a person reads
    let text = lab.ok(
        &[
            "run",
            "needs-flair",
            "--select",
            "selection:most@1",
            "--preflight",
        ],
        None,
    );
    assert!(text.contains("2 (1 ready, 1 missing an input)"), "{text}");
    // a parameter it does not have is a blocker, not a run
    let bad = lab.json(&[
        "run",
        "needs-flair",
        "--select",
        "selection:most@1",
        "--preflight",
        "--param",
        "nope=1",
        "--json",
    ]);
    assert_eq!(bad["ready"], false, "{bad}");

    // the door answers the same, and at detail plain names no session
    let server = Server::start(&lab);
    let (status, door) = server.call(
        "POST",
        "/api/pipelines/needs-flair/preflight",
        Some(json!({"select": "selection:most@1"})),
        OPERATOR,
    );
    assert_eq!(status, 200, "{door}");
    assert_eq!(door["units"], pre["units"], "{door}");
    assert!(door["missing"][0]["session_day"].is_string(), "{door}");
    let (status, flat) = server.call(
        "POST",
        "/api/pipelines/needs-flair/preflight",
        Some(json!({"handle": pre["handle"]})),
        PLAIN,
    );
    assert_eq!(status, 200, "{flat}");
    assert_eq!(flat["units"], pre["units"]);
    assert!(flat["missing"][0].get("session_day").is_none(), "{flat}");
    assert!(flat["missing"][0]["why"].is_array(), "{flat}");
    let (status, _) = server.call(
        "POST",
        "/api/pipelines/needs-flair/preflight",
        Some(json!({"handle": pre["handle"]})),
        READER,
    );
    assert_eq!(status, 403, "a reader holds no pipelines:see");
    let (status, _) = server.call(
        "POST",
        "/api/pipelines/no-such/preflight",
        Some(json!({"handle": pre["handle"]})),
        OPERATOR,
    );
    assert_eq!(status, 404);
    drop(server);

    // the run then has those units, and skips the one named
    let v = lab.json(&[
        "run",
        "needs-flair",
        "--select",
        "selection:most@1",
        "--json",
    ]);
    assert_eq!(v["summary"]["units"]["total"], pre["units"]["total"], "{v}");
    // the unit missing an input is skipped, not failed (record 49 A3)
    assert_eq!(
        v["summary"]["units"]["skipped"], pre["units"]["missing"],
        "{v}"
    );
    assert_eq!(v["summary"]["units"]["failed"], 0, "{v}");
    assert_eq!(
        v["summary"]["units"]["succeeded"], pre["units"]["ready"],
        "{v}"
    );
    // a session's table is the session's measure in the ask
    assert_eq!(v["summary"]["numbers"]["measures"], 1, "{v}");
    let sessions = json!({
        "ast_version": 1,
        "sets": {"s": {"grain": "session"}},
        "out": {"set": "s", "level": "record", "columns": [
            ["field", {}, "id"], ["field", {}, "measure.needs-flair.bytes"],
            ["field", {}, "measure.needs-flair.run"],
        ]},
    });
    let file = ask_file(&lab, "sessions", &sessions);
    let answer = lab.json(&[
        "ask",
        "run",
        "--file",
        &file,
        "--pack-dir",
        packs.to_str().unwrap(),
        "--json",
    ]);
    let rows = exported(&lab, &answer["handle"]);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let measured: Vec<&std::collections::BTreeMap<String, String>> = rows
        .iter()
        .filter(|r| !cell(r, "measure.needs-flair.bytes").is_empty())
        .collect();
    assert_eq!(measured.len(), 1, "the session with both: {rows:?}");
    assert!(
        cell(measured[0], "measure.needs-flair.bytes")
            .parse::<f64>()
            .unwrap()
            > 0.0
    );
    assert_eq!(
        cell(measured[0], "measure.needs-flair.run"),
        v["id"].to_string()
    );
    // and the next pre-flight estimates from that run
    let after = lab.json(&[
        "run",
        "needs-flair",
        "--select",
        "selection:most@1",
        "--preflight",
        "--json",
    ]);
    assert_eq!(after["estimate"]["source"], "runs", "{after}");
    assert_eq!(after["estimate"]["runs"], 1, "{after}");
}

/// Record 55 C4 ("FLAIR is always a modifier"): the starters that read a
/// FLAIR, over the release a run makes, which names it a T2w with FLAIR
/// among the `+` tokens of its `acq-`. The pre-flight finds each session's
/// FLAIR for SAMSEG with lesions, which needs one; segcsvd reads a FLAIR
/// where a session has one and needs only the T1w. Then the three run as
/// the runner runs them, their command lines as shipped, the images' tools
/// stood in for by scripts that keep their words, and each unit's needs
/// made small enough for any machine's lane: SynthSeg's label maps,
/// segcsvd's WMH segmented on each session's FLAIR and named for it, and
/// SAMSEG with the FLAIR resampled onto the T1w. Both check each FLAIR
/// against its T1w first (the review of 2026-10-12), and the session whose
/// brain masks agree below 0.85 is flagged, never failed.
#[test]
fn the_starters_that_read_a_flair_find_it_in_the_release_a_run_makes() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-flair-starters");
    // the shipped descriptors, each unit asking one core and 2 GB, which
    // its threads follow
    let cores = regex::Regex::new(r"(?m)^    cores: \d+$").unwrap();
    let memory = regex::Regex::new(r"(?m)^    memory-gb: \d+$").unwrap();
    let mut labels = BTreeMap::new();
    for name in ["synthseg", "segcsvd", "samseg-lesions"] {
        let text =
            std::fs::read_to_string(repo().join(format!("pipelines/{name}/nils.job.yml"))).unwrap();
        let small = cores.replace_all(&text, "    cores: 1");
        let small = memory.replace_all(&small, "    memory-gb: 2").to_string();
        assert_ne!(small, text, "{name} declares its needs");
        labels.insert(name, lab.add_descriptor(name, &small)["label"].clone());
    }
    // the images' tools: each keeps its words, a line a call, and writes
    // what the command line reads next
    let log = lab.bin.path().join("tools.log");
    let keep = format!(
        "l=${{0##*/}}; for a; do l=\"$l\t$a\"; done; printf '%s\\n' \"$l\" >> '{}'",
        log.display()
    );
    let tools: [(&str, &str); 7] = [
        (
            "mri_synthseg",
            r#"while [ $# -gt 0 ]; do case "$1" in --o) o=$2;; --vol) v=$2;; --qc) q=$2;; esac; shift; done
printf x > "$o"
printf 'subject,total intracranial\nx,1500000\n' > "$v"
printf 'subject,general white matter,general grey matter,general csf\nx,0.9,0.9,0.9\n' > "$q""#,
        ),
        ("sbtResliceLike", r#"printf x > "$3""#),
        (
            "segment_wmh",
            r#"printf x > "$3"; printf x > "$(dirname "$3")/thr_wmh.nii.gz""#,
        ),
        (
            "segment_pvs",
            r#"printf x > "$4"; printf x > "$(dirname "$4")/thr_pvs.nii.gz""#,
        ),
        // the alignment check, the masks of the first session it is given
        // agreeing at 0.6, the other's at 0.97, the first claimed with the
        // shell's own noclobber open (O_EXCL), since two units check at
        // once and a `mkdir` claim is not atomic under uutils coreutils
        // (the Ubuntu 26.04 runners); SAMSEG's folder read for its
        // measures, and the numbers after it; otherwise an image written
        // to its last word
        (
            "fspython",
            r#"case "$2" in
*affine_transform*) if (set -C; : > "$(dirname "$0")/samseg-low") 2>/dev/null; then echo 0.60; else echo 0.97; fi;;
*samseg.stats*) shift 3; s='"Intra-Cranial": 1500000.0, "Lesions": 1200.0'; while [ $# -gt 1 ]; do v=$2; [ "$1" = flair_source ] && v=\"$2\"; s="$s, \"$1\": $v"; shift 2; done; echo "{$s}";;
*) for l; do :; done; printf x > "$l";;
esac"#,
        ),
        (
            "run_samseg",
            r#"while [ $# -gt 0 ]; do [ "$1" = -o ] && o=$2; shift; done; mkdir -p "$o"; printf x > "$o/seg.mgz""#,
        ),
        // a brain mask of the image it is given
        (
            "mri_synthstrip",
            r#"while [ $# -gt 0 ]; do [ "$1" = -m ] && m=$2; shift; done; printf x > "$m""#,
        ),
    ];
    // python3 runs the stand-in podman too: only the image's nibabel steps
    // are stood in for, the alignment check as fspython's is, and the
    // volumes of the masks given in pairs, each there, beside the numbers
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join("python3"))
        .find(|p| p.is_file())
        .unwrap();
    let python3 = format!(
        r#"case "$2" in
*threshold_otsu*) if (set -C; : > "$(dirname "$0")/segcsvd-low") 2>/dev/null; then echo 0.60; else echo 0.97; fi; exit 0;;
*nibabel*json.dumps*) shift 2; s=; while [ $# -gt 1 ]; do v=$2; case "$1" in *_volume) [ -s "$2" ] || exit 1; v=1.0;; esac; case "$v" in *[!0-9.]*) v="\"$v\"";; esac; s="$s${{s:+, }}\"$1\": $v"; shift 2; done; echo "{{$s}}"; exit 0;;
*nibabel*) for l; do :; done; printf x > "$l"; exit 0;;
esac
exec '{}' "$@""#,
        python.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for (tool, body) in tools {
            let f = lab
                .bin
                .file(tool, format!("#!/bin/sh\n{keep}\n{body}\n").as_bytes());
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let f = lab
            .bin
            .file("python3", format!("#!/bin/sh\n{python3}\n").as_bytes());
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // the pre-flight finds the FLAIR the release will write in each session
    for name in ["samseg-lesions", "segcsvd"] {
        let pre = lab.json(&[
            "run",
            name,
            "--select",
            "selection:every@1",
            "--preflight",
            "--json",
        ]);
        let roles = if name == "segcsvd" {
            json!(["t1w"])
        } else {
            json!(["t1w", "flair"])
        };
        assert_eq!(pre["roles"], roles, "{pre}");
        assert_eq!(pre["units"]["total"], 2, "{name}: {pre}");
        // segcsvd's label maps are SynthSeg's, which has not run yet: each
        // session lacks that input, as the run would find (the T33 pipe
        // test), and has its roles
        let lacking = if name == "segcsvd" { 2 } else { 0 };
        assert_eq!(pre["units"]["missing"], lacking, "{name}: {pre}");
        for m in pre["missing"].as_array().unwrap() {
            assert_eq!(
                m["why"],
                json!(["no mask derivative of it for the input synthseg"]),
                "{pre}"
            );
        }
    }

    let run = |name: &str| -> Value {
        let v = lab.json(&["run", name, "--select", "selection:every@1", "--json"]);
        assert_eq!(v["status"], "done", "{name}: {v}");
        assert_eq!(v["summary"]["units"]["succeeded"], 2, "{name}: {v}");
        v
    };
    // the FLAIR each session's tool was handed: segment_wmh's first word,
    // and the first after the code of SAMSEG's resampling
    let handed = |tool: &str| -> Vec<String> {
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        let mut out: Vec<String> = calls
            .lines()
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .filter_map(|w| match w.as_slice() {
                [t, flair, ..] if *t == tool && tool == "segment_wmh" => Some(flair.to_string()),
                [t, "-c", code, flair, ..] if *t == tool && code.contains("resample_like") => {
                    Some(flair.to_string())
                }
                _ => None,
            })
            .map(|p| p.rsplit('/').next().unwrap_or_default().to_string())
            .collect();
        out.sort();
        out
    };

    let synthseg = run("synthseg");
    let pre = lab.json(&[
        "run",
        "segcsvd",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
    ]);
    assert_eq!(pre["units"]["missing"], 0, "SynthSeg's label maps: {pre}");
    let v = run("segcsvd");
    let flairs = handed("segment_wmh");
    assert_eq!(flairs.len(), 2, "a FLAIR in each session: {flairs:?}");
    assert!(flairs.iter().all(|f| is_flair_image(f)), "{flairs:?}");
    assert_ne!(flairs[0], flairs[1]);
    // the WMH are registered, each named for its FLAIR's stem without
    // the suffix, and measured
    let rows = lab.json(&[
        "derivative",
        "list",
        "--run",
        &v["id"].to_string(),
        "--json",
    ]);
    let mut wmh: Vec<String> = rows
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["path"].as_str())
        .filter_map(|p| {
            p.rsplit('/')
                .next()?
                .strip_suffix("_label-WMH_desc-segcsvd_mask.nii.gz")
                .map(|s| format!("{s}_T2w.nii.gz"))
        })
        .collect();
    wmh.sort();
    assert_eq!(wmh, flairs, "{rows}");
    assert_eq!(v["summary"]["derivatives"], 10, "{v}");
    let volumes: Vec<Value> = rows
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["path"].as_str())
        .filter(|p| p.ends_with("_desc-segcsvd_volumes.json"))
        .map(|p| serde_json::from_slice(&std::fs::read(lab.work.path().join(p)).unwrap()).unwrap())
        .collect();
    assert_eq!(volumes.len(), 2, "{rows}");
    assert!(
        volumes.iter().all(|t| t["wmh_volume"] == 1.0),
        "{volumes:?}"
    );
    // record 57 P11: each unit names the SynthSeg it read, from what the
    // manifest says made the label map: the run, its pipeline and
    // version, and robust (the starter's default); the stand-in's map is
    // no image, so it was never tied to a scan and its contrast is not
    // said (the masks test below has it)
    for t in &volumes {
        assert_eq!(t["synthseg_run"], synthseg["id"], "{t}");
        assert_eq!(t["synthseg_pipeline"], labels["synthseg"], "{t}");
        assert_eq!(t["synthseg_robust"], 1, "{t}");
        assert!(t.get("synthseg_contrast").is_none(), "{t}");
    }
    // the review of 2026-10-12: each unit checks its FLAIR against its
    // T1w, the agreement a column of its table; the session whose masks
    // agree below 0.85 is flagged, a pipeline:qc item, and its unit still
    // succeeded
    let flagged = |v: &Value, volumes: &[Value]| {
        let mut dice: Vec<f64> = volumes
            .iter()
            .map(|t| t["flair_t1_brain_dice"].as_f64().unwrap_or(f64::NAN))
            .collect();
        dice.sort_by(f64::total_cmp);
        assert_eq!(dice, [0.6, 0.97], "{volumes:?}");
        assert_eq!(v["summary"]["numbers"]["checks"]["breaches"], 1, "{v}");
        let items = lab.json(&["review", "list", "--kind", "pipeline:qc", "--json"]);
        let mine: Vec<&Value> = items["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["ref"]["run_id"] == v["id"])
            .collect();
        assert_eq!(mine.len(), 1, "{items}");
        assert_eq!(mine[0]["evidence"]["status"], "breach", "{items}");
        assert_eq!(
            mine[0]["evidence"]["error"],
            "flair_t1_brain_dice is 0.6, and the check is flair_t1_brain_dice >= 0.85",
            "{items}"
        );
    };
    flagged(&v, &volumes);

    let v = run("samseg-lesions");
    let resampled = handed("fspython");
    assert_eq!(resampled, flairs, "SAMSEG reads the FLAIR segcsvd read");
    assert_eq!(v["summary"]["derivatives"], 4, "{v}");
    let calls = std::fs::read_to_string(&log).unwrap();
    let lesions = calls
        .lines()
        .filter(|l| l.starts_with("run_samseg\t") && l.contains("\t--lesion\t"))
        .filter(|l| l.contains("\t--pallidum-separate"))
        .count();
    assert_eq!(
        lesions, 2,
        "the pallidum separated beside the FLAIR: {calls}"
    );
    let rows = lab.json(&[
        "derivative",
        "list",
        "--run",
        &v["id"].to_string(),
        "--json",
    ]);
    let volumes: Vec<Value> = rows
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["path"].as_str())
        .filter(|p| p.ends_with("_desc-samseg_volumes.json"))
        .map(|p| serde_json::from_slice(&std::fs::read(lab.work.path().join(p)).unwrap()).unwrap())
        .collect();
    assert_eq!(volumes.len(), 2, "{rows}");
    assert!(
        volumes.iter().all(|t| t["pallidum_separate"] == 1),
        "{volumes:?}"
    );
    flagged(&v, &volumes);
    // each brain mask made of the session's own two images
    let stripped = calls
        .lines()
        .filter(|l| l.starts_with("mri_synthstrip\t"))
        .count();
    assert_eq!(stripped, 4, "{calls}");
}

/// The descriptors whose masks a check reads (record 55 H3, job type 3):
/// each mask output's grid role, where it names one, and its part sets as
/// key and kind.
type CheckedMasks<'a> = &'a [(&'a str, Option<&'a str>, &'a [(&'a str, &'a str)])];

/// Record 55 H3 (job type 3, the pipelines' slice): SAMSEG with lesions,
/// segcsvd and SynthSeg declare the grid each mask is on and the parts a
/// check reads it as, and the LST-AI descriptor does too; each parses, and
/// a structures set names its labels as FreeSurfer's colour table does.
#[test]
fn the_masks_a_check_reads_declare_their_grid_and_parts() {
    let expect: [(&str, CheckedMasks<'_>); 4] = [
        (
            "samseg-lesions",
            &[(
                "labels",
                Some("t1w"),
                &[("lesions", "components"), ("structures", "labels")],
            )],
        ),
        (
            "segcsvd",
            &[
                ("wmh", None, &[("wmh", "components")]),
                ("pvs", Some("t1w"), &[("pvs", "components")]),
            ],
        ),
        (
            "synthseg",
            &[("labels", Some("t1w"), &[("structures", "labels")])],
        ),
        (
            "lst-ai",
            &[
                ("lesions", Some("flair"), &[("lesions", "components")]),
                (
                    "regions",
                    Some("flair"),
                    &[("lesions", "components"), ("regions", "labels")],
                ),
            ],
        ),
    ];
    for (name, masks) in expect {
        let text =
            std::fs::read_to_string(repo().join(format!("pipelines/{name}/nils.job.yml"))).unwrap();
        let d = nils_pipeline::descriptor::parse(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        let declared: Vec<&str> = d
            .outputs
            .iter()
            .filter(|o| o.kind == "mask")
            .map(|o| o.id.as_str())
            .collect();
        assert_eq!(
            declared,
            masks.iter().map(|m| m.0).collect::<Vec<_>>(),
            "{name}"
        );
        for (id, grid, sets) in masks {
            let o = d.outputs.iter().find(|o| o.id == *id).unwrap();
            assert_eq!(o.grid.as_deref(), *grid, "{name}.{id}");
            let got: Vec<(&str, &str)> = o
                .parts
                .iter()
                .map(|p| (p.key.as_str(), p.kind.as_str()))
                .collect();
            assert_eq!(got, *sets, "{name}.{id}");
            for p in &o.parts {
                assert!(!p.words.is_empty(), "{name}.{id}.{}", p.key);
                if p.kind == "components" {
                    assert_eq!(p.connectivity, 26, "{name}.{id}.{}", p.key);
                }
            }
        }
    }
    // the lesions SAMSEG writes as 99; FreeSurfer's names for its labels
    let text =
        std::fs::read_to_string(repo().join("pipelines/samseg-lesions/nils.job.yml")).unwrap();
    let samseg = nils_pipeline::descriptor::parse(&text).unwrap();
    let parts = &samseg.outputs[0].parts;
    assert_eq!(parts[0].labels, Some(vec![99]));
    assert_eq!(parts[1].labels, None, "every label the map holds");
    for (label, name) in [
        (2, "Left-Cerebral-White-Matter"),
        (17, "Left-Hippocampus"),
        (41, "Right-Cerebral-White-Matter"),
        (99, "Lesion"),
    ] {
        assert_eq!(parts[1].names[&label], name);
    }
    let text = std::fs::read_to_string(repo().join("pipelines/synthseg/nils.job.yml")).unwrap();
    let synthseg = nils_pipeline::descriptor::parse(&text).unwrap();
    let names = &synthseg.outputs[0].parts[0].names;
    assert_eq!(
        names.len(),
        32,
        "SynthSeg's labels without the parcellation"
    );
    assert_eq!(names[&14], "3rd-Ventricle");
    assert_eq!(names[&60], "Right-VentralDC");
    // LST-AI's regions, as its annotation numbers them
    let text = std::fs::read_to_string(repo().join("pipelines/lst-ai/nils.job.yml")).unwrap();
    let lst = nils_pipeline::descriptor::parse(&text).unwrap();
    let regions = &lst.outputs[1].parts[1].names;
    assert_eq!(
        regions.values().map(String::as_str).collect::<Vec<_>>(),
        [
            "Periventricular",
            "Juxtacortical",
            "Subcortical",
            "Infratentorial"
        ]
    );
    assert_eq!(lst.roles, ["t1w", "flair"]);
}

/// A mask writer the stand-in tools call with the real python3: a NIfTI-1
/// of u8 labels on the grid of the image it is given (its header kept,
/// the sform with it), gzipped, as `mode` fills it. `blobs`: two lesions
/// of value 1, a cube of 8 voxels near one corner and one voxel near the
/// other; `regions`: the same, the cube 1 (periventricular) and the voxel
/// 3 (subcortical); `map`: three structures, 2 and 41 on the two halves
/// of a middle plane and 17 in a block above it; `samseg`: the map with
/// the two lesions as 99.
const MKMASK: &str = r#"import gzip, struct, sys
ref, out, mode = sys.argv[1:4]
with (gzip.open if ref.endswith(".gz") else open)(ref, "rb") as f:
    h = bytearray(f.read(348))
e = "<" if struct.unpack("<i", h[0:4])[0] == 348 else ">"
d = struct.unpack(e + "8h", h[40:56])
nx, ny, nz = d[1], d[2], max(d[3], 1)
struct.pack_into(e + "8h", h, 40, 3, nx, ny, nz, 1, 1, 1, 1)
struct.pack_into(e + "hh", h, 70, 2, 8)
struct.pack_into(e + "fff", h, 108, 352.0, 1.0, 0.0)
data = bytearray(nx * ny * nz)
def put(i, j, k, v):
    data[i + nx * (j + ny * k)] = v
if mode in ("map", "samseg"):
    for i in range(nx):
        for j in range(ny):
            put(i, j, nz // 2, 2 if i < nx // 2 else 41)
    for i in (1, 2):
        for j in (1, 2):
            put(i, j, nz // 2 + 1, 17)
if mode != "map":
    a, b = {"blobs": (1, 1), "regions": (1, 3), "samseg": (99, 99)}[mode]
    for i in (1, 2):
        for j in (1, 2):
            for k in (1, 2):
                put(i, j, k, a)
    put(nx - 2, ny - 2, nz - 2, b)
with gzip.open(out, "wb") as f:
    f.write(bytes(h) + bytes(4) + bytes(data))
"#;

/// Record 55 H3's proof for the pipelines (job type 3, the build spec of
/// 2026-10-11, section 16, P1): SynthSeg, segcsvd, SAMSEG with lesions and
/// LST-AI run as the runner runs them, their command lines as shipped and
/// the images' tools stood in for by scripts that write real masks on the
/// grid of the image each is handed, and every mask they make is
/// registered tied `same` to the scan it is on, read into the part sets
/// its descriptor declares: on the T1w the unit was given for SynthSeg's
/// and SAMSEG's label maps and segcsvd's PVS, on the FLAIR for LST-AI's
/// masks, and for segcsvd's WMH, which names no role, on the input whose
/// grid it matches. The stand-in podman runs a command line after the
/// image as an image without an ENTRYPOINT would, which LST-AI's thin
/// image is (`pipelines/lst-ai/Dockerfile`; the image it is built on has
/// one), so this proves the command lines, not the images.
#[test]
fn the_masks_the_starters_make_are_tied_to_their_scans_and_read_into_their_parts() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-check-masks");
    // the shipped descriptors, each unit asking one core and 2 GB
    let cores = regex::Regex::new(r"(?m)^    cores: \d+$").unwrap();
    let memory = regex::Regex::new(r"(?m)^    memory-gb: \d+$").unwrap();
    let names = ["synthseg", "segcsvd", "samseg-lesions", "lst-ai"];
    for name in names {
        let text =
            std::fs::read_to_string(repo().join(format!("pipelines/{name}/nils.job.yml"))).unwrap();
        let small = cores.replace_all(&text, "    cores: 1");
        let small = memory.replace_all(&small, "    memory-gb: 2").to_string();
        assert_ne!(small, text, "{name} declares its needs");
        lab.add_descriptor(name, &small);
    }
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join("python3"))
        .find(|p| p.is_file())
        .unwrap();
    let mkmask = lab.bin.file("mkmask.py", MKMASK.as_bytes());
    let mk = format!("'{}' '{}'", python.display(), mkmask.display());
    let tools: [(&str, String); 7] = [
        (
            "mri_synthseg",
            format!(
                r#"while [ $# -gt 0 ]; do case "$1" in --i) i=$2;; --o) o=$2;; --vol) v=$2;; --qc) q=$2;; esac; shift; done
{mk} "$i" "$o" map || exit 1
printf 'subject,total intracranial\nx,1500000\n' > "$v"
printf 'subject,general white matter,general grey matter,general csf\nx,0.9,0.9,0.9\n' > "$q""#
            ),
        ),
        ("sbtResliceLike", r#"printf x > "$3""#.to_string()),
        (
            "segment_wmh",
            format!(r#"printf x > "$3"; {mk} "$1" "$(dirname "$3")/thr_wmh.nii.gz" blobs"#),
        ),
        (
            "segment_pvs",
            format!(r#"printf x > "$4"; {mk} "$1" "$(dirname "$4")/thr_pvs.nii.gz" blobs"#),
        ),
        // SAMSEG's map, written on its first input's grid, then saved as
        // the label map; its folder read for its measures; the FLAIR's
        // resampling written as anything
        (
            "run_samseg",
            format!(
                r#"while [ $# -gt 0 ]; do case "$1" in -i) [ -n "${{t:-}}" ] || t=$2;; -o) o=$2;; esac; shift; done; mkdir -p "$o"; {mk} "$t" "$o/seg.mgz" samseg"#
            ),
        ),
        (
            "fspython",
            r#"for l; do :; done
case "$2" in
*resample_like*) printf x > "$l";;
*json.dumps*) echo '{"Intra-Cranial": 1500000.0, "Lesions": 1200.0}';;
*) cp "$3" "$l";;
esac"#
                .to_string(),
        ),
        (
            "lst",
            format!(
                r#"while [ $# -gt 0 ]; do case "$1" in --flair) fl=$2;; --output) o=$2;; esac; shift; done; mkdir -p "$o"
{mk} "$fl" "$o/space-flair_seg-lst.nii.gz" blobs || exit 1
{mk} "$fl" "$o/space-flair_desc-annotated_seg-lst.nii.gz" regions || exit 1
printf 'Num_Lesions,Num_Vox,Lesion_Volume\n2,9,9.0\n' > "$o/lesion_stats.csv""#
            ),
        ),
    ];
    // python3 runs the stand-in podman too: only segcsvd's nibabel step,
    // the volumes of the masks it is given in pairs and the numbers and
    // words beside them, is stood in for
    let python3 = format!(
        r#"case "$2" in
*nibabel*json.dumps*) shift 2; s=; while [ $# -gt 1 ]; do v=1.0; case "$1" in *_volume) [ -s "$2" ] || exit 1;; *) v=$2; case "$v" in *[!0-9.]*) v="\"$v\"";; esac;; esac; s="$s${{s:+, }}\"$1\": $v"; shift 2; done; echo "{{$s}}"; exit 0;;
esac
exec '{}' "$@""#,
        python.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for (tool, body) in &tools {
            let f = lab
                .bin
                .file(tool, format!("#!/bin/sh\n{body}\n").as_bytes());
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let f = lab
            .bin
            .file("python3", format!("#!/bin/sh\n{python3}\n").as_bytes());
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // each stack's series, the T1w ending .1 and the FLAIR .2
    let series_of = |stack: i64| -> String {
        lab.store()
            .query(
                &format!(
                    "SELECT se.series_instance_uid FROM stack st JOIN series se ON se.id = st.series_id WHERE st.id = {stack}"
                ),
                &[],
            )
            .unwrap()[0]
            .text(0)
            .unwrap()
            .to_string()
    };
    // what each mask output must be tied to, and the part sets with the
    // parts each holds: the map's three structures, and SAMSEG's 99 too;
    // two lesions everywhere; LST-AI's regions 1 and 3
    type Masks<'a> = &'a [(&'a str, Option<&'a str>, &'a [(&'a str, i64)])];
    let expect: [(&str, Masks<'_>); 4] = [
        (
            "synthseg",
            &[(
                "_desc-synthseg_dseg.nii.gz",
                Some("t1w"),
                &[("structures", 3)],
            )],
        ),
        (
            "segcsvd",
            &[
                ("_label-WMH_desc-segcsvd_mask.nii.gz", None, &[("wmh", 2)]),
                (
                    "_label-PVS_desc-segcsvd_mask.nii.gz",
                    Some("t1w"),
                    &[("pvs", 2)],
                ),
            ],
        ),
        (
            "samseg-lesions",
            &[(
                "_desc-samseg_dseg.nii.gz",
                Some("t1w"),
                &[("lesions", 2), ("structures", 4)],
            )],
        ),
        (
            "lst-ai",
            &[
                (
                    "_label-lesion_desc-lstai_mask.nii.gz",
                    Some("flair"),
                    &[("lesions", 2)],
                ),
                (
                    "_desc-lstai_dseg.nii.gz",
                    Some("flair"),
                    &[("lesions", 2), ("regions", 2)],
                ),
            ],
        ),
    ];
    let mut synthseg = Value::Null;
    for (name, masks) in expect {
        let v = lab.json(&["run", name, "--select", "selection:every@1", "--json"]);
        assert_eq!(v["status"], "done", "{name}: {v}");
        assert_eq!(v["summary"]["units"]["succeeded"], 2, "{name}: {v}");
        let rows = lab.json(&[
            "derivative",
            "list",
            "--run",
            &v["id"].to_string(),
            "--json",
        ]);
        if name == "synthseg" {
            synthseg = v["id"].clone();
        }
        // record 57 P11: segcsvd names the SynthSeg it read, and, its
        // label map tied to the T1w, the contrast that run read
        if name == "segcsvd" {
            let tables: Vec<Value> = rows
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|d| d["path"].as_str())
                .filter(|p| p.ends_with("_desc-segcsvd_volumes.json"))
                .map(|p| {
                    serde_json::from_slice(&std::fs::read(lab.work.path().join(p)).unwrap())
                        .unwrap()
                })
                .collect();
            assert_eq!(tables.len(), 2, "{rows}");
            for t in &tables {
                assert_eq!(t["synthseg_run"], synthseg, "{t}");
                assert_eq!(t["synthseg_robust"], 1, "{t}");
                assert_eq!(t["synthseg_contrast"], "T1w", "{t}");
            }
        }
        for (suffix, role, sets) in masks {
            let made: Vec<i64> = rows
                .as_array()
                .unwrap()
                .iter()
                .filter(|d| d["path"].as_str().is_some_and(|p| p.ends_with(suffix)))
                .map(|d| d["id"].as_i64().unwrap())
                .collect();
            assert_eq!(made.len(), 2, "{name}: one {suffix} a session: {rows}");
            for id in made {
                let shown = lab.json(&["derivative", "show", &id.to_string(), "--json"]);
                assert_eq!(shown["kind"], "mask", "{name}: {shown}");
                assert_eq!(shown["grid_link"], "same", "{name} {suffix}: {shown}");
                let stack = shown["grid_stack_id"].as_i64().unwrap();
                let uid = series_of(stack);
                match role {
                    Some("t1w") => assert!(uid.ends_with(".1"), "{name}: on the T1w: {uid}"),
                    Some(_) => assert!(uid.ends_with(".2"), "{name}: on the FLAIR: {uid}"),
                    // the lab's T1w and FLAIR share one lattice, so the
                    // WMH's matches both, and either is its scan
                    None => assert!(uid.ends_with(".1") || uid.ends_with(".2"), "{uid}"),
                }
                let got: Vec<(&str, i64)> = shown["part_sets"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| (s["key"].as_str().unwrap(), s["count"].as_i64().unwrap()))
                    .collect();
                assert_eq!(got, *sets, "{name} {suffix}: {shown}");
            }
        }
    }
}

/// The manifest `digest` of `repository` (`docker.io/<path>` or
/// `ghcr.io/<path>`) is served to a client with no credentials, and the
/// registry answers that very digest.
fn registry_serves(repository: &str, digest: &str) {
    let (token_url, manifest_url) = if let Some(path) = repository.strip_prefix("docker.io/") {
        (
            format!(
                "https://auth.docker.io/token?service=registry.docker.io&scope=repository:{path}:pull"
            ),
            format!("https://registry-1.docker.io/v2/{path}/manifests/{digest}"),
        )
    } else if let Some(path) = repository.strip_prefix("ghcr.io/") {
        (
            format!("https://ghcr.io/token?service=ghcr.io&scope=repository:{path}:pull"),
            format!("https://ghcr.io/v2/{path}/manifests/{digest}"),
        )
    } else {
        panic!("a registry this test does not ask: {repository}");
    };
    let mut token = ureq::get(token_url).call().unwrap();
    let token: Value = serde_json::from_str(&token.body_mut().read_to_string().unwrap()).unwrap();
    let answer = ureq::head(manifest_url)
        .header(
            "Authorization",
            format!("Bearer {}", token["token"].as_str().unwrap()),
        )
        .header(
            "Accept",
            "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json, application/vnd.oci.image.manifest.v1+json",
        )
        .call()
        .unwrap_or_else(|e| panic!("{repository}@{digest}: {e}"));
    assert_eq!(answer.status(), 200, "{repository}@{digest}");
    let served = answer
        .headers()
        .get("docker-content-digest")
        .and_then(|v| v.to_str().ok());
    assert_eq!(served, Some(digest), "{repository}");
}

/// The digests the LST-AI image names are pinned by manifests their
/// registries still serve (record 55 H3, P1): the image the thin image is
/// built on, named by the Dockerfile's `LST_NAME` and `LST_DIGEST` (Docker
/// Hub), and the image the descriptor pins, which is that one until
/// `scripts/publish-lst-ai.sh --pin` writes the thin image's digest (then
/// `ghcr.io/kineuro/nils-lst-ai`). They ask the registries, so they need
/// the network: run by name with `--ignored`.
#[test]
#[ignore = "asks Docker Hub and ghcr.io: run by hand"]
fn the_lst_ai_image_digests_resolve_at_their_registries() {
    let dockerfile = std::fs::read_to_string(repo().join("pipelines/lst-ai/Dockerfile")).unwrap();
    let arg = |name: &str| {
        dockerfile
            .lines()
            .find_map(|l| l.strip_prefix(&format!("ARG {name}=")))
            .unwrap_or_else(|| panic!("the Dockerfile has no ARG {name}"))
            .to_string()
    };
    let (base, base_digest) = (arg("LST_NAME"), arg("LST_DIGEST"));
    let text = std::fs::read_to_string(repo().join("pipelines/lst-ai/nils.job.yml")).unwrap();
    assert!(
        text.contains(&base_digest),
        "the descriptor names the image the Dockerfile builds on"
    );
    let d = nils_pipeline::descriptor::parse(&text).unwrap();
    registry_serves(&base, &base_digest);
    registry_serves(&d.image.repository, &d.image.digest);
}

/// Record 49 A4's proof: an engine started on a fresh registry seeds the
/// starter catalog, each version marked as a starter and each image pinned;
/// a second start adds nothing, a person's own version is never gone over,
/// and the setting turns the seeding off.
#[test]
fn the_starter_catalog_is_seeded_at_the_engine_s_start() {
    if !have("python3") {
        eprintln!("python3 is not installed; the lab needs it, so this test is skipped");
        return;
    }
    let lab = Lab::new("pipelines-starter");
    let before = lab.json(&["pipeline", "starter", "--json"]);
    assert_eq!(before["seeding"], "on");
    assert!(
        before["starters"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["state"] == "absent"),
        "{before}"
    );
    let server = Server::start(&lab);
    let (status, cat) = server.call("GET", "/api/pipelines", None, OPERATOR);
    assert_eq!(status, 200, "{cat}");
    let names: Vec<&str> = cat["pipelines"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["starter"] == true)
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "freesurfer-recon-all",
            "freesurfer-recon-all-clinical",
            "lst-ai",
            "mriqc",
            "n4-bias-correction",
            "registration-ants",
            "registration-robust",
            "registration-synthmorph",
            "samseg-lesions",
            "segcsvd",
            "synthseg",
            "synthstrip"
        ],
        "{cat}"
    );
    for p in cat["pipelines"].as_array().unwrap() {
        assert_eq!(p["origin"], "starter", "{p}");
        assert!(p["image"].as_str().unwrap().contains("@sha256:"), "{p}");
    }
    drop(server);
    // a second start adds nothing
    let server = Server::start(&lab);
    let (_, again) = server.call("GET", "/api/pipelines", None, OPERATOR);
    assert_eq!(again["pipelines"].as_array().unwrap().len(), 12, "{again}");
    drop(server);
    let listed = lab.json(&["pipeline", "starter", "--json"]);
    for s in listed["starters"].as_array().unwrap() {
        assert!(
            s["state"]
                .as_str()
                .unwrap()
                .starts_with("in the catalog as"),
            "{s}"
        );
    }
    // a person's own version of a starter is left as it is
    let mine = std::fs::read_to_string(repo().join("pipelines/synthstrip/nils.job.yml"))
        .unwrap()
        .replace("default-value: 2\n", "default-value: 3\n");
    let v = lab.add_descriptor("synthstrip-mine", &mine);
    assert_eq!(v["label"], "synthstrip@2", "{v}");
    assert_eq!(v["starter"], false, "{v}");
    let listed = lab.json(&["pipeline", "starter", "--seed", "--json"]);
    assert!(listed["added"].as_array().unwrap().is_empty(), "{listed}");
    let state = listed["starters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "synthstrip")
        .unwrap()["state"]
        .clone();
    assert_eq!(state, "in the catalog as synthstrip@1", "{listed}");

    // the setting turns it off, on a registry that has none yet
    let fresh = Lab::new("pipelines-starter-off");
    fresh.ok(&["pipeline", "starter", "--off"], None);
    let server = Server::start(&fresh);
    let (_, none) = server.call("GET", "/api/pipelines", None, OPERATOR);
    assert!(none["pipelines"].as_array().unwrap().is_empty(), "{none}");
    drop(server);
    let text = fresh.ok(&["pipeline", "starter"], None);
    assert!(
        text.contains("seeding at the engine's start: off"),
        "{text}"
    );
}

/// A pipeline of the bids layout that reads each session's T1w, one unit a
/// session, as the N4 starter does.
const NEEDS_T1W: &str = r#"name: needs-t1w
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/needs-t1w@sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"
command-line: |
  python3 -c '
  import glob, os, shutil, sys
  src, out = sys.argv[1], sys.argv[2]
  n = 0
  for t in sorted(glob.glob(src + "/sub-*/ses-*/anat/*_T1w.nii.gz")):
      rel = os.path.relpath(t, src)
      d = os.path.join(out, os.path.dirname(rel)); os.makedirs(d, exist_ok=True)
      shutil.copy(t, os.path.join(d, os.path.basename(rel).replace("_T1w", "_desc-n4_T1w")))
      n += 1
  sys.exit(0 if n else 3)
  ' [InputDataset] [OutputLocation]
x-nils:
  analysis-level: session
  input: {layout: bids, roles: [t1w]}
  units: apart
  outputs:
    - id: n4
      kind: output
      path-template: "sub-{subject}/ses-{session}/anat/*_desc-n4_T1w.nii.gz"
  needs: {cores: 1, memory-gb: 1, unit-minutes: 2}
"#;

/// Record 49 A3, as the group's install found it: the pre-flight counted
/// one unit more than the run had, and called three sessions ready whose
/// T1w pick the release writes as a FLAIR, which the run then failed. Since
/// Nima's ruling on T1-weighted FLAIR (record 49, mri@0.5.0) a T1-FLAIR is
/// no candidate T1w, so it is never picked and never released as the T1w.
/// Two synthetic people beside the two whole sessions: P3 holds only a
/// T1-weighted FLAIR, which no pick takes, so the input leaves it out and
/// P3 is no unit; P4 holds only a T2 FLAIR, picked as its FLAIR, so P4 is a
/// unit with no T1w. The pre-flight counts the units the release makes,
/// names P4's session as missing its T1w, and the run skips it rather than
/// failing it.
#[test]
fn the_preflight_and_the_run_agree_on_units_and_a_t1_flair_is_no_t1w() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    const BOTH: &[(&str, &str, &str)] = &[
        ("1", "t1_mprage_sag", "MPRAGE"),
        ("2", "t2_flair_sag", "FLAIR"),
    ];
    let src = tree_of(
        |patient, n, slice| format!("{patient}/{n}/{slice}"),
        &[
            ("P1", "20220115", "1.2.826.0.1.3680043.8.498.71", BOTH),
            ("P2", "20230310", "1.2.826.0.1.3680043.8.498.72", BOTH),
            (
                "P3",
                "20230412",
                "1.2.826.0.1.3680043.8.498.73",
                &[("1", "t1_flair_sag", "T1 FLAIR")],
            ),
            (
                "P4",
                "20230519",
                "1.2.826.0.1.3680043.8.498.74",
                &[("2", "t2_flair_sag", "FLAIR")],
            ),
        ],
    );
    let lab = Lab::with_tree("pipelines-t1w-as-flair", src);
    lab.add_descriptor("needs-t1w", NEEDS_T1W);
    let pre = lab.json(&[
        "run",
        "needs-t1w",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
    ]);
    assert_eq!(pre["stacks"], 6, "{pre}");
    assert_eq!(pre["units"]["total"], 3, "{pre}");
    // P3's T1-FLAIR is picked for no role, so the input leaves it out
    assert_eq!(pre["left_out"]["stacks"], 1, "{pre}");
    assert!(
        pre["left_out"]["why"]
            .as_str()
            .unwrap()
            .contains("no live pick takes it"),
        "{pre}"
    );
    // P4 has no T1w
    assert_eq!(pre["units"]["missing"], 1, "{pre}");
    assert_eq!(pre["units"]["ready"], 2, "{pre}");
    let missing = pre["missing"][0]["unit"].as_str().unwrap().to_string();
    let why = pre["missing"][0]["why"][0].as_str().unwrap();
    assert!(why.contains("t1w"), "{pre}");
    assert!(!why.contains("released as FLAIR"), "{pre}");
    assert!(lab.podman_runs().is_empty());

    // the run has the units the pre-flight counted, runs the two ready and
    // skips the one missing its T1w, which is no failure and no review item
    let v = lab.json(&[
        "run",
        "needs-t1w",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    let units = &v["summary"]["units"];
    assert_eq!(units["total"], pre["units"]["total"], "{v}");
    assert_eq!(units["succeeded"], pre["units"]["ready"], "{v}");
    assert_eq!(units["skipped"], pre["units"]["missing"], "{v}");
    assert_eq!(units["missing_input"], 1, "{v}");
    assert_eq!(units["failed"], 0, "{v}");
    assert_eq!(v["status"], "done", "{v}");
    assert_eq!(v["exit_code"], 0, "{v}");
    assert!(
        v["summary"]["review_items"].as_array().unwrap().is_empty(),
        "{v}"
    );
    assert_eq!(
        lab.podman_runs().len(),
        2,
        "the skipped unit had no container"
    );
    let skipped: Vec<&Value> = v["units_run"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|u| u["status"] == "skipped")
        .collect();
    assert_eq!(skipped.len(), 1, "{v}");
    assert_eq!(skipped[0]["unit"], missing.as_str(), "{v}");
    assert_eq!(skipped[0]["attempts"], 0, "{v}");
    let outcome = lab
        .store()
        .query("SELECT outcome FROM pipeline_unit WHERE attempts = 0", &[])
        .unwrap()[0]
        .text(0)
        .unwrap()
        .to_string();
    assert!(outcome.contains("missing an input"), "{outcome}");
}

/// Record 49 R7, as Nima corrected it: a run's outputs go to the lane's
/// output place and its scratch to its scratch place. Unset, both are the
/// first working place, as before; set, the derivatives a run registers
/// lie under the output place and are its rows', and the run's input,
/// units' folders and logs lie under the scratch place; the run records
/// both, and a place that is not an active working place is refused.
#[test]
fn the_lane_puts_a_run_s_outputs_and_its_scratch_where_it_names() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-places");
    lab.add_descriptor("slow", &stack_slow("slow", "{cores: 1, memory-gb: 1}", ""));
    let results = TempDir::new("pipelines-places-results");
    let results_path = results.path().to_str().unwrap().to_string();
    lab.ok(
        &[
            "place",
            "add",
            "results",
            &results_path,
            "--role",
            "working",
            "--fast",
        ],
        None,
    );
    let id_of = |name: &str| {
        lab.store()
            .query(&format!("SELECT id FROM place WHERE name = '{name}'"), &[])
            .unwrap()[0]
            .int(0)
            .unwrap()
    };
    let (scratch_id, results_id) = (id_of("scratch"), id_of("results"));

    // unset: the first working place for both
    let lane = lab.json(&["pipeline", "lane", "--json"]);
    assert_eq!(lane["places"]["output"], "scratch", "{lane}");
    assert_eq!(lane["places"]["scratch"], "scratch", "{lane}");
    assert_eq!(lane["places"]["output_set"], false, "{lane}");
    // a place that is not an active working place is refused
    let (good, _, err) = lab.run(&["pipeline", "lane", "--output-place", "nowhere"], None);
    assert!(!good && err.contains("no active working place"), "{err}");

    // the outputs to results, the scratch where it was
    let lane = lab.json(&["pipeline", "lane", "--output-place", "results", "--json"]);
    assert_eq!(lane["places"]["output"], "results", "{lane}");
    assert_eq!(lane["places"]["scratch"], "scratch", "{lane}");
    let text = lab.ok(&["pipeline", "lane"], None);
    assert!(text.contains("output   results"), "{text}");
    assert!(
        text.contains("scratch  scratch, the first working place"),
        "{text}"
    );
    let pre = lab.json(&[
        "run",
        "slow",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
    ]);
    assert_eq!(pre["place"], "results", "{pre}");
    assert_eq!(pre["scratch"], "scratch", "{pre}");
    let run = lab.json(&[
        "run",
        "slow",
        "--select",
        "selection:every@1",
        "--param",
        "sleep=0",
        "--json",
    ]);
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["place_id"], results_id, "{run}");
    assert_eq!(run["scratch_place_id"], scratch_id, "{run}");
    let id = run["id"].as_i64().unwrap();
    let out = results.path().join(format!("derivatives/slow/{id}"));
    assert!(out.is_dir(), "the outputs are under the output place");
    assert!(
        !lab.work
            .path()
            .join(format!("derivatives/slow/{id}"))
            .exists()
    );
    assert!(
        lab.work.path().join(format!("runs/{id}/units")).is_dir(),
        "the scratch is under the scratch place"
    );
    assert!(!results.path().join("runs").exists());
    let rows = lab
        .store()
        .query(
            &format!("SELECT place_id, path FROM derivative WHERE run_id = {id}"),
            &[],
        )
        .unwrap();
    assert_eq!(rows.len(), 4);
    for r in &rows {
        assert_eq!(r.int(0).unwrap(), results_id);
        assert!(results.path().join(r.text(1).unwrap()).is_file());
    }

    // the other way round: the scratch to results, the outputs back
    lab.ok(
        &[
            "pipeline",
            "lane",
            "--output-place",
            "default",
            "--scratch-place",
            "results",
        ],
        None,
    );
    let run = lab.json(&[
        "run",
        "slow",
        "--select",
        "selection:every@1",
        "--param",
        "sleep=0",
        "--json",
    ]);
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["place_id"], scratch_id, "{run}");
    assert_eq!(run["scratch_place_id"], results_id, "{run}");
    let id = run["id"].as_i64().unwrap();
    assert!(
        lab.work
            .path()
            .join(format!("derivatives/slow/{id}"))
            .is_dir()
    );
    assert!(results.path().join(format!("runs/{id}/units")).is_dir());
    assert!(!lab.work.path().join(format!("runs/{id}")).exists());

    // both unset again: one place, and the run records no scratch of its own
    lab.ok(&["pipeline", "lane", "--scratch-place", "default"], None);
    let run = lab.json(&[
        "run",
        "slow",
        "--select",
        "selection:every@1",
        "--param",
        "sleep=0",
        "--json",
    ]);
    assert_eq!(run["place_id"], scratch_id, "{run}");
    assert!(run["scratch_place_id"].is_null(), "{run}");
}

/// Run `test` over a lab on SQLite, and again on Postgres where
/// `NILS_TEST_POSTGRES_DSN` names one, in a schema of its own that is
/// dropped before and after.
fn on_both(name: &str, schema: &str, test: impl Fn(&Lab)) {
    on_both_over(name, schema, tree, test);
}

/// [`on_both`] over the files `src` makes, made afresh for each lab.
fn on_both_over(name: &str, schema: &str, src: impl Fn() -> TempDir, test: impl Fn(&Lab)) {
    test(&Lab::with_tree(name, src()));
    let Some(dsn) = std::env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
        return;
    };
    let drop = || {
        let mut store = nils_registry::Store::connect_postgres(&dsn, schema).expect("connect");
        store
            .batch(&format!(
                "DROP SCHEMA IF EXISTS {schema} CASCADE; DROP SCHEMA IF EXISTS {schema}_linkage CASCADE"
            ))
            .expect("drop");
    };
    drop();
    test(&Lab::with_backend(
        &format!("{name}-pg"),
        src(),
        Some((dsn.clone(), schema.to_string())),
    ));
    drop();
}

/// A run's `stacks.json`, or a unit's where `unit` names one.
fn stacks_json(lab: &Lab, run: i64, unit: Option<&str>) -> Value {
    let dir = lab.work.path().join("runs").join(run.to_string());
    let file = match unit {
        Some(u) => dir.join("units").join(u).join("input/stacks.json"),
        None => dir.join("input/stacks.json"),
    };
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{file:?}: {e}"));
    serde_json::from_str(&text).unwrap()
}

/// Record 50 E1: a stacks input that asks for the header (`x-nils.input.
/// header`) finds each stack's fingerprint columns, its classification rows
/// by axis, its first ingest batch and its subject's open cohorts in
/// `stacks.json`, together and apart; without the flag the file is what it
/// was, the same entries with no header.
#[test]
fn a_stacks_input_carries_each_stack_s_header_when_it_asks() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both("pipelines-header", "nils_pipelines_header", |lab| {
        let image = format!("example.org/stack-echo@sha256:{}", "a".repeat(64));
        let plain = stack_echo(&image);
        lab.add_descriptor("stack-echo", &plain);
        let with_header = plain
            .replace("name: stack-echo", "name: stack-head")
            .replace(
                "input: {layout: stacks}",
                "input: {layout: stacks, header: true}",
            );
        lab.add_descriptor("stack-head", &with_header);
        lab.add_descriptor(
            "stack-head-apart",
            &with_header
                .replace("name: stack-head", "name: stack-head-apart")
                .replace(
                    "  needs: {gpu: optional}",
                    "  units: apart\n  needs: {gpu: optional}",
                ),
        );

        // cohorts: two open memberships of one subject and one it left
        let mut store = lab.store();
        let (cohort, member) = (store.qualified("cohort"), store.qualified("cohort_member"));
        let stack_t = store.qualified("stack");
        let series_t = store.qualified("series");
        let first = store
            .query(
                &format!(
                    "SELECT st.id, se.subject_id FROM {stack_t} st JOIN {series_t} se ON se.id = st.series_id ORDER BY st.id"
                ),
                &[],
            )
            .unwrap();
        let (stack1, subject1) = (first[0].int(0).unwrap(), first[0].int(1).unwrap());
        for name in ["north", "alpha", "gone"] {
            store
                .execute(
                    &format!(
                        "INSERT INTO {cohort} (name, owner, created_at) VALUES ('{name}', 'anna', '2026-09-01T00:00:00Z')"
                    ),
                    &[],
                )
                .unwrap();
            let left = if name == "gone" {
                "'2026-09-02T00:00:00Z'"
            } else {
                "NULL"
            };
            store
                .execute(
                    &format!(
                        "INSERT INTO {member} (cohort_id, subject_id, joined_at, left_at, source) \
                         SELECT id, {subject1}, '2026-09-01T00:00:00Z', {left}, 'manual' FROM {cohort} WHERE name = '{name}'"
                    ),
                    &[],
                )
                .unwrap();
        }

        let run = |name: &str| -> i64 {
            let r = lab.json(&["run", name, "--select", "selection:every@1", "--json"]);
            assert_eq!(r["status"], "done", "{r}");
            r["id"].as_i64().unwrap()
        };
        let off = stacks_json(lab, run("stack-echo"), None);
        let on = stacks_json(lab, run("stack-head"), None);
        let entries = on["stacks"].as_array().unwrap();
        assert_eq!(entries.len(), 4);

        // without the flag, no header; with it, the same entries and a header
        let mut stripped = on.clone();
        for e in stripped["stacks"].as_array_mut().unwrap() {
            assert!(e.as_object_mut().unwrap().remove("header").is_some(), "{e}");
        }
        assert_eq!(stripped, off, "the header is all the flag adds");
        for e in off["stacks"].as_array().unwrap() {
            let mut keys: Vec<String> = e.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(
                keys,
                [
                    "body_part",
                    "files",
                    "modality",
                    "orientation",
                    "series_id",
                    "slices",
                    "stack_id",
                    "subject_id",
                    "technique",
                    "unit"
                ],
                "the keys a stacks.json had before record 50"
            );
        }

        let fp_t = store.qualified("stack_fingerprint");
        let axis_t = store.qualified("classification_axis");
        let batch_t = store.qualified("ingest_batch");
        for e in entries {
            let stack = e["stack_id"].as_i64().unwrap();
            let h = &e["header"];
            let mut keys: Vec<String> = h.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(
                keys,
                ["batch", "classification", "cohorts", "fingerprint"],
                "{h}"
            );
            // the fingerprint's named columns, as the registry holds them
            let fp = &h["fingerprint"];
            assert_eq!(fp.as_object().unwrap().len(), 22, "{fp}");
            let row = store
                .query(
                    &format!(
                        "SELECT manufacturer, modality, orientation, rows, columns, n_slices, pixel_spacing_row, text_series_description_ci, receive_coil_name FROM {fp_t} WHERE stack_id = {stack}"
                    ),
                    &[],
                )
                .unwrap();
            let row = &row[0];
            assert_eq!(fp["manufacturer"], json!(row.opt_text(0).unwrap()));
            assert_eq!(fp["manufacturer"], "SYNTHETIC");
            assert_eq!(fp["modality"], "MR");
            assert_eq!(fp["orientation"], json!(row.text(2).unwrap()));
            assert_eq!(fp["rows"], 32);
            assert_eq!(fp["columns"], 32);
            assert_eq!(fp["n_slices"], json!(row.opt_int(5).unwrap()));
            assert_eq!(fp["pixel_spacing_row"], json!(8.0));
            assert_eq!(
                fp["text_series_description_ci"],
                json!(row.opt_text(7).unwrap())
            );
            assert!(
                fp["text_series_description_ci"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("t1_mprage") || t.starts_with("t2_flair")),
                "{fp}"
            );
            assert_eq!(fp["receive_coil_name"], Value::Null, "no coil in the tree");
            // every classification row, by axis
            let rows = store
                .query(
                    &format!(
                        "SELECT axis, value, confidence, tier FROM {axis_t} WHERE stack_id = {stack} ORDER BY axis, id"
                    ),
                    &[],
                )
                .unwrap();
            let class = h["classification"].as_object().unwrap();
            assert_eq!(
                class
                    .values()
                    .map(|v| v.as_array().unwrap().len())
                    .sum::<usize>(),
                rows.len(),
                "{h}"
            );
            for (i, r) in rows.iter().enumerate() {
                let axis = r.text(0).unwrap();
                let before = rows[..i]
                    .iter()
                    .filter(|q| q.text(0).unwrap() == axis)
                    .count();
                let got = &class[axis][before];
                assert_eq!(got["value"], json!(r.opt_text(1).unwrap()), "{axis}");
                assert_eq!(got["confidence"], json!(r.double(2).unwrap()), "{axis}");
                assert_eq!(got["tier"], json!(r.text(3).unwrap()), "{axis}");
            }
            assert_eq!(e["technique"], class["technique"][0]["value"], "{h}");
            // the first batch, by name
            let batch = store
                .query(
                    &format!(
                        "SELECT b.name FROM {stack_t} st JOIN {batch_t} b ON b.id = st.first_batch_id WHERE st.id = {stack}"
                    ),
                    &[],
                )
                .unwrap();
            assert_eq!(h["batch"], json!(batch[0].text(0).unwrap()));
            // the open cohorts of its subject, sorted; a left one is not there
            if e["subject_id"] == json!(subject1) {
                assert_eq!(h["cohorts"], json!(["alpha", "north"]), "{h}");
            } else {
                assert_eq!(h["cohorts"], json!([]), "{h}");
            }
        }
        assert!(entries.iter().any(|e| e["stack_id"] == json!(stack1)));

        // apart: each unit's own stacks.json carries its stack's header
        let apart = run("stack-head-apart");
        for e in entries {
            let unit = e["unit"].as_str().unwrap();
            let own = stacks_json(lab, apart, Some(unit));
            assert_eq!(own["stacks"].as_array().unwrap().len(), 1);
            assert_eq!(own["stacks"][0]["header"], e["header"], "{unit}");
        }
    });
}

/// [`tree`] and a third person's Enhanced MR file of eight frames in two
/// orientations, four axial and four sagittal, each where it sits: one file
/// that is two stacks, each given its own frames (record 37 S8).
fn tree_with_frames() -> TempDir {
    let dir = tree();
    let root = "1.2.826.0.1.3680043.8.498.73";
    let (study, series, sop) = (
        format!("{root}.1"),
        format!("{root}.1.3"),
        format!("{root}.1.3.1"),
    );
    let per_frame: Vec<Vec<synth::Elem>> = (0..8u32)
        .map(|i| {
            let (iop, ipp) = if i < 4 {
                ("1\\0\\0\\0\\1\\0", format!("-4\\-4\\{}", 5 * i))
            } else {
                ("0\\1\\0\\0\\0\\-1", format!("{}\\-4\\4", 5 * (i - 4)))
            };
            vec![
                synth::fg_orientation(iop),
                synth::fg(
                    tags::PLANE_POSITION_SEQUENCE,
                    vec![synth::text(tags::IMAGE_POSITION_PATIENT, VR::DS, &ipp)],
                ),
            ]
        })
        .collect();
    let shared = vec![synth::fg(
        tags::PIXEL_MEASURES_SEQUENCE,
        vec![
            synth::text(tags::PIXEL_SPACING, VR::DS, "0.5\\0.5"),
            synth::text(tags::SLICE_THICKNESS, VR::DS, "5"),
        ],
    )];
    let mut e = synth::enhanced_mr(&study, &series, &sop, shared, per_frame);
    e.extend([
        synth::text(tags::PATIENT_ID, VR::LO, "P3"),
        synth::text(tags::STUDY_DATE, VR::DA, "20240101"),
        synth::text(tags::SERIES_TIME, VR::TM, "091415"),
        synth::text(tags::SERIES_DESCRIPTION, VR::LO, "t2_tse"),
        synth::text(tags::PROTOCOL_NAME, VR::LO, "T2 TSE"),
        synth::text(tags::MANUFACTURER, VR::LO, "SYNTHETIC"),
        synth::text(tags::IMAGE_TYPE, VR::CS, "ORIGINAL\\PRIMARY\\M\\NONE"),
        synth::us(tags::ROWS, 16),
        synth::us(tags::COLUMNS, 16),
    ]);
    dir.file(
        "P3/3/1",
        &synth::part10(&synth::enhanced_meta(&sop), &e, true),
    );
    dir
}

/// Record 55 E2: a stacks input that asks for the geometry (`x-nils.input.
/// geometry`) finds, in `stacks.json`, each stack's orientation, slice
/// thickness and spacing, and each of its files their own position, pixel
/// spacing, matrix, number and frame count, as the registry read them from
/// the headers: a single-frame file and both stacks of a file whose frames
/// hold two orientations, together and apart, alone or beside the header.
/// Without the flag the file is what it was.
#[test]
fn a_stacks_input_carries_each_file_s_geometry_when_it_asks() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both_over(
        "pipelines-geometry",
        "nils_pipelines_geometry",
        tree_with_frames,
        |lab| {
            let image = format!("example.org/stack-echo@sha256:{}", "a".repeat(64));
            let plain = stack_echo(&image);
            lab.add_descriptor("stack-echo", &plain);
            let with_geometry = plain
                .replace("name: stack-echo", "name: stack-geo")
                .replace(
                    "input: {layout: stacks}",
                    "input: {layout: stacks, geometry: true}",
                );
            lab.add_descriptor("stack-geo", &with_geometry);
            lab.add_descriptor(
                "stack-geo-apart",
                &with_geometry
                    .replace("name: stack-geo", "name: stack-geo-apart")
                    .replace(
                        "  needs: {gpu: optional}",
                        "  units: apart\n  needs: {gpu: optional}",
                    ),
            );
            lab.add_descriptor(
                "stack-both",
                &with_geometry
                    .replace("name: stack-geo", "name: stack-both")
                    .replace(
                        "input: {layout: stacks, geometry: true}",
                        "input: {layout: stacks, header: true, geometry: true}",
                    ),
            );
            let run = |name: &str| -> i64 {
                let r = lab.json(&["run", name, "--select", "selection:every@1", "--json"]);
                assert_eq!(r["status"], "done", "{r}");
                r["id"].as_i64().unwrap()
            };
            let off = stacks_json(lab, run("stack-echo"), None);
            let geo_run = run("stack-geo");
            let on = stacks_json(lab, geo_run, None);
            // with the geometry the file is compact, three to four times
            // smaller than pretty-printed; without it, as before
            let text = |r: i64| {
                std::fs::read_to_string(
                    lab.work
                        .path()
                        .join("runs")
                        .join(r.to_string())
                        .join("input/stacks.json"),
                )
                .unwrap()
            };
            assert!(!text(geo_run).contains('\n'), "compact with the geometry");
            assert!(
                text(run("stack-echo")).contains("\n  "),
                "pretty without it"
            );
            let entries = on["stacks"].as_array().unwrap();
            assert_eq!(
                entries.len(),
                6,
                "four stacks of single frames, two of one file"
            );

            // without the flag, no geometry; with it, the same entries and
            // the geometry of each stack and each file
            let strip = |doc: &Value| -> Value {
                let mut doc = doc.clone();
                // P1b: a run of whole sessions lists no context
                let context = doc.as_object_mut().unwrap().remove("context");
                assert_eq!(context, Some(json!([])), "{doc}");
                for e in doc["stacks"].as_array_mut().unwrap() {
                    let e = e.as_object_mut().unwrap();
                    assert!(e.remove("geometry").is_some(), "{e:?}");
                    for f in e.get_mut("files").unwrap().as_array_mut().unwrap() {
                        assert!(
                            f.as_object_mut().unwrap().remove("geometry").is_some(),
                            "{f}"
                        );
                    }
                }
                doc
            };
            assert_eq!(strip(&on), off, "the geometry is all the flag adds");
            assert!(off.get("context").is_none(), "{off}");
            for e in off["stacks"].as_array().unwrap() {
                assert!(e.get("geometry").is_none(), "{e}");
                for f in e["files"].as_array().unwrap() {
                    assert!(f.get("geometry").is_none(), "{f}");
                }
            }

            let numbers = |text: Option<&str>| -> Value {
                text.map_or(Value::Null, |t| {
                    json!(
                        t.split('\\')
                            .map(|v| v.trim().parse::<f64>().unwrap())
                            .collect::<Vec<_>>()
                    )
                })
            };
            let mut store = lab.store();
            let stack_t = store.qualified("stack");
            let fp_t = store.qualified("stack_fingerprint");
            let instance_t = store.qualified("instance");
            let file_t = store.qualified("source_file");
            let frame_t = store.qualified("instance_frame");
            let series_t = store.qualified("series");
            let mut studies: std::collections::BTreeSet<i64> = Default::default();
            let mut orientations: Vec<Value> = Vec::new();
            let mut framed = 0;
            for e in entries {
                let stack = e["stack_id"].as_i64().unwrap();
                // the stack's own orientation, and its fingerprint's slices
                let g = &e["geometry"];
                let mut keys: Vec<&String> = g.as_object().unwrap().keys().collect();
                keys.sort();
                assert_eq!(
                    keys,
                    [
                        "image_orientation_patient",
                        "image_type",
                        "n_instances",
                        "sealed",
                        "slice_thickness",
                        "sop_class_uid",
                        "spacing_between_slices",
                        "study"
                    ],
                    "{g}"
                );
                let row = store
                    .query(
                        &format!(
                            "SELECT st.image_orientation_patient, fp.slice_thickness, fp.spacing_between_slices, \
                             se.study_id, st.image_type, fp.sop_class_uid, st.n_instances \
                             FROM {stack_t} st JOIN {series_t} se ON se.id = st.series_id \
                             LEFT JOIN {fp_t} fp ON fp.stack_id = st.id WHERE st.id = {stack}"
                        ),
                        &[],
                    )
                    .unwrap();
                // P1b: the stack's study, image type, SOP class and count,
                // as the registry holds them, and unsealed
                assert_eq!(g["study"], json!(row[0].int(3).unwrap()), "{g}");
                assert_eq!(g["image_type"], json!(row[0].opt_text(4).unwrap()), "{g}");
                assert!(g["image_type"].is_string(), "{g}");
                assert_eq!(
                    g["sop_class_uid"],
                    json!(row[0].opt_text(5).unwrap()),
                    "{g}"
                );
                assert!(g["sop_class_uid"].is_string(), "{g}");
                assert_eq!(g["n_instances"], json!(row[0].opt_int(6).unwrap()), "{g}");
                assert!(g["n_instances"].as_i64().unwrap() >= 1, "{g}");
                assert_eq!(g["sealed"], json!(false), "{g}");
                studies.insert(g["study"].as_i64().unwrap());
                let iop = numbers(row[0].opt_text(0).unwrap());
                assert_eq!(iop.as_array().map(Vec::len), Some(6), "{iop}");
                assert_eq!(g["image_orientation_patient"], iop, "{g}");
                assert_eq!(
                    g["slice_thickness"],
                    json!(row[0].opt_double(1).unwrap()),
                    "{g}"
                );
                assert_eq!(
                    g["spacing_between_slices"],
                    json!(row[0].opt_double(2).unwrap()),
                    "{g}"
                );
                orientations.push(iop);

                // each file's own, as its instance row holds it, found by
                // its name among the stack's files
                let rows = store
                    .query(
                        &format!(
                            "SELECT f.path, i.image_position_patient, i.pixel_spacing, i.rows, i.columns, \
                             i.instance_number, i.number_of_frames FROM {instance_t} i \
                             JOIN {file_t} f ON f.id = i.source_file_id \
                             WHERE i.stack_id = {stack} \
                             OR i.id IN (SELECT fr.instance_id FROM {frame_t} fr WHERE fr.stack_id = {stack})"
                        ),
                        &[],
                    )
                    .unwrap();
                let files = e["files"].as_array().unwrap();
                assert_eq!(files.len(), rows.len(), "{e}");
                for f in files {
                    let geo = &f["geometry"];
                    let mut keys: Vec<&String> = geo.as_object().unwrap().keys().collect();
                    keys.sort();
                    assert_eq!(
                        keys,
                        [
                            "columns",
                            "image_position_patient",
                            "instance_number",
                            "number_of_frames",
                            "pixel_spacing",
                            "rows"
                        ],
                        "{geo}"
                    );
                    let name = f["path"].as_str().unwrap().rsplit('/').next().unwrap();
                    let r = rows
                        .iter()
                        .find(|r| r.text(0).unwrap().rsplit('/').next() == Some(name))
                        .unwrap_or_else(|| panic!("no instance row for {name}"));
                    assert_eq!(
                        geo["image_position_patient"],
                        numbers(r.opt_text(1).unwrap())
                    );
                    assert_eq!(geo["pixel_spacing"], numbers(r.opt_text(2).unwrap()));
                    assert_eq!(geo["rows"], json!(r.opt_int(3).unwrap()));
                    assert_eq!(geo["columns"], json!(r.opt_int(4).unwrap()));
                    assert_eq!(geo["instance_number"], json!(r.opt_int(5).unwrap()));
                    assert_eq!(geo["number_of_frames"], json!(r.opt_int(6).unwrap()));
                    if f["frames"].is_string() {
                        // a file of frames: its matrix, its spacing and its
                        // count, and the first frame's position
                        framed += 1;
                        assert_eq!(geo["number_of_frames"], 8, "{geo}");
                        assert_eq!((&geo["rows"], &geo["columns"]), (&json!(16), &json!(16)));
                        assert_eq!(geo["pixel_spacing"], json!([0.5, 0.5]), "{geo}");
                        assert_eq!(
                            geo["image_position_patient"].as_array().map(Vec::len),
                            Some(3),
                            "{geo}"
                        );
                    } else {
                        // a single frame: where it sits is its number
                        assert_eq!(geo["number_of_frames"], Value::Null, "{geo}");
                        assert_eq!((&geo["rows"], &geo["columns"]), (&json!(32), &json!(32)));
                        // the tree's files are 32 pixels of 8 mm
                        assert_eq!(geo["pixel_spacing"], json!([8.0, 8.0]), "{geo}");
                        let n = geo["instance_number"].as_f64().unwrap();
                        assert_eq!(geo["image_position_patient"], json!([n, 0.0, 0.0]), "{geo}");
                    }
                }
            }
            assert_eq!(framed, 2, "both stacks of the file of frames");
            assert!(studies.len() >= 2, "the tree's studies apart: {studies:?}");
            for want in [
                json!([0.0, 1.0, 0.0, 0.0, 0.0, -1.0]),
                json!([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            ] {
                assert!(orientations.contains(&want), "{want} in {orientations:?}");
            }

            // apart: each unit's own stacks.json carries its stack's geometry
            let apart = run("stack-geo-apart");
            for e in entries {
                let unit = e["unit"].as_str().unwrap();
                let own = stacks_json(lab, apart, Some(unit));
                assert_eq!(own["stacks"].as_array().unwrap().len(), 1);
                assert_eq!(own["stacks"][0]["geometry"], e["geometry"], "{unit}");
                assert_eq!(own["stacks"][0]["files"], e["files"], "{unit}");
                // and the rest of its session as its context (P1b)
                let others: Vec<&Value> = own["context"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| &c["stack_id"])
                    .collect();
                let want: Vec<&Value> = entries
                    .iter()
                    .filter(|o| {
                        o["geometry"]["study"] == e["geometry"]["study"]
                            && o["stack_id"] != e["stack_id"]
                    })
                    .map(|o| &o["stack_id"])
                    .collect();
                assert_eq!(others, want, "{unit}: {own}");
            }

            // beside the header: each entry carries both, and nothing else
            let both = stacks_json(lab, run("stack-both"), None);
            let mut stripped = strip(&both);
            for e in stripped["stacks"].as_array_mut().unwrap() {
                assert!(e.as_object_mut().unwrap().remove("header").is_some(), "{e}");
            }
            assert_eq!(
                stripped, off,
                "the header and the geometry are all the flags add"
            );
            for (a, b) in both["stacks"]
                .as_array()
                .unwrap()
                .iter()
                .zip(entries.iter())
            {
                assert_eq!(a["geometry"], b["geometry"]);
                assert_eq!(a["files"], b["files"]);
            }

            // P1b: a run that holds part of a session lists the rest of it
            // as context, each MR stack with the geometry and the files'
            // geometry a run of the whole session gives it, and no path; a
            // page of --chunk 1 holds one stack of its session
            let context_of = |doc: &Value, sealed: Option<i64>| {
                let held = &doc["stacks"][0];
                let study = &held["geometry"]["study"];
                let want: Vec<Value> = entries
                    .iter()
                    .filter(|e| {
                        &e["geometry"]["study"] == study && e["stack_id"] != held["stack_id"]
                    })
                    .filter(|e| e["stack_id"].as_i64() != sealed)
                    .map(|e| {
                        let files: Vec<Value> = e["files"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|f| json!({"geometry": f["geometry"]}))
                            .collect();
                        json!({"stack_id": e["stack_id"], "modality": e["modality"],
                               "geometry": e["geometry"], "files": files})
                    })
                    .collect();
                assert_eq!(doc["context"], json!(want), "{doc}");
                want.len()
            };
            let paged = |sealed: Option<i64>| -> usize {
                let before: std::collections::BTreeSet<i64> = lab
                    .json(&["pipeline", "runs", "--limit", "100", "--json"])
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r["id"].as_i64().unwrap())
                    .collect();
                let (good, _out, err) = lab.run(
                    &[
                        "run",
                        "stack-geo",
                        "--select",
                        "selection:every@1",
                        "--chunk",
                        "1",
                        "--json",
                    ],
                    None,
                );
                assert!(good, "{err}");
                let mut listed = 0;
                let mut pages = 0;
                for r in lab
                    .json(&["pipeline", "runs", "--limit", "100", "--json"])
                    .as_array()
                    .unwrap()
                {
                    let id = r["id"].as_i64().unwrap();
                    if before.contains(&id) {
                        continue;
                    }
                    let doc = stacks_json(lab, id, None);
                    assert_eq!(doc["stacks"].as_array().unwrap().len(), 1, "{doc}");
                    if doc["stacks"][0]["stack_id"].as_i64() == sealed {
                        assert_eq!(
                            doc["context"],
                            json!([]),
                            "a sealed stack's session is not read: {doc}"
                        );
                    } else {
                        listed += context_of(&doc, sealed);
                    }
                    pages += 1;
                }
                assert_eq!(pages, entries.len());
                listed
            };
            let listed = paged(None);
            assert!(
                listed >= 2,
                "the file of frames' two stacks, each the other's context"
            );

            // P1b: a stack of a sample sealed now says so, and only it; one
            // unsealed again does not
            let sealed = entries[0]["stack_id"].as_i64().unwrap();
            let sealed_t = store.qualified("sealed_stack");
            let subject = store
                .query(
                    &format!(
                        "SELECT se.subject_id FROM {stack_t} st JOIN {series_t} se ON se.id = st.series_id \
                         WHERE st.id = {sealed}"
                    ),
                    &[],
                )
                .unwrap()[0]
                .int(0)
                .unwrap();
            store
                .execute(
                    &format!(
                        "INSERT INTO {sealed_t} (sample, stack_id, subject_id, sealed_by, sealed_at) \
                         VALUES ('test-sample@1', {sealed}, {subject}, 'test', '2026-10-11T00:00:00Z')"
                    ),
                    &[],
                )
                .unwrap();
            let after = stacks_json(lab, run("stack-geo"), None);
            for e in after["stacks"].as_array().unwrap() {
                let is = e["stack_id"].as_i64() == Some(sealed);
                assert_eq!(e["geometry"]["sealed"], json!(is), "{e}");
            }
            // and it is no part of its session's context
            paged(Some(sealed));
            store
                .execute(
                    &format!(
                        "UPDATE {sealed_t} SET unsealed_at = '2026-10-11T01:00:00Z', unsealed_by = 'test' \
                         WHERE stack_id = {sealed}"
                    ),
                    &[],
                )
                .unwrap();
            let again = stacks_json(lab, run("stack-geo"), None);
            for e in again["stacks"].as_array().unwrap() {
                assert_eq!(e["geometry"]["sealed"], json!(false), "{e}");
            }
        },
    );
}

/// Record 50 E2: `nils model keep` copies a registered model's artifact
/// into the lane's output place under derivatives/models, registered as a
/// derivative of kind model and scope model that names no subject and no
/// run; the wrong bytes and a retired model are refused, and a second keep
/// writes nothing. A run given the model mounts the kept file's folder at
/// /inputs/<input> and names the file in its manifest.
#[test]
fn a_kept_model_is_mounted_and_named_for_a_run_that_reads_it() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both("pipelines-keep", "nils_pipelines_keep", |lab| {
        let files = TempDir::new("pipelines-keep-files");
        // a name a mount would split on is kept under a safe one
        let artifact = files.file("coarse mode,r7:x.json", br#"{"mode": "coarse"}"#);
        let card = files.file(
            "card.json",
            br#"{"name": "bp-coarse", "version": "r7", "kind": "pass", "task": "axis:body_part"}"#,
        );
        let model = lab.json(&[
            "model",
            "register",
            "--card",
            card.to_str().unwrap(),
            "--artifact",
            artifact.to_str().unwrap(),
            "--json",
        ]);
        let model_id = model["id"].as_i64().unwrap();

        // the wrong bytes are refused, and nothing is written
        let other = files.file("other.json", b"{}");
        let (good, _, err) = lab.run(
            &[
                "model",
                "keep",
                "bp-coarse@r7",
                "--artifact",
                other.to_str().unwrap(),
            ],
            None,
        );
        assert!(!good);
        assert!(err.contains("not the model's artifact"), "{err}");
        assert!(!lab.work.path().join("derivatives/models").exists());

        let kept = lab.json(&[
            "model",
            "keep",
            "bp-coarse@r7",
            "--artifact",
            artifact.to_str().unwrap(),
            "--json",
        ]);
        assert_eq!(kept["kept"], true, "{kept}");
        assert_eq!(kept["kind"], "model");
        assert_eq!(kept["scope"], "model");
        assert_eq!(kept["model_id"], model_id);
        assert_eq!(kept["subject_id"], Value::Null);
        assert_eq!(kept["run_id"], Value::Null);
        assert_eq!(kept["stack_id"], Value::Null);
        assert_eq!(kept["media_type"], "application/json");
        assert!(
            kept["registered_by"]
                .as_str()
                .is_some_and(|w| w.contains("anna")),
            "{kept}"
        );
        let bytes = std::fs::read(&artifact).unwrap();
        assert_eq!(kept["sha256"], sha256(&bytes));
        assert_eq!(kept["bytes"], bytes.len());
        assert_eq!(
            kept["path"], "derivatives/models/bp-coarse-r7/coarse_mode_r7_x.json",
            "{kept}"
        );
        let copy = lab.work.path().join(kept["path"].as_str().unwrap());
        assert_eq!(std::fs::read(&copy).unwrap(), bytes);
        assert!(artifact.is_file(), "copied, never moved");
        let id = kept["id"].as_i64().unwrap();

        // again: kept already, nothing written
        let out = lab.ok(
            &[
                "model",
                "keep",
                &model_id.to_string(),
                "--artifact",
                artifact.to_str().unwrap(),
            ],
            None,
        );
        assert!(out.contains("kept already"), "{out}");
        let listed = lab.json(&["derivative", "list", "--kind", "model", "--json"]);
        assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
        assert_eq!(listed[0]["id"], id);
        let shown = lab.ok(&["derivative", "show", &id.to_string()], None);
        assert!(
            shown.contains(&format!("belongs to       model {model_id}")),
            "{shown}"
        );

        // a run given the model mounts the kept file's folder, read-only
        let descriptor = format!(
            r#"name: reads-coarse
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/reads-coarse@sha256:{}"
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  man = json.load(open(sys.argv[3] + "/manifest.json"))
  assert man["models"][0]["artifact"] == "/" + "inputs/coarse/coarse_mode_r7_x.json", man["models"]
  mode = json.load(open(sys.argv[4]))
  units = []
  for s in m["stacks"]:
      d = os.path.join(out, s["unit"]); os.makedirs(d, exist_ok=True)
      open(os.path.join(d, "mode.txt"), "w").write(mode["mode"])
      units.append({{"unit_id": s["unit"], "status": "succeeded"}})
  json.dump({{"schema_version": "1", "units": units}}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation] [Inputs] [Inputs]/coarse/coarse_mode_r7_x.json
x-nils:
  analysis-level: stack
  input: {{layout: stacks}}
  inputs:
    - {{id: coarse, type: model}}
  outputs:
    - {{id: mode, kind: output, path-template: "stack-{{stack}}/mode.txt"}}
  needs: {{gpu: optional}}
"#,
            "d".repeat(64)
        );
        lab.add_descriptor("reads-coarse", &descriptor);
        let r = lab.json(&[
            "run",
            "reads-coarse",
            "--select",
            "selection:every@1",
            "--model",
            "bp-coarse@r7",
            "--json",
        ]);
        assert_eq!(r["status"], "done", "{r}");
        let run_id = r["id"].as_i64().unwrap();
        let words = lab.podman_runs().pop().unwrap();
        let folder = copy.parent().unwrap().to_str().unwrap().to_string();
        assert!(
            pair(&words, "--volume", &format!("{folder}:/inputs/coarse:ro")),
            "{words:?}"
        );
        let manifest: Value = serde_json::from_slice(
            &std::fs::read(
                lab.work
                    .path()
                    .join("runs")
                    .join(run_id.to_string())
                    .join("inputs/manifest.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let m = &manifest["models"][0];
        assert_eq!(m["input"], "coarse");
        assert_eq!(m["model_id"], model_id);
        assert_eq!(m["artifact"], "/inputs/coarse/coarse_mode_r7_x.json");
        assert_eq!(m["card"]["name"], "bp-coarse", "the card whole: {m}");
        assert_eq!(m["card"]["task"], "axis:body_part");
        let made = lab
            .work
            .path()
            .join("derivatives/reads-coarse")
            .join(run_id.to_string());
        let one = std::fs::read_dir(&made)
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with("stack-"))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(one.path().join("mode.txt")).unwrap(),
            "coarse"
        );

        // a retired model's artifact is not kept
        lab.ok(
            &["model", "retire", "bp-coarse@r7", "--why", "a test"],
            None,
        );
        let (good, _, err) = lab.run(
            &[
                "model",
                "keep",
                "bp-coarse@r7",
                "--artifact",
                artifact.to_str().unwrap(),
            ],
            None,
        );
        assert!(!good);
        assert!(err.contains("is retired"), "{err}");

        // record 55 D4 (T22): a retired model stays runnable, from the file
        // kept while it served, so a past result can be run again
        let again = lab.json(&[
            "run",
            "reads-coarse",
            "--select",
            "selection:every@1",
            "--model",
            "bp-coarse@r7",
            "--json",
        ]);
        assert_eq!(again["status"], "done", "{again}");
        assert_ne!(again["id"], run_id, "{again}");
        let words = lab.podman_runs().pop().unwrap();
        assert!(
            pair(&words, "--volume", &format!("{folder}:/inputs/coarse:ro")),
            "{words:?}"
        );
    });
}

/// A test pipeline of the stacks layout that counts: every stack is a unit
/// that succeeded, and nothing is written but results.json.
const STACK_COUNT: &str = r#"name: stack-count
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/stack-count@sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  units = [{"unit_id": s["unit"], "status": "succeeded"} for s in m["stacks"]]
  json.dump({"schema_version": "1", "units": units}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation]
x-nils:
  analysis-level: stack
  input: {layout: stacks}
  outputs:
    - id: count
      kind: output
      path-template: "stack-{stack}/count.txt"
      media-type: text/plain
  needs: {gpu: optional}
"#;

/// Copies of the lab's first stack, `n` of them, each with one instance of
/// the first stack's first file: a registry of thousands of stacks without
/// reading thousands of files.
fn add_stacks(lab: &Lab, n: usize) {
    let mut store = lab.store();
    let stack = store.qualified("stack");
    let instance = store.qualified("instance");
    let seed = store
        .query(&format!("SELECT MIN(id) FROM {stack}"), &[])
        .unwrap()[0]
        .int(0)
        .unwrap();
    store
        .execute(
            &format!(
                "INSERT INTO {stack} (series_id, stack_index, stack_key, modality, orientation, n_instances, first_batch_id) \
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {n}) \
                 SELECT s.series_id, s.stack_index + 1000 + n.i, s.stack_key || '-syn-' || CAST(n.i AS TEXT), \
                 s.modality, s.orientation, 1, s.first_batch_id FROM {stack} s, n WHERE s.id = {seed}"
            ),
            &[],
        )
        .unwrap();
    store
        .execute(
            &format!(
                "INSERT INTO {instance} (sop_instance_uid, series_id, stack_id, source_file_id, first_batch_id) \
                 SELECT i.sop_instance_uid || '.syn.' || CAST(st.id AS TEXT), st.series_id, st.id, i.source_file_id, st.first_batch_id \
                 FROM {stack} st, {instance} i \
                 WHERE st.stack_key LIKE '%-syn-%' AND i.id = (SELECT MIN(id) FROM {instance} WHERE stack_id = {seed})"
            ),
            &[],
        )
        .unwrap();
    // the seed's fingerprint, which a stack needs for an ask to see it
    let fingerprint = store.qualified("stack_fingerprint");
    let columns: Vec<String> = nils_registry::schema::table("stack_fingerprint")
        .columns
        .iter()
        .filter(|c| c.name != "id" && c.name != "stack_id")
        .map(|c| format!("\"{}\"", c.name))
        .collect();
    let from: Vec<String> = columns.iter().map(|c| format!("f.{c}")).collect();
    store
        .execute(
            &format!(
                "INSERT INTO {fingerprint} (stack_id, {}) SELECT st.id, {} FROM {stack} st, {fingerprint} f \
                 WHERE st.stack_key LIKE '%-syn-%' AND f.stack_id = {seed}",
                columns.join(", "),
                from.join(", ")
            ),
            &[],
        )
        .unwrap();
}

/// The stacks a run's units were, from its stacks.json.
fn run_stacks(lab: &Lab, run: i64) -> BTreeSet<i64> {
    stacks_json(lab, run, None)["stacks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["stack_id"].as_i64().unwrap())
        .collect()
}

/// A pipeline run takes a selection of any size (2026-09-29): one that
/// reaches more stacks than an answer holds (5,000) is frozen whole, and
/// one whose document lists more ids than a statement may bind (65,535 on
/// Postgres, 32,766 on SQLite) is compiled with its list as one value.
/// `--chunk` splits a selection into runs of at most that many stacks that
/// together are the selection, each once. An ask's own answer stays under
/// its cap at the door a person waits at (`ask_serve.rs`); run beside the
/// registry it is a job's, and whole (2026-11-13).
#[test]
fn a_run_takes_a_selection_larger_than_an_answer_holds() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both("pipelines-large", "nils_pipelines_large", |lab| {
        lab.add_descriptor("stack-count", STACK_COUNT);
        add_stacks(lab, 5_100);
        let mut store = lab.store();
        let all: BTreeSet<i64> = store
            .query(&format!("SELECT id FROM {}", store.qualified("stack")), &[])
            .unwrap()
            .iter()
            .map(|r| r.int(0).unwrap())
            .collect();
        assert_eq!(all.len(), 5_104);
        let packs = packs();
        let packs = packs.to_str().unwrap();

        // the ask's own answer, run beside the registry, is a job's: whole
        // and hashed past the 5,000 rows an answer at a door holds, where
        // until 2026-11-13 it was cut there, queued as a job or typed
        let every = lab.work.path().join("every-ask.json");
        std::fs::write(
            &every,
            json!({"ast_version": 1, "sets": {"every": {"grain": "stack"}}, "out": {"set": "every", "level": "record"}}).to_string(),
        )
        .unwrap();
        let asked = lab.json(&[
            "ask",
            "run",
            "--file",
            every.to_str().unwrap(),
            "--pack-dir",
            packs,
            "--json",
        ]);
        assert_eq!(asked["truncated"], false, "{asked}");
        assert_eq!(asked["row_count"], 5_104, "{asked}");
        assert!(asked["content_hash"].is_string(), "{asked}");

        // a listed selection past both backends' bind limits and past the
        // answer's cap, frozen whole: every stack but three, and 70,000 ids
        // that are no stack
        let top = *all.iter().max().unwrap();
        let left_out: Vec<i64> = all.iter().copied().take(3).collect();
        let mut ids: Vec<i64> = all
            .iter()
            .copied()
            .filter(|i| !left_out.contains(i))
            .collect();
        ids.extend((1..=70_000).map(|i| top + 1_000 + i));
        let doc = lab.work.path().join("listed.json");
        std::fs::write(
            &doc,
            json!({"ast_version": 1, "sets": {"listed": {"grain": "stack", "where": [
                ["in", {}, ["field", {}, "id"], ids],
            ]}}, "out": {"set": "listed", "level": "record"}})
            .to_string(),
        )
        .unwrap();
        lab.ok(
            &[
                "ask",
                "selections",
                "save",
                "--name",
                "listed",
                "--file",
                doc.to_str().unwrap(),
                "--pack-dir",
                packs,
            ],
            None,
        );
        let want: BTreeSet<i64> = all
            .iter()
            .copied()
            .filter(|i| !left_out.contains(i))
            .collect();
        let pre = lab.json(&[
            "run",
            "stack-count",
            "--select",
            "selection:listed@1",
            "--preflight",
            "--json",
        ]);
        assert_eq!(pre["stacks"], 5_101, "{pre}");
        assert_eq!(pre["units"]["total"], 5_101, "{pre}");
        let r = lab.json(&[
            "run",
            "stack-count",
            "--select",
            "selection:listed@1",
            "--json",
        ]);
        assert_eq!(r["status"], "done", "{r}");
        assert_eq!(run_stacks(lab, r["id"].as_i64().unwrap()), want);

        // not_in over the same long list: the three left out
        let doc_not = lab.work.path().join("unlisted.json");
        std::fs::write(
            &doc_not,
            json!({"ast_version": 1, "sets": {"unlisted": {"grain": "stack", "where": [
                ["not_in", {}, ["field", {}, "id"], ids],
            ]}}, "out": {"set": "unlisted", "level": "record"}})
            .to_string(),
        )
        .unwrap();
        let got = lab.json(&[
            "ask",
            "run",
            "--file",
            doc_not.to_str().unwrap(),
            "--pack-dir",
            packs,
            "--json",
        ]);
        assert_eq!(got["truncated"], false, "{got}");
        assert_eq!(got["row_count"], 3, "{got}");

        // in parts: three runs of at most 2,000 that are every stack once
        let before: BTreeSet<i64> = lab
            .json(&["pipeline", "runs", "--limit", "100", "--json"])
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_i64().unwrap())
            .collect();
        let (good, _out, err) = lab.run(
            &[
                "run",
                "stack-count",
                "--select",
                "selection:every@1",
                "--chunk",
                "2000",
                "--json",
            ],
            None,
        );
        assert!(good, "{err}");
        assert!(
            err.contains("5104 stack(s) in 3 parts of at most 2000"),
            "{err}"
        );
        let runs: Vec<Value> = lab
            .json(&["pipeline", "runs", "--limit", "100", "--json"])
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| !before.contains(&r["id"].as_i64().unwrap()))
            .cloned()
            .collect();
        assert_eq!(runs.len(), 3, "{runs:?}");
        let mut seen = BTreeSet::new();
        let mut sizes = Vec::new();
        for r in &runs {
            assert_eq!(r["status"], "done", "{r}");
            let part = run_stacks(lab, r["id"].as_i64().unwrap());
            sizes.push(part.len());
            for s in part {
                assert!(seen.insert(s), "stack {s} ran twice");
            }
        }
        sizes.sort_unstable();
        assert_eq!(sizes, [1_104, 2_000, 2_000]);
        assert_eq!(seen, all);

        // a handle runs in parts too (2026-10-17), as the arrival score
        // queues a large one: the smallest part's handle in parts of at most
        // 1,000, two runs over handles of their own that hold its stacks
        // once each
        let smallest = runs
            .iter()
            .map(|r| r["id"].as_i64().unwrap())
            .min_by_key(|id| run_stacks(lab, *id).len())
            .unwrap();
        let handle = lab.count(&format!(
            "SELECT handle_id FROM pipeline_run WHERE id = {smallest}"
        ));
        let before: BTreeSet<i64> = lab
            .json(&["pipeline", "runs", "--limit", "100", "--json"])
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_i64().unwrap())
            .collect();
        let (good, _, err) = lab.run(
            &[
                "run",
                "stack-count",
                "--handle",
                &handle.to_string(),
                "--chunk",
                "1000",
            ],
            None,
        );
        assert!(good, "{err}");
        assert!(
            err.contains(&format!(
                "handle {handle}: 1104 stack(s) in 2 parts of at most 1000"
            )),
            "{err}"
        );
        let parts: Vec<i64> = lab
            .json(&["pipeline", "runs", "--limit", "100", "--json"])
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_i64().unwrap())
            .filter(|id| !before.contains(id))
            .collect();
        assert_eq!(parts.len(), 2, "{parts:?}");
        let mut seen = BTreeSet::new();
        let mut sizes = Vec::new();
        for run in &parts {
            let held = lab.count(&format!(
                "SELECT handle_id FROM pipeline_run WHERE id = {run}"
            ));
            assert_ne!(held, handle, "a part runs over a handle of its own");
            let part = run_stacks(lab, *run);
            sizes.push(part.len());
            for s in part {
                assert!(seen.insert(s), "stack {s} ran twice");
            }
        }
        sizes.sort_unstable();
        assert_eq!(sizes, [104, 1_000]);
        assert_eq!(seen, run_stacks(lab, smallest));

        // a seal takes the whole sample however large, here 5,101 stacks
        let sealed = lab.json(&[
            "labels",
            "seal",
            "--select",
            "selection:listed@1",
            "--pack-dir",
            packs,
            "--json",
        ]);
        assert_eq!(sealed["stacks"], 5_101, "{sealed}");
        let mut store = lab.store();
        let rows = store
            .query(
                &format!(
                    "SELECT COUNT(*) FROM {} WHERE sample = 'selection:listed@1' AND unsealed_at IS NULL",
                    store.qualified("sealed_stack")
                ),
                &[],
            )
            .unwrap();
        assert_eq!(rows[0].int(0).unwrap(), 5_101);
    });
}

/// A pipeline of the bids layout that reads each session's T1w and T2w, as
/// FreeSurfer's pial refinement or SAMSEG's multi-contrast mode would, and
/// fails a unit whose input holds no T2w.
const NEEDS_T2W: &str = r#"name: needs-t2w
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/needs-t2w@sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
command-line: |
  python3 -c '
  import glob, os, shutil, sys
  src, out = sys.argv[1], sys.argv[2]
  n = 0
  for t in sorted(glob.glob(src + "/sub-*/ses-*/anat/*_T2w.nii.gz")):
      rel = os.path.relpath(t, src)
      d = os.path.join(out, os.path.dirname(rel)); os.makedirs(d, exist_ok=True)
      shutil.copy(t, os.path.join(d, os.path.basename(rel).replace("_T2w", "_desc-seen_T2w")))
      n += 1
  sys.exit(0 if n else 3)
  ' [InputDataset] [OutputLocation]
x-nils:
  analysis-level: session
  input: {layout: bids, roles: [t1w, t2w]}
  units: apart
  outputs:
    - id: seen
      kind: output
      path-template: "sub-{subject}/ses-{session}/anat/*_desc-seen_T2w.nii.gz"
  needs: {cores: 1, memory-gb: 1, unit-minutes: 2}
"#;

/// Record 51 R8: the role `t2w`, end to end. P1's session holds a T1w, a 3D
/// T2w turbo spin echo and a 2D-named one; P2's a T1w alone. The run picks
/// P1's T2w on the T2w's own tables, `nils pick list --role t2w` lists it,
/// the pre-flight counts P1 ready and P2 missing its T2w, and the run
/// releases P1's pick into the input as its `_T2w`.
#[test]
fn a_t2w_is_picked_and_released() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    let src = tree_of(
        |patient, n, slice| format!("{patient}/{n}/{slice}"),
        &[
            (
                "P1",
                "20220115",
                "1.2.826.0.1.3680043.8.498.81",
                &[
                    ("1", "t1_mprage_sag", "MPRAGE"),
                    ("2", "t2_space_sag", "T2 SPACE"),
                    ("3", "t2_tse_tra", "T2 TSE"),
                ],
            ),
            (
                "P2",
                "20230310",
                "1.2.826.0.1.3680043.8.498.82",
                &[("1", "t1_mprage_sag", "MPRAGE")],
            ),
        ],
    );
    let lab = Lab::with_tree("pipelines-t2w", src);
    lab.add_descriptor("needs-t2w", NEEDS_T2W);

    // Both T2w stacks are candidates, and the SPACE is picked on the T2w's
    // own tiers.
    let mut store = lab.store();
    let candidates = store
        .query(
            "SELECT a.stack_id, t.value FROM classification_axis a \
             JOIN classification_axis t ON t.stack_id = a.stack_id AND t.axis = 'technique' \
             WHERE a.axis = 'role' AND a.value = 't2w' ORDER BY a.stack_id",
            &[],
        )
        .unwrap();
    let techniques: Vec<String> = candidates
        .iter()
        .map(|r| r.text(1).unwrap().to_string())
        .collect();
    assert_eq!(techniques.len(), 2, "two T2w candidates: {techniques:?}");
    let space = candidates
        .iter()
        .find(|r| r.text(1).unwrap() == "SPACE")
        .unwrap_or_else(|| panic!("a SPACE among {techniques:?}"))
        .int(0)
        .unwrap();
    let listed = lab.json(&["pick", "list", "--role", "t2w", "--json"]);
    let listed = listed.as_array().unwrap();
    assert_eq!(listed.len(), 1, "one T2w pick, P1's: {listed:?}");
    let pick = listed[0]["id"].as_i64().unwrap();
    let explained = lab.json(&["pick", "explain", &pick.to_string(), "--json"]);
    assert_eq!(explained["role"], "t2w", "{explained}");
    assert_eq!(explained["stacks"], json!([space]), "{explained}");
    let tech = explained["parts"]["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "tech")
        .unwrap();
    assert_eq!(tech["score"], 1.0, "the T2w table's SPACE: {explained}");

    // The pre-flight counts P1 ready and P2 missing its T2w.
    let pre = lab.json(&[
        "run",
        "needs-t2w",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
    ]);
    assert_eq!(pre["units"]["total"], 2, "{pre}");
    assert_eq!(pre["units"]["ready"], 1, "{pre}");
    assert_eq!(pre["units"]["missing"], 1, "{pre}");
    let why = pre["missing"][0]["why"][0].as_str().unwrap();
    assert!(why.contains("no t2w is picked"), "{pre}");
    // the 2D-named T2w no pick takes is left out
    assert_eq!(pre["left_out"]["stacks"], 1, "{pre}");

    // And the run releases P1's pick as its T2w: the container finds it.
    let v = lab.json(&[
        "run",
        "needs-t2w",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    let units = &v["summary"]["units"];
    assert_eq!(units["succeeded"], 1, "{v}");
    assert_eq!(units["skipped"], 1, "{v}");
    assert_eq!(units["failed"], 0, "{v}");
    assert_eq!(v["status"], "done", "{v}");
}

/// Record 51 R2's proof at the readers of picks: a person's pick of no
/// stack, which Keep writes on a border where the run picked nothing, is
/// read as no pick said by a person. The pre-flight names it as the reason
/// a session misses its FLAIR, and the release of the picks writes no FLAIR
/// for that session, where before the keep an earlier run's pick of it
/// still applied.
#[test]
fn a_person_s_pick_of_nothing_is_no_pick_to_the_preflight_and_the_release() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    // P1's session holds two FLAIRs of one acquisition, P2's one
    let src = tree_of(
        |patient, n, slice| format!("{patient}/{n}/{slice}"),
        &[
            (
                "P1",
                "20220115",
                "1.2.826.0.1.3680043.8.498.71",
                &[
                    ("1", "t1_mprage_sag", "MPRAGE"),
                    ("2", "t2_flair_sag", "FLAIR"),
                    ("3", "t2_flair_sag", "FLAIR"),
                ],
            ),
            (
                "P2",
                "20230310",
                "1.2.826.0.1.3680043.8.498.72",
                &[
                    ("1", "t1_mprage_sag", "MPRAGE"),
                    ("2", "t2_flair_sag", "FLAIR"),
                ],
            ),
        ],
    );
    let lab = Lab::with_tree("pipelines-nothing", src);
    lab.add_descriptor("needs-flair", NEEDS_FLAIR);
    let packs = packs();
    let p = packs.to_str().unwrap();
    let exported = TempDir::new("pipelines-nothing-out");
    lab.ok(
        &[
            "place",
            "add",
            "out",
            exported.path().to_str().unwrap(),
            "--role",
            "export",
        ],
        None,
    );
    let flairs = |lab: &Lab, out: &str| -> usize {
        let dir = exported.path().join(out);
        lab.ok(
            &[
                "release",
                "--name",
                out,
                "--out",
                dir.to_str().unwrap(),
                "--layout",
                "bids",
                "--picked",
                "--role",
                "flair",
                "--on-unknown",
                "write",
                "--pack-dir",
                p,
            ],
            None,
        );
        let mut n = 0;
        let mut stack = vec![dir];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let path = e.path();
                if path.is_dir() {
                    stack.push(path);
                } else if is_flair_image(&e.file_name().to_string_lossy()) {
                    n += 1;
                }
            }
        }
        n
    };
    let preflight = |lab: &Lab| -> Value {
        lab.json(&[
            "run",
            "needs-flair",
            "--select",
            "selection:every@1",
            "--preflight",
            "--json",
        ])
    };
    // P1's two FLAIRs are one acquisition, picked together
    assert_eq!(flairs(&lab, "before"), 3);

    // P1's two FLAIRs made the outputs of one Dixon that the pack does not
    // measure on: nothing is eligible there
    let mut store = lab.store();
    let mut by_subject: std::collections::BTreeMap<i64, Vec<i64>> = Default::default();
    for r in store
        .query(
            "SELECT f.subject_id, a.stack_id FROM classification_axis a \
             JOIN stack_fingerprint f ON f.stack_id = a.stack_id \
             WHERE a.axis = 'role' AND a.value = 'flair' ORDER BY a.stack_id",
            &[],
        )
        .unwrap()
    {
        by_subject
            .entry(r.int(0).unwrap())
            .or_default()
            .push(r.int(1).unwrap());
    }
    let p1 = by_subject
        .into_values()
        .find(|s| s.len() == 2)
        .expect("P1's two FLAIRs");
    let list = p1.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
    store
        .execute(
            &format!(
                "DELETE FROM classification_axis WHERE axis = 'construct' AND stack_id IN ({list})"
            ),
            &[],
        )
        .unwrap();
    for s in &p1 {
        store
            .execute(
                &format!(
                    "INSERT INTO classification_axis (stack_id, axis, value, confidence, tier) VALUES \
                     ({s}, 'modifier', 'Dixon', 1.0, 'rule'), ({s}, 'construct', 'Fat', 1.0, 'rule')"
                ),
                &[],
            )
            .unwrap();
    }
    // axis rows written by hand: their stacks' rows follow, as with every
    // writer of an axis
    nils_registry::stack_axis::rebuild(&mut store).unwrap();
    // the earlier run's pick on P1's occasion, which says where it looked
    let earlier = store
        .query(
            &format!(
                "SELECT model, subject_id, CAST(session_day AS TEXT), scheme, scheme_digest, pack, \
                        pack_version FROM pick WHERE role = 'flair' AND author_kind = 'agent' \
                        AND subject_id = (SELECT subject_id FROM stack_fingerprint WHERE stack_id = {})",
                p1[0]
            ),
            &[],
        )
        .unwrap()
        .remove(0);
    let run = lab.json(&["pick", "run", "--pack-dir", p, "--json"]);
    // record 55, decision 6: under the rules nothing is asked, and where
    // nothing is eligible the earlier run's pick is removed
    assert_eq!(run["raised"], 0, "{run}");
    assert!(run["empty"].as_i64().unwrap() >= 1, "{run}");
    let pre = preflight(&lab);
    assert_eq!(
        pre["units"]["missing"], 1,
        "no pick applies there now: {pre}"
    );

    // a border on the occasion, as a run before the rules raised one
    let scheme = json!({
        "name": earlier.text(3).unwrap(), "digest": earlier.text(4).unwrap(),
        "definition": nils_registry::session::Scheme::default(),
    });
    nils_registry::review::raise_pick_border(
        &mut store,
        &nils_registry::review::PickBorder {
            model: earlier.text(0).unwrap(),
            role: "flair",
            subject_id: earlier.int(1).unwrap(),
            day: &earlier.text(2).unwrap()[..10],
            borders: &["nothing_eligible"],
            pick_id: None,
            score: None,
            margin: None,
            runner_up_score: None,
            considered: &json!([]),
            notes: &json!({}),
            job_id: None,
            scheme: &scheme,
            pack: earlier.text(5).unwrap(),
            pack_version: earlier.text(6).unwrap(),
        },
        "2026-10-10T00:00:00Z",
    )
    .unwrap();

    // kept: no FLAIR stands for P1's session, said by a person
    let items = lab.json(&[
        "review",
        "list",
        "--kind",
        "pick.border",
        "--status",
        "open",
        "--json",
    ]);
    let item = items["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["evidence"]["borders"] == json!(["nothing_eligible"]))
        .unwrap_or_else(|| panic!("{items}"));
    let kept = lab.json(&[
        "review",
        "accept",
        &item["id"].as_i64().unwrap().to_string(),
        "--json",
    ]);
    let person = kept["pick"]["id"].as_i64().unwrap();
    assert_eq!(kept["pick"]["stacks"], json!([]), "{kept}");
    let pre = preflight(&lab);
    assert_eq!(pre["units"]["total"], 2, "{pre}");
    assert_eq!(pre["units"]["missing"], 1, "{pre}");
    let why = pre["missing"][0]["why"][0].as_str().unwrap();
    assert!(
        why.contains(&format!(
            "no flair stands for it: a person's pick {person} says so"
        )),
        "{pre}"
    );
    assert_eq!(flairs(&lab, "after"), 1, "the kept nothing writes no FLAIR");
}

// ------------------------------------------------------- runs side by side

/// The lab's stacks, in id order.
fn stack_ids(lab: &Lab) -> Vec<i64> {
    lab.store()
        .query("SELECT id FROM stack ORDER BY id", &[])
        .unwrap()
        .iter()
        .map(|r| r.int(0).unwrap())
        .collect()
}

/// Save a selection of these stacks under `name`, as its version 1.
fn select_stacks(lab: &Lab, name: &str, ids: &[i64]) {
    let doc = lab.work.path().join(format!("{name}.json"));
    std::fs::write(
        &doc,
        json!({"ast_version": 1, "sets": {name: {"grain": "stack", "where": [
            ["in", {}, ["field", {}, "id"], ids],
        ]}}, "out": {"set": name, "level": "record"}})
        .to_string(),
    )
    .unwrap();
    let packs = packs();
    lab.ok(
        &[
            "ask",
            "selections",
            "save",
            "--name",
            name,
            "--file",
            doc.to_str().unwrap(),
            "--pack-dir",
            packs.to_str().unwrap(),
        ],
        None,
    );
    std::fs::remove_file(&doc).unwrap();
}

/// An engine started in the background, in a process group of its own so
/// that a kill takes its containers with it; one still running when the
/// test ends, or fails, is killed with its group.
struct Started {
    child: Option<Child>,
    /// Where its stdout and stderr go: files, so that a run that says a
    /// great deal never fills a pipe no one reads while it runs.
    said: (PathBuf, PathBuf),
}

impl Started {
    /// Kill the engine and everything it started, as a crash would.
    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let killed = Command::new("kill")
                .args(["-KILL", "--", &format!("-{}", child.id())])
                .status()
                .unwrap();
            assert!(killed.success(), "the engine's group was not killed");
            let _ = child.wait();
        }
    }

    /// Wait for the engine to end, within `secs`: whether it succeeded, and
    /// what it printed.
    fn finish(&mut self, secs: u64) -> (bool, String, String) {
        let started = std::time::Instant::now();
        loop {
            let child = self.child.as_mut().unwrap();
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if started.elapsed().as_secs() >= secs {
                self.kill();
                panic!(
                    "the run did not end within {secs} s: {}",
                    std::fs::read_to_string(&self.said.1).unwrap_or_default()
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let status = self.child.take().unwrap().wait().unwrap();
        (
            status.success(),
            std::fs::read_to_string(&self.said.0).unwrap_or_default(),
            std::fs::read_to_string(&self.said.1).unwrap_or_default(),
        )
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        if self.child.is_some() {
            self.kill();
        }
    }
}

impl Lab {
    /// Start `nils` in the background with these words, its units noting
    /// themselves in `trace`, with `env` beside the lab's own.
    fn start(&self, trace: &Path, args: &[&str], env: &[(&str, &Path)]) -> Started {
        use std::os::unix::process::CommandExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static STARTED: AtomicUsize = AtomicUsize::new(0);
        let n = STARTED.fetch_add(1, Ordering::SeqCst);
        let said = (
            self.work.path().join(format!("started-{n}.out")),
            self.work.path().join(format!("started-{n}.err")),
        );
        let mut c = self.command(&self.path);
        c.args(args)
            .env("LANE_TRACE", trace)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&said.0).unwrap())
            .stderr(std::fs::File::create(&said.1).unwrap())
            .process_group(0);
        for (k, v) in env {
            c.env(k, v);
        }
        Started {
            child: Some(c.spawn().unwrap()),
            said,
        }
    }

    /// Wait until `sql` counts at least `n`, within a minute.
    fn wait_count(&self, sql: &str, n: i64, what: &str) {
        let started = std::time::Instant::now();
        while self.count(sql) < n {
            assert!(started.elapsed().as_secs() < 60, "{what}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// The units of a trace whose names are among `units`: when the first of
/// them started, and when the last ended.
fn span(events: &[(String, f64, String, String)], units: &[String]) -> (f64, f64) {
    let mine = events.iter().filter(|e| units.contains(&e.2));
    let first = mine
        .clone()
        .filter(|e| e.0 == "start")
        .map(|e| e.1)
        .fold(f64::INFINITY, f64::min);
    let last = mine
        .filter(|e| e.0 == "end")
        .map(|e| e.1)
        .fold(f64::NEG_INFINITY, f64::max);
    (first, last)
}

/// The most units that ran at once, by the trace, counting only the units
/// that ended: a start with no end is a unit whose engine was killed.
fn most_at_once_ended(path: &Path) -> usize {
    let mut open: std::collections::BTreeMap<String, f64> = Default::default();
    let mut spans: Vec<(f64, f64)> = Vec::new();
    for (w, at, unit, _) in trace(path) {
        if w == "start" {
            open.insert(unit, at);
        } else if let Some(from) = open.remove(&unit) {
            spans.push((from, at));
        }
    }
    let mut edges: Vec<(f64, i32)> = spans
        .iter()
        .flat_map(|(a, b)| [(*a, 1), (*b, -1)])
        .collect();
    edges.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap().then(a.1.cmp(&b.1)));
    let (mut now, mut most) = (0i32, 0i32);
    for (_, d) in edges {
        now += d;
        most = most.max(now);
    }
    most as usize
}

fn units_of(stacks: &[i64]) -> Vec<String> {
    stacks.iter().map(|s| format!("stack-{s}")).collect()
}

/// 2026-09-30: runs whose stacks do not meet go on side by side, within
/// the lane's one budget, which holds across them: a unit of the second
/// run waits for the cores the first run's units hold, though its own run
/// holds almost none. A run that would take a stack a running run holds is
/// refused, naming that run, and runs once that run has ended.
#[test]
fn runs_over_disjoint_stacks_go_on_together_within_one_lane() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both("pipelines-side-by-side", "nils_pipelines_side", |lab| {
        lab.add_descriptor("slow", &stack_slow("slow", "{cores: 1, memory-gb: 1}", ""));
        // three cores: the first run's two units and one of the second's
        lab.ok(
            &["pipeline", "lane", "--cores", "3", "--memory-gb", "100"],
            None,
        );
        let s = stack_ids(lab);
        assert_eq!(s.len(), 4);
        select_stacks(lab, "left", &s[..2]);
        select_stacks(lab, "right", &s[2..]);
        select_stacks(lab, "wide", &s[1..3]);
        // the first run is held in its intake until the refusals below are
        // made, so it is still running however slowly this machine starts
        // them; its units run long enough that the second run's first unit
        // starts beside them
        let mut holder = lab.store();
        let held = nils_registry::lock::try_take(&mut holder, "pipeline-intake")
            .unwrap()
            .expect("the intake lock is free");
        let t = lab.work.path().join("trace-side");
        let mut a = lab.start(
            &t,
            &[
                "run",
                "slow",
                "--select",
                "selection:left@1",
                "--param",
                "sleep=15",
                "--json",
            ],
            &[],
        );
        lab.wait_count(
            "SELECT COUNT(*) FROM pipeline_unit WHERE state = 'running'",
            2,
            "the first run's units never started",
        );
        let mut b = lab.start(
            &t,
            &[
                "run",
                "slow",
                "--select",
                "selection:right@1",
                "--param",
                "sleep=1",
                "--json",
            ],
            &[],
        );
        // the same stacks, and one stack of each, are refused while they run
        let (ok, _, err) = lab.run(&["run", "slow", "--select", "selection:left@1"], None);
        assert!(!ok);
        assert!(
            err.contains("run 1 of slow")
                && err.contains("holds 2 of the stacks this run would take")
                && err.contains("nils jobs cancel"),
            "{err}"
        );
        let (ok, _, err) = lab.run(&["run", "slow", "--select", "selection:wide@1"], None);
        assert!(!ok);
        assert!(
            err.contains("holds 1 of the stacks this run would take"),
            "{err}"
        );
        nils_registry::lock::release(&mut holder, held).unwrap();
        drop(holder);
        let (ok, out, err) = b.finish(120);
        assert!(ok, "{err}");
        let rb: Value = serde_json::from_str(&out).unwrap();
        let (ok, out, err) = a.finish(120);
        assert!(ok, "{err}");
        let ra: Value = serde_json::from_str(&out).unwrap();
        for r in [&ra, &rb] {
            assert_eq!(r["status"], "done", "{r}");
            assert_eq!(r["summary"]["units"]["succeeded"], 2, "{r}");
        }
        // the two ran at once, and never more units than the lane's cores
        let events = trace(&t);
        let (a_first, a_last) = span(&events, &units_of(&s[..2]));
        let (b_first, b_last) = span(&events, &units_of(&s[2..]));
        assert!(
            b_first < a_last && a_first < b_last,
            "the runs never overlapped: {events:?}"
        );
        assert_eq!(most_at_once(&t), 3, "{events:?}");
        // none refused left a run behind; the wide one runs now
        assert_eq!(lab.count("SELECT COUNT(*) FROM pipeline_run"), 2);
        let rc = lab.json(&["run", "slow", "--select", "selection:wide@1", "--json"]);
        assert_eq!(rc["status"], "done", "{rc}");
        assert_eq!(lab.count("SELECT COUNT(DISTINCT path) FROM derivative"), 6);
    });
}

/// 2026-09-30: the card's lease is the lane's across its runs. Two GPU
/// runs over other stacks, at once, on a card with room for one unit's
/// need: one unit at a time across both, each run's image built once by
/// the first run that needs it, and both runs done.
#[test]
fn two_runs_take_the_card_s_lease_one_unit_at_a_time() {
    if !have("python3") {
        eprintln!("python3 is not installed; the stand-ins need it, so this test is skipped");
        return;
    }
    on_both("pipelines-side-gpu", "nils_pipelines_side_gpu", |lab| {
        let fake = lab.bin.file("apptainer", FAKE_APPTAINER.as_bytes());
        let smi = lab.bin.file("nvidia-smi", FAKE_SMI.as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for f in [&fake, &smi] {
                std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let free = lab.work.path().join("gpu-free");
        std::fs::write(&free, "6000").unwrap();
        let asked = lab.work.path().join("gpu-asked");
        let apptainer_args = lab.bin.path().join("apptainer.log");
        let t = lab.work.path().join("trace-gpu");
        lab.add_descriptor(
            "gpu-slow",
            &stack_slow(
                "gpu-slow",
                "{gpu: required, gpu-memory-gb: 4, cores: 1, memory-gb: 1}",
                "",
            ),
        );
        lab.ok(&["pipeline", "runtime", "--set", "apptainer"], None);
        lab.ok(
            &[
                "pipeline",
                "lane",
                "--cores",
                "8",
                "--memory-gb",
                "100",
                "--gpu-card",
                "1",
            ],
            None,
        );
        let s = stack_ids(lab);
        select_stacks(lab, "left", &s[..2]);
        select_stacks(lab, "right", &s[2..]);
        let env: [(&str, &Path); 3] = [
            ("FAKE_APPTAINER_ARGS", &apptainer_args),
            ("FAKE_GPU_FREE", &free),
            ("FAKE_GPU_ASKED", &asked),
        ];
        let words = |sel: &'static str| {
            [
                "run", "gpu-slow", "--select", sel, "--param", "sleep=1", "--json",
            ]
        };
        let mut a = lab.start(&t, &words("selection:left@1"), &env);
        let mut b = lab.start(&t, &words("selection:right@1"), &env);
        for run in [&mut a, &mut b] {
            let (ok, out, err) = run.finish(180);
            assert!(ok, "{err}");
            let r: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(r["status"], "done", "{r}");
            assert_eq!(r["device"], "cuda:Stand-in Card", "{r}");
        }
        // room for one unit's 4 GB on the card: one lease at a time, though
        // each run alone would have taken one
        assert_eq!(trace(&t).len(), 8, "{:?}", trace(&t));
        assert_eq!(most_at_once(&t), 1, "{:?}", trace(&t));
        assert!(trace(&t).iter().all(|e| e.3 == "1"), "{:?}", trace(&t));
        let builds = std::fs::read_to_string(&apptainer_args)
            .unwrap()
            .lines()
            .filter(|l| l.starts_with("[\"build\""))
            .count();
        assert_eq!(builds, 1, "the image was built once");
    });
}

/// A pipeline of the stacks layout that proposes `brain` on the body part
/// of each of its stacks, by the model it is given.
const PROPOSE: &str = r#"name: propose
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/propose@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  man = json.load(open(sys.argv[3] + "/manifest.json"))
  model = man["models"][0]["model_id"]
  units = [{"unit_id": s["unit"], "status": "succeeded"} for s in m["stacks"]]
  props = [{"stack_id": s["stack_id"], "axis": "body_part", "value": "brain", "probabilities": {"brain": 0.9, "spine": 0.1}, "model_id": model} for s in m["stacks"]]
  json.dump({"schema_version": "1", "units": units, "proposals": props}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation] [Inputs]
x-nils:
  analysis-level: stack
  input: {layout: stacks}
  inputs:
    - {id: model, type: model}
  outputs:
    - {id: note, kind: output, path-template: "notes/{stack}.txt"}
  proposals: [{axis: body_part}]
"#;

/// [`PROPOSE`] whose first unit fails, with no proposal of its stack.
const PROPOSE_ONE_FAILS: &str = r#"name: propose-partial
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/propose@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  man = json.load(open(sys.argv[3] + "/manifest.json"))
  model = man["models"][0]["model_id"]
  first, rest = m["stacks"][0], m["stacks"][1:]
  units = [{"unit_id": first["unit"], "status": "failed", "error": "refused on purpose"}] + [{"unit_id": s["unit"], "status": "succeeded"} for s in rest]
  props = [{"stack_id": s["stack_id"], "axis": "body_part", "value": "brain", "probabilities": {"brain": 0.9, "spine": 0.1}, "model_id": model} for s in rest]
  json.dump({"schema_version": "1", "units": units, "proposals": props}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation] [Inputs]
x-nils:
  analysis-level: stack
  input: {layout: stacks}
  inputs:
    - {id: model, type: model}
  outputs:
    - {id: note, kind: output, path-template: "notes/{stack}.txt"}
  proposals: [{axis: body_part}]
"#;

/// 1.0.0-alpha.82 took none of a run's proposals where a unit failed: the
/// unit's `pipeline:qc` item, keyed to the run, read as proposals in
/// already. A run with a failed unit takes the others' in; `nils pipeline
/// ingest` takes in those of a run that closed without them, once, and
/// takes nothing the second time; a run not ended is refused.
#[test]
fn a_run_with_a_failed_unit_takes_its_proposals_and_ingest_takes_them_once() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both(
        "pipelines-ingest-failed-unit",
        "nils_pipelines_ingest_failed_unit",
        |lab| {
            lab.add_descriptor("propose-partial", PROPOSE_ONE_FAILS);
            let card = lab.work.path().join("card.json");
            std::fs::write(
                &card,
                json!({"name": "bp-partial", "version": "1", "kind": "pass",
                   "digest": format!("sha256:{}", "6".repeat(64)), "task": "axis:body_part"})
                .to_string(),
            )
            .unwrap();
            lab.ok(
                &["model", "register", "--card", card.to_str().unwrap()],
                None,
            );
            let stacks = stack_ids(lab).len() as i64;
            assert!(stacks >= 3, "{stacks}");
            let r = lab.json(&[
                "run",
                "propose-partial",
                "--select",
                "selection:every@1",
                "--model",
                "bp-partial@1",
                "--json",
            ]);
            assert_eq!(r["status"], "partial", "{r}");
            assert_eq!(r["summary"]["units"]["failed"], 1, "{r}");
            let run = r["id"].as_i64().unwrap();
            let id = run.to_string();
            // the failed unit's item, and the others' proposals in one group
            let qc = format!(
                "SELECT COUNT(*) FROM review_item WHERE kind = 'pipeline:qc' \
                 AND group_key LIKE 'run:{run}|unit:%'"
            );
            let items = format!(
                "SELECT COUNT(*) FROM review_item WHERE kind = 'body_part:model' \
                 AND group_key LIKE 'run:{run}|%'"
            );
            let members = format!(
                "SELECT COUNT(*) FROM review_member WHERE item_id IN \
                 (SELECT id FROM review_item WHERE kind = 'body_part:model' \
                 AND group_key LIKE 'run:{run}|%')"
            );
            assert_eq!(lab.count(&qc), 1);
            let proposed = &r["summary"]["proposals"];
            assert!(proposed["refused"].is_null(), "{r}");
            assert_eq!(proposed["taken"], stacks - 1, "{r}");
            assert_eq!(lab.count(&items), 1);
            assert_eq!(lab.count(&members), stacks - 1);

            // its proposals are in: taking in again takes nothing, and says so
            let again = lab.json(&["pipeline", "ingest", &id, "--json"]);
            assert_eq!(again["taken"], 0, "{again}");
            assert_eq!(again["in_already"], 1, "{again}");
            let out = lab.ok(&["pipeline", "ingest", &id], None);
            assert!(
                out.contains("in already") && out.contains("nothing was taken"),
                "{out}"
            );
            assert_eq!(lab.count(&items), 1);

            // the run as 1.0.0-alpha.82 left it: its unit's item, no proposals
            {
                let mut store = lab.store();
                store
                    .execute(
                        &format!(
                            "DELETE FROM review_member WHERE item_id IN (SELECT id FROM review_item \
                             WHERE kind = 'body_part:model' AND group_key LIKE 'run:{run}|%')"
                        ),
                        &[],
                    )
                    .unwrap();
                store
                    .execute(
                        &format!(
                            "DELETE FROM review_item WHERE kind = 'body_part:model' \
                             AND group_key LIKE 'run:{run}|%'"
                        ),
                        &[],
                    )
                    .unwrap();
            }
            assert_eq!(lab.count(&items), 0);
            let taken = lab.json(&["pipeline", "ingest", &id, "--json"]);
            assert_eq!(taken["taken"], stacks - 1, "{taken}");
            assert_eq!(taken["in_already"], 0, "{taken}");
            assert_eq!(taken["ingested"]["items"], 1, "{taken}");
            assert_eq!(lab.count(&items), 1);
            assert_eq!(lab.count(&members), stacks - 1);
            assert_eq!(lab.count(&qc), 1);
            // the run's summary says what was taken, and when
            let shown = lab.json(&["pipeline", "runs", &id, "--json"]);
            let proposed = &shown["summary"]["proposals"];
            assert_eq!(proposed["taken"], stacks - 1, "{shown}");
            assert!(proposed["taken_later"]["at"].is_string(), "{shown}");

            // a second time takes nothing
            let again = lab.json(&["pipeline", "ingest", &id, "--json"]);
            assert_eq!(again["taken"], 0, "{again}");
            assert_eq!(again["in_already"], 1, "{again}");
            assert_eq!(lab.count(&items), 1);
            assert_eq!(lab.count(&members), stacks - 1);

            // no such run, or one that has not ended, is refused
            let (ok, _, err) = lab.run(&["pipeline", "ingest", "9999"], None);
            assert!(!ok && err.contains("no pipeline run 9999"), "{err}");
            lab.store()
                .execute(
                    &format!("UPDATE pipeline_run SET status = 'running' WHERE id = {run}"),
                    &[],
                )
                .unwrap();
            let (ok, _, err) = lab.run(&["pipeline", "ingest", &id], None);
            assert!(!ok && err.contains("is running"), "{err}");
        },
    );
}

/// The open `body_part:model` groups, each with its member stacks.
fn open_groups(lab: &Lab) -> Vec<(i64, BTreeSet<i64>)> {
    let mut store = lab.store();
    let items: Vec<i64> = store
        .query(
            "SELECT id FROM review_item WHERE kind = 'body_part:model' \
             AND status IN ('open', 'staged') ORDER BY id",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.int(0).unwrap())
        .collect();
    items
        .into_iter()
        .map(|id| {
            let members = store
                .query(
                    &format!("SELECT stack_id FROM review_member WHERE item_id = {id}"),
                    &[],
                )
                .unwrap()
                .iter()
                .map(|r| r.int(0).unwrap())
                .collect();
            (id, members)
        })
        .collect()
}

/// 2026-09-30: two runs that take their results in at once take the
/// shared steps one at a time. Two runs of one model over halves of what
/// an earlier run proposed supersede its group between them, and no stack
/// is left in two open groups, nor carried for a run that proposed it
/// again; two runs that meet one unregistered encoder register it once.
#[test]
fn two_runs_taking_in_at_once_leave_one_group_per_stack() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both(
        "pipelines-side-intake",
        "nils_pipelines_side_intake",
        |lab| {
            lab.add_descriptor("propose", PROPOSE);
            let card = lab.work.path().join("card.json");
            std::fs::write(
                &card,
                json!({"name": "bp-side", "version": "1", "kind": "pass",
                   "digest": format!("sha256:{}", "7".repeat(64)), "task": "axis:body_part"})
                .to_string(),
            )
            .unwrap();
            lab.ok(
                &["model", "register", "--card", card.to_str().unwrap()],
                None,
            );
            // a thousand stacks, so each intake takes long enough to meet the
            // other's
            add_stacks(lab, 996);
            let s = stack_ids(lab);
            assert_eq!(s.len(), 1000);
            select_stacks(lab, "left", &s[..500]);
            select_stacks(lab, "right", &s[500..]);
            let all: BTreeSet<i64> = s.iter().copied().collect();
            // the earlier run: one group of every stack
            let r0 = lab.json(&[
                "run",
                "propose",
                "--select",
                "selection:every@1",
                "--model",
                "bp-side@1",
                "--json",
            ]);
            assert_eq!(r0["status"], "done", "{r0}");
            let groups = open_groups(lab);
            assert_eq!(groups.len(), 1, "{groups:?}");
            assert_eq!(groups[0].1, all);

            // two newer runs, one over each half, that come to take in their
            // results while the intake lock is held here: both wait for it,
            // beating their hearts, and neither writes a review item
            let mut holder = lab.store();
            let held = nils_registry::lock::try_take(&mut holder, "pipeline-intake")
                .unwrap()
                .expect("the intake lock is free");
            let t = lab.work.path().join("trace-intake");
            let words = |sel: &'static str| {
                [
                    "run",
                    "propose",
                    "--select",
                    sel,
                    "--model",
                    "bp-side@1",
                    "--json",
                ]
            };
            let mut a = lab.start(&t, &words("selection:left@1"), &[]);
            let mut b = lab.start(&t, &words("selection:right@1"), &[]);
            lab.wait_count(
                "SELECT COUNT(*) FROM pipeline_unit WHERE run_id IN (2, 3) AND state = 'over'",
                1000,
                "the two runs' containers never ended",
            );
            std::thread::sleep(std::time::Duration::from_secs(1));
            assert_eq!(
                lab.count("SELECT COUNT(*) FROM pipeline_run WHERE status = 'running'"),
                2,
                "a run closed while the intake lock was held"
            );
            assert_eq!(
                lab.count(
                    "SELECT COUNT(*) FROM review_item WHERE group_key LIKE 'run:2|%' \
                 OR group_key LIKE 'run:3|%'"
                ),
                0,
                "a run took its proposals in while the intake lock was held"
            );
            // let go: the two take it one after the other
            nils_registry::lock::release(&mut holder, held).unwrap();
            drop(holder);
            let mut superseded = 0;
            for run in [&mut a, &mut b] {
                let (ok, out, err) = run.finish(120);
                assert!(ok, "{err}");
                let r: Value = serde_json::from_str(&out).unwrap();
                assert_eq!(r["status"], "done", "{r}");
                let ingested = &r["summary"]["proposals"]["ingested"];
                assert_eq!(ingested["items"], 1, "{r}");
                superseded += ingested["superseded"].as_i64().unwrap();
            }
            // the earlier group, and what the first of the two carried of it
            // for the other, are superseded; each stack is in one open group,
            // the newer run's own
            assert_eq!(superseded, 2);
            let groups = open_groups(lab);
            assert_eq!(groups.len(), 2, "{groups:?}");
            let mut seen = BTreeSet::new();
            for (_, members) in &groups {
                assert_eq!(members.len(), 500, "{groups:?}");
                for m in members {
                    assert!(
                        seen.insert(*m),
                        "stack {m} is in two open groups: {groups:?}"
                    );
                }
            }
            assert_eq!(seen, all);
            assert_eq!(
                lab.count(
                    "SELECT COUNT(*) FROM review_item WHERE kind = 'body_part:model' \
                 AND group_key LIKE '%carried%'"
                ),
                1,
                "one carried group, by the first of the two"
            );

            // two runs that meet an encoder no one registered register it once
            lab.add_descriptor("bp-embed", &stand_in("bp-embed"));
            select_stacks(lab, "two", &s[..2]);
            select_stacks(lab, "other_two", &s[2..4]);
            let t = lab.work.path().join("trace-embed");
            let words = |sel: &'static str| ["run", "bp-embed", "--select", sel, "--json"];
            let mut a = lab.start(&t, &words("selection:two@1"), &[]);
            let mut b = lab.start(&t, &words("selection:other_two@1"), &[]);
            for run in [&mut a, &mut b] {
                let (ok, out, err) = run.finish(120);
                assert!(ok, "{err}");
                let r: Value = serde_json::from_str(&out).unwrap();
                assert_eq!(r["status"], "done", "{r}");
                assert_eq!(r["summary"]["embeddings"]["registered"], 2, "{r}");
            }
            assert_eq!(
                lab.count("SELECT COUNT(*) FROM model WHERE kind = 'encoder'"),
                1
            );
            assert_eq!(
                lab.count("SELECT COUNT(*) FROM derivative WHERE kind = 'embedding'"),
                4
            );
        },
    );
}

/// 2026-09-30: a run killed with units in flight, beside another run,
/// holds nothing of the lane once its engine is gone, though its rows
/// still say running: the other run starts its units in the whole lane.
/// Taken up again while that other run goes on, it finishes, and nothing
/// of it is registered twice.
#[test]
fn a_run_killed_beside_another_is_taken_up_while_the_other_goes_on() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both("pipelines-side-crash", "nils_pipelines_side_crash", |lab| {
        lab.add_descriptor("slow", &stack_slow("slow", "{cores: 1, memory-gb: 1}", ""));
        lab.ok(
            &["pipeline", "lane", "--cores", "2", "--memory-gb", "100"],
            None,
        );
        let s = stack_ids(lab);
        select_stacks(lab, "left", &s[..2]);
        select_stacks(lab, "right", &s[2..]);
        let t = lab.work.path().join("trace-crash");
        let mut a = lab.start(
            &t,
            &[
                "run",
                "slow",
                "--select",
                "selection:left@1",
                "--param",
                "sleep=30",
            ],
            &[],
        );
        // the lane is full of the first run's units; then its engine dies
        lab.wait_count(
            "SELECT COUNT(*) FROM pipeline_unit WHERE state = 'running'",
            2,
            "the first run's units never started",
        );
        a.kill();
        assert_eq!(
            lab.count("SELECT COUNT(*) FROM pipeline_unit WHERE state = 'running'"),
            2,
            "a killed engine leaves its units saying running"
        );
        // the other run has the whole lane: both its units at once
        let mut b = lab.start(
            &t,
            &[
                "run",
                "slow",
                "--select",
                "selection:right@1",
                "--param",
                "sleep=3",
                "--json",
            ],
            &[],
        );
        lab.wait_count(
            "SELECT COUNT(*) FROM pipeline_unit u JOIN pipeline_run r ON r.id = u.run_id \
             WHERE r.id = 2 AND u.state = 'running'",
            2,
            "the second run waited for a lane the killed run no longer holds",
        );
        // the killed run, taken up while the other goes on
        let mut resumed = lab.start(&t, &["run", "--resume", "1", "--json"], &[]);
        let (ok, out, err) = resumed.finish(120);
        assert!(ok, "{err}");
        let r1: Value = serde_json::from_str(&out).unwrap();
        let (ok, out, err) = b.finish(120);
        assert!(ok, "{err}");
        let r2: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(r1["status"], "done", "{r1}");
        assert_eq!(r1["resumes"], 1, "{r1}");
        assert_eq!(r1["summary"]["units"]["succeeded"], 2, "{r1}");
        assert_eq!(r2["status"], "done", "{r2}");
        assert_eq!(lab.count("SELECT COUNT(*) FROM derivative"), 4);
        assert_eq!(lab.count("SELECT COUNT(DISTINCT path) FROM derivative"), 4);
        // the lane never held more than its two cores of live units: the
        // units taken up again waited for the other run's
        assert_eq!(most_at_once_ended(&t), 2, "{:?}", trace(&t));
    });
}

/// 2026-09-30: a run whose intake is held past the freshness a claim
/// allows keeps its job. Its heart beats from a thread of its own while
/// the run waits and writes, so a second run over other stacks, claimed
/// from another host where the first run's process cannot be seen, finds
/// it fresh and leaves it running, and both finish. The freshness is three
/// seconds here, and the first run's own beats come every five.
#[test]
fn a_run_held_in_its_intake_past_the_freshness_is_not_taken_over() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both("pipelines-side-heart", "nils_pipelines_side_heart", |lab| {
        lab.add_descriptor("slow", &stack_slow("slow", "{cores: 1, memory-gb: 1}", ""));
        let s = stack_ids(lab);
        select_stacks(lab, "left", &s[..2]);
        select_stacks(lab, "right", &s[2..]);
        // the freshness, as the environment carries it
        let fresh = Path::new("3");
        let mut holder = lab.store();
        let held = nils_registry::lock::try_take(&mut holder, "pipeline-intake")
            .unwrap()
            .expect("the intake lock is free");
        let t = lab.work.path().join("trace-heart");
        let mut a = lab.start(
            &t,
            &[
                "run",
                "slow",
                "--select",
                "selection:left@1",
                "--param",
                "sleep=0",
                "--json",
            ],
            &[("NILS_TEST_JOB_FRESH_SECS", fresh)],
        );
        lab.wait_count(
            "SELECT COUNT(*) FROM pipeline_unit WHERE run_id = 1 AND state = 'over'",
            2,
            "the first run's units never ended",
        );
        // held in its intake for three freshnesses and more
        let age = |lab: &Lab| -> u64 {
            let mut store = lab.store();
            let job = lab.count("SELECT job_id FROM pipeline_run WHERE id = 1");
            let j = nils_registry::job::show(&mut store, job).unwrap().unwrap();
            let heard = j
                .heartbeat_at
                .as_deref()
                .and_then(nils_registry::time::secs_of);
            nils_registry::time::now_secs().saturating_sub(heard.unwrap_or(0))
        };
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            assert!(age(lab) < 3, "the held run's heart stopped");
        }
        // a run over other stacks, from another host, claims beside it
        let mut b = {
            use std::os::unix::process::CommandExt;
            let out = lab.work.path().join("b.out");
            let err = lab.work.path().join("b.err");
            let mut c = lab.command(&lab.path);
            c.args([
                "run",
                "slow",
                "--select",
                "selection:right@1",
                "--param",
                "sleep=0",
                "--json",
            ])
            .env("HOSTNAME", "ward-4")
            .env("NILS_TEST_JOB_FRESH_SECS", "3")
            .env("LANE_TRACE", &t)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&out).unwrap())
            .stderr(std::fs::File::create(&err).unwrap())
            .process_group(0);
            Started {
                child: Some(c.spawn().unwrap()),
                said: (out, err),
            }
        };
        lab.wait_count(
            "SELECT COUNT(*) FROM pipeline_unit WHERE run_id = 2 AND state = 'over'",
            2,
            "the second run's units never ended",
        );
        assert_eq!(
            lab.count("SELECT COUNT(*) FROM job WHERE kind = 'pipeline' AND state = 'running'"),
            2,
            "a claim failed the held run"
        );
        nils_registry::lock::release(&mut holder, held).unwrap();
        drop(holder);
        for run in [&mut a, &mut b] {
            let (ok, out, err) = run.finish(120);
            assert!(ok, "{err}");
            let r: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(r["status"], "done", "{r}");
        }
        assert_eq!(
            lab.count("SELECT COUNT(*) FROM job WHERE kind = 'pipeline' AND state = 'done'"),
            2
        );
    });
}

/// Record 48, D1 of the move: a pipeline of the stacks layout that writes,
/// for each stack, a table of its own (one row, which names no stack) and,
/// for the run, one table of every stack's score, a row a stack's unit.
const SCORES: &str = r#"name: scores
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/scores@sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  units, rows = [], ["unit,score"]
  for s in m["stacks"]:
      u = s["unit"]; d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
      json.dump({"score": 1000 + s["stack_id"]}, open(os.path.join(d, "score.json"), "w"))
      rows.append("%s,%d" % (u, 1000 + s["stack_id"]))
      units.append({"unit_id": u, "status": "succeeded", "derivatives": [u + "/score.json"]})
  open(os.path.join(out, "scores.csv"), "w").write("\n".join(rows) + "\n")
  json.dump({"schema_version": "1", "units": units}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation]
x-nils:
  analysis-level: stack
  input: {layout: stacks}
  outputs:
    - id: score
      kind: table
      format: json
      path-template: "stack-{stack}/score.json"
      columns: [{name: score}]
    - id: scores
      kind: table
      level: run
      path-template: "scores.csv"
      unit-column: unit
      columns: [{name: run_score, from: score}]
"#;

/// Record 48: seal these stacks as the certification sample `name@1`.
fn seal(lab: &Lab, name: &str, ids: &[i64]) {
    select_stacks(lab, name, ids);
    let packs = packs();
    let done = lab.json(&[
        "labels",
        "seal",
        "--select",
        &format!("selection:{name}@1"),
        "--pack-dir",
        packs.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(done["stacks"].as_i64(), Some(ids.len() as i64), "{done}");
}

/// The `sealed.read` rows of the audit: each one's principal and the
/// derivative it names.
fn sealed_reads(lab: &Lab) -> Vec<(String, Option<i64>)> {
    lab.store()
        .query(
            "SELECT principal, scope FROM audit WHERE action = 'sealed.read' ORDER BY id",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| {
            let scope: Value = serde_json::from_str(r.text(1).unwrap()).unwrap();
            (r.text(0).unwrap().to_string(), scope["derivative"].as_i64())
        })
        .collect()
}

/// Record 48, D1 of the move: sealed means sealed at the derivative
/// content door. A run's table that names a stack a row loses the sealed
/// stack's row and says how many rows went, never which; the sealed
/// stack's own table and a mask of it are withheld whole, by what they
/// were made from, as the mask's parts and layer are; a table registered
/// by hand of the sealed stack's subject loses that stack's row alone; the
/// open stacks' come as they were registered; and the certificate's grant
/// reads every one of them, each read audited as sealed.read. A shared
/// path reads the whole file, so it is refused where rows are withheld.
#[test]
fn the_content_door_withholds_a_sealed_stack_s_rows_and_its_own_results() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both(
        "pipelines-sealed-content",
        "nils_pipelines_sealed_content",
        |lab| {
            lab.add_descriptor("scores", SCORES);
            let v = lab.json(&["run", "scores", "--select", "selection:every@1", "--json"]);
            assert_eq!(v["status"], "done", "{v}");
            let run = v["id"].as_i64().unwrap();
            let made = lab.json(&["derivative", "list", "--run", &run.to_string(), "--json"]);
            let made = made.as_array().unwrap();
            let table = made
                .iter()
                .find(|d| d["scope"] == "run")
                .unwrap_or_else(|| panic!("no run table: {made:?}"))
                .clone();
            let own: BTreeMap<i64, Value> = made
                .iter()
                .filter(|d| d["scope"] == "stack")
                .map(|d| (d["stack_id"].as_i64().unwrap(), d.clone()))
                .collect();
            assert_eq!(own.len(), 4, "{made:?}");
            let stacks: Vec<i64> = own.keys().copied().collect();
            let (open, sealed) = (stacks[0], stacks[1]);
            // registered by hand: a mask of each, and a table of the sealed
            // stack's subject whose rows name its stacks
            let subject = lab.count(&format!(
                "SELECT se.subject_id FROM stack st JOIN series se ON se.id = st.series_id WHERE st.id = {sealed}"
            ));
            let mates: Vec<i64> = lab
                .store()
                .query(
                    &format!(
                        "SELECT st.id FROM stack st JOIN series se ON se.id = st.series_id WHERE se.subject_id = {subject} ORDER BY st.id"
                    ),
                    &[],
                )
                .unwrap()
                .iter()
                .map(|r| r.int(0).unwrap())
                .collect();
            assert!(mates.len() >= 2 && mates.contains(&sealed), "{mates:?}");
            let tsv = lab.work.path().join("by-hand.tsv");
            let lines: Vec<String> = std::iter::once("stack_id\tvolume".to_string())
                .chain(mates.iter().map(|s| format!("{s}\t{}", 5000 + s)))
                .collect();
            std::fs::write(&tsv, lines.join("\n") + "\n").unwrap();
            let by_hand = lab.json(&[
                "derivative",
                "add",
                tsv.to_str().unwrap(),
                "--kind",
                "table",
                "--subject",
                &subject.to_string(),
                "--media-type",
                "text/tab-separated-values",
                "--json",
            ]);
            let mask_of = |stack: i64| {
                let f = lab.work.path().join(format!("mask-{stack}.nii.gz"));
                std::fs::write(&f, format!("a result of stack {stack}, no NIfTI")).unwrap();
                lab.json(&[
                    "derivative",
                    "add",
                    f.to_str().unwrap(),
                    "--kind",
                    "mask",
                    "--stack",
                    &stack.to_string(),
                    "--json",
                ])
            };
            let (mask, open_mask) = (mask_of(sealed), mask_of(open));
            // the sample is sealed after the run, as a certification sample is
            seal(lab, "sealed", &[sealed]);

            let server = Server::start(lab);
            let content = |d: &Value| format!("/api/derivatives/{}/content", d["id"]);
            let file_of = |d: &Value| {
                std::fs::read(lab.work.path().join(d["path"].as_str().unwrap())).unwrap()
            };
            let header = |h: &BTreeMap<String, String>, k: &str| h.get(k).cloned();

            // the run's table: every row but the sealed stack's, and how many went
            let (status, h, bytes) = server.fetch("GET", &content(&table), None, OPERATOR);
            let text = String::from_utf8(bytes.clone()).unwrap();
            assert_eq!(status, 200, "{text}");
            assert_eq!(
                header(&h, "x-nils-withheld-sealed").as_deref(),
                Some("1"),
                "{h:?}"
            );
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(lines[0], "unit,score", "{text}");
            assert_eq!(lines.len(), 4, "the header and three rows of four: {text}");
            assert!(!text.contains(&format!("stack-{sealed},")), "{text}");
            assert!(!text.contains(&(1000 + sealed).to_string()), "{text}");
            for s in stacks.iter().filter(|s| **s != sealed) {
                assert!(
                    text.contains(&format!("stack-{s},{}\n", 1000 + s)),
                    "{text}"
                );
            }
            assert_eq!(header(&h, "x-nils-sha256"), Some(sha256(&bytes)), "{h:?}");
            assert_ne!(table["sha256"].as_str(), Some(sha256(&bytes).as_str()));
            // the sealed stack's own table and its mask: withheld whole,
            // saying why and nothing of what they hold
            for d in [&own[&sealed], &mask] {
                let (status, doc) = server.call("GET", &content(d), None, OPERATOR);
                assert_eq!(status, 403, "{doc}");
                assert_eq!(doc["sealed"], true, "{doc}");
                let why = doc["error"].as_str().unwrap();
                assert!(why.contains("sealed for certification"), "{doc}");
                assert!(why.contains("sealed:see"), "{doc}");
                assert!(
                    !doc.to_string().contains(&(1000 + sealed).to_string()),
                    "{doc}"
                );
            }
            // as are the mask's parts and its layer, to pipelines:see alone
            for door in [
                format!("/api/derivatives/{}/parts", mask["id"]),
                format!(
                    "/api/derivatives/{}/layers/{sealed}/whole/manifest",
                    mask["id"]
                ),
            ] {
                let (status, doc) = server.call("GET", &door, None, OPERATOR);
                assert_eq!(status, 403, "{door}: {doc}");
                assert_eq!(doc["sealed"], true, "{door}: {doc}");
            }
            // the open stack's: as they were registered
            let (status, h, bytes) = server.fetch("GET", &content(&own[&open]), None, OPERATOR);
            assert_eq!(status, 200);
            assert_eq!(bytes, file_of(&own[&open]));
            assert_eq!(
                header(&h, "x-nils-sha256").as_deref(),
                own[&open]["sha256"].as_str()
            );
            assert!(header(&h, "x-nils-withheld-sealed").is_none(), "{h:?}");
            let (status, bytes) = server.raw("GET", &content(&open_mask), None, OPERATOR);
            assert_eq!(status, 200);
            assert_eq!(bytes, file_of(&open_mask));
            let (status, doc) = server.call(
                "GET",
                &format!("/api/derivatives/{}/parts", open_mask["id"]),
                None,
                OPERATOR,
            );
            assert_ne!(status, 403, "{doc}");
            // the table by hand: the rows of the subject's other stacks
            let (status, h, bytes) = server.fetch("GET", &content(&by_hand), None, OPERATOR);
            let text = String::from_utf8(bytes).unwrap();
            assert_eq!(status, 200, "{text}");
            assert_eq!(
                header(&h, "x-nils-withheld-sealed").as_deref(),
                Some("1"),
                "{h:?}"
            );
            assert_eq!(text.lines().count(), mates.len(), "{text}");
            assert!(!text.contains(&format!("{sealed}\t")), "{text}");
            for s in mates.iter().filter(|s| **s != sealed) {
                assert!(text.contains(&format!("{s}\t{}\n", 5000 + s)), "{text}");
            }

            // the certificate's grant reads every one as it was registered
            for d in [&table, &own[&sealed], &mask, &by_hand, &own[&open]] {
                let (status, h, bytes) = server.fetch("GET", &content(d), None, CERT);
                assert_eq!(status, 200, "{d}");
                assert_eq!(bytes, file_of(d), "{d}");
                assert_eq!(header(&h, "x-nils-sha256").as_deref(), d["sha256"].as_str());
                assert!(header(&h, "x-nils-withheld-sealed").is_none(), "{h:?}");
            }
            let (status, doc) = server.call(
                "GET",
                &format!("/api/derivatives/{}/parts", mask["id"]),
                None,
                CERT,
            );
            assert_ne!(status, 403, "{doc}");

            // the mask's row keeps the file's facts and loses what it holds:
            // its parts' counts and its check; nor is it listed by a check
            let (status, row) = server.call(
                "GET",
                &format!("/api/derivatives/{}", mask["id"]),
                None,
                OPERATOR,
            );
            assert_eq!(status, 200, "{row}");
            assert_eq!(row["sealed"], true, "{row}");
            assert_eq!(row["sha256"], mask["sha256"], "{row}");
            let sets = row["part_sets"].as_array().unwrap();
            assert!(!sets.is_empty(), "{row}");
            for set in sets {
                assert!(
                    set.get("count").is_none() && set.get("note").is_none(),
                    "{row}"
                );
            }
            let (_, row) = server.call(
                "GET",
                &format!("/api/derivatives/{}", mask["id"]),
                None,
                CERT,
            );
            assert!(row.get("sealed").is_none(), "{row}");
            assert!(row["part_sets"][0]["count"].is_number(), "{row}");
            let unchecked = |token: &str| -> BTreeSet<i64> {
                let (status, doc) = server.call(
                    "GET",
                    "/api/derivatives?check=unchecked&limit=500",
                    None,
                    token,
                );
                assert_eq!(status, 200, "{doc}");
                doc["derivatives"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|d| d["id"].as_i64())
                    .collect()
            };
            let (mask_id, open_mask_id) = (
                mask["id"].as_i64().unwrap(),
                open_mask["id"].as_i64().unwrap(),
            );
            assert!(!unchecked(OPERATOR).contains(&mask_id));
            assert!(unchecked(OPERATOR).contains(&open_mask_id));
            assert!(unchecked(CERT).contains(&mask_id));
            let (_, listed) = server.call(
                "GET",
                &format!("/api/derivatives?stack={sealed}&limit=500"),
                None,
                OPERATOR,
            );
            assert!(
                listed["derivatives"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|d| d["id"] == mask_id && d["sealed"] == true),
                "{listed}"
            );
            // the keyboard withholds the same, unless --unsealed-access says why
            let mid = mask_id.to_string();
            let shown = lab.json(&["derivative", "show", &mid, "--json"]);
            assert_eq!(shown["sealed"], true, "{shown}");
            let read = lab.json(&["derivative", "parts", &mid, "--force", "--json"]);
            assert_eq!(read["results"][0]["withheld_sealed"], true, "{read}");
            let why = "grading the segmenter on the sealed sample";
            let shown = lab.json(&[
                "derivative",
                "show",
                &mid,
                "--json",
                "--unsealed-access",
                why,
            ]);
            assert!(shown.get("sealed").is_none(), "{shown}");
            assert!(shown["part_sets"][0]["count"].is_number(), "{shown}");
            let read = lab.json(&[
                "derivative",
                "parts",
                &mid,
                "--force",
                "--json",
                "--unsealed-access",
                why,
            ]);
            assert!(
                read["results"][0].get("withheld_sealed").is_none(),
                "{read}"
            );
            let listed = lab.ok(&["derivative", "list", "--check", "unchecked"], None);
            let rows: Vec<Vec<&str>> = listed
                .lines()
                .map(|l| l.split_whitespace().take(2).collect())
                .collect();
            assert!(!rows.contains(&vec![mid.as_str(), "mask"]), "{listed}");
            let open_mid = open_mask_id.to_string();
            assert!(rows.contains(&vec![open_mid.as_str(), "mask"]), "{listed}");

            // a shared path reads the whole file
            let places: Value =
                serde_json::from_str(&lab.ok(&["place", "list", "--json"], None)).unwrap();
            let place = places
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["role"] == "working")
                .unwrap()["id"]
                .to_string();
            let work = lab.work.path().canonicalize().unwrap();
            lab.ok(
                &["place", "set", &place, "--share", work.to_str().unwrap()],
                None,
            );
            let share = |d: &Value| format!("{}?transport=share", content(d));
            let (status, doc) = server.call("GET", &share(&table), None, OPERATOR);
            assert_eq!(status, 403, "{doc}");
            assert_eq!(doc["withheld_sealed"], 1, "{doc}");
            assert!(
                doc["error"].as_str().unwrap().contains("transport=door"),
                "{doc}"
            );
            let (status, doc) = server.call("GET", &share(&own[&sealed]), None, OPERATOR);
            assert_eq!(status, 403, "{doc}");
            let (status, doc) = server.call("GET", &share(&own[&open]), None, OPERATOR);
            assert_eq!(status, 200, "{doc}");
            let (status, doc) = server.call("GET", &share(&table), None, CERT);
            assert_eq!(status, 200, "{doc}");
            assert_eq!(doc["sha256"], table["sha256"], "{doc}");
            drop(server);

            // each read of what the seal withholds is the grant's, and audited:
            // the door's name the derivative, the keyboard's its command
            let reads = sealed_reads(lab);
            let (door, keyboard): (Vec<_>, Vec<_>) = reads.iter().partition(|(_, d)| d.is_some());
            assert!(door.iter().all(|(p, _)| p == "cert@lab"), "{reads:?}");
            let named: BTreeSet<i64> = door.iter().filter_map(|(_, d)| *d).collect();
            let want: BTreeSet<i64> = [&table, &own[&sealed], &mask, &by_hand]
                .iter()
                .map(|d| d["id"].as_i64().unwrap())
                .collect();
            assert_eq!(named, want, "{reads:?}");
            assert_eq!(
                door.len(),
                5,
                "four by the door, one by the share: {reads:?}"
            );
            assert_eq!(keyboard.len(), 2, "show and parts: {reads:?}");
            // every download stays a derivative.read; a table less its rows says how many went
            let left_out = lab
                .store()
                .query(
                    "SELECT details FROM audit WHERE action = 'derivative.read' AND principal = 'ops@lab'",
                    &[],
                )
                .unwrap()
                .iter()
                .filter_map(|r| r.opt_text(0).unwrap().map(str::to_string))
                .filter_map(|t| serde_json::from_str::<Value>(&t).ok())
                .filter(|d| d["withheld_sealed"] == 1)
                .count();
            assert_eq!(left_out, 2, "the run's table and the table by hand");
        },
    );
}

/// Record 48 with a bids session pipeline: each session's own table and a
/// table of the run, a row a session, whose unit column names its rows.
const SESSION_FILES: &str = r#"name: session-files
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/session-files@sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
command-line: |
  python3 -c '
  import glob, json, os, sys
  src, out = sys.argv[1], sys.argv[2]
  rows = ["session\tfiles"]
  for s in sorted(glob.glob(src + "/sub-*/ses-*")):
      rel = os.path.relpath(s, src)
      n = len(glob.glob(s + "/*/*.nii.gz"))
      d = os.path.join(out, rel, "anat"); os.makedirs(d, exist_ok=True)
      json.dump({"files": n}, open(os.path.join(d, "files.json"), "w"))
      rows.append("%s\t%d" % (rel.replace("/", "_"), n))
  open(os.path.join(out, "sessions.tsv"), "w").write("\n".join(rows) + "\n")
  ' [InputDataset] [OutputLocation]
x-nils:
  analysis-level: session
  input: {layout: bids}
  outputs:
    - id: files
      kind: table
      path-template: "sub-{subject}/ses-{session}/anat/files.json"
      columns: [{name: files, type: integer}]
    - id: sessions
      kind: table
      level: run
      path-template: "sessions.tsv"
      unit-column: session
      columns: [{name: session_files, from: files, type: integer}]
"#;

/// Record 48, D1 of the move, by a session's unit: a session's own table
/// is withheld whole where the stacks the run's release placed in its
/// folder hold a stack sealed now, and the other session's is served; the
/// run's table loses that session's row; the ask reads that session's
/// measures as nothing, unless `--unsealed-access` says why, which the
/// audit keeps.
#[test]
fn a_session_is_withheld_by_the_stacks_its_unit_was_given() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    on_both(
        "pipelines-sealed-sessions",
        "nils_pipelines_sealed_sessions",
        |lab| {
            lab.add_descriptor("session-files", SESSION_FILES);
            let v = lab.json(&[
                "run",
                "session-files",
                "--select",
                "selection:every@1",
                "--json",
            ]);
            assert_eq!(v["status"], "done", "{v}");
            assert_eq!(v["summary"]["units"]["total"], 2, "{v}");
            let run = v["id"].as_i64().unwrap();
            let release = v["input_release_id"].as_i64().unwrap();
            // a stack the release placed in a session's folder
            let placed: Vec<(i64, String)> = lab
                .store()
                .query(
                    &format!(
                        "SELECT rs.stack_id, rs.dir FROM release r JOIN release_stack rs ON rs.dataset_id = r.dataset_id WHERE r.id = {release} ORDER BY rs.stack_id"
                    ),
                    &[],
                )
                .unwrap()
                .iter()
                .map(|r| (r.int(0).unwrap(), r.text(1).unwrap().to_string()))
                .collect();
            let (sealed, dir) = placed
                .iter()
                .find(|(_, d)| d.starts_with("sub-") && d.contains("/ses-"))
                .cloned()
                .unwrap_or_else(|| panic!("{placed:?}"));
            let folder = dir.split('/').take(2).collect::<Vec<_>>().join("/");
            let made = lab.json(&["derivative", "list", "--run", &run.to_string(), "--json"]);
            let made = made.as_array().unwrap();
            let table = made
                .iter()
                .find(|d| d["scope"] == "run")
                .unwrap_or_else(|| panic!("no run table: {made:?}"))
                .clone();
            let (mine, other): (Vec<&Value>, Vec<&Value>) = made
                .iter()
                .filter(|d| d["scope"] == "session")
                .partition(|d| d["path"].as_str().unwrap().contains(&format!("{folder}/")));
            assert_eq!((mine.len(), other.len()), (1, 1), "{made:?}");
            seal(lab, "sealed", &[sealed]);

            let server = Server::start(lab);
            let content = |d: &Value| format!("/api/derivatives/{}/content", d["id"]);
            let file_of = |d: &Value| {
                std::fs::read(lab.work.path().join(d["path"].as_str().unwrap())).unwrap()
            };
            let (status, doc) = server.call("GET", &content(mine[0]), None, OPERATOR);
            assert_eq!(status, 403, "{doc}");
            assert_eq!(doc["sealed"], true, "{doc}");
            let (status, bytes) = server.raw("GET", &content(other[0]), None, OPERATOR);
            assert_eq!(status, 200);
            assert_eq!(bytes, file_of(other[0]));
            let (status, h, bytes) = server.fetch("GET", &content(&table), None, OPERATOR);
            let text = String::from_utf8(bytes).unwrap();
            assert_eq!(status, 200, "{text}");
            assert_eq!(
                h.get("x-nils-withheld-sealed").map(String::as_str),
                Some("1"),
                "{h:?}"
            );
            assert_eq!(
                text.lines().count(),
                2,
                "the header and the other session's row: {text}"
            );
            assert!(!text.contains(&folder.replace('/', "_")), "{text}");
            for d in [mine[0], other[0], &table] {
                let (status, bytes) = server.raw("GET", &content(d), None, CERT);
                assert_eq!(status, 200, "{d}");
                assert_eq!(bytes, file_of(d), "{d}");
            }
            drop(server);
            let named: BTreeSet<i64> = sealed_reads(lab).iter().filter_map(|(_, d)| *d).collect();
            assert_eq!(
                named,
                [
                    mine[0]["id"].as_i64().unwrap(),
                    table["id"].as_i64().unwrap()
                ]
                .into_iter()
                .collect(),
            );

            // the ask: a session's measures are what the run said of its stacks
            let packs = packs();
            let p = packs.to_str().unwrap();
            let doc = json!({
                "ast_version": 1,
                "sets": {"s": {"grain": "session"}},
                "out": {"set": "s", "level": "record", "columns": [
                    ["field", {}, "measure.session-files.files"],
                    ["field", {}, "measure.session-files.session_files"],
                    ["field", {}, "measure.session-files.run"],
                ]},
            });
            let file = ask_file(lab, "sessions", &doc);
            let filled = |extra: &[&str]| -> (usize, usize) {
                let mut args: Vec<&str> = vec![
                    "ask",
                    "run",
                    "--file",
                    file.as_str(),
                    "--pack-dir",
                    p,
                    "--json",
                ];
                args.extend_from_slice(extra);
                let answer = lab.json(&args);
                let csv = lab
                    .work
                    .path()
                    .join(format!("sessions-{}.csv", extra.len()));
                let mut export = vec![
                    "ask".to_string(),
                    "handles".into(),
                    "export".into(),
                    "--handle".into(),
                    answer["handle"].to_string(),
                    "--out".into(),
                    csv.to_str().unwrap().into(),
                ];
                export.extend(extra.iter().map(|s| s.to_string()));
                let words: Vec<&str> = export.iter().map(String::as_str).collect();
                lab.ok(&words, None);
                let text = std::fs::read_to_string(&csv).unwrap();
                let mut lines = text.lines();
                let header: Vec<String> = lines
                    .next()
                    .unwrap_or_default()
                    .split(',')
                    .map(|c| c.trim_matches('"').to_string())
                    .collect();
                let rows: Vec<BTreeMap<String, String>> = lines
                    .map(|l| {
                        header
                            .iter()
                            .cloned()
                            .zip(l.split(',').map(|c| c.trim_matches('"').to_string()))
                            .collect()
                    })
                    .collect();
                let n = |name: &str| rows.iter().filter(|r| !cell(r, name).is_empty()).count();
                assert_eq!(
                    n("measure.session-files.files"),
                    n("measure.session-files.session_files"),
                    "{rows:?}"
                );
                assert_eq!(
                    n("measure.session-files.files"),
                    n("measure.session-files.run"),
                    "{rows:?}"
                );
                (rows.len(), n("measure.session-files.files"))
            };
            assert_eq!(
                filled(&[]),
                (2, 1),
                "the sealed session's measures withheld"
            );
            assert_eq!(
                filled(&[
                    "--unsealed-access",
                    "grading the session pipeline on the sealed sample"
                ]),
                (2, 2),
                "the keyboard's audited access reads them"
            );
            let audit = lab.ok(
                &["audit", "list", "--action", "sealed.read", "--json"],
                None,
            );
            assert!(
                audit.contains("grading the session pipeline on the sealed sample"),
                "{audit}"
            );
        },
    );
}

/// The `sealed.read` rows of the audit that name a run: each one's
/// principal and how many units' breaches it read.
fn sealed_run_reads(lab: &Lab, run: i64) -> Vec<(String, i64)> {
    lab.store()
        .query(
            "SELECT principal, scope FROM audit WHERE action = 'sealed.read' ORDER BY id",
            &[],
        )
        .unwrap()
        .iter()
        .filter_map(|r| {
            let scope: Value = serde_json::from_str(r.text(1).unwrap()).unwrap();
            (scope["run"].as_i64() == Some(run)).then(|| {
                (
                    r.text(0).unwrap().to_string(),
                    scope["breaches_of_units"].as_i64().unwrap_or(-1),
                )
            })
        })
        .collect()
}

/// Record 48, D1 of the move: sealed means sealed in a run's QC summary.
/// Every unit of a run breaches a check, and one unit's stack is of a
/// sample sealed after the run. At detail quasi the run doors, the jobs
/// doors and the keyboard leave that unit's breaches out, its name and its
/// value with them, and say how many units went, never which; below quasi
/// the counts by check leave it out as well, and the count of what went is
/// held as any count of scans is; a holder of sealed:see reads every
/// breach, each read audited as sealed.read, and so does the keyboard with
/// --unsealed-access.
#[test]
fn a_run_s_qc_summary_withholds_the_breaches_of_a_sealed_stack() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both("pipelines-sealed-qc", "nils_pipelines_sealed_qc", |lab| {
        lab.add_descriptor("volumes", VOLUMES);
        let stacks: Vec<i64> = lab
            .store()
            .query("SELECT id FROM stack ORDER BY id", &[])
            .unwrap()
            .iter()
            .map(|r| r.int(0).unwrap())
            .collect();
        assert_eq!(stacks.len(), 4);
        let server = Server::start(lab);
        // every volume over the check's bound: each of the four units breaches it
        let command = json!({"command": ["run", "volumes", "--select", "selection:every@1", "--param", "scale=1000000000"]});
        let (status, doc) = server.call("POST", "/api/jobs", Some(command), OPERATOR);
        assert_eq!(status, 202, "{doc}");
        let job = doc["job"].as_i64().unwrap();
        let mut state = Value::Null;
        for _ in 0..600 {
            let (_, j) = server.call("GET", &format!("/api/jobs/{job}"), None, OPERATOR);
            state = j;
            if matches!(
                state["state"].as_str(),
                Some("done" | "failed" | "cancelled")
            ) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(state["state"], "done", "{state}");
        let run = state["result"]["run"].as_i64().unwrap();
        let units = |s: &Value| -> Vec<String> {
            s["breaches"]
                .as_array()
                .unwrap_or_else(|| panic!("{s}"))
                .iter()
                .map(|b| b["unit"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(units(&state["result"]["summary"]).len(), 4, "{state}");
        // the sample is sealed after the run, as a certification sample is
        let sealed = stacks[1];
        seal(lab, "sealed_qc", &[sealed]);
        let unit = format!("stack-{sealed}");
        let value = format!("{}", 1_000_000_000 * sealed);
        let open: Vec<String> = stacks
            .iter()
            .filter(|s| **s != sealed)
            .map(|s| format!("stack-{s}"))
            .collect();
        // the unit is still one the run ran (`units_run`); what its check
        // said of it, its breach and the value, is gone from every summary
        let quiet = |what: &str, doc: &Value| {
            let text = doc.to_string();
            assert!(!text.contains(&value), "{what}: its value in {text}");
            let mut docs = vec![doc];
            docs.extend(doc["runs"].as_array().into_iter().flatten());
            docs.extend(doc["jobs"].as_array().into_iter().flatten());
            for d in docs {
                for s in [&d["summary"], &d["result"]["summary"]] {
                    for b in s["breaches"].as_array().into_iter().flatten() {
                        assert_ne!(b["unit"], unit.as_str(), "{what}: its breach in {text}");
                    }
                }
            }
        };
        let withheld = |what: &str, s: &Value| {
            let mut shown = units(s);
            shown.sort();
            assert_eq!(shown, open, "{what}: {s}");
            assert_eq!(s["breaches_withheld_sealed"], 1, "{what}: {s}");
            // the run's own counts stay what they were
            assert_eq!(s["numbers"]["checks"]["breaches"], 4, "{what}: {s}");
        };

        // detail quasi: the run doors and the jobs doors
        let (status, doc) =
            server.call("GET", &format!("/api/pipeline-runs/{run}"), None, OPERATOR);
        assert_eq!(status, 200, "{doc}");
        quiet("the run door", &doc);
        withheld("the run door", &doc["summary"]);
        let (_, list) = server.call("GET", "/api/pipeline-runs", None, OPERATOR);
        quiet("the runs door", &list);
        let listed = list["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == run)
            .unwrap()
            .clone();
        withheld("the runs door", &listed["summary"]);
        let (_, j) = server.call("GET", &format!("/api/jobs/{job}"), None, OPERATOR);
        quiet("the job door", &j);
        withheld("the job door", &j["result"]["summary"]);
        let (_, all) = server.call("GET", "/api/jobs?all=1", None, OPERATOR);
        quiet("the jobs door", &all);
        let mine = all["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == job)
            .unwrap()
            .clone();
        withheld("the jobs door", &mine["result"]["summary"]);

        // below detail quasi: the counts by check leave it out, and how many
        // went is a count of scans, held below 5
        let (_, plain) = server.call("GET", &format!("/api/pipeline-runs/{run}"), None, PLAIN);
        quiet("below quasi", &plain);
        let s = &plain["summary"];
        assert_eq!(s["detail"], "totals", "{plain}");
        assert!(s["breaches_withheld_sealed"].is_null(), "{plain}");
        assert!(
            s["withheld"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w == "breaches_withheld_sealed"),
            "{plain}"
        );
        assert_eq!(
            s["breaches_by_check"],
            json!([{"check": "brain_volume <= 100000000", "metric": "brain_volume", "units": null, "withheld": true}]),
            "three units, fewer than five: {plain}"
        );
        assert!(sealed_run_reads(lab, run).is_empty());

        // the certificate's grant reads every breach, each read audited
        let (_, cert) = server.call("GET", &format!("/api/pipeline-runs/{run}"), None, CERT);
        let mut every = units(&cert["summary"]);
        every.sort();
        assert_eq!(every.len(), 4, "{cert}");
        assert!(every.contains(&unit), "{cert}");
        assert!(
            cert["summary"].get("breaches_withheld_sealed").is_none(),
            "{cert}"
        );
        let (_, j) = server.call("GET", &format!("/api/jobs/{job}"), None, CERT);
        assert_eq!(units(&j["result"]["summary"]).len(), 4, "{j}");
        assert_eq!(
            sealed_run_reads(lab, run),
            vec![("cert@lab".to_string(), 1), ("cert@lab".to_string(), 1)]
        );
        drop(server);

        // the keyboard withholds the same, unless --unsealed-access says why
        let run_id = run.to_string();
        let shown = lab.json(&["pipeline", "runs", &run_id, "--json"]);
        quiet("the keyboard", &shown);
        withheld("the keyboard", &shown["summary"]);
        let listed = lab.json(&["pipeline", "runs", "--json"]);
        quiet("the keyboard's list", &listed);
        let shown_job = lab.json(&["jobs", "show", &job.to_string(), "--json"]);
        quiet("the keyboard's job", &shown_job);
        withheld("the keyboard's job", &shown_job["result"]["summary"]);
        let why = "grading the QC of the sealed sample";
        let read = lab.json(&[
            "pipeline",
            "runs",
            &run_id,
            "--json",
            "--unsealed-access",
            why,
        ]);
        assert_eq!(units(&read["summary"]).len(), 4, "{read}");
        assert!(
            read["summary"].get("breaches_withheld_sealed").is_none(),
            "{read}"
        );
    });
}

/// Record 48: a pipeline of the bids layout whose every session breaches
/// its check, as the volumes pipeline's stacks do.
const SESSION_QC: &str = r#"name: session-qc
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/session-qc@sha256:abababababababababababababababababababababababababababababababab"
command-line: |
  python3 -c '
  import glob, json, os, sys
  src, out = sys.argv[1], sys.argv[2]
  units = []
  for s in sorted(glob.glob(src + "/sub-*/ses-*")):
      rel = os.path.relpath(s, src); sub, ses = rel.split(os.sep)
      d = os.path.join(out, rel, "anat"); os.makedirs(d, exist_ok=True)
      open(os.path.join(d, "qc.txt"), "w").write("read\n")
      units.append({"unit_id": sub + "_" + ses, "status": "succeeded", "derivatives": [rel + "/anat/qc.txt"], "metrics": {"snr": 3.25}})
  json.dump({"schema_version": "1", "units": units}, open(os.path.join(out, "results.json"), "w"))
  ' [InputDataset] [OutputLocation]
x-nils:
  analysis-level: session
  input: {layout: bids}
  outputs:
    - id: qc
      kind: output
      path-template: "sub-{subject}/ses-{session}/anat/qc.txt"
  qc: ["snr >= 8"]
"#;

/// Record 48, D1 of the move: a session's unit holds the stacks its run
/// placed in its folder, so where one of them is of a sample sealed now,
/// the session's breaches leave the run's QC summary and its `pipeline:qc`
/// item leaves the review doors, for every caller but a holder of
/// sealed:see; the other session's stay.
#[test]
fn a_session_s_qc_is_withheld_where_the_session_holds_a_sealed_stack() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    on_both(
        "pipelines-sealed-session-qc",
        "nils_pipelines_sealed_session_qc",
        |lab| {
            lab.add_descriptor("session-qc", SESSION_QC);
            let v = lab.json(&[
                "run",
                "session-qc",
                "--select",
                "selection:every@1",
                "--json",
            ]);
            assert_eq!(v["status"], "done", "{v}");
            let run = v["id"].as_i64().unwrap();
            let units = |s: &Value| -> Vec<String> {
                let mut out: Vec<String> = s["breaches"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{s}"))
                    .iter()
                    .map(|b| b["unit"].as_str().unwrap().to_string())
                    .collect();
                out.sort();
                out
            };
            let both = units(&v["summary"]);
            assert_eq!(both.len(), 2, "{v}");
            // the first session's unit, its subject, and a stack of it
            let (unit, subject): (String, i64) = lab
                .store()
                .query(
                    "SELECT ref FROM review_item WHERE kind = 'pipeline:qc' ORDER BY id",
                    &[],
                )
                .unwrap()
                .iter()
                .map(|r| {
                    let reference: Value = serde_json::from_str(r.text(0).unwrap()).unwrap();
                    (
                        reference["unit"].as_str().unwrap().to_string(),
                        reference["subject_id"].as_i64().unwrap(),
                    )
                })
                .find(|(u, _)| *u == both[0])
                .unwrap();
            assert!(unit.contains("_ses-"), "a session's unit: {unit}");
            let stack = lab.count(&format!(
                "SELECT MIN(st.id) FROM stack st JOIN series se ON se.id = st.series_id WHERE se.subject_id = {subject}"
            ));
            seal(lab, "sealed_session", &[stack]);

            let server = Server::start(lab);
            let (status, doc) =
                server.call("GET", &format!("/api/pipeline-runs/{run}"), None, OPERATOR);
            assert_eq!(status, 200, "{doc}");
            assert_eq!(units(&doc["summary"]), vec![both[1].clone()], "{doc}");
            assert_eq!(doc["summary"]["breaches_withheld_sealed"], 1, "{doc}");
            // the review doors: the session's item is not listed, the other is
            let (_, items) = server.call("GET", "/api/review?kind=pipeline:qc", None, OPERATOR);
            let listed: Vec<&str> = items["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["ref"]["unit"].as_str().unwrap())
                .collect();
            assert_eq!(listed, vec![both[1].as_str()], "{items}");
            assert!(!items.to_string().contains(&unit), "{items}");
            // the certificate's grant reads both
            let (_, cert) = server.call("GET", &format!("/api/pipeline-runs/{run}"), None, CERT);
            assert_eq!(units(&cert["summary"]), both, "{cert}");
            let (_, items) = server.call("GET", "/api/review?kind=pipeline:qc", None, CERT);
            assert_eq!(items["count"], 2, "{items}");
        },
    );
}

/// 2026-10-12: a stacks pipeline whose first unit fails for a full disk,
/// as a tool says it, and whose others succeed.
const DISK_FULL: &str = r#"name: disk-full
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/disk-full@sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  units = []
  for i, s in enumerate(m["stacks"]):
      u = s["unit"]
      if i == 0:
          units.append({"unit_id": u, "status": "failed", "error": "OSError: [Errno 28] No space left on device"})
          continue
      d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
      open(os.path.join(d, "out.txt"), "w").write("x")
      units.append({"unit_id": u, "status": "succeeded", "derivatives": [u + "/out.txt"]})
  json.dump({"schema_version": "1", "units": units}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation]
x-nils:
  analysis-level: stack
  input: {layout: stacks}
  outputs:
    - id: out
      kind: output
      path-template: "stack-{stack}/out.txt"
      media-type: text/plain
  needs: {gpu: none}
"#;

/// The newest run, as `nils pipeline runs <id>` answers it.
fn newest_run(lab: &Lab) -> Value {
    let runs = lab.json(&["pipeline", "runs", "--json"]);
    let id = runs[0]["id"].as_i64().unwrap_or_else(|| panic!("{runs}"));
    lab.json(&["pipeline", "runs", &id.to_string(), "--json"])
}

/// 2026-10-12: a run's failure, and each unit's, says its kind beside its
/// error, on both backends: a unit whose tool found the disk full is a
/// resource's and the run partial; a container killed with 137 is memory
/// for every unit and the run, its job saying the same; podman's own 125
/// with an image it cannot find is a dependency. The error stays as it was
/// written, and the words a person reads say what to do.
#[test]
fn a_failure_says_its_kind_beside_its_error() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both("pipelines-failures", "nils_failures", |lab| {
        lab.add_descriptor("disk-full", DISK_FULL);
        let v = lab.json(&[
            "run",
            "disk-full",
            "--select",
            "selection:every@1",
            "--json",
        ]);
        assert_eq!(v["status"], "partial", "{v}");
        assert!(v["failure"].is_null(), "a partial run did not fail: {v}");
        assert_eq!(
            v["summary"]["failures_by_cause"],
            json!([{"kind": "resource", "cause": "disk", "units": 1}]),
            "{v}"
        );
        let shown = newest_run(lab);
        let failed: Vec<&Value> = shown["units_run"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|u| u["status"] == "failed")
            .collect();
        assert_eq!(failed.len(), 1, "{shown}");
        assert_eq!(failed[0]["failure"]["kind"], "resource", "{shown}");
        assert_eq!(failed[0]["failure"]["cause"], "disk", "{shown}");
        assert_eq!(
            failed[0]["error"], "OSError: [Errno 28] No space left on device",
            "the error is kept as it was written: {shown}"
        );
        assert!(
            shown["units_run"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|u| u["status"] == "succeeded")
                .all(|u| u["failure"].is_null()),
            "{shown}"
        );

        lab.add_descriptor(
            "stack-echo",
            &stack_echo(&format!("example.org/stack-echo@sha256:{}", "a".repeat(64))),
        );
        let killed = lab
            .command(&lab.path)
            .args(["run", "stack-echo", "--select", "selection:every@1"])
            .env("FAKE_PODMAN_EXIT", "137")
            .output()
            .unwrap();
        assert!(!killed.status.success());
        let err = String::from_utf8_lossy(&killed.stderr);
        assert!(err.contains("the container exited 137"), "{err}");
        assert!(
            err.contains("resource (memory): a container was killed for memory"),
            "{err}"
        );
        let run = newest_run(lab);
        assert_eq!(run["status"], "failed", "{run}");
        assert!(
            run["error"].as_str().unwrap().contains("exited 137"),
            "{run}"
        );
        assert_eq!(run["failure"]["kind"], "resource", "{run}");
        assert_eq!(run["failure"]["cause"], "memory", "{run}");
        assert!(run["failure"]["fix"].is_null(), "{run}");
        assert!(
            run["units_run"]
                .as_array()
                .unwrap()
                .iter()
                .all(|u| u["failure"]["cause"] == "memory"),
            "{run}"
        );
        let job = lab.json(&["jobs", "show", &run["job_id"].to_string(), "--json"]);
        assert_eq!(job["state"], "failed", "{job}");
        assert_eq!(job["failure"]["cause"], "memory", "{job}");
        let text = lab.ok(&["pipeline", "runs", &run["id"].to_string()], None);
        assert!(
            text.contains("failure          resource (memory)"),
            "{text}"
        );
        let text = lab.ok(&["jobs", "show", &run["job_id"].to_string()], None);
        assert!(text.contains("failure     resource (memory)"), "{text}");
        let text = lab.ok(&["pipeline", "runs"], None);
        assert!(text.contains("resource (memory)"), "{text}");

        let missing = lab
            .command(&lab.path)
            .args(["run", "stack-echo", "--select", "selection:every@1"])
            .env("FAKE_PODMAN_EXIT", "125")
            .output()
            .unwrap();
        assert!(!missing.status.success());
        let run = newest_run(lab);
        assert_eq!(run["failure"]["kind"], "dependency", "{run}");
        assert_eq!(run["failure"]["cause"], "image", "{run}");
    });
}

/// A search path for a lab that holds python3 and no dcm2niix.
fn path_without_dcm2niix(lab: &Lab) -> OsString {
    let tools = lab.bin.path().join("no-dcm2niix");
    std::fs::create_dir_all(&tools).unwrap();
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join("python3"))
        .find(|p| p.is_file())
        .expect("python3");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&python, tools.join("python3")).unwrap();
    let mut path = lab.bin.path().as_os_str().to_owned();
    path.push(":");
    path.push(tools.as_os_str());
    path
}

/// 2026-10-12: what a run needs of this machine is checked before it is
/// queued. Without dcm2niix a bids run is refused at the pre-flight, at
/// `nils run` and at the jobs door, by its kind and with the engine's own
/// install as the fix, and nothing is queued; a unit whose declared disk is
/// more than the working place has free is refused as a resource's. An
/// image not pulled yet is information, never a refusal.
#[test]
fn a_run_is_refused_before_it_is_queued_for_what_it_lacks() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-refused");
    let path = path_without_dcm2niix(&lab);
    lab.add_descriptor("bids-copy", BIDS_COPY);
    let pre = lab.run_on(
        &path,
        &[
            "run",
            "bids-copy",
            "--select",
            "selection:every@1",
            "--preflight",
            "--json",
        ],
        None,
    );
    assert!(pre.0, "{}", pre.2);
    let pre: Value = serde_json::from_str(&pre.1).unwrap();
    assert_eq!(pre["ready"], false, "{pre}");
    assert_eq!(pre["failure"]["kind"], "dependency", "{pre}");
    assert_eq!(pre["failure"]["cause"], "dcm2niix", "{pre}");
    assert_eq!(
        pre["failure"]["fix"]["door"], "POST /api/tools/dcm2niix/install",
        "{pre}"
    );
    let converter = pre["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "converter")
        .unwrap();
    assert_eq!(converter["ok"], false, "{pre}");
    assert!(
        pre["blockers"]
            .to_string()
            .contains("dcm2niix is not on the engine's search path"),
        "{pre}"
    );
    let image = pre["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "image")
        .unwrap();
    assert_eq!(image["ok"], true, "the stand-in holds every image: {pre}");
    let text = lab.run_on(
        &path,
        &[
            "run",
            "bids-copy",
            "--select",
            "selection:every@1",
            "--preflight",
        ],
        None,
    );
    assert!(
        text.1.contains("what to do: dependency (dcm2niix)"),
        "{}",
        text.1
    );

    let (good, _, err) = lab.run_on(
        &path,
        &["run", "bids-copy", "--select", "selection:every@1"],
        None,
    );
    assert!(!good);
    assert!(err.contains("refused before it started"), "{err}");
    assert!(err.contains("nils tools install dcm2niix"), "{err}");
    let count = |sql: &str| -> i64 { lab.store().query(sql, &[]).unwrap()[0].int(0).unwrap() };
    assert_eq!(count("SELECT COUNT(*) FROM job WHERE kind = 'pipeline'"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM pipeline_run"), 0);

    // a declared disk no place has free
    let huge = stack_echo(&format!("example.org/stack-echo@sha256:{}", "a".repeat(64))).replace(
        "needs: {gpu: optional}",
        "needs: {gpu: optional, disk-gb: 900000000}",
    );
    lab.add_descriptor("stack-echo", &huge);
    let (good, _, err) = lab.run_on(
        &path,
        &["run", "stack-echo", "--select", "selection:every@1"],
        None,
    );
    assert!(!good);
    assert!(err.contains("(failure: disk)"), "{err}");
    assert!(err.contains("which has"), "{err}");

    // the doors refuse the same and queue nothing
    let server = Server::start_env(&lab, &[], &[("PATH", Path::new(&path))]);
    let (status, refused) = server.call(
        "POST",
        "/api/jobs",
        Some(json!({"command": ["run", "bids-copy", "--select", "selection:every@1"]})),
        OPERATOR,
    );
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["failure"]["cause"], "dcm2niix", "{refused}");
    assert_eq!(
        refused["failure"]["fix"]["grant"], "install:work",
        "{refused}"
    );
    assert!(refused["requirements"].is_array(), "{refused}");
    let (status, refused) = server.call(
        "POST",
        "/api/jobs",
        Some(json!({"command": ["run", "stack-echo", "--select", "selection:every@1"]})),
        OPERATOR,
    );
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["failure"]["kind"], "resource", "{refused}");
    assert_eq!(refused["failure"]["cause"], "disk", "{refused}");
    let (status, door) = server.call(
        "POST",
        "/api/pipelines/bids-copy/preflight",
        Some(json!({"select": "selection:every@1"})),
        OPERATOR,
    );
    assert_eq!(status, 200, "{door}");
    assert_eq!(door["failure"]["cause"], "dcm2niix", "{door}");
    drop(server);
    assert_eq!(count("SELECT COUNT(*) FROM job WHERE kind = 'pipeline'"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM pipeline_run"), 0);
}

/// 2026-10-12, with record 48: a unit's error is what its pipeline said of
/// its stack, so once that stack is of a sample sealed, a reader who does
/// not read sealed stacks reads the unit's failure by its kind and cause
/// and never its words, at the door and at the keyboard; the keyboard with
/// --unsealed-access reads them.
#[test]
fn a_sealed_stack_s_unit_says_its_failure_and_not_its_words() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-sealed-errors");
    lab.add_descriptor("disk-full", DISK_FULL);
    let v = lab.json(&[
        "run",
        "disk-full",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(v["status"], "partial", "{v}");
    let id = v["id"].to_string();
    let shown = lab.json(&["pipeline", "runs", &id, "--json"]);
    let failed = shown["units_run"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["status"] == "failed")
        .cloned()
        .unwrap();
    let unit = failed["unit"].as_str().unwrap().to_string();
    let stack: i64 = unit.trim_start_matches("stack-").parse().unwrap();
    seal(&lab, "sealed_errors", &[stack]);
    let of = |doc: &Value| -> Value {
        doc["units_run"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["unit"] == unit.as_str())
            .cloned()
            .unwrap()
    };
    let kept = of(&lab.json(&["pipeline", "runs", &id, "--json"]));
    assert!(kept["error"].is_null(), "{kept}");
    assert_eq!(kept["sealed"], true, "{kept}");
    assert_eq!(kept["failure"]["cause"], "disk", "{kept}");
    let read = of(&lab.json(&[
        "pipeline",
        "runs",
        &id,
        "--json",
        "--unsealed-access",
        "reading why a sealed unit failed",
    ]));
    assert_eq!(
        read["error"], "OSError: [Errno 28] No space left on device",
        "{read}"
    );
    let server = Server::start(&lab);
    let (status, doc) = server.call("GET", &format!("/api/pipeline-runs/{id}"), None, OPERATOR);
    assert_eq!(status, 200, "{doc}");
    let at_door = of(&doc);
    assert!(at_door["error"].is_null(), "{at_door}");
    assert_eq!(at_door["failure"]["kind"], "resource", "{at_door}");
    drop(server);
}

// ------------------------------------------- what a run made, unit by unit

/// The stacks picked as a FLAIR, in stack order.
fn flair_stacks(lab: &Lab) -> Vec<i64> {
    lab.store()
        .query(
            "SELECT DISTINCT ps.stack_id FROM pick_stack ps JOIN pick p ON p.id = ps.pick_id \
             WHERE p.role = 'flair' AND p.withdrawn_at IS NULL ORDER BY ps.stack_id",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.int(0).unwrap())
        .collect()
}

/// A selection of every stack but `leave_out`, saved as `name` version 1.
fn save_but(lab: &Lab, name: &str, leave_out: &[i64]) {
    let not: Vec<Value> = leave_out
        .iter()
        .map(|s| json!(["<>", {}, ["field", {}, "id"], s]))
        .collect();
    let file = ask_file(
        lab,
        name,
        &json!({"ast_version": 1, "sets": {name: {"grain": "stack", "where": not}},
                "out": {"set": name, "level": "record"}}),
    );
    lab.ok(
        &[
            "ask",
            "selections",
            "save",
            "--name",
            name,
            "--file",
            &file,
            "--pack-dir",
            packs().to_str().unwrap(),
        ],
        None,
    );
}

/// A search path whose first folder holds a dcm2niix that answers its
/// version and converts nothing: a run passes its checks and stops at the
/// release of its input, as one does whose converter went missing between.
fn broken_dcm2niix_path(lab: &Lab) -> OsString {
    let dir = lab.bin.path().join("broken-dcm2niix");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("dcm2niix");
    std::fs::write(
        &file,
        "#!/bin/sh\ncase \"$1\" in --version|-v) echo \"dcm2niiX version v0.0.0-broken\"; exit 0;; esac\necho 'converts nothing, on purpose' >&2\nexit 3\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut path = dir.as_os_str().to_owned();
    path.push(":");
    path.push(&lab.path);
    path
}

/// A pipeline run's job once it is over, read at the door.
fn job_over(server: &Server, id: i64) -> Value {
    let started = std::time::Instant::now();
    loop {
        let (status, job) = server.call("GET", &format!("/api/jobs/{id}"), None, OPERATOR);
        assert_eq!(status, 200, "{job}");
        if ["done", "failed", "cancelled"].contains(&job["state"].as_str().unwrap_or_default()) {
            return job;
        }
        assert!(
            started.elapsed().as_secs() < 180,
            "job {id} did not end: {job}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// 2026-10-12 (Nima, trying the desk: "done-fail should be per unit of job
/// not the whole thing"): a run reads as its units summed, never a bare
/// done. A run of a pipeline that needs a T1w and a FLAIR a session, over a
/// selection one session of which lacks its FLAIR, is done with one session
/// made and one skipped, and says so with the skipped one's reason in a few
/// words: at the command line, at the doors (at detail plain too, naming no
/// session) and on its job. A run from before every unit of which was
/// skipped, its reasons not summed, reads as having made nothing, with its
/// reasons read from its units.
#[test]
fn a_run_reads_as_what_its_units_made() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    on_both("pipelines-made", "nils_pipelines_made", |lab| {
        lab.add_descriptor("needs-flair", NEEDS_FLAIR);
        let flairs = flair_stacks(lab);
        assert_eq!(flairs.len(), 2, "{flairs:?}");
        save_but(lab, "most", &flairs[..1]);
        let v = lab.json(&[
            "run",
            "needs-flair",
            "--select",
            "selection:most@1",
            "--json",
        ]);
        assert_eq!(v["status"], "done", "{v}");
        let line = "1 of 2 made · 1 skipped: no FLAIR picked";
        assert_eq!(v["made"]["line"], line, "{v}");
        assert_eq!(v["made"]["nothing"], false, "{v}");
        assert_eq!(
            (
                &v["made"]["made"],
                &v["made"]["skipped"],
                &v["made"]["failed"]
            ),
            (&json!(1), &json!(1), &json!(0)),
            "{v}"
        );
        assert_eq!(
            v["summary"]["skipped_by_why"],
            json!([{"why": "no FLAIR picked", "units": 1}]),
            "{v}"
        );
        let skipped: Vec<&Value> = v["units_run"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|u| u["status"] == "skipped")
            .collect();
        assert_eq!(skipped.len(), 1, "{v}");
        assert_eq!(skipped[0]["lacks"], json!(["no FLAIR picked"]), "{v}");
        let run = v["id"].as_i64().unwrap();
        let job = v["job_id"].as_i64().unwrap();

        // the command line
        let text = lab.ok(&["pipeline", "runs", &run.to_string()], None);
        assert!(
            text.contains(&format!("run {run} of needs-flair@1: done · {line}")),
            "{text}"
        );
        let list = lab.ok(&["pipeline", "runs"], None);
        assert!(list.contains(line), "{list}");
        let doc = lab.json(&["jobs", "show", &job.to_string(), "--json"]);
        assert_eq!(doc["made"]["line"], line, "{doc}");
        assert!(doc["taken_up"].is_null(), "{doc}");
        let said = lab.ok(&["jobs", "show", &job.to_string()], None);
        assert!(said.contains(&format!("made        {line}")), "{said}");

        // the doors, at detail plain too, which names no session
        let server = Server::start(lab);
        for token in [OPERATOR, PLAIN] {
            let (status, one) =
                server.call("GET", &format!("/api/pipeline-runs/{run}"), None, token);
            assert_eq!(status, 200, "{one}");
            assert_eq!(one["made"]["line"], line, "{one}");
            assert!(!one["made"].to_string().contains("sub-"), "{one}");
            let (status, all) = server.call("GET", "/api/pipeline-runs", None, token);
            assert_eq!(status, 200, "{all}");
            let listed = all["runs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == run)
                .unwrap_or_else(|| panic!("{all}"));
            assert_eq!(listed["made"]["line"], line, "{listed}");
            let (status, j) = server.call("GET", &format!("/api/jobs/{job}"), None, token);
            assert_eq!(status, 200, "{j}");
            assert_eq!(j["made"]["line"], line, "{j}");
        }
        drop(server);

        // a run from before: every unit skipped, its reasons not summed in
        // its summary, as a laptop install's engine left one on 2026-10-12
        let mut store = lab.store();
        let units = store
            .query(
                &format!("SELECT id, outcome FROM pipeline_unit WHERE run_id = {run}"),
                &[],
            )
            .unwrap();
        let outcomes: Vec<(i64, Value)> = units
            .iter()
            .map(|r| {
                (
                    r.int(0).unwrap(),
                    serde_json::from_str(r.text(1).unwrap()).unwrap(),
                )
            })
            .collect();
        let (_, skipped) = outcomes
            .iter()
            .find(|(_, o)| o["status"] == "skipped")
            .cloned()
            .unwrap();
        let quoted = |v: &Value| v.to_string().replace('\'', "''");
        for (id, o) in &outcomes {
            if o["status"] == "succeeded" {
                store
                    .execute(
                        &format!(
                            "UPDATE pipeline_unit SET outcome = '{}', attempts = 0 WHERE id = {id}",
                            quoted(&skipped)
                        ),
                        &[],
                    )
                    .unwrap();
            }
        }
        let before = json!({"units": {"total": 2, "succeeded": 0, "failed": 0, "skipped": 2,
                                      "unreported": 0, "missing_input": 2},
                            "failures_by_cause": [], "derivatives": 0});
        store
            .execute(
                &format!(
                    "UPDATE pipeline_run SET summary = '{}' WHERE id = {run}",
                    quoted(&before)
                ),
                &[],
            )
            .unwrap();
        let nothing = "nothing made · 2 of 2 skipped: no FLAIR picked";
        let one = lab.json(&["pipeline", "runs", &run.to_string(), "--json"]);
        assert_eq!(one["made"]["line"], nothing, "{one}");
        assert_eq!(one["made"]["nothing"], true, "{one}");
        let all = lab.json(&["pipeline", "runs", "--json"]);
        let listed = all
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == run)
            .unwrap_or_else(|| panic!("{all}"));
        assert_eq!(listed["made"]["line"], nothing, "{listed}");
        assert_eq!(listed["made"]["nothing"], true, "{listed}");
        let text = lab.ok(&["pipeline", "runs", &run.to_string()], None);
        assert!(text.contains(&format!("done · {nothing}")), "{text}");
    });
}

/// 2026-10-12 (Nima: "if the selection does not fulfill or maybe some part
/// of it the pipeline should say that these sessions cannot be [run] unless
/// they have whatever"): the pre-flight names the sessions that cannot run,
/// one line a reason with the sessions under it, and says so plainly where
/// every one can; a run none of whose sessions could run is not ready, and
/// `nils run` and the jobs door refuse it before anything is made or
/// queued, saying why.
#[test]
fn a_run_none_of_whose_units_could_run_is_refused_and_says_why() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    on_both("pipelines-cannot", "nils_pipelines_cannot", |lab| {
        lab.add_descriptor("needs-flair", NEEDS_FLAIR);
        let flairs = flair_stacks(lab);
        save_but(lab, "t1s", &flairs);
        let over = [
            "run",
            "needs-flair",
            "--select",
            "selection:t1s@1",
            "--preflight",
        ];
        let pre = lab.json(&[&over[..], &["--json"]].concat());
        assert_eq!(
            pre["units"],
            json!({"total": 2, "ready": 0, "missing": 2}),
            "{pre}"
        );
        assert_eq!(pre["ready"], false, "{pre}");
        assert_eq!(pre["unit"], "session", "{pre}");
        assert_eq!(pre["cannot"].as_array().unwrap().len(), 1, "{pre}");
        assert_eq!(pre["cannot"][0]["why"], "no FLAIR picked", "{pre}");
        assert_eq!(pre["cannot"][0]["units"], 2, "{pre}");
        let named = pre["cannot"][0]["named"].as_array().unwrap();
        assert_eq!(named.len(), 2, "{pre}");
        assert!(
            named
                .iter()
                .all(|n| n.as_str().unwrap().starts_with("sub-")),
            "{pre}"
        );
        assert_eq!(
            pre["missing"][0]["lacks"],
            json!(["no FLAIR picked"]),
            "{pre}"
        );
        let blocker = "no session can run: 2 of 2 lack an input (no FLAIR picked)";
        assert!(
            pre["blockers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b == blocker),
            "{pre}"
        );
        let text = lab.ok(&over, None);
        assert!(
            text.contains("cannot run       2 sessions: no FLAIR picked"),
            "{text}"
        );
        assert!(text.contains(&format!("not ready: {blocker}")), "{text}");

        // the run is refused before anything is made
        let (good, _, err) = lab.run(&["run", "needs-flair", "--select", "selection:t1s@1"], None);
        assert!(!good, "{err}");
        assert!(
            err.contains(&format!("refused before it started: {blocker}")),
            "{err}"
        );
        assert!(err.contains("(failure: input)"), "{err}");
        assert_eq!(lab.count("SELECT COUNT(*) FROM pipeline_run"), 0);
        assert!(lab.podman_runs().is_empty(), "nothing ran");

        // and at the jobs door, with nothing queued
        let server = Server::start(lab);
        let runs_queued = "SELECT COUNT(*) FROM job WHERE kind = 'pipeline'";
        let jobs = lab.count(runs_queued);
        let (status, refused) = server.call(
            "POST",
            "/api/jobs",
            Some(json!({"command": ["run", "needs-flair", "--select", "selection:t1s@1"]})),
            OPERATOR,
        );
        assert_eq!(status, 409, "{refused}");
        assert!(
            refused["error"].as_str().unwrap().contains(blocker),
            "{refused}"
        );
        assert_eq!(refused["failure"]["kind"], "input", "{refused}");
        assert_eq!(refused["cannot"][0]["why"], "no FLAIR picked", "{refused}");
        assert_eq!(refused["units"]["total"], 2, "{refused}");
        assert_eq!(refused["unit"], "session", "{refused}");
        assert!(refused["requirements"].is_array(), "{refused}");
        assert_eq!(lab.count(runs_queued), jobs, "nothing queued");
        // the door's pre-flight, at detail plain naming no session
        let (status, flat) = server.call(
            "POST",
            "/api/pipelines/needs-flair/preflight",
            Some(json!({"select": "selection:t1s@1"})),
            PLAIN,
        );
        assert_eq!(status, 200, "{flat}");
        assert_eq!(flat["cannot"][0]["units"], 2, "{flat}");
        assert_eq!(flat["cannot"][0]["named"], json!([]), "{flat}");
        assert_eq!(
            flat["missing"][0]["lacks"],
            json!(["no FLAIR picked"]),
            "{flat}"
        );
        assert!(flat["missing"][0].get("unit").is_none(), "{flat}");
        drop(server);

        // a selection every session of which can run says so plainly
        let every = [
            "run",
            "needs-flair",
            "--select",
            "selection:every@1",
            "--preflight",
        ];
        let text = lab.ok(&every, None);
        assert!(
            text.contains("can run          every session: 2 sessions"),
            "{text}"
        );
        let pre = lab.json(&[&every[..], &["--json"]].concat());
        assert_eq!(pre["cannot"], json!([]), "{pre}");
        assert_eq!(pre["ready"], true, "{pre}");
    });
}

/// 2026-10-12, found on a laptop install: a run that stopped at its release for want of
/// a dependency, taken up again with Run again once the dependency was
/// there, ran with no session able to run and read as done. A run taken up
/// again is checked as a new run is: its pre-flight (`nils run --resume
/// --preflight`, `{resume}` at the door) says what it needs of this machine
/// and which of the sessions it still has to run cannot, and `nils run
/// --resume` and the jobs door refuse it, nothing claimed or queued, where
/// none of them could run or a check fails; once they can, the door takes
/// it up, and the job that stopped says which job took its run up again.
#[test]
fn a_run_taken_up_again_is_checked_as_a_new_run_is() {
    if !have("python3") || !have("dcm2niix") {
        eprintln!(
            "python3 or dcm2niix is not installed; the bids layout needs a converter, so this test is skipped"
        );
        return;
    }
    on_both("pipelines-again", "nils_pipelines_again", |lab| {
        lab.add_descriptor("needs-flair", NEEDS_FLAIR);
        let broken = broken_dcm2niix_path(lab);
        let (good, _, err) = lab.run_on(
            &broken,
            &["run", "needs-flair", "--select", "selection:every@1"],
            None,
        );
        assert!(!good, "the release stops: {err}");
        // as the run a laptop install's engine stopped on did, its release never
        // recorded: the release of its input is made again when it goes on
        assert!(
            lab.store()
                .execute(
                    "UPDATE pipeline_run SET input_release_id = NULL WHERE id = 1",
                    &[]
                )
                .unwrap()
                == 1
        );
        let run = lab.json(&["pipeline", "runs", "1", "--json"]);
        assert_eq!(run["status"], "failed", "{run}");
        assert!(run["input_release_id"].is_null(), "{run}");
        let first = run["job_id"].as_i64().unwrap();

        // its FLAIR picks withdrawn since: none of its sessions can run
        let withdraw = |on: bool| {
            let sql = if on {
                "UPDATE pick SET withdrawn_at = '2026-10-12T12:00:00Z', withdrawn_by = 'the test' \
                 WHERE role = 'flair' AND withdrawn_at IS NULL"
            } else {
                "UPDATE pick SET withdrawn_at = NULL, withdrawn_by = NULL WHERE withdrawn_by = 'the test'"
            };
            assert!(lab.store().execute(sql, &[]).unwrap() > 0, "{sql}");
        };
        withdraw(true);
        let pre = lab.json(&["run", "--resume", "1", "--preflight", "--json"]);
        assert_eq!(pre["resume"]["run"], 1, "{pre}");
        assert_eq!(pre["resume"]["kept"], 0, "{pre}");
        assert_eq!(pre["units"]["total"], 2, "{pre}");
        assert_eq!(pre["units"]["ready"], 0, "{pre}");
        assert_eq!(pre["ready"], false, "{pre}");
        assert_eq!(pre["cannot"][0]["why"], "no FLAIR picked", "{pre}");
        let blocker = "no session can run: 2 of 2 lack an input (no FLAIR picked)";
        assert!(pre["blockers"].to_string().contains(blocker), "{pre}");
        let text = lab.ok(&["run", "--resume", "1", "--preflight"], None);
        assert!(text.contains("taken up again   run 1 (failed)"), "{text}");
        assert!(
            text.contains("cannot run       2 sessions: no FLAIR picked"),
            "{text}"
        );
        let (good, _, err) = lab.run(&["run", "--resume", "1"], None);
        assert!(!good, "{err}");
        assert!(
            err.contains(&format!("refused before it started: {blocker}")),
            "{err}"
        );
        let kept = lab.json(&["pipeline", "runs", "1", "--json"]);
        assert_eq!(kept["status"], "failed", "nothing was claimed: {kept}");
        assert_eq!(kept["job_id"], first, "{kept}");
        assert_eq!(kept["resumes"].as_i64().unwrap_or(0), 0, "{kept}");

        let server = Server::start(lab);
        let (status, door) = server.call(
            "POST",
            "/api/pipelines/needs-flair/preflight",
            Some(json!({"resume": 1})),
            OPERATOR,
        );
        assert_eq!(status, 200, "{door}");
        assert_eq!(door["ready"], false, "{door}");
        assert_eq!(door["cannot"], pre["cannot"], "{door}");
        assert_eq!(door["resume"]["run"], 1, "{door}");
        let (status, _) = server.call(
            "POST",
            "/api/pipelines/needs-flair/preflight",
            Some(json!({"resume": 99})),
            OPERATOR,
        );
        assert_eq!(status, 404, "no such run");
        let (status, caps) = server.call("GET", "/api/capabilities", None, OPERATOR);
        assert_eq!(status, 200, "{caps}");
        assert_eq!(caps["pipelines"]["preflight"]["resume"], true, "{caps}");
        let runs_queued = "SELECT COUNT(*) FROM job WHERE kind = 'pipeline'";
        let jobs = lab.count(runs_queued);
        let (status, refused) = server.call(
            "POST",
            "/api/jobs",
            Some(json!({"command": ["run", "--resume", "1"]})),
            OPERATOR,
        );
        assert_eq!(status, 409, "{refused}");
        assert_eq!(refused["failure"]["kind"], "input", "{refused}");
        assert_eq!(refused["cannot"][0]["why"], "no FLAIR picked", "{refused}");
        assert_eq!(lab.count(runs_queued), jobs, "nothing queued");

        // its picks back, it can run, and its pre-flight says so
        withdraw(false);
        let (status, door) = server.call(
            "POST",
            "/api/pipelines/needs-flair/preflight",
            Some(json!({"resume": 1})),
            OPERATOR,
        );
        assert_eq!(status, 200, "{door}");
        assert_eq!(door["ready"], true, "{door}");
        assert_eq!(door["units"]["ready"], 2, "{door}");
        assert_eq!(door["cannot"], json!([]), "{door}");
        // without its converter it is refused for it, as a new run is
        // (in this shell beside the engine's worker, UX round 3: --here)
        let (good, _, err) = lab.run_on(
            &path_without_dcm2niix(lab),
            &["run", "--resume", "1", "--here"],
            None,
        );
        assert!(!good, "{err}");
        assert!(err.contains("refused before it started"), "{err}");
        assert!(err.contains("nils tools install dcm2niix"), "{err}");

        // taken up again at the door, and the job that stopped says which
        // job took its run up again
        let (status, queued) = server.call(
            "POST",
            "/api/jobs",
            Some(json!({"command": ["run", "--resume", "1"]})),
            OPERATOR,
        );
        assert_eq!(status, 202, "{queued}");
        let again = queued["job"].as_i64().unwrap();
        let done = job_over(&server, again);
        assert_eq!(done["state"], "done", "{done}");
        assert_eq!(done["made"]["line"], "2 of 2 made", "{done}");
        assert!(done["taken_up"].is_null(), "{done}");
        let (status, run) = server.call("GET", "/api/pipeline-runs/1", None, OPERATOR);
        assert_eq!(status, 200, "{run}");
        assert_eq!(run["status"], "done", "{run}");
        assert_eq!(run["job_id"], again, "{run}");
        assert_eq!(run["made"]["line"], "2 of 2 made", "{run}");
        let (status, old) = server.call("GET", &format!("/api/jobs/{first}"), None, OPERATOR);
        assert_eq!(status, 200, "{old}");
        assert_eq!(
            old["taken_up"],
            json!({"job": again, "state": "done", "run": 1}),
            "{old}"
        );
        let (status, all) = server.call("GET", "/api/jobs?all=1", None, OPERATOR);
        assert_eq!(status, 200, "{all}");
        let listed = all["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == first)
            .unwrap_or_else(|| panic!("{all}"));
        assert_eq!(listed["taken_up"]["job"], again, "{listed}");
        drop(server);
        let said = lab.ok(&["jobs", "show", &first.to_string()], None);
        assert!(
            said.contains(&format!("taken up    again as job {again} (done)")),
            "{said}"
        );
        // and a run that is done has nothing left to run, at the door too
        let server = Server::start(lab);
        let (status, done) = server.call(
            "POST",
            "/api/jobs",
            Some(json!({"command": ["run", "--resume", "1"]})),
            OPERATOR,
        );
        assert_eq!(status, 409, "{done}");
        assert!(
            done["error"]
                .as_str()
                .unwrap()
                .contains("nothing is left to run"),
            "{done}"
        );
        drop(server);
    });
}

/// Nima's ruling of 2026-10-12 on pipeline versions: a version that fixes
/// earlier ones says so (`x-nils.replaces`), and the catalog answers each
/// name's versions with how each stands: current, selectable, or replaced
/// by which and why. A replaced version is not offered for a new run: the
/// run, the pre-flight and the jobs door refuse it naming the version that
/// replaces it, and only `--replaced` at the keyboard runs it still. Its
/// old run is read and named as before. On SQLite and on Postgres.
#[test]
fn a_replaced_version_is_not_offered_for_a_new_run_and_its_old_run_still_reads() {
    if !have("python3") {
        eprintln!("python3 is not installed; the lab needs it, so this test is skipped");
        return;
    }
    on_both("pipelines-versions", "nils_pipelines_versions", |lab| {
        let image = format!("example.org/stack-echo@sha256:{}", "a".repeat(64));
        let v1 = stack_echo(&image);
        lab.add_descriptor("stack-echo-1", &v1);
        // a run of the first version, before any later one
        let old = lab.json(&[
            "run",
            "stack-echo",
            "--select",
            "selection:every@1",
            "--json",
        ]);
        assert_eq!(old["status"], "done", "{old}");
        assert_eq!(old["pipeline"], "stack-echo@1");
        let old_id = old["id"].as_i64().unwrap();

        // the second version fixes the first; the third changes what it
        // makes and replaces nothing, so the second stays selectable
        let v2 = v1.replace(
            "  analysis-level: stack\n",
            "  analysis-level: stack\n  replaces: {why: \"the first counted a stack's files twice\"}\n",
        );
        let added = lab.add_descriptor("stack-echo-2", &v2);
        assert_eq!(added["label"], "stack-echo@2", "{added}");
        assert_eq!(added["replaces"], json!(["stack-echo@1"]), "{added}");
        let v3 = v1.replace("tool-version: \"1\"", "tool-version: \"2\"");
        assert_eq!(
            lab.add_descriptor("stack-echo-3", &v3)["label"],
            "stack-echo@3"
        );

        let listed = lab.json(&["pipeline", "list", "--json"]);
        let entry = |label: &str| {
            listed["pipelines"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["label"] == label)
                .unwrap_or_else(|| panic!("{label}: {listed}"))
                .clone()
        };
        let (e1, e2, e3) = (
            entry("stack-echo@1"),
            entry("stack-echo@2"),
            entry("stack-echo@3"),
        );
        assert_eq!(e1["standing"], "replaced", "{e1}");
        assert_eq!(e1["replaced_by"], "stack-echo@2", "{e1}");
        assert_eq!(
            e1["replaced_why"],
            "the first counted a stack's files twice"
        );
        assert_eq!(e1["state"], "active", "replacing retires nothing");
        assert_eq!(e2["standing"], "selectable", "{e2}");
        assert_eq!(e3["standing"], "current", "{e3}");
        let name = listed["names"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == "stack-echo")
            .unwrap_or_else(|| panic!("{listed}"))
            .clone();
        assert_eq!(name["current"], e3["id"], "{name}");
        assert_eq!(
            name["offered"],
            json!([e3["id"], e2["id"]]),
            "newest first: {name}"
        );
        assert_eq!(name["versions"][2]["standing"], "replaced", "{name}");
        let text = lab.ok(&["pipeline", "list"], None);
        assert!(
            text.contains("stack-echo@1 is replaced by stack-echo@2: the first counted"),
            "{text}"
        );
        let shown = lab.ok(&["pipeline", "show", "stack-echo@1"], None);
        assert!(shown.contains("replaced by stack-echo@2"), "{shown}");

        // a new run of it is refused, naming what replaces it and what a
        // new run takes; a name alone runs the current version
        let (good, _, err) = lab.run(
            &["run", "stack-echo@1", "--select", "selection:every@1"],
            None,
        );
        assert!(!good);
        assert!(
            err.contains("stack-echo@1 is replaced by stack-echo@2")
                && err.contains("a new run takes stack-echo@3")
                && err.contains("--replaced"),
            "{err}"
        );
        let pre = lab.json(&[
            "run",
            "stack-echo@1",
            "--preflight",
            "--select",
            "selection:every@1",
            "--json",
        ]);
        assert!(
            pre["blockers"]
                .to_string()
                .contains("is replaced by stack-echo@2"),
            "{pre}"
        );
        let pre = lab.json(&[
            "run",
            "stack-echo@1",
            "--replaced",
            "--preflight",
            "--select",
            "selection:every@1",
            "--json",
        ]);
        assert!(!pre["blockers"].to_string().contains("replaced"), "{pre}");
        // asked for by name at the keyboard with --replaced, it runs still
        let again = lab.json(&[
            "run",
            "stack-echo@1",
            "--replaced",
            "--select",
            "selection:every@1",
            "--json",
        ]);
        assert_eq!(again["status"], "done", "{again}");
        assert_eq!(again["pipeline"], "stack-echo@1");
        let selectable = lab.json(&[
            "run",
            "stack-echo@2",
            "--select",
            "selection:every@1",
            "--json",
        ]);
        assert_eq!(selectable["pipeline"], "stack-echo@2", "{selectable}");

        // its old run reads and names it as before
        let read = lab.json(&["pipeline", "runs", &old_id.to_string(), "--json"]);
        assert_eq!(read["pipeline"], "stack-echo@1", "{read}");
        assert_eq!(read["derivatives"].as_array().unwrap().len(), 4, "{read}");

        // the doors: the catalog by name, the run read, the jobs door and
        // the pre-flight door refuse it, and --replaced is no door's word
        let server = Server::start(lab);
        let (status, cat) = server.call("GET", "/api/pipelines", None, OPERATOR);
        assert_eq!(status, 200, "{cat}");
        let names = cat["names"].as_array().unwrap();
        let echo = names.iter().find(|n| n["name"] == "stack-echo").unwrap();
        assert_eq!(echo["offered"], json!([e3["id"], e2["id"]]), "{echo}");
        let (status, one) = server.call(
            "GET",
            &format!("/api/pipelines/{}", e1["id"]),
            None,
            OPERATOR,
        );
        assert_eq!(status, 200, "{one}");
        assert_eq!(one["standing"], "replaced", "{one}");
        assert_eq!(one["current"], "stack-echo@3", "{one}");
        let (status, run) = server.call(
            "GET",
            &format!("/api/pipeline-runs/{old_id}"),
            None,
            OPERATOR,
        );
        assert_eq!(status, 200, "{run}");
        assert_eq!(run["pipeline"], "stack-echo@1", "{run}");
        let (status, refused) = server.call(
            "POST",
            "/api/jobs",
            Some(json!({"command": ["run", "stack-echo@1", "--select", "selection:every@1"]})),
            OPERATOR,
        );
        assert_eq!(status, 409, "{refused}");
        assert_eq!(
            refused["replaced"]["replaced_by"], "stack-echo@2",
            "{refused}"
        );
        assert_eq!(refused["replaced"]["current"], "stack-echo@3", "{refused}");
        assert!(
            refused["error"]
                .as_str()
                .unwrap_or_default()
                .contains("is replaced by stack-echo@2"),
            "{refused}"
        );
        let (status, doc) = server.call(
            "POST",
            "/api/jobs",
            Some(json!({"command": ["run", "stack-echo@1", "--replaced", "--select", "selection:every@1"]})),
            OPERATOR,
        );
        assert_eq!(status, 400, "{doc}");
        let (status, pre) = server.call(
            "POST",
            "/api/pipelines/stack-echo@1/preflight",
            Some(json!({"select": "selection:every@1"})),
            OPERATOR,
        );
        assert_eq!(status, 200, "{pre}");
        assert!(
            pre["blockers"]
                .to_string()
                .contains("is replaced by stack-echo@2"),
            "{pre}"
        );
        drop(server);
    });
}

/// Nima's ruling of 2026-10-12, at the starters: where a catalog holds an
/// older starter, the engine seeds the new one as the name's next version,
/// and the four whose new version fixes the old (recon-all's memory,
/// MRIQC's `--notrack`, SAMSEG's pallidum beside a FLAIR and segcsvd's
/// SynthSeg named, after their FLAIR alignment check) replace it, while N4's, whose spline distance and bias field change what
/// it makes, leaves it selectable.
#[test]
fn the_starters_that_fix_their_older_versions_replace_them_and_n4_leaves_its_own() {
    if !have("python3") {
        eprintln!("python3 is not installed; the lab needs it, so this test is skipped");
        return;
    }
    let lab = Lab::new("pipelines-starter-versions");
    let fixes = ["freesurfer-recon-all", "mriqc", "samseg-lesions", "segcsvd"];
    // an older starter of each: today's without what it replaces, and
    // marked so N4's differs too
    for name in fixes.iter().chain(&["n4-bias-correction"]) {
        let text =
            std::fs::read_to_string(repo().join(format!("pipelines/{name}/nils.job.yml"))).unwrap();
        let mut old: Vec<&str> = Vec::new();
        let mut skipping = false;
        for line in text.lines() {
            if line == "  replaces:" {
                skipping = true;
                continue;
            }
            if skipping && line.starts_with("    ") {
                continue;
            }
            skipping = false;
            old.push(line);
        }
        let old = old.join("\n").replace(
            "  contract: 1\n",
            "  contract: 1\n  note: an older starter\n",
        );
        assert_eq!(lab.add_descriptor(name, &old)["label"], format!("{name}@1"));
    }
    lab.store()
        .batch("UPDATE pipeline SET origin = 'starter'")
        .unwrap();
    let seeded = lab.json(&["pipeline", "starter", "--seed", "--json"]);
    let added: Vec<&str> = seeded["added"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["label"].as_str())
        .collect();
    for name in fixes.iter().chain(&["n4-bias-correction"]) {
        assert!(added.contains(&format!("{name}@2").as_str()), "{seeded}");
    }
    let listed = lab.json(&["pipeline", "list", "--json"]);
    let standing = |label: &str| {
        listed["pipelines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["label"] == label)
            .unwrap_or_else(|| panic!("{label}: {listed}"))["standing"]
            .clone()
    };
    for name in fixes {
        assert_eq!(standing(&format!("{name}@1")), "replaced", "{name}");
        assert_eq!(standing(&format!("{name}@2")), "current", "{name}");
    }
    // and why, in the newest starter's words: SAMSEG's pallidum and the
    // SynthSeg segcsvd read (record 57 P11)
    let why = |label: &str| {
        listed["pipelines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["label"] == label)
            .unwrap()["replaced_why"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    assert!(why("samseg-lesions@1").contains("pallidum"), "{listed}");
    assert!(why("segcsvd@1").contains("SynthSeg"), "{listed}");
    // N4 replaces its earlier version since the mask input and the levels knob (record 57 P11)
    assert_eq!(standing("n4-bias-correction@1"), "replaced");
    assert_eq!(standing("n4-bias-correction@2"), "current");
    assert_eq!(standing("synthstrip@1"), "current");
    let (good, _, err) = lab.run(
        &["run", "samseg-lesions@1", "--select", "selection:every@1"],
        None,
    );
    assert!(
        !good && err.contains("is replaced by samseg-lesions@2"),
        "{err}"
    );
}

/// Record 55 H2, round 5 (A23): the logs at the doors. A job's log is what
/// its verb printed, written by the worker beside the registry and read in
/// slices, by whoever may run its verb at detail quasi; a run's units ran
/// together keep one log, which each unit answers as shared, and units that
/// ran apart keep one each, read at pipelines:see and detail quasi. A unit
/// holding a stack of a sample sealed now is read only with sealed:see,
/// audited, and a shared log with such a unit in it the same.
#[test]
fn the_logs_of_a_job_a_run_and_its_units_are_read_at_their_doors() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-logs");
    lab.add_descriptor(
        "stack-echo",
        &stack_echo(&format!("example.org/stack-echo@sha256:{}", "a".repeat(64))),
    );
    lab.add_descriptor("slow", &stack_slow("slow", "{cores: 1, memory-gb: 1}", ""));
    let server = Server::start(&lab);
    let (_, caps) = server.call("GET", "/api/capabilities", None, OPERATOR);
    for door in [
        "GET /api/jobs/{id}/log",
        "GET /api/pipeline-runs/{id}/log",
        "GET /api/pipeline-runs/{id}/units/{unit}/log",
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
                .any(|p| p["door"] == door && p["detail"] == "quasi"),
            "{door} at quasi"
        );
    }
    let wait = |job: i64| {
        for _ in 0..600 {
            let (_, j) = server.call("GET", &format!("/api/jobs/{job}"), None, OPERATOR);
            if matches!(j["state"].as_str(), Some("done" | "failed" | "cancelled")) {
                return j;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("job {job} did not end");
    };
    let queue = |command: Value| {
        let (status, doc) = server.call(
            "POST",
            "/api/jobs",
            Some(json!({ "command": command })),
            OPERATOR,
        );
        assert_eq!(status, 202, "{doc}");
        doc["job"].as_i64().unwrap()
    };
    let together = queue(json!([
        "run",
        "stack-echo",
        "--select",
        "selection:every@1"
    ]));
    assert_eq!(wait(together)["state"], "done");
    let apart = queue(json!([
        "run",
        "slow",
        "--select",
        "selection:every@1",
        "--param",
        "sleep=0"
    ]));
    assert_eq!(wait(apart)["state"], "done");

    // the job's log: what the verb printed, read whole by pages that end
    // after a line, and the end of it by default
    let file = lab
        .home
        .path()
        .join("logs/jobs")
        .join(format!("{together}.log"));
    let kept = std::fs::read_to_string(&file).expect("the worker wrote the job's log");
    assert!(!kept.is_empty(), "the run said something");
    let door = format!("/api/jobs/{together}/log");
    let (status, tail) = server.call("GET", &door, None, OPERATOR);
    assert_eq!(status, 200, "{tail}");
    assert_eq!(tail["job"], together);
    assert_eq!(tail["state"], "done");
    assert_eq!(tail["over"], true);
    assert_eq!(tail["size"], kept.len());
    assert_eq!(tail["to"], kept.len());
    assert!(kept.ends_with(tail["text"].as_str().unwrap()), "{tail}");
    let mut read = String::new();
    let mut from = 0;
    loop {
        let (status, page) = server.call(
            "GET",
            &format!("{door}?from={from}&limit=40"),
            None,
            OPERATOR,
        );
        assert_eq!(status, 200, "{page}");
        assert_eq!(page["from"], from);
        assert_eq!(page["earlier"], from > 0);
        read.push_str(page["text"].as_str().unwrap());
        let to = page["to"].as_u64().unwrap();
        if to == kept.len() as u64 {
            break;
        }
        assert!(to > from, "a page moves on: {page}");
        from = to;
    }
    assert_eq!(read, kept, "the pages put together are the log");
    // whoever may run the verb, at quasi: a run's verb is pipelines:work
    let (status, _) = server.call("GET", &door, None, PLAIN);
    assert_eq!(status, 403, "pipelines:work at plain detail");
    let (status, _) = server.call("GET", &door, None, READER);
    assert_eq!(status, 403);
    let (status, doc) = server.call("GET", &format!("{door}?from=start"), None, OPERATOR);
    assert_eq!(status, 400, "{doc}");
    let (status, _) = server.call("GET", "/api/jobs/99999/log", None, OPERATOR);
    assert_eq!(status, 404);
    // a job that kept no log says why
    std::fs::remove_file(&file).unwrap();
    let (status, doc) = server.call("GET", &door, None, OPERATOR);
    assert_eq!(status, 404, "{doc}");
    assert!(
        doc["error"].as_str().unwrap().contains("kept no log"),
        "{doc}"
    );

    // the runs: one together, one apart
    let (_, runs) = server.call("GET", "/api/pipeline-runs", None, OPERATOR);
    let run_of = |job: i64| {
        runs["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["job_id"] == job)
            .unwrap_or_else(|| panic!("{runs}"))["id"]
            .as_i64()
            .unwrap()
    };
    let (run_t, run_a) = (run_of(together), run_of(apart));
    let units_of = |run: i64| -> Vec<String> {
        let (_, r) = server.call("GET", &format!("/api/pipeline-runs/{run}"), None, OPERATOR);
        r["units_run"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["unit"].as_str().unwrap().to_string())
            .collect()
    };
    let (units_t, units_a) = (units_of(run_t), units_of(run_a));
    assert_eq!(units_t.len(), 4, "{units_t:?}");
    assert_eq!(units_a.len(), 4, "{units_a:?}");

    let (status, whole) = server.call(
        "GET",
        &format!("/api/pipeline-runs/{run_t}/log"),
        None,
        OPERATOR,
    );
    assert_eq!(status, 200, "{whole}");
    assert_eq!(whole["run"], run_t);
    assert_eq!(whole["shared"], false);
    assert_eq!(whole["over"], true);
    let (status, unit) = server.call(
        "GET",
        &format!("/api/pipeline-runs/{run_t}/units/{}/log", units_t[0]),
        None,
        OPERATOR,
    );
    assert_eq!(status, 200, "{unit}");
    assert_eq!(
        unit["shared"], true,
        "units that ran together share the run's log"
    );
    assert_eq!(unit["unit"], units_t[0].as_str());
    assert_eq!(unit["text"], whole["text"]);
    let (status, doc) = server.call(
        "GET",
        &format!("/api/pipeline-runs/{run_a}/log"),
        None,
        OPERATOR,
    );
    assert_eq!(status, 404, "{doc}");
    assert!(
        doc["error"].as_str().unwrap().contains("ran apart"),
        "{doc}"
    );
    for u in &units_a {
        let (status, doc) = server.call(
            "GET",
            &format!("/api/pipeline-runs/{run_a}/units/{u}/log"),
            None,
            OPERATOR,
        );
        assert_eq!(status, 200, "{doc}");
        assert_eq!(doc["shared"], false);
        let on_disk = std::fs::read_to_string(
            lab.work
                .path()
                .join(format!("runs/{run_a}/units/{u}/log.txt")),
        )
        .unwrap();
        assert_eq!(doc["size"], on_disk.len(), "{doc}");
    }
    for (path, want) in [
        (format!("/api/pipeline-runs/{run_a}/units/nobody/log"), 404),
        (
            format!("/api/pipeline-runs/{run_a}/units/..%2F..%2Fx/log"),
            404,
        ),
        ("/api/pipeline-runs/99999/log".to_string(), 404),
        (
            format!("/api/pipeline-runs/{run_a}/units/{}/log", units_a[0]),
            403,
        ),
    ] {
        let token = if want == 403 { PLAIN } else { OPERATOR };
        let (status, doc) = server.call("GET", &path, None, token);
        assert_eq!(status, want, "{path}: {doc}");
    }

    // a sealed stack's unit: refused but with sealed:see, which is audited;
    // the shared log of the run that held it, the same
    let mut store = lab.store();
    let stack_t = store.qualified("stack");
    let stacks: Vec<i64> = store
        .query(&format!("SELECT id FROM {stack_t} ORDER BY id"), &[])
        .unwrap()
        .iter()
        .map(|r| r.int(0).unwrap())
        .collect();
    seal(&lab, "cert_logs", &stacks[..1]);
    let refused: Vec<&String> = units_a
        .iter()
        .filter(|u| {
            let (status, _) = server.call(
                "GET",
                &format!("/api/pipeline-runs/{run_a}/units/{u}/log"),
                None,
                OPERATOR,
            );
            status == 403
        })
        .collect();
    assert_eq!(
        refused.len(),
        1,
        "the sealed stack's unit alone: {refused:?}"
    );
    let (status, _) = server.call(
        "GET",
        &format!("/api/pipeline-runs/{run_a}/units/{}/log", refused[0]),
        None,
        CERT,
    );
    assert_eq!(status, 200);
    let (status, _) = server.call(
        "GET",
        &format!("/api/pipeline-runs/{run_t}/log"),
        None,
        OPERATOR,
    );
    assert_eq!(status, 403, "a shared log holds the sealed unit's words");
    let (status, _) = server.call(
        "GET",
        &format!("/api/pipeline-runs/{run_t}/log"),
        None,
        CERT,
    );
    assert_eq!(status, 200);
    let doors: Vec<String> = lab
        .store()
        .query(
            "SELECT scope FROM audit WHERE action = 'sealed.read' ORDER BY id",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| {
            let scope: Value = serde_json::from_str(r.text(0).unwrap()).unwrap();
            scope["door"].as_str().unwrap_or_default().to_string()
        })
        .collect();
    assert_eq!(
        doors,
        [
            "GET /api/pipeline-runs/{id}/units/{unit}/log",
            "GET /api/pipeline-runs/{id}/log"
        ],
        "each sealed read audited"
    );
}

/// Record 55 H2 (no command line inside a desk flow): a pipeline added at
/// its door as `nils pipeline add` adds it, the lane read and set, and a
/// secret kept as a file of the engine's own, set and forgotten, each under
/// its grant. On SQLite and on Postgres.
#[test]
fn the_setup_doors_add_a_pipeline_set_the_lane_and_keep_a_secret() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both("pipelines-setup-doors", "pipelines_setup_doors", |lab| {
        let server = Server::start(lab);
        let pinned = stack_slow(
            "slow",
            "{cores: 1, memory-gb: 1}",
            "  secrets:\n    - id: freesurfer_license\n      env: FS_LICENSE\n",
        );
        let body = json!({ "descriptor": pinned });
        // adding brings an image onto the site: an admin's alone
        for token in [READER, PLAIN, OPERATOR] {
            let (status, v) = server.call("POST", "/api/pipelines", Some(body.clone()), token);
            assert_eq!(status, 403, "{v}");
        }
        // an image named by a tag is refused in words
        let tagged = json!({ "descriptor": stack_echo("ghcr.io/example/tagged:v1") });
        let (status, v) = server.call("POST", "/api/pipelines", Some(tagged), ADMIN);
        assert_eq!(status, 400, "{v}");
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains("not pinned by its registry manifest digest"),
            "{v}"
        );
        let (status, v) = server.call("POST", "/api/pipelines", Some(json!({})), ADMIN);
        assert_eq!(status, 400, "{v}");
        let (status, added) = server.call("POST", "/api/pipelines", Some(body.clone()), ADMIN);
        assert_eq!(status, 201, "{added}");
        assert_eq!(added["label"], "slow@1", "{added}");
        assert_eq!(added["added"], true);
        assert_eq!(added["replaces"], json!([]));
        // the same descriptor again is the version it is, and no new row
        let (status, again) = server.call("POST", "/api/pipelines", Some(body), ADMIN);
        assert_eq!(status, 200, "{again}");
        assert_eq!(again["id"], added["id"]);
        assert_eq!(again["added"], false);
        let n = lab
            .store()
            .query("SELECT scope FROM audit WHERE action = 'pipeline.add'", &[])
            .unwrap()
            .iter()
            .filter(|r| {
                serde_json::from_str::<Value>(r.text(0).unwrap()).unwrap()["name"] == "slow"
            })
            .count();
        assert_eq!(n, 1);
        let (status, listed) = server.call("GET", "/api/pipelines", None, PLAIN);
        assert_eq!(status, 200);
        assert!(
            listed["pipelines"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["label"] == "slow@1"),
            "{listed}"
        );

        // the lane: read on the Pipelines page, set by an admin
        let (status, lane) = server.call("GET", "/api/pipelines/lane", None, PLAIN);
        assert_eq!(status, 200, "{lane}");
        assert!(lane["cores"].as_u64().is_some(), "{lane}");
        assert_eq!(lane["places"]["output"], "scratch", "{lane}");
        let (status, _) = server.call("GET", "/api/pipelines/lane", None, READER);
        assert_eq!(status, 403);
        let change = json!({"cores": 2, "memory_gb": 3, "gpu_card": "none"});
        let (status, _) = server.call("PUT", "/api/pipelines/lane", Some(change.clone()), PLAIN);
        assert_eq!(status, 403);
        let (status, lane) = server.call("PUT", "/api/pipelines/lane", Some(change), ADMIN);
        assert_eq!(status, 200, "{lane}");
        assert_eq!(lane["set"], json!({"cores": 2, "memory_gb": 3}), "{lane}");
        assert!(lane["gpu_card"].is_null(), "{lane}");
        for bad in [
            json!({"output_place": "nowhere"}),
            json!({"cores": 0}),
            json!({"gpu_card": "first"}),
            json!({"lanes": 1}),
        ] {
            let (status, v) = server.call("PUT", "/api/pipelines/lane", Some(bad.clone()), ADMIN);
            assert_eq!(status, 400, "{bad}: {v}");
        }
        let (_, lane) = server.call("GET", "/api/pipelines/lane", None, PLAIN);
        assert_eq!(lane["set"], json!({"cores": 2, "memory_gb": 3}), "{lane}");

        // the secrets: what the pipelines declare, never a byte of them
        let (status, secrets) = server.call("GET", "/api/pipelines/secrets", None, PLAIN);
        assert_eq!(status, 200, "{secrets}");
        let licence_row = |v: &Value| {
            v["secrets"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["id"] == "freesurfer_license")
                .cloned()
                .unwrap_or_else(|| panic!("no freesurfer_license in {v}"))
        };
        let row = licence_row(&secrets);
        assert!(
            row["declared_by"]
                .as_array()
                .unwrap()
                .contains(&json!("slow@1")),
            "{row}"
        );
        assert_eq!(row["optional"], false, "{row}");
        assert_eq!(row["set"], false, "{row}");
        assert_eq!(row["readable"], false, "{row}");
        const LICENCE: &str = "NILS-PLANTED-LICENCE-4e1d\nline two\n";
        let put = json!({ "content": LICENCE });
        let path = "/api/pipelines/secrets/freesurfer_license";
        let (status, _) = server.call("PUT", path, Some(put.clone()), PLAIN);
        assert_eq!(status, 403);
        let (status, v) = server.call(
            "PUT",
            "/api/pipelines/secrets/Bad-Id",
            Some(put.clone()),
            ADMIN,
        );
        assert_eq!(status, 400, "{v}");
        let (status, v) = server.call("PUT", path, Some(json!({"content": "  "})), ADMIN);
        assert_eq!(status, 400, "{v}");
        let (status, one) = server.call("PUT", path, Some(put), ADMIN);
        assert_eq!(status, 200, "{one}");
        assert_eq!(one["set"], true, "{one}");
        assert_eq!(one["readable"], true, "{one}");
        assert!(!one.to_string().contains("PLANTED"), "{one}");
        let file = lab.home.path().join("secrets/freesurfer_license");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), LICENCE);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let dir = std::fs::metadata(file.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir, 0o700);
        }
        let (_, secrets) = server.call("GET", "/api/pipelines/secrets", None, PLAIN);
        assert!(!secrets.to_string().contains("PLANTED"), "{secrets}");
        assert!(!secrets.to_string().contains("secrets/"), "{secrets}");
        // the command line sees the same secret set
        let listed = lab.json(&["pipeline", "secret", "list", "--json"]);
        assert_eq!(
            listed,
            json!([{"id": "freesurfer_license", "readable": true}])
        );
        // nothing of it in the audit
        let rows = lab
            .store()
            .query(
                "SELECT scope FROM audit WHERE action = 'pipeline.runtime'",
                &[],
            )
            .unwrap();
        assert!(!rows.is_empty());
        for r in &rows {
            assert!(!r.text(0).unwrap_or_default().contains("PLANTED"));
        }
        let (status, _) = server.call("DELETE", path, None, PLAIN);
        assert_eq!(status, 403);
        let (status, one) = server.call("DELETE", path, None, ADMIN);
        assert_eq!(status, 200, "{one}");
        assert_eq!(one["set"], false, "{one}");
        assert!(!file.exists());
        drop(server);
    });
}

/// Record 55 H2: the session schemes kept at their door, from the release
/// form, as `nils session scheme add` keeps them, never replaced there. On
/// SQLite and on Postgres.
#[test]
fn a_session_scheme_is_kept_at_its_door_and_never_replaced_there() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both("session-scheme-doors", "session_scheme_doors", |lab| {
        let server = Server::start(lab);
        // a reader holds no release:see
        let (status, _) = server.call("GET", "/api/session-schemes", None, READER);
        assert_eq!(status, 403);
        let (status, v) = server.call("GET", "/api/session-schemes", None, OPERATOR);
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["schemes"], json!([]), "{v}");
        assert_eq!(v["default"]["naming"], "date", "{v}");
        let yearly = json!({
            "name": "yearly",
            "scheme": {"window_days": 30, "naming": {"months": {"cadence": [0, 12, 24], "tolerance": 2.0}}},
            "note": "the cohort's yearly visits",
        });
        // keeping one is release:work
        let (status, _) = server.call("POST", "/api/session-schemes", Some(yearly.clone()), PLAIN);
        assert_eq!(status, 403);
        let (status, kept) = server.call(
            "POST",
            "/api/session-schemes",
            Some(yearly.clone()),
            OPERATOR,
        );
        assert_eq!(status, 201, "{kept}");
        assert_eq!(kept["name"], "yearly");
        assert_eq!(kept["scheme"]["window_days"], 30, "{kept}");
        assert_eq!(kept["note"], "the cohort's yearly visits");
        assert!(kept["digest"].as_str().is_some(), "{kept}");
        // the same name again is refused, never replaced
        let (status, v) = server.call("POST", "/api/session-schemes", Some(yearly), OPERATOR);
        assert_eq!(status, 409, "{v}");
        // a scheme's own error, in its words
        let (status, v) = server.call(
            "POST",
            "/api/session-schemes",
            Some(json!({"name": "onset", "scheme": {"anchor": "event"}})),
            OPERATOR,
        );
        assert_eq!(status, 400, "{v}");
        assert!(
            v["error"].as_str().unwrap().contains("session.event"),
            "{v}"
        );
        for bad in [
            json!({"name": "a b", "scheme": {}}),
            json!({"name": "", "scheme": {}}),
            json!({"name": "x", "scheme": {"window": 3}}),
            json!({"name": "x", "scheme": 3}),
        ] {
            let (status, v) =
                server.call("POST", "/api/session-schemes", Some(bad.clone()), OPERATOR);
            assert_eq!(status, 400, "{bad}: {v}");
        }
        // the text of a scheme file, as the command line reads it
        let (status, kept) = server.call(
            "POST",
            "/api/session-schemes",
            Some(json!({"name": "visits", "scheme": "session:\n  naming: ordinal\n"})),
            OPERATOR,
        );
        assert_eq!(status, 201, "{kept}");
        assert_eq!(kept["scheme"]["naming"], "ordinal", "{kept}");
        let (_, v) = server.call("GET", "/api/session-schemes", None, OPERATOR);
        let names: Vec<&str> = v["schemes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["visits", "yearly"], "{v}");
        // the command line keeps the same rows
        let shown = lab.ok(&["session", "scheme", "show", "yearly", "--json"], None);
        assert!(shown.contains("\"window_days\": 30"), "{shown}");
        let n = lab
            .store()
            .query(
                "SELECT COUNT(*) FROM audit WHERE action = 'session.scheme'",
                &[],
            )
            .unwrap()[0]
            .int(0)
            .unwrap();
        assert_eq!(n, 2);
        drop(server);
    });
}

/// Gate T31, step 15.8: the runtime pipelines run under and the starter
/// catalog's seeding read on the Pipelines page and changed by an admin at
/// their doors, as `nils pipeline runtime` and `nils pipeline starter`
/// change them, each change audited under the caller; a bad word is refused
/// before anything is written.
#[test]
fn the_runtime_and_the_starters_are_set_at_their_doors_by_an_admin() {
    if !have("python3") {
        eprintln!("python3 is not installed; the lab needs it, so this test is skipped");
        return;
    }
    let lab = Lab::new("pipelines-runtime-doors");
    // the engine seeds nothing at its start, so the door's seeding is seen
    lab.json(&["pipeline", "starter", "--off", "--json"]);
    let server = Server::start(&lab);

    // the runtime: read with pipelines:see, set by an admin
    let (status, rt) = server.call("GET", "/api/pipelines/runtime", None, PLAIN);
    assert_eq!(status, 200, "{rt}");
    assert!(
        rt["choices"].as_array().unwrap().contains(&json!("off")),
        "{rt}"
    );
    assert!(rt["capability"].is_object(), "{rt}");
    let (status, _) = server.call("GET", "/api/pipelines/runtime", None, READER);
    assert_eq!(status, 403);
    let off = json!({"choice": "off"});
    let (status, _) = server.call("PUT", "/api/pipelines/runtime", Some(off.clone()), PLAIN);
    assert_eq!(status, 403, "pipelines:work is not an admin's");
    for bad in [
        json!({}),
        json!({"choice": "kubernetes"}),
        json!({"choice": "off", "apptainer_image": "zip"}),
        json!({"choice": 3}),
    ] {
        let (status, v) = server.call("PUT", "/api/pipelines/runtime", Some(bad.clone()), ADMIN);
        assert_eq!(status, 400, "{bad}: {v}");
    }
    // the refused one with a good choice wrote nothing
    assert_ne!(
        lab.json(&["pipeline", "runtime", "--json"])["choice"],
        "off"
    );
    let (status, set) = server.call("PUT", "/api/pipelines/runtime", Some(off), ADMIN);
    assert_eq!(status, 200, "{set}");
    assert_eq!(set["choice"], "off", "{set}");
    let (status, set) = server.call(
        "PUT",
        "/api/pipelines/runtime",
        Some(json!({"apptainer_image": "sandbox"})),
        ADMIN,
    );
    assert_eq!(status, 200, "{set}");
    assert_eq!(set["apptainer_image"], "sandbox", "{set}");
    assert_eq!(set["choice"], "off", "the other field is kept: {set}");

    // the starters: read with pipelines:see, seeding set and run by an admin
    let (status, st) = server.call("GET", "/api/pipelines/starters", None, PLAIN);
    assert_eq!(status, 200, "{st}");
    assert_eq!(st["seeding"], "off", "{st}");
    assert_eq!(st["starters"].as_array().unwrap().len(), 9, "{st}");
    assert!(
        st["starters"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["state"] == "absent"),
        "{st}"
    );
    let (status, _) = server.call("POST", "/api/pipelines/starters/seed", None, PLAIN);
    assert_eq!(status, 403);
    let (status, v) = server.call(
        "PUT",
        "/api/pipelines/starters",
        Some(json!({"seeding": "maybe"})),
        ADMIN,
    );
    assert_eq!(status, 400, "{v}");
    let (status, on) = server.call(
        "PUT",
        "/api/pipelines/starters",
        Some(json!({"seeding": "on"})),
        ADMIN,
    );
    assert_eq!(status, 200, "{on}");
    assert_eq!(on["seeding"], "on", "{on}");
    let (status, seeded) = server.call("POST", "/api/pipelines/starters/seed", None, ADMIN);
    assert_eq!(status, 200, "{seeded}");
    assert_eq!(seeded["added"].as_array().unwrap().len(), 9, "{seeded}");
    let (status, again) = server.call("POST", "/api/pipelines/starters/seed", None, ADMIN);
    assert_eq!(status, 200, "{again}");
    assert!(again["added"].as_array().unwrap().is_empty(), "{again}");
    drop(server);

    // the command line reads what the doors set
    let rt = lab.json(&["pipeline", "runtime", "--json"]);
    assert_eq!(rt["enabled"], false, "{rt}");
    let st = lab.json(&["pipeline", "starter", "--json"]);
    assert_eq!(st["seeding"], "on", "{st}");
    // each change under the admin who made it
    let rows: Vec<(String, Value)> = lab
        .store()
        .query(
            "SELECT principal, scope FROM audit WHERE action = 'pipeline.runtime' ORDER BY id",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| {
            (
                r.text(0).unwrap().to_string(),
                serde_json::from_str(r.text(1).unwrap()).unwrap(),
            )
        })
        .collect();
    let by_admin: Vec<&Value> = rows
        .iter()
        .filter(|(p, _)| p == "ada@lab")
        .map(|(_, s)| s)
        .collect();
    assert_eq!(
        by_admin,
        [
            &json!({"choice": "off"}),
            &json!({"apptainer_image": "sandbox"}),
            &json!({"starter": "on"})
        ],
        "{rows:?}"
    );
}

/// Record 57 P1 to P4 (Wave 7b A1): a stacks pipeline with a pack beside
/// it. Every unit reports a `files` metric; `tag` is a knob the pack's
/// rules set from the stack's base, so a run over a T1w and a FLAIR holds
/// two comparability keys; `mode` stays the person's.
fn pack_echo(image: &str) -> String {
    format!(
        r#"# SPDX-License-Identifier: AGPL-3.0-only
name: pack-echo
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "{image}"
inputs:
  - id: mode
    name: What to do
    type: String
    value-key: "[MODE]"
    default-value: all
    value-choices: [all, silent]
  - id: tag
    name: A tag the pack chooses
    type: String
    value-key: "[TAG]"
    default-value: a
    value-choices: [a, b]
command-line: |
  python3 -c '
  import json, os, sys
  m = json.load(open(sys.argv[1])); out = sys.argv[2]; mode = sys.argv[4]
  units = []
  for s in m["stacks"]:
      u = s["unit"]; d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
      open(os.path.join(d, "out.txt"), "w").write("stack %d holds %d files, tag %s\n" % (s["stack_id"], len(s["files"]), sys.argv[5]))
      units.append({{"unit_id": u, "status": "succeeded", "derivatives": [u + "/out.txt"], "metrics": {{"files": len(s["files"])}}}})
  if mode != "silent":
      json.dump({{"schema_version": "1", "units": units}}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation] [Inputs] [MODE] [TAG]
x-nils:
  analysis-level: stack
  input: {{layout: stacks}}
  units: apart
  outputs:
    - id: echo
      kind: output
      path-template: "stack-{{stack}}/out.txt"
      media-type: text/plain
  needs: {{gpu: none}}
"#
    )
}

/// The pack of [`pack_echo`], pinned to `digest`, with the hard need on
/// the stack given.
fn pack_echo_pack(digest: &str, hard: &str) -> String {
    format!(
        r#"nils_pack: 1
pipeline: {{name: pack-echo, descriptor_sha256: "{digest}", version: "0.1"}}
goals: {{goal: [fast, standard, research], strict: ["on", "off"]}}
needs:
  stack:
    hard:
      - {{when: "{hard}", words: "the stack does not meet the need", source: policy}}
    soft:
      - {{when: "field_strength_t >= 1.5", words: "the field strength is below 1.5 T", source: policy}}
  host:
    soft: [{{when: "host.memory_gb >= 1", words: "the host has less than 1 GB", source: policy}}]
knobs:
  mode: {{comparability: none, set_by: person}}
  tag: {{comparability: breaks, set_by: rule}}
rules:
  - {{id: tag-by-base, when: "stack.base == 'T1w'", set: {{tag: a}}, why: "a T1w is tagged a", source: policy}}
  - {{id: tag-other, when: "stack.base != 'T1w'", set: {{tag: b}}, why: "anything else is tagged b", source: policy}}
checks:
  - {{metric: files, op: ">=", value: 20, action: flag, source: policy, words: "fewer files than a whole stack"}}
  - {{metric: files, op: "<=", action: flag, cohort: true, min_sessions: 30, source: policy}}
"#
    )
}

impl Lab {
    /// Add a descriptor with a pack beside it, from a folder, as `nils
    /// pipeline add <folder>` adds the pair.
    fn add_pair(&self, name: &str, descriptor: &str, pack: &str) -> Value {
        let dir = self.work.path().join(format!("pair-{name}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("nils.job.yml"), descriptor).unwrap();
        std::fs::write(dir.join("nils-pack.yaml"), pack).unwrap();
        self.json(&["pipeline", "add", dir.to_str().unwrap(), "--json"])
    }
}

#[test]
fn g1_g2_a_pack_judges_every_unit_at_the_pre_flight_and_at_the_run() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-pack-judge");
    let image = format!("example.org/pack-echo@sha256:{}", "c".repeat(64));
    let descriptor = pack_echo(&image);
    let digest = nils_pipeline::descriptor::parse(&descriptor)
        .unwrap()
        .digest();

    // G1 at the catalog: a pack with an unknown fact is refused with the
    // loader's words, and nothing is added
    let dir = lab.work.path().join("pair-bad");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("nils.job.yml"), &descriptor).unwrap();
    std::fs::write(
        dir.join("nils-pack.yaml"),
        pack_echo_pack(&digest, "colour == 'red'"),
    )
    .unwrap();
    let (good, _, err) = lab.run(&["pipeline", "add", dir.to_str().unwrap(), "--json"], None);
    assert!(!good, "a pack with an unknown fact was added");
    assert!(err.contains("unknown fact"), "{err}");
    let (good, out, err) = lab.run(&["pipeline", "validate", dir.to_str().unwrap()], None);
    assert!(!good && err.contains("unknown fact"), "{out}{err}");
    assert_eq!(
        lab.json(&["pipeline", "list", "--json"])["pipelines"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // the pair is added; the same pair again is the version it is; the
    // catalog says the pack and the digests
    let v = lab.add_pair(
        "one",
        &descriptor,
        &pack_echo_pack(&digest, "dimension == '3D'"),
    );
    assert_eq!(v["added"], true, "{v}");
    assert_eq!(v["version"], 1, "{v}");
    assert_eq!(v["pack"]["nils_pack"], 1, "{v}");
    assert!(
        v["pack_digest"].as_str().unwrap().starts_with("sha256:"),
        "{v}"
    );
    assert!(
        v["version_digest"].as_str().unwrap().starts_with("sha256:"),
        "{v}"
    );
    let again = lab.add_pair(
        "one",
        &descriptor,
        &pack_echo_pack(&digest, "dimension == '3D'"),
    );
    assert_eq!(again["added"], false, "{again}");
    assert_eq!(again["id"], v["id"]);
    // nils pipeline validate says the digest the pack must pin
    let dir = lab.work.path().join("pair-one");
    let checked = lab.json(&["pipeline", "validate", dir.to_str().unwrap(), "--json"]);
    assert_eq!(checked["descriptor_digest"], digest, "{checked}");
    assert_eq!(checked["pack"]["rules"], 2, "{checked}");
    assert_eq!(checked["version_digest"], v["version_digest"], "{checked}");

    // the pre-flight judges both units: ready, the tag chosen by a rule
    // from the stack's base, the field strength a caveat it cannot tell
    let pf = lab.json(&[
        "run",
        "pack-echo",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
    ]);
    assert_eq!(pf["ready"], true, "{pf}");
    let judged = &pf["units_judged"];
    assert_eq!(judged["ready"], 4, "{pf}");
    assert_eq!(judged["skipped"], 0, "{pf}");
    assert_eq!(pf["units"]["skipped_by_pack"], 0, "{pf}");
    let units = judged["units"].as_array().unwrap();
    assert_eq!(units.len(), 4, "two people, a T1w and a FLAIR each: {pf}");
    let mut tags: Vec<String> = Vec::new();
    for u in units {
        assert_eq!(u["status"], "ready", "{u}");
        let by = u["knobs"]["tag"]["by"].as_str().unwrap();
        assert!(by == "rule:tag-by-base" || by == "rule:tag-other", "{u}");
        assert_eq!(u["knobs"]["mode"]["by"], "default", "{u}");
        tags.push(u["knobs"]["tag"]["value"].as_str().unwrap().to_string());
        let caveats: Vec<&str> = u["caveats"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            caveats
                .iter()
                .any(|c| c.starts_with("cannot tell: stack.field_strength_t")),
            "{u}"
        );
    }
    tags.sort();
    assert_eq!(
        tags,
        ["a", "a", "b", "b"],
        "a T1w is tagged a and a FLAIR b"
    );
    assert_eq!(pf["person"]["goal"], Value::Null);
    // a person may not set a knob the rules set; a goal the pack does not
    // offer is a blocker
    let pf = lab.json(&[
        "run",
        "pack-echo",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
        "--param",
        "tag=b",
    ]);
    assert_eq!(pf["ready"], false, "{pf}");
    assert!(
        pf["blockers"]
            .to_string()
            .contains("set by pack-echo's rules"),
        "{pf}"
    );
    let pf = lab.json(&[
        "run",
        "pack-echo",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
        "--goal",
        "slow",
    ]);
    assert_eq!(pf["ready"], false, "{pf}");
    assert!(
        pf["blockers"]
            .to_string()
            .contains("the goal is one of fast, standard, research, not slow"),
        "{pf}"
    );

    // G2: a hard need no unit meets skips every unit in the pack's words,
    // at the pre-flight (not ready) and at the run (0 run, nothing made)
    let v2 = lab.add_pair(
        "two",
        &descriptor,
        &pack_echo_pack(&digest, "dimension == '2D'"),
    );
    assert_eq!(
        v2["version"], 2,
        "a pack that differs is the name's next version: {v2}"
    );
    let pf = lab.json(&[
        "run",
        "pack-echo",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
    ]);
    assert_eq!(pf["ready"], false, "{pf}");
    assert_eq!(pf["units_judged"]["skipped"], 4, "{pf}");
    assert_eq!(pf["units"]["ready"], 0, "{pf}");
    let words = pf["units_judged"]["units"][0]["words"].as_str().unwrap();
    assert_eq!(words, "the stack does not meet the need");
    assert_eq!(
        pf["units_judged"]["units"][0]["need"],
        "stack: dimension == '2D'"
    );
    assert!(
        pf["blockers"].to_string().contains("no stack can run: 4 of 4 are skipped by the pack's needs (the stack does not meet the need)"),
        "{pf}"
    );
    let run = lab.json(&[
        "run",
        "pack-echo",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["summary"]["units"]["skipped"], 4, "{run}");
    assert_eq!(run["summary"]["units"]["succeeded"], 0, "{run}");
    assert_eq!(run["summary"]["derivatives"], 0, "{run}");
    for u in run["units_run"].as_array().unwrap() {
        assert_eq!(u["status"], "skipped", "{u}");
        assert_eq!(u["words"], "the stack does not meet the need", "{u}");
        assert_eq!(u["error"], "the stack does not meet the need", "{u}");
    }
    assert!(
        lab.podman_runs().is_empty(),
        "no container ran for a skipped unit"
    );

    // a hard need on a fact the registry cannot tell skips with "cannot
    // tell", and the person may let it run, recorded as their choice
    let v3 = lab.add_pair(
        "three",
        &descriptor,
        &pack_echo_pack(&digest, "field_strength_t >= 1"),
    );
    assert_eq!(v3["version"], 3, "{v3}");
    let pf = lab.json(&[
        "run",
        "pack-echo",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
    ]);
    assert_eq!(pf["ready"], false, "{pf}");
    assert_eq!(pf["units_judged"]["cannot_tell"], 4, "{pf}");
    assert_eq!(
        pf["units_judged"]["units"][0]["words"], "cannot tell: stack.field_strength_t",
        "{pf}"
    );
    let pf = lab.json(&[
        "run",
        "pack-echo",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
        "--let-run",
    ]);
    assert_eq!(pf["ready"], true, "{pf}");
    assert_eq!(pf["units_judged"]["ready"], 4, "{pf}");
    assert!(
        pf["units_judged"]["units"][0]["let_run_by"]
            .as_str()
            .unwrap()
            .starts_with("person:anna"),
        "{pf}"
    );
    assert_eq!(pf["person"]["let_run"], true, "{pf}");
    let run = lab.json(&[
        "run",
        "pack-echo",
        "--select",
        "selection:every@1",
        "--json",
        "--let-run",
    ]);
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["summary"]["units"]["succeeded"], 4, "{run}");
    let u = &run["units_run"][0];
    assert_eq!(u["pack_status"], "ready", "{u}");
    assert!(
        u["caveats"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["cannot_tell"] == "stack.field_strength_t"
                && c["words"].as_str().unwrap().contains("let it run")),
        "{u}"
    );
}

#[test]
fn g3_g4_g5_a_run_records_who_chose_its_flags_and_its_keys_and_no_door_pools_across_keys() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-pack-keys");
    let image = format!("example.org/pack-echo@sha256:{}", "d".repeat(64));
    let descriptor = pack_echo(&image);
    let d = nils_pipeline::descriptor::parse(&descriptor).unwrap();
    let pack_text = pack_echo_pack(&d.digest(), "dimension == '3D'");
    let pack = nils_pipeline::pack::load(&pack_text, &d, None).unwrap();
    let added = lab.add_pair("one", &descriptor, &pack_text);
    let pipeline_id = added["id"].as_i64().unwrap();

    let run = lab.json(&[
        "run",
        "pack-echo",
        "--select",
        "selection:every@1",
        "--json",
        "--goal",
        "fast",
    ]);
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["summary"]["units"]["succeeded"], 4, "{run}");
    let run_id = run["id"].as_i64().unwrap();
    // G3: every unit records each knob's value, by and the facts read
    let units = run["units_run"].as_array().unwrap();
    assert_eq!(units.len(), 4);
    let mut keys: BTreeSet<String> = BTreeSet::new();
    for u in units {
        assert_eq!(u["pack_status"], "ready", "{u}");
        let tag = &u["knobs"]["tag"];
        assert!(tag["by"].as_str().unwrap().starts_with("rule:"), "{u}");
        assert!(
            tag["facts"]["stack.base"].is_string(),
            "the rule's facts are kept: {u}"
        );
        assert_eq!(u["knobs"]["mode"]["by"], "default", "{u}");
        assert_eq!(u["knobs"]["mode"]["value"], "all", "{u}");
        // G4: a fixture's bad output (12 files, the check wants 20) gives
        // the flagged status, never a failure; the cohort check says not yet
        let flags = u["flags"].as_array().unwrap();
        assert_eq!(flags.len(), 1, "{u}");
        assert_eq!(flags[0]["check"], "files >= 20", "{u}");
        assert_eq!(flags[0]["value"], 12.0, "{u}");
        assert_eq!(flags[0]["action"], "flag", "{u}");
        let cohort = u["cohort_checks"].as_array().unwrap();
        assert_eq!(cohort.len(), 1, "{u}");
        assert_eq!(cohort[0]["status"], "not yet", "{u}");
        // a cohort is the sessions of one comparability key: the two
        // keys here hold two stacks each
        assert_eq!(cohort[0]["words"], "not yet: 2 of 30 sessions", "{u}");
        let key = u["keys"]["comparability"].as_str().unwrap().to_string();
        assert!(
            key.starts_with("sha256:")
                && u["keys"]["result"].as_str().unwrap().starts_with("sha256:"),
            "{u}"
        );
        // the names and values that made the key are named beside it
        assert!(
            u["key_members"].is_object() && !u["key_members"].as_object().unwrap().is_empty(),
            "{u}"
        );
        keys.insert(key);
    }
    assert_eq!(
        keys.len(),
        2,
        "a breaking knob set differently is another key: {keys:?}"
    );
    assert_eq!(
        run["summary"]["flags"].as_array().unwrap().len(),
        4,
        "{run}"
    );
    // the tag reached each container: a unit that runs apart takes the
    // knobs its pack chose
    let tags: BTreeSet<String> = lab
        .podman_runs()
        .iter()
        .map(|words| words.last().unwrap().clone())
        .collect();
    assert_eq!(
        tags,
        ["a".to_string(), "b".to_string()].into_iter().collect(),
        "{:?}",
        lab.podman_runs()
    );
    // G3: replaying the rules on the recorded facts gives the recorded values
    let mut store = lab.store();
    for u in nils_registry::pipeline::units(&mut store, run_id).unwrap() {
        let again = nils_pipeline::pack::rules::replay(&pack, &d, &u.pack).unwrap();
        for (k, c) in u.pack["knobs"].as_object().unwrap() {
            assert_eq!(again[k], c["value"], "{}: {k}", u.unit);
        }
        assert_eq!(u.pack["facts"]["values"]["goal"], "fast", "{}", u.pack);
    }
    drop(store);

    // G5: every door that returns measures answers per comparability key
    // or refuses, in the same words
    let server = Server::start(&lab);
    let (status, doc) = server.call(
        "GET",
        &format!("/api/pipelines/{pipeline_id}/pack"),
        None,
        OPERATOR,
    );
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["pack"]["nils_pack"], 1, "{doc}");
    assert!(
        doc["facts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "stack.base"),
        "{doc}"
    );
    assert_eq!(doc["breaking_knobs"], json!(["tag"]), "{doc}");
    // the run's numbers door
    let (status, numbers) = server.call(
        "GET",
        &format!("/api/pipeline-runs/{run_id}/numbers"),
        None,
        OPERATOR,
    );
    assert_eq!(status, 200, "{numbers}");
    assert_eq!(numbers["pooled"], false, "{numbers}");
    assert_eq!(numbers["keys"].as_array().unwrap().len(), 2, "{numbers}");
    let words = numbers["words"].as_str().unwrap();
    assert!(
        words.starts_with("these results hold 2 comparability keys ("),
        "{words}"
    );
    assert!(words.contains("never summed together"), "{words}");
    for k in numbers["keys"].as_array().unwrap() {
        assert_eq!(k["units"], 2, "{k}");
        assert_eq!(k["measures"]["files"]["count"], 2, "{k}");
        assert_eq!(k["measures"]["files"]["sum"], 24.0, "{k}");
    }
    // the export
    let (status, csv) = server.call(
        "GET",
        &format!("/api/pipeline-runs/{run_id}/numbers?format=csv"),
        None,
        OPERATOR,
    );
    assert_eq!(status, 200, "{csv}");
    let csv = csv.as_str().unwrap();
    assert!(
        csv.starts_with("# these results hold 2 comparability keys ("),
        "{csv}"
    );
    assert!(
        csv.contains("run,unit,comparability_key,name,value,unit_of_measure\n"),
        "{csv}"
    );
    assert_eq!(csv.matches(",files,12,").count(), 4, "{csv}");
    // the ask door: a sum over the measure is refused while the pipeline's
    // results hold two keys; grouped by the key it answers per key
    let pooled = json!({"document": {
        "ast_version": 1,
        "sets": {"s": {"grain": "stack"}},
        "out": {"set": "s", "level": "aggregate", "columns": [["sum", {"set": "s"}, ["field", {}, "measure.pack-echo.files"]]]},
    }});
    let (status, refused) = server.call("POST", "/api/ask/run", Some(pooled.clone()), OPERATOR);
    assert_eq!(status, 409, "{refused}");
    let said = refused["error"].as_str().unwrap_or_default();
    assert!(
        said.starts_with("these results hold 2 comparability keys ("),
        "{refused}"
    );
    assert!(said.contains("group by measure.pack-echo.key"), "{refused}");
    let (status, refused) = server.call("POST", "/api/ask/jobs", Some(pooled), OPERATOR);
    assert_eq!(status, 409, "{refused}");
    // read per unit with its key, nothing is pooled: the ask answers, and
    // the key field tells the two keys apart
    let per_key = json!({"document": {
        "ast_version": 1,
        "sets": {"s": {"grain": "stack"}},
        "out": {"set": "s", "level": "record", "columns": [["field", {}, "measure.pack-echo.key"], ["field", {}, "measure.pack-echo.files"]]},
    }});
    let (status, answered) = server.call("POST", "/api/ask/run", Some(per_key), OPERATOR);
    assert_eq!(status, 200, "{answered}");
    let at = answered["columns"]
        .as_array()
        .unwrap()
        .iter()
        .position(|c| c == "measure.pack-echo.key")
        .expect("the key column");
    let seen: BTreeSet<String> = answered["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r[at].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        seen.len(),
        2,
        "two comparability keys among the rows: {answered}"
    );
    assert!(seen.iter().all(|k| k.starts_with("sha256:")), "{answered}");
}

/// Review of 2026-10-19, finding 1: a pipeline that runs its units together
/// in one container takes the values its pack's rules chose (they agree, or
/// the run is refused), and the unit rows record what ran.
#[test]
fn a_together_run_takes_the_values_the_rules_chose() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-pack-together");
    let image = format!("example.org/pack-echo@sha256:{}", "e".repeat(64));
    let descriptor = pack_echo(&image).replace("units: apart", "units: together");
    assert!(descriptor.contains("units: together"));
    let d = nils_pipeline::descriptor::parse(&descriptor).unwrap();
    // both rules choose b, whatever the stack: the descriptor's default is a
    let pack_text =
        pack_echo_pack(&d.digest(), "dimension == '3D'").replace("set: {tag: a}", "set: {tag: b}");
    let added = lab.add_pair("together", &descriptor, &pack_text);
    assert_eq!(added["added"], true, "{added}");
    let run = lab.json(&[
        "run",
        "pack-echo",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(run["status"], "done", "{run}");
    let runs = lab.podman_runs();
    assert_eq!(runs.len(), 1, "one container for the whole run: {runs:?}");
    assert_eq!(
        runs[0].last().unwrap(),
        "b",
        "the container got the rules' value, not the descriptor's default: {runs:?}"
    );
    for u in run["units_run"].as_array().unwrap() {
        assert_eq!(u["knobs"]["tag"]["value"], "b", "{u}");
        assert!(
            u["knobs"]["tag"]["by"]
                .as_str()
                .unwrap()
                .starts_with("rule:"),
            "{u}"
        );
    }
}

/// Review of 2026-10-19, finding 5: the person's choices stay with the run,
/// and a resume judges only the units still to run, under them.
#[test]
fn a_resume_keeps_a_finished_unit_s_record_and_judges_the_rest_under_the_runs_goal() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-pack-resume");
    let image = format!("example.org/pack-echo@sha256:{}", "f".repeat(64));
    let descriptor = pack_echo(&image);
    let d = nils_pipeline::descriptor::parse(&descriptor).unwrap();
    lab.add_pair(
        "one",
        &descriptor,
        &pack_echo_pack(&d.digest(), "dimension == '3D'"),
    );
    let run = lab.json(&[
        "run",
        "pack-echo",
        "--select",
        "selection:every@1",
        "--json",
        "--goal",
        "fast",
    ]);
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(lab.podman_runs().len(), 4);
    // the run began with the person's goal, and kept it
    let mut store = lab.store();
    let kept = nils_registry::pipeline::run(&mut store, 1)
        .unwrap()
        .unwrap();
    assert_eq!(kept.person["goal"], "fast", "{}", kept.person);
    // stop it as a cancel would have: one unit back in the queue
    let units = nils_registry::pipeline::units(&mut store, 1).unwrap();
    let before: Vec<Value> = units.iter().map(|u| u.pack.clone()).collect();
    for u in &before {
        assert_eq!(u["flags"].as_array().unwrap().len(), 1, "{u}");
        assert!(u["cohort_checks"].is_array(), "{u}");
    }
    let again = units[0].id;
    nils_registry::pipeline::unit_requeued(&mut store, again).unwrap();
    let sql = format!(
        "UPDATE {} SET status = 'cancelled', results_digest = NULL, finished_at = NULL WHERE id = 1",
        store.qualified("pipeline_run")
    );
    store.execute(&sql, &[]).unwrap();
    drop(store);
    // taken up again with no flag at all
    let resumed = lab.json(&["run", "--resume", "1", "--json"]);
    assert_eq!(resumed["status"], "done", "{resumed}");
    assert_eq!(lab.podman_runs().len(), 5, "only the unit left ran");
    let mut store = lab.store();
    let after = nils_registry::pipeline::units(&mut store, 1).unwrap();
    for (i, u) in after.iter().enumerate() {
        assert_eq!(
            u.pack["flags"].as_array().unwrap().len(),
            1,
            "{}: flags kept: {}",
            u.unit,
            u.pack
        );
        assert!(u.pack["cohort_checks"].is_array(), "{}: {}", u.unit, u.pack);
        assert_eq!(u.pack["facts"]["values"]["goal"], "fast", "{}", u.pack);
        if i > 0 {
            // a finished unit's record is the one it was run under
            assert_eq!(u.pack["knobs"], before[i]["knobs"], "{}", u.unit);
            assert_eq!(u.pack["flagged_at"], before[i]["flagged_at"], "{}", u.unit);
            assert_eq!(u.comparability_key, units[i].comparability_key);
        }
    }
}

/// Review of 2026-10-19, finding 6: a stored pack this engine cannot parse
/// is said so by the pack door, the catalog and the pre-flight, never read
/// as no pack.
#[test]
fn a_stored_pack_the_engine_cannot_read_is_named_not_taken_for_none() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-pack-unreadable");
    let image = format!("example.org/pack-echo@sha256:{}", "1".repeat(64));
    let descriptor = pack_echo(&image);
    let d = nils_pipeline::descriptor::parse(&descriptor).unwrap();
    let added = lab.add_pair(
        "one",
        &descriptor,
        &pack_echo_pack(&d.digest(), "dimension == '3D'"),
    );
    let id = added["id"].as_i64().unwrap();
    let digest = added["pack_digest"].as_str().unwrap().to_string();
    // a pack of a newer contract than this engine's
    let mut store = lab.store();
    let sql = format!(
        "UPDATE {} SET pack = '{{\"nils_pack\": 99}}' WHERE id = {id}",
        store.qualified("pipeline")
    );
    store.execute(&sql, &[]).unwrap();
    drop(store);
    let server = Server::start(&lab);
    let (status, doc) = server.call("GET", &format!("/api/pipelines/{id}/pack"), None, OPERATOR);
    assert_eq!(status, 200, "{doc}");
    let words = doc["pack"]["error"]
        .as_str()
        .unwrap_or_else(|| panic!("{doc}"));
    assert!(words.contains("cannot read"), "{doc}");
    assert_eq!(doc["pack_digest"], digest, "{doc}");
    let (status, one) = server.call("GET", &format!("/api/pipelines/{id}"), None, OPERATOR);
    assert_eq!(status, 200, "{one}");
    assert_eq!(
        one["pack"]["error"], words,
        "the catalog marks the version: {one}"
    );
    assert_eq!(one["pack_error"], words, "{one}");
    // the pre-flight refuses with those words, the jobs door with a 409
    let pf = lab.json(&[
        "run",
        "pack-echo",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
    ]);
    assert_eq!(pf["ready"], false, "{pf}");
    assert!(pf["blockers"].to_string().contains("cannot read"), "{pf}");
    let (status, refused) = server.call(
        "POST",
        "/api/jobs",
        Some(json!({"command": ["run", "pack-echo", "--select", "selection:every@1"]})),
        OPERATOR,
    );
    assert_eq!(status, 409, "{refused}");
    assert!(refused.to_string().contains("cannot read"), "{refused}");
    assert!(lab.podman_runs().is_empty(), "nothing ran");
}

/// Review of 2026-10-19, finding 7: `nils pipelines validate` is offline,
/// whatever the machine holds.
#[test]
fn validate_runs_on_a_machine_with_no_install() {
    let work = TempDir::new("pipelines-validate-offline");
    let image = format!("example.org/pack-echo@sha256:{}", "2".repeat(64));
    let descriptor = pack_echo(&image);
    let d = nils_pipeline::descriptor::parse(&descriptor).unwrap();
    let dir = work.path().join("pair");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("nils.job.yml"), &descriptor).unwrap();
    std::fs::write(
        dir.join("nils-pack.yaml"),
        pack_echo_pack(&d.digest(), "dimension == '3D'"),
    )
    .unwrap();
    let home = work.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let out = nils()
        .arg("--registry")
        .arg(work.path().join("no-install-here"))
        .args(["pipelines", "validate"])
        .arg(&dir)
        .arg("--json")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env_remove("NILS_DSN")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(doc["ok"], true, "{doc}");
    assert_eq!(doc["descriptor_digest"], d.digest(), "{doc}");
    assert!(
        !work.path().join("no-install-here").exists(),
        "validate made no install"
    );
}

/// Wave 7b P1 (record 57 P11), G2 and section 10 (G14): the shipped packs
/// over the lab's registry. A hard need skips every session it excludes in
/// the pack's words and nothing runs; a session the needs refuse is routed
/// to the variant; every pack replays over the registry read-only, with its
/// counts, against the version the catalog runs, and through the door.
#[test]
fn g2_g14_the_shipped_packs_skip_in_their_words_run_nothing_and_replay_read_only() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-shipped-packs");
    const SHIPPED: [&str; 9] = [
        "freesurfer-recon-all",
        "freesurfer-recon-all-clinical",
        "samseg-lesions",
        "synthseg",
        "synthstrip",
        "mriqc",
        "n4-bias-correction",
        "segcsvd",
        "lst-ai",
    ];
    let folder = |name: &str| repo().join("pipelines").join(name);
    let mut ids: BTreeMap<&str, i64> = BTreeMap::new();
    for name in SHIPPED {
        let v = lab.json(&["pipeline", "add", folder(name).to_str().unwrap(), "--json"]);
        assert_eq!(v["added"], true, "{name}: {v}");
        assert_eq!(v["pack"]["nils_pack"], 1, "{name}: {v}");
        assert_eq!(v["pack"]["pipeline"]["name"], name, "{v}");
        ids.insert(name, v["id"].as_i64().unwrap());
    }
    // the licence recon-all reads
    let licence = lab.work.path().join("license.txt");
    std::fs::write(&licence, "a licence for the lab\n").unwrap();
    lab.ok(
        &[
            "pipeline",
            "secret",
            "set",
            "freesurfer_license",
            "--file",
            licence.to_str().unwrap(),
        ],
        None,
    );

    // G2 at the pre-flight: the lab's T1s have 8 mm pixels, so recon-all's
    // hard need on the voxel skips both sessions in the pack's words and
    // routes them to recon-all-clinical
    let pf = lab.json(&[
        "run",
        "freesurfer-recon-all",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
    ]);
    let judged = &pf["units_judged"];
    assert_eq!(judged["skipped"], 2, "{pf}");
    assert_eq!(
        judged["routed"], 0,
        "a skipped unit is skipped, its variant recorded: {pf}"
    );
    for u in judged["units"].as_array().unwrap() {
        assert_eq!(u["status"], "skipped", "{u}");
        assert!(u["words"].as_str().unwrap().contains("over 1.5 mm"), "{u}");
        assert_eq!(u["need"], "t1w: voxel_max_mm <= 1.5", "{u}");
        assert_eq!(u["variant"]["variant"], "clinical", "{u}");
        assert_eq!(
            u["variant"]["pipeline"], "freesurfer-recon-all-clinical",
            "{u}"
        );
        assert_eq!(u["variant"]["rule"], "route-to-recon-all-clinical", "{u}");
    }
    assert!(
        pf["blockers"]
            .to_string()
            .contains("skipped by the pack's needs"),
        "{pf}"
    );

    // section 10: every pack replayed over the registry, read-only, against
    // the version the catalog runs (its own: nothing changes)
    for name in SHIPPED {
        let doc = lab.json(&[
            "pipeline",
            "replay",
            folder(name).to_str().unwrap(),
            "--json",
        ]);
        assert_eq!(doc["read_only"], true, "{name}: {doc}");
        assert_eq!(doc["pipeline"], name, "{doc}");
        assert_eq!(
            doc["against"]["pipeline"],
            format!("{name}@1"),
            "{name}: {doc}"
        );
        assert_eq!(doc["against"]["same_pack"], true, "{name}: {doc}");
        assert_eq!(doc["sessions"], 2, "{name}: {doc}");
        let now = &doc["now"];
        assert_eq!(
            now["run"].as_u64().unwrap() + now["skipped"].as_u64().unwrap(),
            doc["with_inputs"].as_u64().unwrap(),
            "{name}: {doc}"
        );
        assert_eq!(doc["changes"]["run_to_skipped"], 0, "{name}: {doc}");
        assert_eq!(doc["changes"]["skipped_to_run"], 0, "{name}: {doc}");
        assert_eq!(doc["changes"]["knobs"], json!({}), "{name}: {doc}");
        eprintln!(
            "replay {name}: with_inputs {} run {} skipped {} routed {} cannot_tell {} caveats {} skipped_by_need {} kept {}",
            doc["with_inputs"],
            now["run"],
            now["skipped"],
            now["routed"],
            now["cannot_tell"],
            now["with_caveats"],
            now["skipped_by_need"],
            doc["kept"]
        );
        let (good, text, err) = lab.run(
            &["pipeline", "replay", folder(name).to_str().unwrap()],
            None,
        );
        assert!(good, "{err}");
        assert!(
            text.contains("read-only") && text.contains("kept results:"),
            "{text}"
        );
    }
    let doc = lab.json(&[
        "pipeline",
        "replay",
        folder("freesurfer-recon-all").to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(doc["now"]["skipped"], 2, "{doc}");
    assert_eq!(doc["now"]["routed_to"]["clinical"], 2, "{doc}");
    assert_eq!(doc["now"]["skipped_by_need"][0]["sessions"], 2, "{doc}");
    // review item 5: a skipped session that names a variant is counted
    // apart; routed is a subset of run
    assert_eq!(doc["now"]["routed"], 0, "{doc}");
    assert_eq!(doc["now"]["skipped_routed"], 2, "{doc}");
    let (good, text, err) = lab.run(
        &[
            "pipeline",
            "replay",
            folder("freesurfer-recon-all").to_str().unwrap(),
        ],
        None,
    );
    assert!(good, "{err}");
    assert!(
        text.contains("0 run (0 routed to a variant), 2 skipped (2 of them routed to a variant"),
        "{text}"
    );
    // review item 10: a raw series is never skull-stripped, so MRIQC's units
    // are judged to run (the lab's stacks are acquisitions); the replay and
    // the pre-flight agree, and nothing is "cannot tell"
    let doc = lab.json(&[
        "pipeline",
        "replay",
        folder("mriqc").to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(doc["now"]["run"], 2, "{doc}");
    assert_eq!(doc["now"]["cannot_tell"], 0, "{doc}");
    assert_eq!(doc["now"]["skipped"], 0, "{doc}");
    // the lab's machine is small, so the pair runs as version 2 with the
    // descriptor's memory lowered and the pack pinned to that descriptor
    let descriptor = std::fs::read_to_string(folder("mriqc").join("nils.job.yml")).unwrap();
    let pack = std::fs::read_to_string(folder("mriqc").join("nils-pack.yaml")).unwrap();
    let small = descriptor
        .replace("    memory-gb: 12\n", "    memory-gb: 2\n")
        .replace("    default-value: 12\n", "    default-value: 2\n");
    assert_ne!(small, descriptor);
    let small_digest = nils_pipeline::descriptor::parse(&small).unwrap().digest();
    let pinned = pack
        .lines()
        .find(|l| l.contains("descriptor_sha256:"))
        .unwrap()
        .to_string();
    let v2 = lab.add_pair(
        "mriqc-small",
        &small,
        &pack.replace(&pinned, &format!("  descriptor_sha256: \"{small_digest}\"")),
    );
    assert_eq!(v2["version"], 2, "{v2}");
    let pf = lab.json(&[
        "run",
        "mriqc",
        "--select",
        "selection:every@1",
        "--preflight",
        "--json",
    ]);
    let judged = &pf["units_judged"];
    assert_eq!(judged["skipped"], 0, "{pf}");
    assert_eq!(judged["units"].as_array().unwrap().len(), 2, "{pf}");
    for u in judged["units"].as_array().unwrap() {
        assert_ne!(u["status"], "skipped", "{u}");
    }

    // a pack change: recon-all's pack with the voxel need relaxed is version
    // 2; the folder's pack replayed against it moves 2 sessions from run to
    // skipped, and names the need
    let descriptor =
        std::fs::read_to_string(folder("freesurfer-recon-all").join("nils.job.yml")).unwrap();
    let pack =
        std::fs::read_to_string(folder("freesurfer-recon-all").join("nils-pack.yaml")).unwrap();
    let relaxed = pack.replace(
        "when: \"voxel_max_mm <= 1.5\"",
        "when: \"voxel_max_mm <= 20\"",
    );
    assert_ne!(relaxed, pack);
    let r2 = lab.add_pair("recon-all-relaxed", &descriptor, &relaxed);
    assert_eq!(r2["version"], 2, "{r2}");
    let doc = lab.json(&[
        "pipeline",
        "replay",
        folder("freesurfer-recon-all").to_str().unwrap(),
        "--against",
        "freesurfer-recon-all@2",
        "--json",
    ]);
    assert_eq!(doc["against"]["same_pack"], false, "{doc}");
    assert_eq!(doc["before"]["run"], 2, "{doc}");
    assert_eq!(doc["changes"]["run_to_skipped"], 2, "{doc}");
    assert!(
        doc["changes"]["run_to_skipped_by_need"][0]["words"]
            .as_str()
            .unwrap()
            .contains("over 1.5 mm"),
        "{doc}"
    );
    // the door: version 2 against version 1 moves them from skipped to run;
    // with no version named it is read against the newest active earlier one
    let server = Server::start(&lab);
    let (status, doc) = server.call(
        "GET",
        &format!(
            "/api/pipelines/{}/replay?against={}",
            r2["id"], ids["freesurfer-recon-all"]
        ),
        None,
        OPERATOR,
    );
    assert_eq!(status, 200, "{doc}");
    assert_eq!(doc["pipeline_id"], r2["id"], "{doc}");
    assert_eq!(doc["changes"]["skipped_to_run"], 2, "{doc}");
    assert_eq!(doc["read_only"], true, "{doc}");
    let (status, again) = server.call(
        "GET",
        &format!("/api/pipelines/{}/replay", r2["id"]),
        None,
        OPERATOR,
    );
    assert_eq!(status, 200, "{again}");
    assert_eq!(
        again["against"]["pipeline_id"], ids["freesurfer-recon-all"],
        "{again}"
    );
    let (status, _) = server.call(
        "GET",
        &format!("/api/pipelines/{}/replay?against=999", r2["id"]),
        None,
        OPERATOR,
    );
    assert_eq!(status, 404);
    // item 7: nothing saved to pick from says why, in the answer and the words
    assert_eq!(
        doc["population"],
        json!({"sessions": 2}),
        "the lab saved its picks: {doc}"
    );
}

/// The registration family in the lab (record 57 P6, Wave 7b section 7;
/// G11's first half): added as one row over three members, the routing at
/// the pre-flight on the lab's sessions (whose T1 and FLAIR have 8 mm
/// pixels, so within a session they go to SynthMorph; one visit each, so
/// across visits they are skipped in words), the replay per member, and a
/// run that makes one member run whose units record the member, the rule
/// and the family.
#[test]
fn g11_the_registration_family_routes_lists_replays_and_records_the_member() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-registration-family");
    let folder = repo().join("pipelines").join("registration");
    // validated offline, then added: three members, one family
    let v = lab.json(&["pipelines", "validate", folder.to_str().unwrap(), "--json"]);
    assert_eq!(v["family"], "registration", "{v}");
    assert_eq!(v["members"].as_array().unwrap().len(), 3, "{v}");
    let v = lab.json(&["pipeline", "add", folder.to_str().unwrap(), "--json"]);
    assert_eq!(v["added"], true, "{v}");
    assert_eq!(v["family"], true, "{v}");
    assert_eq!(v["name"], "registration", "{v}");
    let members = v["members"].as_array().unwrap();
    assert_eq!(members.len(), 3, "{v}");
    for m in members {
        assert!(m["pipeline_id"].is_i64(), "{m}");
        assert_eq!(m["standing"], "current", "{m}");
    }
    assert_eq!(
        members
            .iter()
            .map(|m| m["level"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["session", "participant", "session"],
        "{v}"
    );
    // the same folder again is the family it is
    let again = lab.json(&["pipeline", "add", folder.to_str().unwrap(), "--json"]);
    assert_eq!(again["added"], false, "{again}");
    // the catalog: one family row that opens to its members, and each
    // member's row names its family
    let list = lab.json(&["pipeline", "list", "--json"]);
    let families = list["families"].as_array().unwrap();
    assert_eq!(families.len(), 1, "{list}");
    assert_eq!(families[0]["name"], "registration");
    assert_eq!(families[0]["opens"], "/api/pipelines/family/registration");
    let member_rows: Vec<&Value> = list["pipelines"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["family"] == "registration")
        .collect();
    assert_eq!(member_rows.len(), 3, "{list}");
    let show = lab.json(&["pipeline", "show", "registration", "--json"]);
    assert_eq!(show["rules"].as_array().unwrap().len(), 6, "{show}");

    // the pre-flight: the lab's stacks have no body part the registry can
    // tell, so the family's refusal reads cannot tell and skips, the member
    // the rules would send them to recorded
    let pf = lab.json(&[
        "run",
        "registration",
        "--select",
        "selection:every@1",
        "--switch",
        "task=within_session",
        "--preflight",
        "--json",
    ]);
    assert_eq!(pf["counts"]["units"], 2, "{pf}");
    assert_eq!(pf["counts"]["skipped"], 2, "{pf}");
    assert_eq!(pf["counts"]["cannot_tell"], 2, "{pf}");
    for u in pf["units"].as_array().unwrap() {
        assert_eq!(u["status"], "skipped", "{u}");
        assert_eq!(u["words"], "cannot tell: flair.body_part", "{u}");
        assert_eq!(u["member"], "synthmorph", "{u}");
    }
    // let run: within a session the lab's coarse pairs go to SynthMorph by
    // the thick-or-2D rule, the cannot-tell as a caveat
    let pf = lab.json(&[
        "run",
        "registration",
        "--select",
        "selection:every@1",
        "--switch",
        "task=within_session",
        "--let-run",
        "--preflight",
        "--json",
    ]);
    assert_eq!(pf["task"], "within_session", "{pf}");
    assert_eq!(pf["level"], "session", "{pf}");
    assert_eq!(pf["counts"]["units"], 2, "{pf}");
    assert_eq!(pf["counts"]["routed"], 2, "{pf}");
    assert_eq!(pf["counts"]["with_caveats"], 2, "{pf}");
    assert_eq!(pf["counts"]["by_member"]["synthmorph"], 2, "{pf}");
    for u in pf["units"].as_array().unwrap() {
        assert_eq!(u["status"], "routed", "{u}");
        assert!(
            u["let_run_by"].as_str().unwrap().starts_with("person:"),
            "{u}"
        );
        assert_eq!(u["member"], "synthmorph", "{u}");
        assert_eq!(u["pipeline"], "registration-synthmorph", "{u}");
        assert_eq!(u["rule"], "within-session-thick-or-2d", "{u}");
        assert!(u["unit"].as_str().unwrap().starts_with("sub-"), "{u}");
    }
    // across visits: one visit each, skipped in the family's words, as
    // participant units
    let pf = lab.json(&[
        "run",
        "registration",
        "--select",
        "selection:every@1",
        "--switch",
        "task=across_visits",
        "--let-run",
        "--preflight",
        "--json",
    ]);
    assert_eq!(pf["level"], "participant", "{pf}");
    assert_eq!(pf["counts"]["skipped"], 2, "{pf}");
    let words = pf["counts"]["skipped_by_words"][0]["words"]
        .as_str()
        .unwrap();
    assert!(words.contains("one visit alone"), "{pf}");
    // a switch the family has not, or a task it has not, is refused
    let (good, _, err) = lab.run(
        &[
            "run",
            "registration",
            "--select",
            "selection:every@1",
            "--switch",
            "task=labels_back",
            "--preflight",
        ],
        None,
    );
    assert!(!good && err.contains("task takes"), "{err}");

    // the replay over the registry's main-scan picks, per member, against
    // the family the registry holds (the same document)
    let rp = lab.json(&[
        "pipeline",
        "replay",
        folder.to_str().unwrap(),
        "--switch",
        "task=within_session",
        "--json",
    ]);
    assert_eq!(rp["read_only"], true, "{rp}");
    assert_eq!(rp["units"], 2, "{rp}");
    // a replay lets nothing run: the body part the registry cannot tell
    // skips both, and the words say so
    assert_eq!(rp["now"]["cannot_tell"], 2, "{rp}");
    assert_eq!(rp["against"]["same"], true, "{rp}");
    assert_eq!(rp["changes"]["member"].as_array().unwrap().len(), 0, "{rp}");
    let text = lab.ok(
        &[
            "pipeline",
            "replay",
            folder.to_str().unwrap(),
            "--switch",
            "task=across_visits",
        ],
        None,
    );
    assert!(
        text.contains("skipped 2: cannot tell: t1w.body_part"),
        "{text}"
    );

    // the run: the shipped members ask more memory than this lab has, so a
    // small family of two echo members stands in for it: one member run
    // over the units the rules sent, each unit's pack record naming the
    // member, the rule and the family
    if !have("dcm2niix") {
        eprintln!("dcm2niix is not installed; the family run over a bids input is skipped");
        return;
    }
    let fam = lab.work.path().join("fam");
    for (member, tag) in [("fine", "fine"), ("coarse", "coarse")] {
        let dir = fam.join(member);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("nils.job.yml"),
            bids_echo(&format!("echo-{member}"), tag),
        )
        .unwrap();
        let v = lab.json(&["pipelines", "validate", dir.to_str().unwrap(), "--json"]);
        let digest = v["descriptor_digest"].as_str().unwrap();
        std::fs::write(
            dir.join("nils-pack.yaml"),
            format!(
                "nils_pack: 1\npipeline: {{name: echo-{member}, descriptor_sha256: \"{digest}\", version: \"0.1\"}}\ngoals: {{goal: [fast, standard, research], task: [within_session, to_template]}}\nknobs:\n  threads: {{comparability: none, set_by: person}}\n"
            ),
        )
        .unwrap();
    }
    std::fs::write(
        fam.join("nils-family.yaml"),
        r#"nils_family: 1
family: {name: fam, version: "0.1", words: "two echoes"}
roles: [t1w, flair]
goals: {goal: [fast, standard, research], task: [within_session, to_template]}
tasks:
  within_session: {level: session, members: [fine, coarse]}
  to_template: {level: session, members: [fine, coarse]}
members:
  fine: {pipeline: echo-fine}
  coarse: {pipeline: echo-coarse}
rules:
  - {id: fine, when: "t1w.voxel_max_mm <= 1.5", route: fine, why: "a fine T1w", source: policy}
  - {id: coarse, when: "task == 'within_session' or task == 'to_template'", route: coarse, why: "a coarse T1w", source: policy}
"#,
    )
    .unwrap();
    let v = lab.json(&["pipeline", "add", fam.to_str().unwrap(), "--json"]);
    assert_eq!(v["added"], true, "{v}");
    let fam_digest = v["digest"].as_str().unwrap().to_string();
    let (good, _out, err) = lab.run(
        &[
            "run",
            "fam",
            "--select",
            "selection:every@1",
            "--switch",
            "task=within_session",
        ],
        None,
    );
    assert!(good, "{err}");
    assert!(err.contains("2 unit(s) to coarse (echo-coarse)"), "{err}");
    let runs = lab.json(&["pipeline", "runs", "--limit", "100", "--json"]);
    let run = runs
        .as_array()
        .unwrap()
        .iter()
        .find(|r| {
            r["pipeline"]
                .as_str()
                .is_some_and(|p| p.starts_with("echo-coarse"))
        })
        .unwrap_or_else(|| panic!("no member run: {runs}"));
    assert!(
        runs.as_array().unwrap().iter().all(|r| !r["pipeline"]
            .as_str()
            .unwrap_or_default()
            .starts_with("echo-fine")),
        "no unit went to the fine member: {runs}"
    );
    let id = run["id"].as_i64().unwrap().to_string();
    let doc = lab.json(&["pipeline", "runs", &id, "--json"]);
    let units = doc["units_run"].as_array().unwrap();
    assert_eq!(units.len(), 2, "{doc}");
    for u in units {
        assert_eq!(u["status"], "succeeded", "{u}");
        assert_eq!(u["pack_status"], "routed", "{u}");
        assert_eq!(u["variant"]["variant"], "coarse", "{u}");
        assert_eq!(u["variant"]["pipeline"], "echo-coarse", "{u}");
        assert_eq!(u["variant"]["rule"], "coarse", "{u}");
        assert_eq!(u["variant"]["why"], "a coarse T1w", "{u}");
        assert_eq!(u["family"]["name"], "fam", "{u}");
        assert_eq!(u["family"]["digest"], fam_digest, "{u}");
    }
    assert_eq!(doc["params"]["task"], "within_session", "{doc}");
    // the G11 proof: a run of the family under another task records the
    // family's switch, not the member descriptor's default, and its units
    // ran under it
    let (good, _out, err) = lab.run(
        &[
            "run",
            "fam",
            "--select",
            "selection:every@1",
            "--switch",
            "task=to_template",
        ],
        None,
    );
    assert!(good, "{err}");
    let runs = lab.json(&["pipeline", "runs", "--limit", "100", "--json"]);
    let newest = runs
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            r["pipeline"]
                .as_str()
                .is_some_and(|p| p.starts_with("echo-coarse"))
        })
        .max_by_key(|r| r["id"].as_i64().unwrap())
        .unwrap_or_else(|| panic!("no member run: {runs}"));
    assert_ne!(newest["id"], run["id"], "{runs}");
    let id = newest["id"].as_i64().unwrap().to_string();
    let doc = lab.json(&["pipeline", "runs", &id, "--json"]);
    assert_eq!(doc["params"]["task"], "to_template", "{doc}");
    let mut tags: Vec<String> = Vec::new();
    let mut stack = vec![lab.work.path().to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.to_string_lossy().ends_with("_desc-echo_tag.txt") {
                tags.push(std::fs::read_to_string(&p).unwrap_or_default());
            }
        }
    }
    assert!(
        tags.iter().any(|t| t.contains("to_template")),
        "the units ran the switch's task: {tags:?}"
    );
}

/// A bids echo pipeline at the session level: for each session it writes
/// one file with the tag, so a family run has a member that runs in the lab.
fn bids_echo(name: &str, tag: &str) -> String {
    format!(
        r#"# SPDX-License-Identifier: AGPL-3.0-only
name: {name}
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "example.org/echo@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
inputs:
  - id: threads
    name: Threads
    type: Number
    value-key: "[THREADS]"
    default-value: 1
    integer: true
    minimum: 1
    maximum: 4
  - id: task
    name: Task
    type: String
    value-key: "[TASK]"
    value-choices: ["within_session", "to_template"]
    default-value: "within_session"
command-line: >-
  bash -c 'cd [InputDataset]; for f in sub-*/ses-*/anat/*_T1w.nii.gz; do a=$(dirname "$f"); mkdir -p [OutputLocation]/$a;
  b=$(basename "$f" .nii.gz); echo "{tag} [THREADS] [TASK]" > [OutputLocation]/$a/${{b%_T1w}}_desc-echo_tag.txt; done'
x-nils:
  contract: 1
  analysis-level: session
  input:
    layout: bids
    roles: [t1w, flair]
  units: apart
  outputs:
    - id: tag
      kind: output
      path-template: "sub-{{subject}}/ses-{{session}}/anat/*_desc-echo_tag.txt"
      media-type: text/plain
  needs:
    gpu: none
    cores: 1
    memory-gb: 1
    unit-minutes: 1
"#
    )
}

/// The first step of a chain over stacks: for each stack one file, typed
/// as an image, with a tag the pack lets the person set and that breaks
/// comparability.
fn chain_a(image: &str) -> String {
    format!(
        r#"name: chain-a
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "{image}"
inputs:
  - id: tag
    name: A tag
    type: String
    value-key: "[TAG]"
    default-value: a
    value-choices: [a, b]
command-line: |
  python3 -c '
  import json, os, sys, time
  m = json.load(open(sys.argv[1])); out = sys.argv[2]
  def mark(w, u):
      t = os.environ.get("LANE_TRACE")
      if t:
          open(t, "a").write("%s %.6f %s chain-a\n" % (w, time.time(), u))
  units = []
  for s in m["stacks"]:
      u = s["unit"]; d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
      mark("start", u)
      if s["stack_id"] % 2 == 1:
          time.sleep(float(os.environ.get("CHAIN_A_SLEEP", "0")))
      if str(s["stack_id"]) == os.environ.get("CHAIN_A_FAIL", ""):
          units.append({{"unit_id": u, "status": "failed", "error": "asked to fail"}})
          mark("end", u)
          continue
      open(os.path.join(d, "out.txt"), "w").write("stack %d tag %s\n" % (s["stack_id"], sys.argv[3]))
      units.append({{"unit_id": u, "status": "succeeded", "derivatives": [u + "/out.txt"], "metrics": {{"files": len(s["files"])}}}})
      mark("end", u)
  json.dump({{"schema_version": "1", "units": units}}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation] [TAG]
x-nils:
  analysis-level: stack
  input: {{layout: stacks}}
  units: apart
  outputs:
    - id: out
      kind: image
      path-template: "stack-{{stack}}/out.txt"
      media-type: text/plain
  needs: {{gpu: none}}
"#
    )
}

fn chain_a_pack(digest: &str) -> String {
    format!(
        r#"nils_pack: 1
pipeline: {{name: chain-a, descriptor_sha256: "{digest}", version: "0.1"}}
goals: {{goal: [fast, standard, research]}}
knobs:
  tag: {{comparability: breaks, set_by: person}}
"#
    )
}

/// The second step: reads the first's file of each stack from its typed
/// input and writes what it saw.
fn chain_b(image: &str) -> String {
    format!(
        r#"name: chain-b
schema-version: "0.5"
tool-version: "1"
container-image:
  type: docker
  image: "{image}"
command-line: |
  python3 -c '
  import glob, json, os, sys, time
  m = json.load(open(sys.argv[1])); out = sys.argv[2]; prev = sys.argv[3]
  def mark(w, u):
      t = os.environ.get("LANE_TRACE")
      if t:
          open(t, "a").write("%s %.6f %s chain-b\n" % (w, time.time(), u))
  units = []
  for s in m["stacks"]:
      u = s["unit"]; d = os.path.join(out, u); os.makedirs(d, exist_ok=True)
      mark("start", u)
      seen = sorted(glob.glob(prev + "/**/" + u + "/out.txt", recursive=True))
      open(os.path.join(d, "seen.txt"), "w").write("\n".join(open(f).read().strip() for f in seen) + "\n")
      units.append({{"unit_id": u, "status": "succeeded", "derivatives": [u + "/seen.txt"]}})
      mark("end", u)
  json.dump({{"schema_version": "1", "units": units}}, open(os.path.join(out, "results.json"), "w"))
  ' [Manifest] [OutputLocation] [Inputs]/prev
x-nils:
  analysis-level: stack
  input: {{layout: stacks}}
  units: apart
  inputs:
    - {{id: prev, type: "derivative:image"}}
  outputs:
    - id: seen
      kind: output
      path-template: "stack-{{stack}}/seen.txt"
      media-type: text/plain
  needs: {{gpu: none}}
"#
    )
}

fn chain_b_pack(digest: &str) -> String {
    format!(
        r#"nils_pack: 1
pipeline: {{name: chain-b, descriptor_sha256: "{digest}", version: "0.1"}}
goals: {{goal: [fast, standard, research]}}
"#
    )
}

const CHAIN_WORKFLOW: &str = r#"nils_workflow: 1
name: chain
title: A chain of two
what: "chain-a's image into chain-b"
steps:
  - {id: a, pipeline: chain-a, knobs: [tag]}
  - {id: b, pipeline: chain-b}
links:
  - {from: a.out, to: b.prev}
"#;

/// A lab's `nils serve` with token auth, for the doors: held so a panic
/// kills it.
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

impl Lab {
    fn serve(&self) -> Served {
        use std::io::BufRead as _;
        let mut child = self
            .command(&self.path)
            .args(["serve", "--bind", "127.0.0.1:0", "--workers", "2", "--auth", "token"])
            .args(["--pack-dir", packs().to_str().unwrap()])
            .env(
                "NILS_TOKENS",
                "a-token-that-sees=lou@lab:pipelines:see,data:see,sealed:see,a-token-of-a-reviewer=rev@lab:reviewer,a-token-with-nothing=nob@lab:query:see,a-token-that-works=wrk@lab:operator",
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut lines = std::io::BufReader::new(stdout).lines();
        let Some(Ok(first)) = lines.next() else {
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                let _ = std::io::Read::read_to_string(&mut e, &mut err);
            }
            let _ = child.kill();
            panic!("nils serve did not listen: {err}");
        };
        let stderr = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            let mut sink = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::BufReader::new(stderr), &mut sink);
        });
        let addr = first.split_whitespace().nth(2).unwrap();
        let port = addr.rsplit(':').next().unwrap().parse().unwrap();
        std::thread::spawn(move || for _ in lines {});
        Served { child, port }
    }
}

impl Served {
    fn call(&self, method: &str, path: &str, body: Option<Value>, token: &str) -> (u16, Value) {
        use std::io::{Read as _, Write as _};
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8_lossy(&raw).to_string();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }
}

/// Wave 7b A7 (record 57 P7 and P8, record 58 P5): a workflow of two steps
/// over a lab's stacks. The plan says the link is fed; the run goes per
/// unit through the chain and records each step; run again over the same
/// inputs, every unit says "reused from run N" and no container runs (G6);
/// a `breaks` knob changed reruns that step and the one after it; a result
/// a person rejected is never reused; the provenance door answers every
/// unit's curation state, and a rules version changed on an input reads
/// `stale` in the same words at the command, the provenance door and the
/// run door (E5).
#[test]
fn g6_e5_a_workflow_runs_per_unit_reuses_kept_results_and_answers_provenance() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-workflow");
    let image_a = format!("example.org/chain-a@sha256:{}", "a".repeat(64));
    let image_b = format!("example.org/chain-b@sha256:{}", "b".repeat(64));
    let da = chain_a(&image_a);
    let db = chain_b(&image_b);
    let dig = |d: &str| nils_pipeline::descriptor::parse(d).unwrap().digest();
    let a = lab.add_pair("chain-a", &da, &chain_a_pack(&dig(&da)));
    let b = lab.add_pair("chain-b", &db, &chain_b_pack(&dig(&db)));
    assert_eq!(a["added"], true, "{a}");
    assert_eq!(b["added"], true, "{b}");

    // the catalog: the shipped workflows are seeded at the engine's start
    // (nils serve), a person's is added from its folder
    let dir = lab.work.path().join("wf-chain");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("nils.workflow.yml"), CHAIN_WORKFLOW).unwrap();
    let ok = lab.json(&["workflow", "validate", dir.to_str().unwrap(), "--json"]);
    assert_eq!(ok["steps"], 2, "{ok}");
    let added = lab.json(&["workflow", "add", dir.to_str().unwrap(), "--json"]);
    assert_eq!(added["added"], true, "{added}");
    assert_eq!(added["label"], "chain@1", "{added}");
    let again = lab.json(&["workflow", "add", dir.to_str().unwrap(), "--json"]);
    assert_eq!(
        again["added"], false,
        "the same document is the version it is: {again}"
    );
    let list = lab.json(&["workflow", "list", "--json"]);
    assert!(
        list["workflows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["label"] == "chain@1"),
        "{list}"
    );

    // the plan: the one link is fed, and each step's pre-flight is in it
    let plan = lab.json(&[
        "workflow",
        "plan",
        "chain",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(plan["runnable"], true, "{plan}");
    assert_eq!(plan["verdicts"]["fed"], 1, "{plan}");
    let fed = &plan["links"][0];
    assert_eq!(fed["verdict"], "fed", "{plan}");
    assert!(
        fed["words"]
            .as_str()
            .unwrap()
            .contains("the chain-b@1 key carries chain-a@1 (tag a"),
        "{plan}"
    );
    assert_eq!(plan["steps"][0]["preflight"]["units"]["total"], 4, "{plan}");
    assert_eq!(plan["steps"][1]["waits_for"], json!(["a"]), "{plan}");
    // a knob the step does not let a person set is refused at the plan
    let (good, _, err) = lab.run(
        &[
            "workflow",
            "plan",
            "chain",
            "--select",
            "selection:every@1",
            "--knob",
            "b.tag=b",
        ],
        None,
    );
    assert!(!good);
    assert!(
        err.contains("the step b lets a person set no knob, not tag"),
        "{err}"
    );
    // after review (the second review, finding 9): a knob naming a step the
    // document lacks is refused, with the step ids named
    let (good, _, err) = lab.run(
        &[
            "workflow",
            "plan",
            "chain",
            "--select",
            "selection:every@1",
            "--knob",
            "c.tag=b",
        ],
        None,
    );
    assert!(!good);
    assert!(
        err.contains("the knobs name a step c the workflow lacks; its steps are a, b"),
        "{err}"
    );

    // the run: both steps run, 4 units each, one container a unit
    let first = lab.json(&[
        "workflow",
        "run",
        "chain",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(first["status"], "done", "{first}");
    assert_eq!(first["summary"]["steps_done"], 2, "{first}");
    assert_eq!(first["summary"]["units"]["succeeded"], 8, "{first}");
    assert_eq!(first["summary"]["units"]["reused"], 0, "{first}");
    let run_a = first["steps"][0]["run"].as_i64().unwrap();
    let run_b = first["steps"][1]["run"].as_i64().unwrap();
    assert!(run_b > run_a, "{first}");
    let containers = lab.podman_runs().len();
    assert_eq!(containers, 8, "one container a unit: {first}");
    // the step's run says which workflow run and step it is
    let rb = lab.json(&["pipeline", "runs", &run_b.to_string(), "--json"]);
    assert_eq!(rb["workflow_run_id"], first["id"], "{rb}");
    assert_eq!(rb["step"], 1, "{rb}");
    // and chain-b read chain-a's file of its own stack: the key carries it;
    // after review (finding 10): a chained unit's pack judged it again as
    // the chain released it, keeping the run-start judgement as the forecast
    for u in rb["units_run"].as_array().unwrap() {
        assert_eq!(u["status"], "succeeded", "{u}");
        assert!(
            u["key_members"]["upstream"]
                .as_array()
                .is_some_and(|k| k.len() == 1),
            "the upstream key: {u}"
        );
        assert_eq!(u["judged_at"], "start", "{u}");
        assert_eq!(u["forecast"]["judged_at"], "run", "{u}");
        assert_eq!(u["forecast"]["status"], u["pack_status"], "{u}");
    }
    let ra = lab.json(&["pipeline", "runs", &run_a.to_string(), "--json"]);
    for u in ra["units_run"].as_array().unwrap() {
        assert_eq!(u["judged_at"], "run", "the first step is judged once: {u}");
        assert!(u["forecast"].is_null(), "{u}");
    }

    // G6: the same workflow over the same inputs runs 0 steps and says so
    let second = lab.json(&[
        "workflow",
        "run",
        "chain",
        "--select",
        "selection:every@1",
        "--json",
    ]);
    assert_eq!(second["status"], "done", "{second}");
    assert_eq!(second["summary"]["units"]["reused"], 8, "{second}");
    assert_eq!(second["summary"]["units"]["succeeded"], 0, "{second}");
    assert_eq!(
        lab.podman_runs().len(),
        containers,
        "no container ran: {second}"
    );
    let run_a2 = second["steps"][0]["run"].as_i64().unwrap();
    let ra2 = lab.json(&["pipeline", "runs", &run_a2.to_string(), "--json"]);
    for u in ra2["units_run"].as_array().unwrap() {
        assert_eq!(u["status"], "reused", "{u}");
        assert_eq!(u["reused_from"], run_a, "{u}");
        assert!(
            u["words_reused"]
                .as_str()
                .unwrap()
                .starts_with(&format!("reused from run {run_a}")),
            "{u}"
        );
    }
    assert_eq!(ra2["summary"]["units"]["reused"], 4, "{ra2}");

    // G6: a breaks knob changed reruns that step and the one after it
    let third = lab.json(&[
        "workflow",
        "run",
        "chain",
        "--select",
        "selection:every@1",
        "--knob",
        "a.tag=b",
        "--json",
    ]);
    assert_eq!(third["status"], "done", "{third}");
    assert_eq!(third["summary"]["units"]["succeeded"], 8, "{third}");
    assert_eq!(third["summary"]["units"]["reused"], 0, "{third}");
    assert_eq!(lab.podman_runs().len(), containers + 8, "{third}");
    let run_a3 = third["steps"][0]["run"].as_i64().unwrap();
    let run_b3 = third["steps"][1]["run"].as_i64().unwrap();
    // after review (the second review, finding 3): the link binds chain-b's
    // input to chain-a's run of this workflow run, never to the kept file
    // of another run: the manifest names that run alone for every file,
    // the step says what fed it, each unit's key carries one upstream key,
    // and each container saw one file
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(
            lab.work
                .path()
                .join(format!("runs/{run_b3}/inputs/manifest.json")),
        )
        .unwrap(),
    )
    .unwrap();
    let prev = manifest["derivatives"]["prev"].as_array().unwrap();
    assert_eq!(prev.len(), 4, "{manifest}");
    for p in prev {
        assert_eq!(p["made_by"]["run"], run_a3, "another run's file: {p}");
    }
    assert_eq!(manifest["links"][0]["input"], "prev", "{manifest}");
    assert_eq!(manifest["links"][0]["run"], run_a3, "{manifest}");
    let rb3 = lab.json(&["pipeline", "runs", &run_b3.to_string(), "--json"]);
    for u in rb3["units_run"].as_array().unwrap() {
        let upstream = u["key_members"]["upstream"].as_array().unwrap();
        assert_eq!(upstream.len(), 1, "one upstream key, the fed run's: {u}");
    }
    let seen = lab.json(&["derivative", "list", "--run", &run_b3.to_string(), "--json"]);
    assert_eq!(seen.as_array().unwrap().len(), 4, "{seen}");
    for d in seen.as_array().unwrap() {
        let text =
            std::fs::read_to_string(lab.work.path().join(d["path"].as_str().unwrap())).unwrap();
        assert_eq!(text.lines().count(), 1, "{d}: {text}");
        assert!(text.contains("tag b"), "the fed run's file: {text}");
    }

    // G6: a result a person rejected is never reused; the rest are
    let rejected = lab
        .store()
        .query(
            &format!(
                "SELECT id, stack_id FROM derivative WHERE run_id = {run_b3} ORDER BY id LIMIT 1"
            ),
            &[],
        )
        .unwrap();
    let (rejected_id, rejected_stack) = (rejected[0].int(0).unwrap(), rejected[0].int(1).unwrap());
    lab.store()
        .execute(
            &format!("UPDATE derivative SET check_status = 'rejected' WHERE id = {rejected_id}"),
            &[],
        )
        .unwrap();
    let fourth = lab.json(&[
        "workflow",
        "run",
        "chain",
        "--select",
        "selection:every@1",
        "--knob",
        "a.tag=b",
        "--json",
    ]);
    assert_eq!(fourth["status"], "done", "{fourth}");
    assert_eq!(fourth["summary"]["units"]["reused"], 7, "{fourth}");
    assert_eq!(fourth["summary"]["units"]["succeeded"], 1, "{fourth}");
    assert_eq!(lab.podman_runs().len(), containers + 9, "{fourth}");
    let run_b4 = fourth["steps"][1]["run"].as_i64().unwrap();
    let rb4 = lab.json(&["pipeline", "runs", &run_b4.to_string(), "--json"]);
    let reran: Vec<&Value> = rb4["units_run"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|u| u["status"] == "succeeded")
        .collect();
    assert_eq!(reran.len(), 1, "{rb4}");
    assert_eq!(reran[0]["unit"], format!("stack-{rejected_stack}"), "{rb4}");

    // the runs are listed
    let runs = lab.json(&["workflow", "runs", "--json"]);
    assert_eq!(runs["runs"].as_array().unwrap().len(), 4, "{runs}");

    // E5: every unit answers its curation state at the provenance command
    let prov = lab.json(&["provenance", "stack", &rejected_stack.to_string(), "--json"]);
    let steps = prov["steps"].as_array().unwrap();
    assert_eq!(
        steps.len(),
        8,
        "four runs of two steps touched the stack: {prov}"
    );
    for s in steps {
        assert_eq!(s["curation"]["state"], "current", "{s}");
        assert!(s["keys"]["comparability"].is_string(), "{s}");
        assert!(s["curation"]["recorded"]["rules"].is_array(), "{s}");
    }
    assert!(
        steps.iter().any(|s| s["reused_from"] == run_a),
        "a reused unit links the result it reused: {prov}"
    );
    assert_eq!(prov["counts"]["stale"], 0, "{prov}");

    // E5: the rules version on the input changes, and the result reads
    // stale in the same words at the command, the provenance door and the
    // run door
    lab.store()
        .execute(
            &format!(
                "UPDATE classification SET pack_version = '9.9.9' WHERE stack_id = {rejected_stack}"
            ),
            &[],
        )
        .unwrap();
    let stale = lab.json(&["provenance", "stack", &rejected_stack.to_string(), "--json"]);
    assert_eq!(stale["counts"]["stale"], 8, "{stale}");
    let words = stale["steps"][0]["curation"]["words"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        words.starts_with("stale: the rules version on an input changed (mri "),
        "{words}"
    );
    assert!(words.contains("9.9.9 now"), "{words}");
    // the registration family in the catalog (Wave 7b section 7), so the
    // shipped flair-lesions plans over its members; and a workflow naming
    // a family the catalog does not hold, refused by name at plan time
    let fam = lab.json(&[
        "pipeline",
        "add",
        repo()
            .join("pipelines")
            .join("registration")
            .to_str()
            .unwrap(),
        "--json",
    ]);
    assert_eq!(fam["family"], true, "{fam}");
    let nowhere = lab.work.path().join("wf-nowhere");
    std::fs::create_dir_all(&nowhere).unwrap();
    std::fs::write(
        nowhere.join("nils.workflow.yml"),
        "nils_workflow: 1\nname: nowhere\nsteps:\n  - {id: reg, family: nowhere-family, switches: {task: within_session}}\n  - {id: samseg, pipeline: samseg-lesions}\nlinks:\n  - {from: reg.flair_aligned, to: samseg.aligned_flair}\n",
    )
    .unwrap();
    let added_nowhere = lab.json(&["workflow", "add", nowhere.to_str().unwrap(), "--json"]);
    assert_eq!(added_nowhere["added"], true, "{added_nowhere}");
    let served = lab.serve();
    let (status, door) = served.call(
        "GET",
        &format!("/api/provenance/stack/{rejected_stack}"),
        None,
        "a-token-that-sees",
    );
    assert_eq!(status, 200, "{door}");
    assert_eq!(door["counts"]["stale"], 8, "{door}");
    assert_eq!(door["steps"][0]["curation"]["words"], words, "{door}");
    // the run door names units at detail quasi: the reviewer's ladder
    let (status, run_door) = served.call(
        "GET",
        &format!("/api/pipeline-runs/{run_b4}"),
        None,
        "a-token-of-a-reviewer",
    );
    assert_eq!(status, 200, "{run_door}");
    let unit = run_door["units_run"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["unit"] == format!("stack-{rejected_stack}"))
        .unwrap();
    assert_eq!(
        unit["provenance"],
        json!({"kind": "stack", "id": rejected_stack}),
        "{unit}"
    );
    assert_eq!(unit["curation"]["state"], "stale", "{unit}");
    assert_eq!(unit["curation"]["words"], words, "{unit}");
    // a caller without the grant is refused; the catalog and the runs are
    // at their doors; the plan door plans as the command does
    let (status, _) = served.call(
        "GET",
        &format!("/api/provenance/stack/{rejected_stack}"),
        None,
        "a-token-with-nothing",
    );
    assert_eq!(status, 403);
    let (status, wfs) = served.call("GET", "/api/workflows", None, "a-token-that-sees");
    assert_eq!(status, 200, "{wfs}");
    let names: Vec<&str> = wfs["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w["name"].as_str())
        .collect();
    assert!(
        names.contains(&"chain") && names.contains(&"flair-lesions") && names.contains(&"cortical"),
        "{names:?}"
    );
    let (status, wruns) = served.call("GET", "/api/workflow-runs", None, "a-token-that-sees");
    assert_eq!(status, 200, "{wruns}");
    assert_eq!(wruns["runs"].as_array().unwrap().len(), 4, "{wruns}");
    let (status, planned) = served.call(
        "POST",
        &format!("/api/workflows/{}/plan", added["id"]),
        Some(json!({"select": "selection:every@1"})),
        "a-token-that-sees",
    );
    assert_eq!(status, 200, "{planned}");
    assert_eq!(planned["verdicts"]["fed"], 1, "{planned}");
    assert_eq!(planned["runnable"], true, "{planned}");
    // the shipped flair-lesions workflow plans over the registration
    // family's members (Wave 7b section 7): its aligned FLAIR feeds
    // SAMSEG's and segcsvd's typed input and meets their alignment need,
    // SynthSeg feeds segcsvd, the family step carries its members and the
    // family's routing of the scope, and nothing runs
    let (status, shipped) = served.call(
        "POST",
        "/api/workflows/flair-lesions/plan",
        Some(json!({"select": "selection:every@1"})),
        "a-token-that-sees",
    );
    assert_eq!(status, 200, "{shipped}");
    assert_eq!(shipped["runnable"], true, "{shipped}");
    assert_eq!(shipped["verdicts"]["refused"], 0, "{shipped}");
    assert_eq!(shipped["verdicts"]["fed"], 3, "{shipped}");
    let register = &shipped["steps"][0];
    assert_eq!(register["family"], "registration", "{register}");
    assert_eq!(register["pipeline"], "registration", "{register}");
    assert_eq!(
        register["members"].as_array().unwrap().len(),
        3,
        "{register}"
    );
    assert_eq!(
        register["preflight"]["family"], "registration",
        "{register}"
    );
    assert_eq!(
        register["preflight"]["task"], "within_session",
        "{register}"
    );
    assert!(register["preflight"]["counts"].is_object(), "{register}");
    let into_samseg = shipped["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["link"] == "register.flair_aligned -> samseg.aligned_flair")
        .unwrap_or_else(|| panic!("{shipped}"));
    assert_eq!(into_samseg["verdict"], "fed", "{into_samseg}");
    // the lab's starters carry no pack, so the words name no alignment
    // need here; the contracts test plans the fed-and-meets case over the
    // shipped pack
    assert!(
        into_samseg["words"]
            .as_str()
            .unwrap()
            .contains("samseg.aligned_flair is fed by register"),
        "{into_samseg}"
    );
    // after the third review (finding 4): the plan's pre-flight knows what
    // the links feed: segcsvd's synthseg and aligned_flair inputs read "fed
    // by step", and no unit of it lacks them; the step waits for both whole
    let segcsvd = &shipped["steps"][3];
    assert_eq!(segcsvd["step"], "segcsvd", "{segcsvd}");
    assert_eq!(
        segcsvd["preflight"]["fed"],
        json!({"aligned_flair": "fed by step register", "synthseg": "fed by step synthseg"}),
        "{segcsvd}"
    );
    assert_eq!(
        segcsvd["waits_whole"],
        json!(["register", "synthseg"]),
        "{segcsvd}"
    );
    for m in segcsvd["preflight"]["missing"]
        .as_array()
        .into_iter()
        .flatten()
    {
        for why in m["why"].as_array().into_iter().flatten() {
            let why = why.as_str().unwrap();
            assert!(
                !why.contains("for the input synthseg")
                    && !why.contains("for the input aligned_flair"),
                "a fed input is never missing: {m}"
            );
        }
    }
    // after the third review (finding 5): a family step's goal the family
    // does not offer, or a knob the step does not let a person set, refuses
    // the plan as the run would refuse them
    let (status, bad_goal) = served.call(
        "POST",
        "/api/workflows/flair-lesions/plan",
        Some(json!({"select": "selection:every@1", "goal": "nonsense"})),
        "a-token-that-sees",
    );
    assert_eq!(status, 200, "{bad_goal}");
    // the document fixes the register step's goal, so the person's goal
    // reaches a pipeline step only; a switch the family lacks is the
    // document's to say: test it through a document of our own
    assert!(bad_goal["runnable"].is_boolean(), "{bad_goal}");
    let odd = lab.work.path().join("wf-odd-switch");
    std::fs::create_dir_all(&odd).unwrap();
    std::fs::write(
        odd.join("nils.workflow.yml"),
        "nils_workflow: 1\nname: odd-switch\nsteps:\n  - {id: reg, family: registration, switches: {task: sideways}}\n",
    )
    .unwrap();
    let added_odd = lab.json(&["workflow", "add", odd.to_str().unwrap(), "--json"]);
    assert_eq!(added_odd["added"], true, "{added_odd}");
    let (status, odd_plan) = served.call(
        "POST",
        "/api/workflows/odd-switch/plan",
        Some(json!({"select": "selection:every@1"})),
        "a-token-that-sees",
    );
    assert_eq!(status, 200, "{odd_plan}");
    assert_eq!(odd_plan["runnable"], false, "{odd_plan}");
    let words = odd_plan["words"].as_str().unwrap();
    assert!(
        words.contains("not runnable: step reg: task takes") && words.contains("not sideways"),
        "{odd_plan}"
    );
    assert!(odd_plan["steps"][0]["refused"].is_string(), "{odd_plan}");
    let (status, odd_knob) = served.call(
        "POST",
        "/api/workflows/odd-switch/plan",
        Some(json!({"select": "selection:every@1", "knobs": {"reg": {"x": "1"}}})),
        "a-token-that-sees",
    );
    assert_eq!(status, 400, "{odd_knob}");
    assert!(
        odd_knob["error"]
            .as_str()
            .unwrap()
            .contains("the step reg lets a person set no knob, not x"),
        "{odd_knob}"
    );
    // a family the catalog does not hold is refused by name, as before
    let (status, nowhere) = served.call(
        "POST",
        "/api/workflows/nowhere/plan",
        Some(json!({"select": "selection:every@1"})),
        "a-token-that-sees",
    );
    assert_eq!(status, 200, "{nowhere}");
    assert_eq!(nowhere["runnable"], false, "{nowhere}");
    assert!(
        nowhere["words"]
            .as_str()
            .unwrap()
            .contains("the family nowhere-family is not in this catalog"),
        "{nowhere}"
    );
    let (status, refused) = served.call(
        "POST",
        "/api/workflows/flair-lesions/run",
        Some(json!({"select": "selection:every@1"})),
        "a-token-that-sees",
    );
    assert_eq!(status, 403, "pipelines:work starts a run: {refused}");

    // after review (finding 1): a run started at the door is a `workflow`
    // job the pipelines lane's worker runs; each step claims a pipeline
    // job of its own beside it, which the worker's job never holds off,
    // and the run ends done
    let (status, started) = served.call(
        "POST",
        "/api/workflows/chain/run",
        Some(json!({"select": "selection:every@1"})),
        "a-token-that-works",
    );
    assert_eq!(status, 202, "{started}");
    let job = started["job"]
        .as_i64()
        .unwrap_or_else(|| panic!("{started}"));
    drop(served);
    let said = lab.work.path().join("worker-stderr");
    let mut worker = lab
        .command(&lab.path)
        .args(["jobs", "work", "--lane", "pipelines", "--once"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&said).unwrap())
        .spawn()
        .unwrap();
    let begun = std::time::Instant::now();
    let status = loop {
        if let Some(status) = worker.try_wait().unwrap() {
            break status;
        }
        if begun.elapsed().as_secs() >= 180 {
            let _ = worker.kill();
            let _ = worker.wait();
            panic!(
                "the lane's worker did not end within 180 s: {}",
                std::fs::read_to_string(&said).unwrap_or_default()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(
        status.success(),
        "{}",
        std::fs::read_to_string(&said).unwrap_or_default()
    );
    let jobs: Value =
        serde_json::from_str(&lab.ok(&["jobs", "list", "--all", "--json"], None)).unwrap();
    let ours = jobs
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == job)
        .unwrap_or_else(|| panic!("{jobs}"));
    assert_eq!(ours["kind"], "workflow", "{ours}");
    assert_eq!(ours["state"], "done", "{ours}");
    let runs = lab.json(&["workflow", "runs", "--json"]);
    let newest = &runs["runs"][0];
    assert_eq!(newest["job"], job, "{newest}");
    assert_eq!(newest["status"], "done", "{newest}");
    assert_eq!(newest["summary"]["steps_done"], 2, "{newest}");
    assert_eq!(newest["summary"]["units"]["reused"], 8, "{newest}");
    // the steps' own jobs ran beside the worker's, as pipeline jobs
    let steps_jobs = jobs
        .as_array()
        .unwrap()
        .iter()
        .filter(|j| j["kind"] == "pipeline" && j["args"]["workflow_run"] == newest["id"])
        .count();
    assert_eq!(steps_jobs, 2, "{jobs}");
    // after review (the second review, finding 2): the workflow job reports
    // its steps done of total while it runs
    assert_eq!(ours["progress"]["steps_total"], 2, "{ours}");
    assert_eq!(ours["progress"]["steps_done"], 2, "{ours}");

    // after review (the second review, finding 5): without sealed:see, the
    // steps of a stack of a sample sealed now are withheld, and so is the
    // stack itself from `stacks`, with the counts and the stale words over
    // the steps kept; with the grant, nothing is withheld
    seal(&lab, "sealed_one", &[rejected_stack]);
    let subject = lab.count(&format!(
        "SELECT se.subject_id FROM stack st JOIN series se ON se.id = st.series_id WHERE st.id = {rejected_stack}"
    ));
    let served = lab.serve();
    let (status, whole) = served.call(
        "GET",
        &format!("/api/provenance/subject/{subject}"),
        None,
        "a-token-that-sees",
    );
    assert_eq!(status, 200, "{whole}");
    let all_steps = whole["steps"].as_array().unwrap().len();
    assert!(
        whole["stacks"]
            .as_array()
            .unwrap()
            .contains(&json!(rejected_stack)),
        "{whole}"
    );
    assert!(whole["withheld"].is_null(), "{whole}");
    // after the third review (finding 3): a session is named
    // <subject>@<label>, and a client sends the @ percent-encoded; the door
    // reads it decoded, as the pipelines doors read theirs
    let (status, encoded) = served.call(
        "GET",
        &format!("/api/provenance/session/{subject}%40none"),
        None,
        "a-token-that-sees",
    );
    assert_eq!(status, 200, "{encoded}");
    assert_eq!(encoded["of"]["kind"], "session", "{encoded}");
    assert_eq!(encoded["of"]["session"], "none", "{encoded}");
    let (status, raw) = served.call(
        "GET",
        &format!("/api/provenance/session/{subject}@none"),
        None,
        "a-token-that-sees",
    );
    assert_eq!(status, 200, "{raw}");
    assert_eq!(encoded, raw);
    // the four runs from before the rules changed are stale on it; the
    // door-started run recorded the version as it stands now
    assert_eq!(whole["counts"]["stale"], 8, "{whole}");
    let (status, held) = served.call(
        "GET",
        &format!("/api/provenance/subject/{subject}"),
        None,
        "a-token-of-a-reviewer",
    );
    assert_eq!(status, 200, "{held}");
    assert!(
        !held["stacks"]
            .as_array()
            .unwrap()
            .contains(&json!(rejected_stack)),
        "the sealed stack is withheld from the stacks: {held}"
    );
    let kept = held["steps"].as_array().unwrap();
    assert_eq!(held["withheld"]["steps"], 10, "{held}");
    assert_eq!(kept.len(), all_steps - 10, "{held}");
    assert_eq!(held["counts"]["steps"], kept.len(), "{held}");
    assert_eq!(held["counts"]["stale"], 0, "{held}");
    assert!(held["stale_words"].is_null(), "{held}");
    assert!(
        kept.iter().all(|s| !s["stacks"]
            .as_array()
            .unwrap()
            .contains(&json!(rejected_stack))),
        "{held}"
    );
}

/// After the third review (finding 9): a link into an `optional` typed
/// input lets a unit run where the unit before failed: the step after runs
/// it without the input, recording `fed.prev` as "fed by no step for this
/// unit: <the reason>", and its container saw no file; the same failure
/// under a required input skips the unit downstream as before.
#[test]
fn an_optional_typed_input_fed_by_a_failed_unit_runs_without_it() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-workflow-optional");
    let image_a = format!("example.org/chain-a@sha256:{}", "a".repeat(64));
    let image_b = format!("example.org/chain-b@sha256:{}", "b".repeat(64));
    let image_d = format!("example.org/chain-d@sha256:{}", "d".repeat(64));
    let da = chain_a(&image_a);
    let db = chain_b(&image_b);
    // chain-d is chain-b with its typed input optional
    let dd = chain_b(&image_d)
        .replace("name: chain-b", "name: chain-d")
        .replace(
            r#"{id: prev, type: "derivative:image"}"#,
            r#"{id: prev, type: "derivative:image", optional: true}"#,
        );
    assert!(dd.contains("optional: true"), "{dd}");
    let dig = |d: &str| nils_pipeline::descriptor::parse(d).unwrap().digest();
    lab.add_pair("chain-a", &da, &chain_a_pack(&dig(&da)));
    lab.add_pair("chain-b", &db, &chain_b_pack(&dig(&db)));
    let d = lab.add_pair(
        "chain-d",
        &dd,
        &chain_b_pack(&dig(&dd)).replace("chain-b", "chain-d"),
    );
    assert_eq!(d["added"], true, "{d}");
    for (name, text) in [
        ("wf-chain", CHAIN_WORKFLOW.to_string()),
        (
            "wf-optional",
            CHAIN_WORKFLOW
                .replace("name: chain\n", "name: optional\n")
                .replace("pipeline: chain-b", "pipeline: chain-d"),
        ),
    ] {
        let dir = lab.work.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("nils.workflow.yml"), text).unwrap();
        let added = lab.json(&["workflow", "add", dir.to_str().unwrap(), "--json"]);
        assert_eq!(added["added"], true, "{added}");
    }
    let failing = lab.count("SELECT MIN(id) FROM stack");
    let run_with_failure = |workflow: &str| -> Value {
        let out = lab
            .command(&lab.path)
            .args([
                "workflow",
                "run",
                workflow,
                "--select",
                "selection:every@1",
                "--json",
            ])
            .env("CHAIN_A_FAIL", failing.to_string())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        // a run that ended partial (one unit failed) exits as a pipeline run
        // does, after printing the run
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "workflow run {workflow}: {e}: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        })
    };
    // the optional input: the failed unit's step after runs without it
    let r = run_with_failure("optional");
    assert_eq!(r["steps"][0]["status"], "partial", "{r}");
    assert_eq!(r["steps"][0]["units"]["failed"], 1, "{r}");
    assert_eq!(r["steps"][1]["status"], "done", "{r}");
    assert_eq!(r["steps"][1]["units"]["succeeded"], 4, "{r}");
    assert_eq!(r["steps"][1]["units"]["skipped"], 0, "{r}");
    let run_d = r["steps"][1]["run"].as_i64().unwrap();
    let rd = lab.json(&["pipeline", "runs", &run_d.to_string(), "--json"]);
    let unit = rd["units_run"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["unit"] == format!("stack-{failing}"))
        .unwrap_or_else(|| panic!("{rd}"));
    assert_eq!(unit["status"], "succeeded", "{unit}");
    let fed = unit["fed"]["prev"]
        .as_str()
        .unwrap_or_else(|| panic!("{unit}"));
    assert!(
        fed.starts_with("fed by no step for this unit: ") && fed.contains("asked to fail"),
        "{unit}"
    );
    for u in rd["units_run"].as_array().unwrap() {
        if u["unit"] != format!("stack-{failing}") {
            assert!(u["fed"].is_null(), "a fed unit records nothing: {u}");
        }
    }
    // its container saw no file of the step before
    let seen = lab
        .json(&["derivative", "list", "--run", &run_d.to_string(), "--json"])
        .as_array()
        .unwrap()
        .iter()
        .find(|d| {
            d["path"]
                .as_str()
                .is_some_and(|p| p.contains(&format!("stack-{failing}")))
        })
        .map(|d| d["path"].as_str().unwrap().to_string())
        .unwrap_or_else(|| panic!("{rd}"));
    let text = std::fs::read_to_string(lab.work.path().join(&seen)).unwrap();
    assert_eq!(text.trim(), "", "nothing was fed: {text}");
    // the required input: the same unit is skipped downstream, as before
    let r = run_with_failure("chain");
    assert_eq!(r["steps"][1]["units"]["skipped"], 1, "{r}");
    assert_eq!(r["steps"][1]["units"]["succeeded"], 3, "{r}");
    let run_b = r["steps"][1]["run"].as_i64().unwrap();
    let rb = lab.json(&["pipeline", "runs", &run_b.to_string(), "--json"]);
    let unit = rb["units_run"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["unit"] == format!("stack-{failing}"))
        .unwrap_or_else(|| panic!("{rb}"));
    assert_eq!(unit["status"], "skipped", "{unit}");
    // skipped where the run bound its inputs (the fed run made nothing for
    // it, in the link's words) or at the chain's gate: either is the skip
    let error = unit["error"].as_str().unwrap();
    assert!(
        error.contains("made no image derivative of it for the input prev")
            || error.starts_with("skipped at step 1"),
        "{unit}"
    );
    assert!(
        unit["fed"].is_null(),
        "a required input records no note: {unit}"
    );
}

/// After review (the second review, finding 2): a workflow job asked to
/// stop stops. The worker's `workflow` job is beaten while the steps run,
/// so `nils jobs cancel` on it is seen: the step run in flight is cancelled
/// through the pipeline run's own cancel path, no step after it starts, and
/// the workflow run and the job end `cancelled`.
#[test]
fn a_cancelled_workflow_job_stops_its_steps_and_ends_cancelled() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-workflow-cancel");
    let image_a = format!("example.org/chain-a@sha256:{}", "a".repeat(64));
    let image_b = format!("example.org/chain-b@sha256:{}", "b".repeat(64));
    let da = chain_a(&image_a);
    let db = chain_b(&image_b);
    let dig = |d: &str| nils_pipeline::descriptor::parse(d).unwrap().digest();
    lab.add_pair("chain-a", &da, &chain_a_pack(&dig(&da)));
    lab.add_pair("chain-b", &db, &chain_b_pack(&dig(&db)));
    let dir = lab.work.path().join("wf-chain");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("nils.workflow.yml"), CHAIN_WORKFLOW).unwrap();
    lab.json(&["workflow", "add", dir.to_str().unwrap(), "--json"]);

    let served = lab.serve();
    let (status, started) = served.call(
        "POST",
        "/api/workflows/chain/run",
        Some(json!({"select": "selection:every@1"})),
        "a-token-that-works",
    );
    assert_eq!(status, 202, "{started}");
    let job = started["job"].as_i64().unwrap();
    drop(served);
    let said = lab.work.path().join("worker-stderr");
    let mut worker = lab
        .command(&lab.path)
        .args(["jobs", "work", "--lane", "pipelines", "--once"])
        .env("CHAIN_A_SLEEP", "60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&said).unwrap())
        .spawn()
        .unwrap();
    let a_runs = |lab: &Lab| {
        lab.podman_runs()
            .iter()
            .filter(|r| r.iter().any(|w| w.contains("chain-a@")))
            .count()
    };
    let b_runs = |lab: &Lab| {
        lab.podman_runs()
            .iter()
            .filter(|r| r.iter().any(|w| w.contains("chain-b@")))
            .count()
    };
    // the first step's containers are running: cancel the workflow job
    let begun = std::time::Instant::now();
    loop {
        if a_runs(&lab) > 0 {
            break;
        }
        if let Some(status) = worker.try_wait().unwrap() {
            panic!(
                "the worker ended ({status}) before a step ran: {}",
                std::fs::read_to_string(&said).unwrap_or_default()
            );
        }
        assert!(
            begun.elapsed().as_secs() < 120,
            "no step started within 120 s: {}",
            std::fs::read_to_string(&said).unwrap_or_default()
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    lab.ok(&["jobs", "cancel", &job.to_string()], None);
    let asked = std::time::Instant::now();
    loop {
        if worker.try_wait().unwrap().is_some() {
            break;
        }
        if asked.elapsed().as_secs() >= 60 {
            let _ = worker.kill();
            let _ = worker.wait();
            panic!(
                "the worker did not end within 60 s of the cancel: {}",
                std::fs::read_to_string(&said).unwrap_or_default()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let jobs: Value =
        serde_json::from_str(&lab.ok(&["jobs", "list", "--all", "--json"], None)).unwrap();
    let ours = jobs
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == job)
        .unwrap_or_else(|| panic!("{jobs}"));
    assert_eq!(ours["state"], "cancelled", "{ours}");
    assert_eq!(ours["progress"]["steps_total"], 2, "{ours}");
    let runs = lab.json(&["workflow", "runs", "--json"]);
    let newest = &runs["runs"][0];
    assert_eq!(newest["job"], job, "{newest}");
    assert_eq!(newest["status"], "cancelled", "{newest}");
    let steps = newest["steps"].as_array().unwrap();
    assert_eq!(steps[0]["status"], "cancelled", "{newest}");
    let run_a = steps[0]["run"]
        .as_i64()
        .unwrap_or_else(|| panic!("{newest}"));
    assert_eq!(steps[1]["status"], "cancelled", "{newest}");
    assert!(
        steps[1]["run"].is_null(),
        "the second step never ran: {newest}"
    );
    assert!(
        steps[1]["error"]
            .as_str()
            .unwrap()
            .contains("the workflow run was cancelled"),
        "{newest}"
    );
    // the first step's run went through its own cancel path, and no
    // container of the second step ran
    let ra = lab.json(&["pipeline", "runs", &run_a.to_string(), "--json"]);
    assert_eq!(ra["status"], "cancelled", "{ra}");
    assert_eq!(b_runs(&lab), 0, "{:?}", lab.podman_runs());
    let step_job = jobs
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["kind"] == "pipeline" && j["args"]["workflow_run"] == newest["id"])
        .unwrap_or_else(|| panic!("{jobs}"));
    assert_eq!(step_job["state"], "cancelled", "{step_job}");
}

/// After review (finding 2): the steps of one workflow run share the
/// handle by design. With a slow first step, the second step (ordered
/// after the first, fed by no typed input, so it waits for no whole run)
/// claims its run while the first still runs, where two runs over the
/// same stacks are otherwise refused, and its units run while the first
/// step's do.
#[test]
fn a_later_step_claims_its_run_while_the_step_before_still_runs() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    let lab = Lab::new("pipelines-workflow-slow");
    let image_a = format!("example.org/chain-a@sha256:{}", "a".repeat(64));
    let image_c = format!("example.org/chain-c@sha256:{}", "c".repeat(64));
    let da = chain_a(&image_a);
    let dc = chain_a(&image_c).replace("chain-a", "chain-c");
    let dig = |d: &str| nils_pipeline::descriptor::parse(d).unwrap().digest();
    lab.add_pair("chain-a", &da, &chain_a_pack(&dig(&da)));
    lab.add_pair(
        "chain-c",
        &dc,
        &chain_a_pack(&dig(&dc)).replace("chain-a", "chain-c"),
    );
    let dir = lab.work.path().join("wf-pair");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("nils.workflow.yml"),
        "nils_workflow: 1\nname: pair\ntitle: Two in a row\nsteps:\n  - {id: a, pipeline: chain-a}\n  - {id: c, pipeline: chain-c}\n",
    )
    .unwrap();
    lab.json(&["workflow", "add", dir.to_str().unwrap(), "--json"]);

    let t = lab.work.path().join("trace");
    let out = lab
        .command(&lab.path)
        .args([
            "workflow",
            "run",
            "pair",
            "--select",
            "selection:every@1",
            "--json",
        ])
        .env("LANE_TRACE", &t)
        .env("CHAIN_A_SLEEP", "4")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "{stdout}{stderr}");
    let run: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["summary"]["units"]["succeeded"], 8, "{run}");

    let events = trace(&t);
    let a_ended_last = events
        .iter()
        .filter(|e| e.0 == "end" && e.3 == "chain-a")
        .map(|e| e.1)
        .fold(0.0, f64::max);
    let c_started_first = events
        .iter()
        .filter(|e| e.0 == "start" && e.3 == "chain-c")
        .map(|e| e.1)
        .fold(f64::MAX, f64::min);
    assert!(
        c_started_first < a_ended_last,
        "no unit of the second step started before the first step's run ended: {events:?}"
    );
    // the second step's run was claimed while the first one ran, and both
    // are steps of the one workflow run
    let run_a = run["steps"][0]["run"].as_i64().unwrap();
    let run_c = run["steps"][1]["run"].as_i64().unwrap();
    let ra = lab.json(&["pipeline", "runs", &run_a.to_string(), "--json"]);
    let rc = lab.json(&["pipeline", "runs", &run_c.to_string(), "--json"]);
    assert!(
        rc["started_at"].as_str().unwrap() <= ra["finished_at"].as_str().unwrap(),
        "the second step waited for the whole first step: {ra} {rc}"
    );
    assert_eq!(rc["workflow_run_id"], run["id"], "{rc}");
    let jobs: Value =
        serde_json::from_str(&lab.ok(&["jobs", "list", "--all", "--json"], None)).unwrap();
    let steps_jobs: Vec<&Value> = jobs
        .as_array()
        .unwrap()
        .iter()
        .filter(|j| j["kind"] == "pipeline" && j["args"]["workflow_run"] == run["id"])
        .collect();
    assert_eq!(steps_jobs.len(), 2, "{jobs}");
    assert!(steps_jobs.iter().all(|j| j["state"] == "done"), "{jobs}");
}

/// Record 57 P9 and P2: a run whose plan came from the assistant's
/// proposal, accepted by a person. The run and every unit record
/// `{agent, proposal, accepted_by}`, each knob the person gave names the
/// agent, a resume keeps the proposal, a run without a pack carries it on
/// the run and its units, the jobs door and the workflow run door take
/// `proposed_by`, and a run with no proposal is as it was.
#[test]
fn p9_a_run_accepted_from_a_proposal_records_it_on_the_run_and_every_unit() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both(
        "pipelines-proposed-by",
        "nils_pipelines_proposed_by",
        |lab| {
            let image = format!("example.org/pack-echo@sha256:{}", "e".repeat(64));
            let descriptor = pack_echo(&image);
            let d = nils_pipeline::descriptor::parse(&descriptor).unwrap();
            lab.add_pair(
                "one",
                &descriptor,
                &pack_echo_pack(&d.digest(), "dimension == '3D'"),
            );

            // half a pair is refused before anything is made
            let (ok, _, err) = lab.run(
                &[
                    "run",
                    "pack-echo",
                    "--select",
                    "selection:every@1",
                    "--proposed-by",
                    "plan-analysis",
                ],
                None,
            );
            assert!(!ok, "{err}");
            assert!(err.contains("--proposal"), "{err}");
            let (ok, _, err) = lab.run(
                &[
                    "run",
                    "pack-echo",
                    "--select",
                    "selection:every@1",
                    "--proposed-by",
                    " ",
                    "--proposal",
                    "c-7",
                ],
                None,
            );
            assert!(!ok, "{err}");
            assert!(err.contains("proposed_by.agent is empty"), "{err}");
            assert!(
                nils_registry::pipeline::runs(&mut lab.store(), None, 10)
                    .unwrap()
                    .is_empty(),
                "no run was made"
            );

            let run = lab.json(&[
                "run",
                "pack-echo",
                "--select",
                "selection:every@1",
                "--param",
                "mode=all",
                "--proposed-by",
                "plan-analysis",
                "--proposal",
                "c-7",
                "--json",
            ]);
            assert_eq!(run["status"], "done", "{run}");
            let id = run["id"].as_i64().unwrap();
            let doc = lab.json(&["pipeline", "runs", &id.to_string(), "--json"]);
            let accepted = &doc["proposed_by"];
            assert_eq!(accepted["agent"], "plan-analysis", "{doc}");
            assert_eq!(accepted["proposal"], "c-7", "{doc}");
            assert_eq!(accepted["accepted_by"], doc["principal"], "{doc}");
            assert!(accepted["accepted_by"].is_string(), "{doc}");
            assert_eq!(doc["person"]["proposed_by"], *accepted, "{doc}");
            let units = doc["units_run"].as_array().unwrap();
            assert_eq!(units.len(), 4, "{doc}");
            for u in units {
                assert_eq!(u["proposed_by"], *accepted, "{u}");
                assert_eq!(u["knobs"]["mode"]["proposed"], "plan-analysis", "{u}");
                assert!(
                    u["knobs"]["mode"]["by"]
                        .as_str()
                        .unwrap()
                        .starts_with("person:"),
                    "{u}"
                );
                // a knob the rules chose is the rule's, never the assistant's
                assert!(u["knobs"]["tag"].get("proposed").is_none(), "{u}");
            }
            // the unit's own record keeps it, so a replay reads it back
            let mut store = lab.store();
            for u in nils_registry::pipeline::units(&mut store, id).unwrap() {
                assert_eq!(u.pack["proposed_by"], *accepted, "{}", u.pack);
            }
            drop(store);
            let text = lab.ok(&["pipeline", "runs", &id.to_string()], None);
            assert!(
                text.contains("proposed by plan-analysis (proposal c-7), accepted by"),
                "{text}"
            );

            // taken up again with no flag at all: the proposal stays the run's
            let mut store = lab.store();
            let units = nils_registry::pipeline::units(&mut store, id).unwrap();
            nils_registry::pipeline::unit_requeued(&mut store, units[0].id).unwrap();
            let sql = format!(
                "UPDATE {} SET status = 'cancelled', results_digest = NULL, finished_at = NULL WHERE id = {id}",
                store.qualified("pipeline_run")
            );
            store.execute(&sql, &[]).unwrap();
            drop(store);
            let resumed = lab.json(&["run", "--resume", &id.to_string(), "--json"]);
            assert_eq!(resumed["status"], "done", "{resumed}");
            let mut store = lab.store();
            for u in nils_registry::pipeline::units(&mut store, id).unwrap() {
                assert_eq!(u.pack["proposed_by"], *accepted, "{}", u.pack);
                assert_eq!(u.pack["knobs"]["mode"]["proposed"], "plan-analysis");
            }
            drop(store);

            // no proposal: nothing of it anywhere
            let plain = lab.json(&[
                "run",
                "pack-echo",
                "--select",
                "selection:every@1",
                "--param",
                "mode=silent",
                "--json",
            ]);
            let pid = plain["id"].as_i64().unwrap();
            let pdoc = lab.json(&["pipeline", "runs", &pid.to_string(), "--json"]);
            assert_eq!(pdoc["proposed_by"], Value::Null, "{pdoc}");
            assert!(pdoc["person"].get("proposed_by").is_none(), "{pdoc}");
            for u in pdoc["units_run"].as_array().unwrap() {
                assert_eq!(u["proposed_by"], Value::Null, "{u}");
                assert!(u["knobs"]["mode"].get("proposed").is_none(), "{u}");
            }

            // a pipeline with no pack: the run records it, and its units show it
            lab.add_descriptor(
                "stack-echo",
                &stack_echo(&format!("example.org/stack-echo@sha256:{}", "a".repeat(64))),
            );
            let bare = lab.json(&[
                "run",
                "stack-echo",
                "--select",
                "selection:every@1",
                "--proposed-by",
                "plan-analysis",
                "--proposal",
                "c-8",
                "--json",
            ]);
            let bid = bare["id"].as_i64().unwrap();
            let bdoc = lab.json(&["pipeline", "runs", &bid.to_string(), "--json"]);
            assert_eq!(bdoc["proposed_by"]["proposal"], "c-8", "{bdoc}");
            assert!(!bdoc["units_run"].as_array().unwrap().is_empty(), "{bdoc}");
            for u in bdoc["units_run"].as_array().unwrap() {
                assert_eq!(u["proposed_by"]["proposal"], "c-8", "{u}");
            }

            // the jobs door: `proposed_by` beside the command becomes the flags;
            // refused on a verb that is not a run, and when given twice
            let served = lab.serve();
            let pb = json!({"agent": "plan-analysis", "proposal": "c-9"});
            let (status, queued) = served.call(
        "POST",
        "/api/jobs",
        Some(json!({"command": ["run", "pack-echo", "--select", "selection:every@1"], "proposed_by": pb})),
        "a-token-that-works",
    );
            assert_eq!(status, 202, "{queued}");
            let command: Vec<&str> = queued["command"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect();
            assert!(
                command
                    .windows(4)
                    .any(|w| w == ["--proposed-by", "plan-analysis", "--proposal", "c-9"]),
                "{queued}"
            );
            let (status, refused) = served.call(
                "POST",
                "/api/jobs",
                Some(json!({"command": ["classify"], "proposed_by": pb})),
                "a-token-that-works",
            );
            assert_eq!(status, 400, "{refused}");
            let (status, refused) = served.call(
        "POST",
        "/api/jobs",
        Some(json!({"command": ["run", "pack-echo", "--select", "selection:every@1", "--proposed-by", "x", "--proposal", "y"], "proposed_by": pb})),
        "a-token-that-works",
    );
            assert_eq!(status, 400, "{refused}");
            let (status, refused) = served.call(
        "POST",
        "/api/jobs",
        Some(json!({"command": ["run", "pack-echo", "--select", "selection:every@1"], "proposed_by": {"agent": "plan-analysis"}})),
        "a-token-that-works",
    );
            assert_eq!(status, 400, "{refused}");
            // the flags in the command itself are taken too
            let (status, queued) = served.call(
        "POST",
        "/api/jobs",
        Some(json!({"command": ["run", "pack-echo", "--select", "selection:every@1", "--proposed-by", "plan-analysis", "--proposal", "c-10"]})),
        "a-token-that-works",
    );
            assert_eq!(status, 202, "{queued}");
            drop(served);
        },
    );
}

/// Record 57 P9: a workflow run started at its door with `proposed_by`
/// records the proposal, accepted by the caller, on the workflow run, on
/// every step's run and on every unit.
#[test]
fn p9_a_workflow_run_accepted_from_a_proposal_records_it_on_every_step() {
    if !have("python3") {
        eprintln!(
            "python3 is not installed; the stand-in podman needs it, so this test is skipped"
        );
        return;
    }
    on_both(
        "pipelines-workflow-proposed-by",
        "nils_pipelines_workflow_proposed_by",
        |lab| {
            let image_a = format!("example.org/chain-a@sha256:{}", "a".repeat(64));
            let image_b = format!("example.org/chain-b@sha256:{}", "b".repeat(64));
            let da = chain_a(&image_a);
            let db = chain_b(&image_b);
            let dig = |d: &str| nils_pipeline::descriptor::parse(d).unwrap().digest();
            lab.add_pair("chain-a", &da, &chain_a_pack(&dig(&da)));
            lab.add_pair("chain-b", &db, &chain_b_pack(&dig(&db)));
            let dir = lab.work.path().join("wf-chain");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("nils.workflow.yml"), CHAIN_WORKFLOW).unwrap();
            lab.json(&["workflow", "add", dir.to_str().unwrap(), "--json"]);

            let served = lab.serve();
            let (status, refused) = served.call(
        "POST",
        "/api/workflows/chain/run",
        Some(json!({"select": "selection:every@1", "proposed_by": {"agent": "a", "proposal": ""}})),
        "a-token-that-works",
    );
            assert_eq!(status, 400, "{refused}");
            let (status, started) = served.call(
        "POST",
        "/api/workflows/chain/run",
        Some(json!({
            "select": "selection:every@1",
            "proposed_by": {"agent": "plan-analysis", "proposal": "c-11", "accepted_by": "someone-else"},
        })),
        "a-token-that-works",
    );
            assert_eq!(status, 202, "{started}");
            drop(served);
            let said = lab.work.path().join("worker-stderr");
            let mut worker = lab
                .command(&lab.path)
                .args(["jobs", "work", "--lane", "pipelines", "--once"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(std::fs::File::create(&said).unwrap())
                .spawn()
                .unwrap();
            let begun = std::time::Instant::now();
            let status = loop {
                if let Some(status) = worker.try_wait().unwrap() {
                    break status;
                }
                if begun.elapsed().as_secs() >= 180 {
                    let _ = worker.kill();
                    let _ = worker.wait();
                    panic!(
                        "the lane's worker did not end within 180 s: {}",
                        std::fs::read_to_string(&said).unwrap_or_default()
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            };
            assert!(
                status.success(),
                "{}",
                std::fs::read_to_string(&said).unwrap_or_default()
            );
            let runs = lab.json(&["workflow", "runs", "--json"]);
            let wr = &runs["runs"][0];
            assert_eq!(wr["status"], "done", "{wr}");
            let accepted =
                json!({"agent": "plan-analysis", "proposal": "c-11", "accepted_by": "wrk@lab"});
            // the caller is the one who accepted, never the body's word
            assert_eq!(wr["proposed_by"], accepted, "{wr}");
            assert_eq!(wr["person"]["proposed_by"], accepted, "{wr}");
            let text = lab.ok(&["workflow", "runs", &wr["id"].to_string()], None);
            assert!(
                text.contains("proposed by plan-analysis (proposal c-11), accepted by wrk@lab"),
                "{text}"
            );
            for s in wr["steps"].as_array().unwrap() {
                let run = s["run"].as_i64().unwrap();
                let doc = lab.json(&["pipeline", "runs", &run.to_string(), "--json"]);
                assert_eq!(doc["proposed_by"], accepted, "{doc}");
                for u in doc["units_run"].as_array().unwrap() {
                    assert_eq!(u["proposed_by"], accepted, "{u}");
                }
            }
        },
    );
}
