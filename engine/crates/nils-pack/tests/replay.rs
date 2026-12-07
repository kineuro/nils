// SPDX-License-Identifier: AGPL-3.0-only

//! Record 53 S3: the MRI pack replayed over header packets. A packet that
//! carries the private elements the pack shows exercises the rules that read
//! them, as production does, and one without them does not; an element the
//! pack does not show is not read, and a value shaped like an identifier is
//! withheld; the session list of a packet exercises the session pass. Every
//! packet is invented.

mod common;

use serde_json::{Value, json};

fn mri() -> nils_pack::Pack {
    nils_pack::load(&common::shipped_mri(), None).expect("the MRI pack loads")
}

/// A GE EPIMix block whose words do not say EPIMix, as 5 archive stacks were.
fn epimix(private: Value) -> Value {
    json!({
        "stack": 11,
        "header": {
            "texts": {"series_description": "Ax T2"},
            "sequence": {"image_type": "ORIGINAL\\PRIMARY\\OTHER", "scanning_sequence": "EP",
                         "mr_acquisition_type": "2D"},
            "physics": {"manufacturer": "GE MEDICAL SYSTEMS", "repetition_time": 3000,
                        "echo_time": 100, "flip_angle": 90},
            "geometry": {"orientation": "Axial", "n_slices": 30, "n_instances": 30},
            "private": private,
        },
    })
}

#[test]
fn a_packet_with_the_shown_private_elements_exercises_the_rules_that_read_them() {
    let pack = mri();
    let with = nils_pack::replay::replay(
        &pack,
        &epimix(json!({"ge_pulse_sequence_name": "ksepimix_2"})),
    )
    .unwrap();
    assert_eq!(with["values"]["provenance"], "EPIMix", "{with}");
    assert_eq!(with["private"], json!(["ge_pulse_sequence_name"]), "{with}");
    let without = nils_pack::replay::replay(&pack, &epimix(json!({}))).unwrap();
    assert_ne!(without["values"]["provenance"], "EPIMix", "{without}");

    // An ingested element the pack does not show is not read, whatever the
    // packet holds; a shown one whose value looks like an identifier is
    // withheld, and the rule that reads it does not fire.
    let hidden = nils_pack::replay::replay(
        &pack,
        &epimix(json!({"ge_peak_sar": "1.2", "ge_pulse_sequence_name": "121212-1212"})),
    )
    .unwrap();
    assert_eq!(hidden["private"], json!([]), "{hidden}");
    assert_eq!(
        hidden["withheld"],
        json!(["ge_pulse_sequence_name"]),
        "{hidden}"
    );
    assert_ne!(hidden["values"]["provenance"], "EPIMix", "{hidden}");
    assert!(!hidden.to_string().contains("121212"), "{hidden}");

    // Philips' isotropic image by its private direction.
    let philips = json!({
        "stack": 12,
        "header": {
            "texts": {"series_description": "DTI_high"},
            "sequence": {"image_type": "ORIGINAL\\PRIMARY\\DIFFUSION\\NONE", "scanning_sequence": "SE",
                         "mr_acquisition_type": "2D"},
            "physics": {"manufacturer": "Philips Medical Systems", "repetition_time": 5000,
                        "echo_time": 80, "diffusion_b_value": "1000"},
            "private": {"philips_diffusion_direction": "I", "philips_scanning_technique": "DwiSE"},
        },
    });
    let p = nils_pack::replay::replay(&pack, &philips).unwrap();
    assert!(
        p["values"]["construct"].as_str().unwrap().contains("Trace"),
        "{p}"
    );
}

/// A GE SWAN image and its session, as a packet builder writes it: each
/// other stack with the fields the session pass names and its relations.
fn swan(computed: Value) -> Value {
    let geometry = json!({"orientation": "Axial", "rows": 256, "columns": 256, "n_slices": 60});
    json!({
        "stack": 21,
        "header": {
            "texts": {"series_description": "Ax SWAN"},
            "sequence": {"image_type": "ORIGINAL\\PRIMARY\\OTHER", "scanning_sequence": "GR",
                         "mr_acquisition_type": "3D"},
            "physics": {"manufacturer": "GE MEDICAL SYSTEMS", "repetition_time": 40,
                        "echo_time": 25, "flip_angle": 15},
            "geometry": geometry.as_object().unwrap().clone().into_iter()
                .chain([("series_number".to_string(), json!(5))]).collect::<serde_json::Map<_, _>>(),
        },
        "session": [
            {"this_stack": true, "series_number": 5, "description": "Ax SWAN"},
            computed,
        ],
    })
}

#[test]
fn a_packet_s_session_list_exercises_the_session_pass() {
    let pack = mri();
    let sibling = |frame: Value| {
        json!({
            "stack": 22, "series_number": 500, "description": "SWI: Ax SWAN",
            "same_series": false, "same_frame_of_reference": frame,
            "fields": {"manufacturer": "GE MEDICAL SYSTEMS", "image_type": "ORIGINAL\\PRIMARY\\OTHER",
                       "orientation": "Axial", "rows": 256, "columns": 256, "n_slices": 60},
        })
    };
    let r = nils_pack::replay::replay(&pack, &swan(sibling(json!(true)))).unwrap();
    assert_eq!(r["values"]["construct"], "Magnitude", "{r}");
    assert_eq!(r["values"]["provenance"], "RawRecon", "{r}");
    assert_eq!(r["values"]["base"], "T2starw", "{r}");
    assert_eq!(r["tiers"]["construct"], "session", "{r}");
    assert_eq!(
        r["session"][0]["rule"], "ge_swan_beside_its_computed_output",
        "{r}"
    );
    assert_eq!(r["session"][0]["cited"], json!([22]), "{r}");
    // The disposition phase ran on what the session decided.
    assert!(r["values"]["directory_type"].is_string(), "{r}");

    // A packet that cannot say the frame of reference cannot replay it,
    // and the route's fallback stands.
    let r = nils_pack::replay::replay(&pack, &swan(sibling(Value::Null))).unwrap();
    assert_eq!(r["values"]["construct"], "SWI", "{r}");
    assert_eq!(r["tiers"]["construct"], "stated", "{r}");
    assert_eq!(r["session"], json!([]), "{r}");
}

#[test]
fn a_replay_names_the_axes_a_rule_decided_as_nothing() {
    // A phase image has no base, which a rule decides; a gradient echo
    // whose base no rule reached is only empty. A grade scores the first
    // as none and the second as a gap, so the line says which is which.
    let pack = mri();
    let packet = |image_type: &str, stack: u64| {
        json!({
            "stack": stack,
            "header": {
                "texts": {"series_description": "Ax 3D"},
                "sequence": {"image_type": image_type, "scanning_sequence": "GR",
                             "sequence_variant": "SP", "mr_acquisition_type": "3D"},
                "physics": {"manufacturer": "SIEMENS", "repetition_time": 40,
                            "echo_time": 20, "flip_angle": 15},
            },
        })
    };
    let phase = nils_pack::replay::replay(&pack, &packet("ORIGINAL\\PRIMARY\\P\\ND", 21)).unwrap();
    assert_eq!(phase["values"]["base"], "", "{phase}");
    assert!(
        phase["none"].as_array().unwrap().contains(&json!("base")),
        "{phase}"
    );
    let magnitude =
        nils_pack::replay::replay(&pack, &packet("ORIGINAL\\PRIMARY\\M\\ND", 22)).unwrap();
    assert_ne!(magnitude["values"]["base"], "", "{magnitude}");
    assert!(
        !magnitude["none"]
            .as_array()
            .unwrap()
            .contains(&json!("base")),
        "{magnitude}"
    );
}

#[test]
fn a_replay_names_the_constraints_its_answer_breaks() {
    // As a classification does (record 48): the pack's constraints read on
    // the answer, the rule set that decided each axis left out of its own
    // implication. A plain T2 TSE breaks none, and the line says so.
    let pack = mri();
    let tse = json!({
        "stack": 31,
        "header": {
            "texts": {"series_description": "t2_tse_tra", "sequence_name": "*tse2d1_15"},
            "sequence": {"image_type": "ORIGINAL\\PRIMARY\\M\\ND", "scanning_sequence": "SE",
                         "sequence_variant": "SK\\SP", "mr_acquisition_type": "2D"},
            "physics": {"manufacturer": "SIEMENS", "repetition_time": 4000,
                        "echo_time": 100, "flip_angle": 150, "echo_train_length": 15},
        },
    });
    let r = nils_pack::replay::replay(&pack, &tse).unwrap();
    assert_eq!(r["values"]["technique"], "TSE", "{r}");
    assert_eq!(r["broken"], json!([]), "{r}");
}

/// MRI pack 1.6.0, the owner's ruling of 2026-12-06: a Siemens MPRAGE an
/// export wrote again as `ORIGINAL\SECONDARY`, and its session.
fn resaved(session: Vec<Value>) -> Value {
    let mut list = vec![json!({"this_stack": true})];
    list.extend(session);
    json!({
        "stack": 41,
        "header": {
            "texts": {"series_description": "t1_mprage_sag_p2_iso", "sequence_name": "*tfl3d1_16ns"},
            "sequence": {"image_type": "ORIGINAL\\SECONDARY\\M\\NORM\\DIS2D", "scanning_sequence": "GR\\IR",
                         "sequence_variant": "SK\\SP\\MP", "mr_acquisition_type": "3D",
                         "sop_class_uid": "1.2.840.10008.5.1.4.1.1.4"},
            "physics": {"manufacturer": "SIEMENS", "repetition_time": 2300, "echo_time": 2.3,
                        "inversion_time": 900, "flip_angle": 8},
            "geometry": {"orientation": "Sagittal", "n_slices": 176, "series_number": 7},
        },
        "session": list,
    })
}

/// Another stack of the session, as a packet builder writes it.
fn beside(stack: i64, image_type: &str, description: &str, series: i64, frame: Value) -> Value {
    json!({
        "stack": stack, "series_number": series, "description": description,
        "sequence_name": "*tfl3d1_16ns", "image_type": image_type,
        "same_series": false, "same_frame_of_reference": frame,
    })
}

#[test]
fn a_resaved_original_is_counted_and_its_copy_is_not() {
    let pack = mri();
    const PRIMARY: &str = "ORIGINAL\\PRIMARY\\M\\NORM\\DIS2D";
    const NAME: &str = "t1_mprage_sag_p2_iso";

    // Alone in its session: the re-saved original is the acquisition.
    let alone = nils_pack::replay::replay(&pack, &resaved(vec![])).unwrap();
    assert_eq!(alone["values"]["quality"], "Resaved", "{alone}");
    assert_eq!(alone["tiers"]["quality"], "stated", "{alone}");
    assert_eq!(alone["values"]["disposition"], "acquisition", "{alone}");
    assert_eq!(alone["session"], json!([]), "{alone}");

    // Beside the PRIMARY image of the same series, by its series number or
    // by its frame of reference: a copy, filed as a reformat.
    for (why, twin) in [
        ("series number", beside(42, PRIMARY, NAME, 7, json!(false))),
        ("frame", beside(42, PRIMARY, NAME, 1007, json!(true))),
    ] {
        let r = nils_pack::replay::replay(&pack, &resaved(vec![twin])).unwrap();
        assert_eq!(r["values"]["quality"], "Duplicate,Resaved", "{why}: {r}");
        assert_eq!(r["tiers"]["quality"], "session", "{why}: {r}");
        assert_eq!(r["values"]["disposition"], "reformat", "{why}: {r}");
        assert_eq!(
            r["session"][0]["pass"], "session_resaved_copy",
            "{why}: {r}"
        );
        assert_eq!(r["session"][0]["cited"], json!([42]), "{why}: {r}");
        assert_eq!(r["session"][0]["writes"], json!(["quality"]), "{why}: {r}");
    }

    // Not a copy: a twin of another name, of another series number and
    // frame, one the session pass cannot place, an MPR written PRIMARY, and
    // another re-saved stack.
    for (why, other) in [
        (
            "another name",
            beside(42, PRIMARY, "t1_mprage_tra", 7, json!(true)),
        ),
        (
            "another series and frame",
            beside(42, PRIMARY, NAME, 9, json!(false)),
        ),
        ("frame unknown", beside(42, PRIMARY, NAME, 9, Value::Null)),
        (
            "a reformat",
            beside(
                42,
                "DERIVED\\PRIMARY\\MPR\\NORM\\DIS2D",
                NAME,
                7,
                json!(true),
            ),
        ),
        (
            "not primary",
            beside(
                42,
                "ORIGINAL\\SECONDARY\\M\\NORM\\DIS2D",
                NAME,
                7,
                json!(true),
            ),
        ),
    ] {
        let r = nils_pack::replay::replay(&pack, &resaved(vec![other])).unwrap();
        assert_eq!(r["values"]["quality"], "Resaved", "{why}: {r}");
        assert_eq!(r["values"]["disposition"], "acquisition", "{why}: {r}");
    }

    // A Philips image names no sequence: two stacks that both name none are
    // of the same sequence, and one that names one is not.
    let philips = |sequence: Option<&str>| {
        let mut texts = json!({"series_description": "T1W_SE tra"});
        if let Some(s) = sequence {
            texts["sequence_name"] = json!(s);
        }
        json!({
            "stack": 51,
            "header": {
                "texts": texts,
                "sequence": {"image_type": "ORIGINAL\\SECONDARY\\M_SE\\M\\SE", "scanning_sequence": "SE",
                             "mr_acquisition_type": "2D", "sop_class_uid": "1.2.840.10008.5.1.4.1.1.4"},
                "physics": {"manufacturer": "Philips Medical Systems", "repetition_time": 520,
                            "echo_time": 12},
                "geometry": {"n_slices": 22, "series_number": 301},
            },
            "session": [
                {"this_stack": true},
                {"stack": 52, "series_number": 301, "description": "T1W_SE tra",
                 "image_type": "ORIGINAL\\PRIMARY\\M_SE\\M\\SE", "same_series": false,
                 "same_frame_of_reference": false},
            ],
        })
    };
    let copy = nils_pack::replay::replay(&pack, &philips(None)).unwrap();
    assert_eq!(copy["values"]["quality"], "Duplicate,Resaved", "{copy}");
    assert_eq!(copy["values"]["disposition"], "reformat", "{copy}");
    assert_eq!(
        copy["session"][0]["rule"], "a_primary_twin_of_its_series_number_no_sequence_name",
        "{copy}"
    );
    let named = nils_pack::replay::replay(&pack, &philips(Some("T1SE"))).unwrap();
    assert_eq!(named["values"]["quality"], "Resaved", "{named}");
    assert_eq!(named["values"]["disposition"], "acquisition", "{named}");
}
