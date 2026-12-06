// SPDX-License-Identifier: AGPL-3.0-only

//! MRI pack 1.6.0, the owner's ruling of 2026-12-06, end to end on both
//! backends: an original acquisition an export wrote again as
//! `ORIGINAL\SECONDARY` is marked quality `Resaved` and disposed as the
//! acquisition it is; where its session also holds the PRIMARY image of the
//! same series, the session pass adds `Duplicate`, the disposition files it
//! as a reformat, and the evidence and a review item name the pass and the
//! twin; an `ORIGINAL\SECONDARY\MPR` stays a reformat. A second
//! classification gives the same answers. Synthetic headers only.

mod common;

use std::env;
use std::sync::{Mutex, MutexGuard};

use dicom_core::VR;
use dicom_dictionary_std::tags;
use nils_dicom::synth::{self, Elem, MetaFields, TempDir};
use nils_digest::{Cancel, digest};
use nils_registry::home::{Home, InitOptions};
use nils_registry::{Backend, Registry, Row, Scheme, Store};

static POSTGRES: Mutex<()> = Mutex::new(());
const SCHEMA: &str = "nils_classify_resaved";

fn postgres_dsn() -> Option<String> {
    env::var("NILS_TEST_POSTGRES_DSN")
        .ok()
        .filter(|d| !d.is_empty())
}

struct Lab {
    name: &'static str,
    home: Home,
    _dir: TempDir,
    _guard: Option<MutexGuard<'static, ()>>,
}

impl Lab {
    fn new(name: &'static str, backend: Backend, dsn: Option<String>) -> Lab {
        let dir = TempDir::new("classify-resaved-home");
        let home = Home::new(dir.path());
        home.keys(None)
            .add("k", b"nils-classify-resaved-key")
            .unwrap();
        home.init(&InitOptions {
            backend,
            dsn,
            schema: (backend == Backend::Postgres).then(|| SCHEMA.to_string()),
            scheme: Scheme::Blake2b32,
            key: "k".to_string(),
            display_length: 12,
            session_scheme: None,
        })
        .unwrap();
        Lab {
            name,
            home,
            _dir: dir,
            _guard: None,
        }
    }
}

fn drop_schema(dsn: &str) {
    let mut store = Store::connect_postgres(dsn, SCHEMA).expect("connect");
    store
        .batch(&format!(
            "DROP SCHEMA IF EXISTS {SCHEMA} CASCADE; DROP SCHEMA IF EXISTS {SCHEMA}_linkage CASCADE"
        ))
        .expect("drop");
}

impl Drop for Lab {
    fn drop(&mut self) {
        if let Some(dsn) = postgres_dsn().filter(|_| self._guard.is_some()) {
            drop_schema(&dsn);
        }
    }
}

fn labs() -> Vec<Lab> {
    let mut out = vec![Lab::new("sqlite", Backend::Sqlite, None)];
    if let Some(dsn) = postgres_dsn() {
        let guard = POSTGRES.lock().unwrap_or_else(|e| e.into_inner());
        drop_schema(&dsn);
        let mut lab = Lab::new("postgres", Backend::Postgres, Some(dsn));
        lab._guard = Some(guard);
        out.push(lab);
    }
    out
}

fn rows(reg: &mut Registry, sql: &str) -> Vec<Row> {
    let mut text = sql.to_string();
    for t in [
        "classification_evidence",
        "classification_axis",
        "review_item",
        "stack",
        "series",
    ] {
        text = text.replace(&format!("{{{t}}}"), &reg.store().qualified(t));
    }
    reg.store().query(&text, &[]).unwrap()
}

/// One Siemens MPRAGE series of three sagittal slices with the image type
/// given, the series number and frame of reference given.
fn mprage(
    study: &str,
    series: &str,
    number: i64,
    image_type: &str,
    frame: &str,
) -> Vec<(String, Vec<Elem>)> {
    (0..3)
        .map(|i| {
            let sop = format!("{series}.{}", i + 1);
            let mut e = synth::minimal_mr(study, series, &sop);
            for (tag, vr, v) in [
                (tags::PATIENT_ID, VR::LO, format!("P{study}")),
                (tags::MANUFACTURER, VR::LO, "SIEMENS".into()),
                (
                    tags::SERIES_DESCRIPTION,
                    VR::LO,
                    "t1_mprage_sag_p2_iso".into(),
                ),
                (tags::SEQUENCE_NAME, VR::SH, "*tfl3d1_16ns".into()),
                (tags::SERIES_NUMBER, VR::IS, number.to_string()),
                (tags::IMAGE_TYPE, VR::CS, image_type.into()),
                (tags::SCANNING_SEQUENCE, VR::CS, "GR\\IR".into()),
                (tags::SEQUENCE_VARIANT, VR::CS, "SK\\SP\\MP".into()),
                (tags::MR_ACQUISITION_TYPE, VR::CS, "3D".into()),
                (tags::REPETITION_TIME, VR::DS, "2300".into()),
                (tags::ECHO_TIME, VR::DS, "2.3".into()),
                (tags::INVERSION_TIME, VR::DS, "900".into()),
                (tags::FLIP_ANGLE, VR::DS, "8".into()),
                (tags::SLICE_THICKNESS, VR::DS, "1".into()),
                (tags::PIXEL_SPACING, VR::DS, "1\\1".into()),
                (
                    tags::IMAGE_ORIENTATION_PATIENT,
                    VR::DS,
                    "0\\1\\0\\0\\0\\-1".into(),
                ),
                (tags::IMAGE_POSITION_PATIENT, VR::DS, format!("{i}\\0\\0")),
                (tags::SLICE_LOCATION, VR::DS, format!("{i}")),
                (tags::FRAME_OF_REFERENCE_UID, VR::UI, frame.into()),
            ] {
                e.push(synth::text(tag, vr, &v));
            }
            e.push(synth::num(tags::ROWS, VR::US, 256.0));
            e.push(synth::num(tags::COLUMNS, VR::US, 256.0));
            e.push(synth::text(
                tags::INSTANCE_NUMBER,
                VR::IS,
                &(i + 1).to_string(),
            ));
            (sop, e)
        })
        .collect()
}

fn write(dir: &TempDir, files: Vec<(String, Vec<Elem>)>) {
    for (sop, e) in files {
        dir.file(
            &format!("f/{sop}"),
            &synth::part10(&MetaFields::mr(&sop), &e, true),
        );
    }
}

const PRIMARY: &str = "ORIGINAL\\PRIMARY\\M\\NORM\\DIS2D";
const RESAVED: &str = "ORIGINAL\\SECONDARY\\M\\NORM\\DIS2D";

/// Three sessions:
/// - A: a re-saved original alone. An acquisition.
/// - B: the PRIMARY original, series 7, and the export's copy of it, series
///   7 again in a frame of reference of its own. The copy is a reformat.
/// - C: a re-saved reformat, `ORIGINAL\SECONDARY\MPR`. A reformat.
fn tree() -> TempDir {
    let dir = TempDir::new("classify-resaved");
    write(&dir, mprage("8.1", "8.1.1", 7, RESAVED, "8.1.0"));
    write(&dir, mprage("8.2", "8.2.1", 7, PRIMARY, "8.2.0"));
    write(&dir, mprage("8.2", "8.2.2", 7, RESAVED, "8.2.9"));
    write(
        &dir,
        mprage("8.3", "8.3.1", 7, "ORIGINAL\\SECONDARY\\MPR", "8.3.0"),
    );
    dir
}

fn stack_of(reg: &mut Registry, series: &str) -> i64 {
    rows(
        reg,
        &format!(
            "SELECT k.id FROM {{stack}} k JOIN {{series}} s ON s.id = k.series_id \
             WHERE s.series_instance_uid = '{series}'"
        ),
    )[0]
    .int(0)
    .unwrap()
}

/// The values of one axis of a stack, sorted and joined, and the tier.
fn axis(reg: &mut Registry, stack: i64, name: &str) -> (String, String) {
    let got = rows(
        reg,
        &format!(
            "SELECT COALESCE(value, ''), COALESCE(tier, '') FROM {{classification_axis}} \
             WHERE stack_id = {stack} AND axis = '{name}' ORDER BY value"
        ),
    );
    let values: Vec<String> = got
        .iter()
        .map(|r| r.text(0).unwrap().to_string())
        .filter(|v| !v.is_empty())
        .collect();
    let tier = got
        .first()
        .map(|r| r.text(1).unwrap().to_string())
        .unwrap_or_default();
    (values.join(","), tier)
}

fn classify(reg: &mut Registry, pack: &nils_pack::Pack) -> nils_classify::Classified {
    nils_classify::classify::classify(reg, pack, &Default::default(), &Cancel::new())
        .expect("classify")
}

#[test]
fn a_resaved_original_is_an_acquisition_and_its_copy_a_reformat() {
    let pack = nils_pack::load(&common::shipped_mri(), None).expect("the MRI pack loads");
    for lab in labs() {
        let name = lab.name;
        let dir = tree();
        let mut reg = lab.home.open().unwrap();
        let mut s = nils_digest::Settings::new(dir.path());
        s.name = "t".into();
        s.workers = 2;
        s.walk_threads = 2;
        digest(&s, &mut reg).unwrap_or_else(|e| panic!("{name}: {e}"));
        nils_classify::run(
            &mut reg,
            &nils_classify::Settings::default(),
            &Cancel::new(),
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));

        let alone = stack_of(&mut reg, "8.1.1");
        let original = stack_of(&mut reg, "8.2.1");
        let copy = stack_of(&mut reg, "8.2.2");
        let reformat = stack_of(&mut reg, "8.3.1");

        for run in ["first", "second"] {
            let report = classify(&mut reg, &pack);
            let ran = report
                .passes
                .iter()
                .find(|p| p.pass == "session_resaved_copy")
                .unwrap_or_else(|| panic!("{name}: the pass ran: {:?}", report.passes));
            // The two re-saved originals are its targets, and the copy is
            // decided, on every run: the rules write Resaved again first.
            assert_eq!((ran.targets, ran.decided), (2, 1), "{name}: {run}: {ran:?}");
            assert_eq!(
                ran.by_method["a_primary_twin_of_its_series_number"], 1,
                "{name}: {run}"
            );
            let standing = nils_registry::stack_axis::verify(reg.store()).unwrap();
            assert!(standing.agrees(), "{name}: {run}: {standing:?}");

            let pair = |v: &str, t: &str| (v.to_string(), t.to_string());
            // A: the re-saved original, counted.
            assert_eq!(
                axis(&mut reg, alone, "quality"),
                pair("Resaved", "stated"),
                "{name}: {run}"
            );
            assert_eq!(
                axis(&mut reg, alone, "disposition").0,
                "acquisition",
                "{name}: {run}"
            );
            // B: the original as the scanner wrote it, and its copy, not
            // counted twice.
            assert_eq!(axis(&mut reg, original, "quality").0, "", "{name}: {run}");
            assert_eq!(
                axis(&mut reg, original, "disposition").0,
                "acquisition",
                "{name}: {run}"
            );
            assert_eq!(
                axis(&mut reg, copy, "quality"),
                pair("Duplicate,Resaved", "session"),
                "{name}: {run}"
            );
            assert_eq!(
                axis(&mut reg, copy, "disposition").0,
                "reformat",
                "{name}: {run}"
            );
            // C: a reformat, as before.
            assert_eq!(axis(&mut reg, reformat, "quality").0, "", "{name}: {run}");
            assert_eq!(
                axis(&mut reg, reformat, "disposition").0,
                "reformat",
                "{name}: {run}"
            );
        }

        // The evidence names the pass, its rule and the twin by stack id;
        // the disposition names its rule; and a person is asked.
        let ev = rows(
            &mut reg,
            &format!(
                "SELECT rule, matched FROM {{classification_evidence}} \
                 WHERE stack_id = {copy} AND axis = 'quality' AND tier = 'session'"
            ),
        );
        assert_eq!(ev.len(), 1, "{name}");
        assert_eq!(
            ev[0].text(0).unwrap(),
            "a_primary_twin_of_its_series_number",
            "{name}"
        );
        assert_eq!(
            ev[0].text(1).unwrap(),
            format!("sibling stacks {original}"),
            "{name}"
        );
        let disposed = rows(
            &mut reg,
            &format!(
                "SELECT rule FROM {{classification_evidence}} \
                 WHERE stack_id = {copy} AND axis = 'disposition'"
            ),
        );
        assert_eq!(disposed[0].text(0).unwrap(), "resaved_duplicate", "{name}");
        let asked = rows(
            &mut reg,
            "SELECT kind FROM {review_item} WHERE kind = 'quality:session'",
        );
        assert!(!asked.is_empty(), "{name}: the copy is asked about");
    }
}
