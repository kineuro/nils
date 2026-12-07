// SPDX-License-Identifier: AGPL-3.0-only

//! The MRI pack in the repository loads, and its own corpus is what says so.

mod common;

/// The latest of some versions, pre-releases included.
fn newest<'a>(versions: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    versions.reduce(|a, b| {
        if nils_pack::engines::newer(b, a) {
            b
        } else {
            a
        }
    })
}

#[test]
fn the_mri_pack_loads_and_its_corpus_holds() {
    let pack = match nils_pack::load(&common::shipped_mri(), None) {
        Ok(p) => p,
        Err(e) => panic!("the MRI pack does not load:\n{e}"),
    };
    assert_eq!(pack.name, "mri");
    // the version is the release's: the newest MRI rules release the
    // CHANGELOG names and the newest row of the pack's provenance, so a
    // change that forgets to raise it, or raises it without saying so, fails
    let changelog =
        std::fs::read_to_string(common::shipped_mri().join("../../CHANGELOG.md")).unwrap();
    // the newest of all the headings, whatever their order in the file
    let released = newest(
        changelog
            .lines()
            .filter_map(|l| l.strip_prefix("## [pack-mri-v")?.split(']').next()),
    )
    .expect("the CHANGELOG names an MRI rules release");
    let provenance = std::fs::read_to_string(common::shipped_mri().join("PROVENANCE.md")).unwrap();
    // a pre-release row counts as well as a release
    let newest_row = newest(provenance.lines().filter_map(|l| {
        let v = l.strip_prefix("| ")?.split(" |").next()?;
        (v.starts_with(|c: char| c.is_ascii_digit()) && nils_pack::Version::parse(v, "row").is_ok())
            .then_some(v)
    }))
    .expect("the provenance has version rows");
    assert_eq!(
        pack.id(),
        format!("mri@{released}"),
        "the CHANGELOG's newest MRI rules release"
    );
    assert_eq!(
        pack.id(),
        format!("mri@{newest_row}"),
        "the provenance's newest row"
    );
    assert_eq!(pack.modality, "MR");
    assert_eq!(
        pack.parsers.len(),
        6,
        "v0 has five parsers, and MRI pack 0.21.0 adds the Philips per-frame \
         ImageType"
    );
    assert_eq!(
        pack.parsers.iter().map(|p| p.preds.len()).sum::<usize>(),
        240,
        "v0's 220 predicates, all of them, the two record 37 added, the \
         five of pack 0.10.0: the time reversed steady state and the anchored \
         Siemens stems, the two of pack 0.11.0: GE's MT_GEMS and Siemens' \
         dynamic FLASH, the one of pack 0.12.0: Philips' projection image \
         without GE's collapse, the one of pack 0.13.0: a workstation's \
         thick-slab average, the one of pack 0.15.0: a Siemens BLADE \
         diffusion, the one of pack 0.16.0: a Siemens BLADE turbo spin \
         echo by its stem, the two of pack 0.18.0: GE's SCOUT and \
         Siemens' standard deviation projections, and the four of pack \
         0.21.0: the Dixon parts W, F, IP and OP of the Philips per-frame \
         ImageType, and the one of pack 0.24.0: a Siemens BLADE \
         inversion-recovery TSE by its stem"
    );
    assert_eq!(
        pack.flags.len(),
        600,
        "v0's 138 flags and the seven helpers it keeps as context methods: \
         record 37 removed four that said the Dixon part twice and added \
         four that say what is wrong with an image, pack 0.9.0 added the \
         dual-echo TSE, pack 0.10.0 the 36 of fMRI, perfusion and the \
         gradient-echo family, pack 0.11.0 the 17 of its new constructs \
         and the re-measures' fixes, pack 0.12.0 the five of dev-1's: \
         a projection plane, a projection named, a phase word that is no \
         phase image, RESTORE and an MT weighting named, and pack 0.13.0 \
         the 22 of dev-1's second round: an echo train, PROPELLER, FLAIR and \
         STIR by inversion time, an inversion stated, black blood, MultiVane, WATS, t1_mpr, a \
         workstation reformat, a diffusion projection, trace, b0, MD, FA \
         and eADC by name, three for filtered images, PROMO, SyMRI's \
         tissue maps and a GE calibration scan, and pack 0.14.0 the 19 \
         of dev-2's: a synthetic image or map, a FLAIR on a spin-echo \
         readout and the IR-TSE readout it makes, PROPELLER and radial by \
         name, a GE spin echo in research mode, a multi-echo GRE by name \
         and the ME-GRE it makes, Philips' mFFE, GE's FSPGR, TOF by words, \
         MobiView, radial MIP views, MT switched off, SmartBrain, \
         spectroscopy, a GE SWI magnitude, and GE's Evec and tensor outputs, \
         and pack 0.15.0 the 9 of Nima's rulings of 2026-09-30 and dev-3's: \
         a TSE diffusion by its words, by Philips' bandwidth and as the \
         DWI-TSE it makes, Philips' projection trace and the trace image, a \
         GE EPI SWI by its train, GE's GRASS, GE's MAGiC and Siemens' tun, \
         and pack 0.16.0 the 3 of dev-4's: a reformat named for another \
         plane than its protocol, a dual-echo spin echo named FLAIR and a \
         Siemens acquired diffusion image, and pack 0.18.0 the 49 of the \
         sealed checkpoint's rule bugs and the vendor conventions of the \
         deep research: GE's rewritten numeric headers, an enhanced object's \
         spin echo by its train, a DSC that is no SWI, the DSC maps and a \
         derived MoCo DSC, a single-volume DSC, Philips' s3DI and QMap, \
         EPIMix by its pulse sequence, the names read as what they do not \
         mean, an EPI named T2*, a b value that is no diffusion, GE's SPGR, \
         TRICKS, SPGR-EPI and fast steady-state echo, a Philips diffusion \
         by its technique, MobiView, an acquired SWI echo, Silent MRA, TTEST \
         on an ASL, the projections and reformats, a subtraction, the QMap \
         maps by name, Philips' isotropic image, a diffusion SBRef, MRCP, \
         VASCTOF as TOF, FIESTA-C and the CSF null of an inversion, and \
         the 8 of the values the vocabulary lacked: MRS, ZTE, CE-MRA and \
         its words, NeuroMix's pulse sequence, PBP, K2 and a velocity image, and pack 0.19.0 the 23 of record 53: an enhanced object's mechanism by the MR Pulse Sequence module's table (a spin, gradient or both echo, EPI, a train, single shot, SE-EPI, GRE-EPI, GRASE, SS-TSE, 3D-TSE, TSE, bSSFP, SS-GRE, SSFP, spoiled, TOF, PC, ASL, radial, spiral and inversion recovery) and an MR spectroscopy object by its SOP class, and pack \
         0.20.0 the 30 of a development grade's nine disputes and rule \
         bugs, less the derived MoCo DSC it withdraws: a Philips FFE by its \
         spoiling, private technique and steady state, a Philips SWIp \
         output of combined echoes, a Siemens MEAN phase or magnitude over echoes, a \
         Philips FFE written one echo per stack or with one echo, a Siemens \
         real inversion recovery, a tensor's source by name, GE's AvDC as a \
         tensor output, a planning series of few slices and a Swedish \
         survey, a reversed-phase b=0 run and its own sign, a Siemens \
         in-phase and opposed-phase echo by name and echo time, a FLAIR \
         name the physics rule out, GE's research-mode spin echo by its \
         train and gradient echo by its name, GE's DTI output on a numeric \
         header, a Siemens gradient-echo stem against letters inside a \
         word, a minIP in mixed case and GE's Inhance velocity, and pack \
         0.21.0 the 41 of record 48's conventions round 3 and a development \
         grade's rule bugs: the vendors' localizer flags and the slice \
         count, a stitched composite, a MAXIMUM projection, a CSA MPR image, \
         a temporal standard deviation, GE's and Philips' phase-contrast \
         outputs, a calibration scan, GE's gradient-echo pulse sequences, \
         Philips' mDixon TSE and Dixon part, Siemens' Dixon part, Philips' \
         echo count, a 3D TFE with no inversion, Silent MRA's output, GE's \
         private phase, a spin-echo component without PSIR, a registered \
         copy, MUSE and IRIS, GE's fast recovery, an acquired SWI echo, a \
         single-echo MEMP, a short-TE spin echo named T2, an MTw gradient \
         echo, a direction count named, and an echo STAGE acquired, and pack \
         0.22.0 the 3 of a development grade's rule bugs: an image typed \
         LOCALIZER on a gradient echo, and a STAGE echo named PD or T1, and \
         pack 0.23.0 the 4 of the next: a tensor source and a plain DWI as a \
         session sees them, a diffusion named for fewer than six directions, \
         and a Siemens range reformat, and pack 0.24.0 the 4 of the broken \
         T2* exclusion: a position display on a gradient echo, a \
         gradient-echo scout, a GE fast gradient echo by its pulse sequence, \
         and a readout that keeps a spin-echo word off, and the 9 of the \
         final certificate's Siemens rule gaps: a reformat of an inversion \
         recovery whose component only its source states and the one the \
         rules leave IR and MPR, its real and magnitude sources, a reformat \
         with no black-blood word and a black-blood source, MOLLI's inline \
         T1 map, a MEAN magnitude over echoes, and an MPRAGE by its shot \
         interval, the 11 of its GE rule gaps (an SPGR name on a TOF \
         option, a MAGiC real image, a SWI output and a multi-echo QSM by \
         the pulse sequence, GE's own map names, a B0 map and a SWI read out \
         by EPI), the 4 of its settled disputes (a 3D ksepi gradient echo, \
         a Philips directional set, a Siemens filter copy and a QSM-named \
         echo), the 10 of its Philips and keyword rule gaps, and a TWIST-VIBE \
         dynamic run kept out of CE-MRA, and the 24 of round 4, the name \
         against the physics: the field bins, the inversion and its STIR, \
         T1-IR and FLAIR windows, the weighting words, the readouts, R1 to R8 \
         and their qualifiers, and the 5 of pack 0.25.0, conventions round \
         5: a GE SWAN's echoes combined, the IP of a GE MIN IP, an old \
         Philips acquisition written T1 MAP, a quantitative T1 map, and a \
         subtraction of a composite, and the 55 of a protocol sweep's rule gaps \
         (exported and session reformats, planning series, two-echo and \
         combined gradient echoes, a fast FLASH CE-MRA, velocity-encoded \
         FLASH, gradient-echo components, Dixon part prefixes, GE's map \
         families, SyMRI's synthetic contrasts and split maps, diffusion \
         references, names against the sequence, MT weighting, STIR and PSIR \
         edges) and its settled disputes, and the 8 of the study's questions \
         as Nima answered them after research round 6, less case 17's 3D TFE \
         with no inversion it withdraws: a Philips 3D TFE and one whose \
         prepulse cannot be told, a GE BRAVO reformat named a Cube FLAIR, a \
         Siemens name with fs, a two-echo FLASH's \
         SWI outputs, and a GE reversed run, its nominal b=0 values and its \
         review band, and the 18 that read the fingerprint's fields of \
         2026-10-03: the TFE prepulse (five), AngioFlag (three: the flag, a TWIST's \
         angio signal and an unnamed FLASH angiogram), Acquisition \
         Contrast (seven), an isotropic directionality, and a SyMRI stack \
         saved in colour (two), and the 21 of pack 1.0.1: certificate 2's \
         rule gaps (a Siemens SMWI, GE's registered copy and either \
         vendor's), a real STIR (six), a pituitary dynamic (three) and GE's \
         output labels in ReceiveCoilName (nine), and the 4 of pack 1.2.0: \
         ruling 17's acquired image, a component other than the magnitude, \
         an ASL label or control image and an SWI-type EPI with SWI off, and the five of pack 1.2.2: what a \
         gradient-echo scout's header states (STIR, FLAIR, Trace, ADC, Velocity), \
         and the one of pack 1.4.0: a coil named for the spine alone, \
         and the six of pack 1.6.0: a re-saved original, the image type's \
         reformat tokens, a reformat mark the pack knows, an MR image's SOP \
         class, the twin a copy is of, and a sequence named"
    );
    assert!(pack.cases >= 15, "{} cases", pack.cases);
    assert!(pack.overlay.is_none());
}

/// Record 37, slice S5. The archive states an identity in `ImageType` on
/// 17,065 stacks that no axis of the pack read, in thirteen flags that were
/// parsed and never looked at again. Every spelling the 2026-09-19 survey
/// counted is below, with the axis it now reaches: the table is the breadth
/// of the archive's vocabulary, where the pack's own corpus carries the
/// headline claims one at a time.
#[test]
fn every_image_type_identity_record_37_named_reaches_an_axis() {
    let pack = nils_pack::load(&common::shipped_mri(), None).expect("the MRI pack loads");
    // image type, axis, what the row should store.
    let want: &[(&str, &str, &str)] = &[
        // Composed: the largest single discriminator in the archive, 2,792
        // stacks over six spellings, parsed into a dead `is_composite`.
        ("DERIVED\\PRIMARY\\M\\COMPOSED", "construct", "Composed"),
        ("DERIVED\\PRIMARY\\M\\COMP_SP", "construct", "Composed"),
        ("DERIVED\\PRIMARY\\M\\COMP_AD", "construct", "Composed"),
        ("DERIVED\\PRIMARY\\M\\COMP_AN", "construct", "Composed"),
        ("DERIVED\\PRIMARY\\M\\COMP_AD_N", "construct", "Composed"),
        ("DERIVED\\PRIMARY\\M\\COMP_MIP", "construct", "Composed"),
        // The echo-combined image, 1,154 stacks, in a dead `is_mean`. It
        // reaches the axis through the susceptibility route as well, which
        // is where 1,084 of those stacks are.
        ("ORIGINAL\\PRIMARY\\M\\MEAN", "construct", "EchoCombined"),
        (
            "DERIVED\\PRIMARY\\SWI\\MEAN",
            "construct",
            "EchoCombined,SWI",
        ),
        (
            "DERIVED\\PRIMARY\\MINIP\\MEAN",
            "construct",
            "EchoCombined,MinIP",
        ),
        // The Dixon parts, 2,773 stacks. These have been on the construct
        // axis since it was written; what was dead was a second spelling of
        // them, and the case here is that the part survived its removal.
        ("ORIGINAL\\PRIMARY\\W\\WATER", "construct", "Water"),
        ("ORIGINAL\\PRIMARY\\M\\FAT", "construct", "Fat"),
        ("ORIGINAL\\PRIMARY\\M\\IN_PHASE", "construct", "InPhase"),
        ("ORIGINAL\\PRIMARY\\M\\IP", "construct", "InPhase"),
        ("ORIGINAL\\PRIMARY\\M\\OUT_PHASE", "construct", "OutPhase"),
        ("ORIGINAL\\PRIMARY\\M\\OPP_PHASE", "construct", "OutPhase"),
        // The quantitative maps, 3,633 stacks. `QMAP` said which quantity it
        // was of in a predicate the axis never read, so every one of them
        // came out as a T1 map and a T2 map at once.
        ("DERIVED\\PRIMARY\\QMAP\\T1", "construct", "T1map"),
        ("DERIVED\\PRIMARY\\QMAP\\T2", "construct", "T2map"),
        ("DERIVED\\PRIMARY\\QMAP\\PD", "construct", "PDmap"),
        ("DERIVED\\PRIMARY\\QMAP", "construct", "Qmap"),
        ("DERIVED\\PRIMARY\\T1 MAP", "construct", "T1map"),
        ("DERIVED\\PRIMARY\\R1", "construct", "R1map"),
        ("DERIVED\\PRIMARY\\R2", "construct", "R2map"),
        ("DERIVED\\PRIMARY\\FLIP ANGLE MAP", "construct", "B1map"),
        // The projection spellings with no predicate at all, 549 stacks, and
        // the truncated value on 326 more.
        ("DERIVED\\PRIMARY\\MINIMUM", "construct", "MinIP"),
        // MRI pack 0.21.0: Philips' MAXIMUM is a MIP only where the geometry
        // shows a projection (record 48, conventions round 3, case 2); the token
        // alone, with no slices stated, is none.
        ("DERIVED\\PRIMARY\\MAXIMUM", "construct", ""),
        ("DERIVED\\PRIMARY\\HD MIP", "construct", "MIP"),
        ("DERIVED\\PRIMARY\\MAX_IP", "construct", "MIP"),
        ("DERIVED\\PRIMARY\\MIPT", "construct", "MIP"),
        ("DERIVED\\PRIMARY\\CPR", "construct", "MPR"),
        (
            "DERIVED\\PRIMARY\\PROJECTION IMAG",
            "provenance",
            "ProjectionDerived",
        ),
        (
            "DERIVED\\PRIMARY\\COLLAPSE",
            "provenance",
            "ProjectionDerived",
        ),
        ("DERIVED\\PRIMARY\\PJN", "provenance", "ProjectionDerived"),
        // A statistic over a series, 357 stacks, telling 209 colliding names
        // apart.
        ("DERIVED\\PRIMARY\\TTEST", "construct", "TTestMap"),
        // The metal artefact technique, 16 stacks in two spellings, in a
        // dead `is_mavric`. The composite it also writes is the sum over the
        // spectral bins of one acquisition, and since MRI pack 0.18.0 no
        // construct (the 2026-09-30 deep research, case 3).
        ("ORIGINAL\\PRIMARY\\M\\MAVRIC", "technique", "MSI"),
        ("DERIVED\\PRIMARY\\MAVRIC_COMPOSITE", "technique", "MSI"),
        ("DERIVED\\PRIMARY\\MAVRIC_COMPOSITE", "construct", ""),
        // And what the file says is wrong with its own image.
        (
            "DERIVED\\PRIMARY\\SWI\\NAVAIL",
            "quality",
            "InputUnavailable",
        ),
        ("ORIGINAL\\PRIMARY\\M\\DISTORTED", "quality", "Distorted"),
        ("DERIVED\\PRIMARY\\ENCRYPTED", "quality", "Encrypted"),
        // An ordinary stack says none of it.
        ("ORIGINAL\\PRIMARY\\M\\ND\\NORM", "quality", ""),
    ];
    let mut wrong = Vec::new();
    for (image_type, axis, expected) in want {
        let mut stack = nils_pack::Stack::new();
        stack
            .set(
                "image_type",
                nils_pack::stack::Value::Text(Some(image_type)),
            )
            .expect("image_type is a field");
        let got = nils_pack::Evaluated::new(&pack, &stack)
            .classify()
            .stored(axis);
        if got != *expected {
            wrong.push(format!(
                "  {image_type}: {axis} is {got:?}, not {expected:?}"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} identities do not reach their axis:\n{}",
        wrong.len(),
        want.len(),
        wrong.join("\n")
    );
}

/// A BIDS suffix that waits for a technique names the technique by its
/// identity. One spelled as a label (`TIRM` for `IR-TSE`) or misspelled
/// would load and never match, and the stack would fall through to its base
/// contrast without a word, so the pack is refused and says where.
#[test]
fn a_bids_suffix_waits_for_a_technique_the_pack_has() {
    fn copy(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if p.is_dir() {
                copy(&p, &to.join(e.file_name()));
            } else {
                std::fs::copy(&p, to.join(e.file_name())).unwrap();
            }
        }
    }
    let to = std::env::temp_dir().join(format!("nils-bids-technique-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&to);
    copy(&common::shipped_mri(), &to);
    let bids = std::fs::read_to_string(to.join("bids.yml")).unwrap();
    assert!(bids.contains("when_technique: MP2RAGE"));
    std::fs::write(
        to.join("bids.yml"),
        bids.replacen("when_technique: MP2RAGE", "when_technique: MP2RAG", 1),
    )
    .unwrap();
    let e = match nils_pack::load(&to, None) {
        Ok(_) => panic!("a technique the pack does not have loaded"),
        Err(e) => e.to_string(),
    };
    let _ = std::fs::remove_dir_all(&to);
    assert!(e.contains("when_technique"), "{e}");
    assert!(
        e.contains("MP2RAG is not a value of the technique axis"),
        "{e}"
    );
}

/// Pack 0.11.0: an `asl` suffix may say what every volume of the image is,
/// which the release writes as the aslcontext.tsv beside it. One of the
/// standard's volume types, and only on suffix `asl`.
#[test]
fn an_asl_suffix_says_its_volume_type_and_nothing_else_may() {
    fn copy(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if p.is_dir() {
                copy(&p, &to.join(e.file_name()));
            } else {
                std::fs::copy(&p, to.join(e.file_name())).unwrap();
            }
        }
    }
    let to = std::env::temp_dir().join(format!("nils-bids-aslcontext-{}", std::process::id()));
    let adc = "    ADC: {datatype: dwi, suffix: ADC}";
    let load = |line: &str| {
        let _ = std::fs::remove_dir_all(&to);
        copy(&common::shipped_mri(), &to);
        let bids = std::fs::read_to_string(to.join("bids.yml")).unwrap();
        assert!(bids.contains(adc), "the test edits the ADC line");
        std::fs::write(to.join("bids.yml"), bids.replacen(adc, line, 1)).unwrap();
        let loaded = nils_pack::load(&to, None).map_err(|e| e.to_string());
        let _ = std::fs::remove_dir_all(&to);
        loaded
    };
    let pack = load("    ADC: {datatype: perf, suffix: asl, aslcontext: deltam}").unwrap();
    assert_eq!(
        pack.bids.from_construct["ADC"].aslcontext.as_deref(),
        Some("deltam")
    );
    let e = match load("    ADC: {datatype: perf, suffix: asl, aslcontext: deltaM}") {
        Ok(_) => panic!("loaded"),
        Err(e) => e,
    };
    assert!(e.contains("deltaM is not a BIDS volume type"), "{e}");
    assert!(e.contains("aslcontext"), "{e}");
    let e = match load("    ADC: {datatype: perf, suffix: m0scan, aslcontext: m0scan}") {
        Ok(_) => panic!("loaded"),
        Err(e) => e,
    };
    assert!(e.contains("aslcontext is for suffix asl"), "{e}");
    // and the shipped pack's suffixes load with or without one
    let pack = nils_pack::load(&common::shipped_mri(), None).unwrap();
    for (value, named) in &pack.bids.from_construct {
        if let Some(t) = &named.aslcontext {
            assert_eq!(named.suffix, "asl", "{value}");
            assert!(nils_pack::bids::ASL_VOLUME_TYPES.contains(&t.as_str()));
        }
    }
}

/// Record 55: an echo STAGE acquired enters the STAGE route, so its evidence
/// names the acquisition (a name says STAGE), and the route makes it RawRecon
/// again, as pack 0.21.0 did (dev-6's A8); its other axes stay the axes' own.
/// A computed STAGE map is entered on as before, and a multi-echo gradient
/// echo outside STAGE never is.
#[test]
fn an_echo_stage_acquired_enters_its_route_and_stays_raw() {
    use nils_pack::stack::Value;
    let pack = nils_pack::load(&common::shipped_mri(), None).expect("the MRI pack loads");
    let stack = |image_type: &str, description: &str, sequence: &str| {
        let mut s = nils_pack::Stack::new();
        for (field, text) in [
            ("image_type", image_type),
            ("scanning_sequence", "GR"),
            ("sequence_variant", "SP"),
            ("mr_acquisition_type", "3D"),
            ("manufacturer", "SIEMENS"),
            ("text_series_description", description),
            ("text_sequence_name", sequence),
        ] {
            s.set(field, Value::Text(Some(text))).unwrap();
        }
        s.set("repetition_time", Value::Num(Some(25.0))).unwrap();
        s.set("echo_time", Value::Num(Some(18.75))).unwrap();
        s.set("flip_angle", Value::Num(Some(24.0))).unwrap();
        s
    };
    let classify = |s: &nils_pack::Stack| nils_pack::Evaluated::new(&pack, s).classify();

    let phase = classify(&stack(
        "ORIGINAL\\PRIMARY\\P\\ND",
        "STAGE_t1_fl3d_tra_ND",
        "*fl3d2r",
    ));
    assert!(
        phase.entered.iter().any(|r| r == "stage"),
        "{:?}",
        phase.entered
    );
    assert_eq!(phase.stored("provenance"), "RawRecon");
    assert_eq!(phase.stored("technique"), "MEGRE");
    assert_eq!(phase.stored("construct"), "ND,Phase");

    let magnitude = classify(&stack(
        "ORIGINAL\\PRIMARY\\M\\NORM\\DIS3D\\DIS2D",
        "STAGE_pd_fl3d_tra",
        "*fl3d2r",
    ));
    assert!(magnitude.entered.iter().any(|r| r == "stage"));
    assert_eq!(magnitude.stored("provenance"), "RawRecon");
    assert_eq!(magnitude.stored("base"), "PDw");

    let map = classify(&stack("DERIVED\\PRIMARY\\T1MAP", "STAGE_T1map", ""));
    assert!(map.entered.iter().any(|r| r == "stage"));
    assert_eq!(map.stored("provenance"), "STAGE");

    let other = classify(&stack("ORIGINAL\\PRIMARY\\M\\ND", "gre_me_pd", "*fl3d6"));
    assert!(!other.entered.iter().any(|r| r == "stage"));
}

/// One spelling of a value in a row, and the one a release name can carry:
/// what the MRI pack stores for a technique, a base and a post-contrast
/// value is a plain word of letters and digits (an underscore in
/// `not_given`, which no name reads), and every word a row held under an
/// earlier version of the pack still names its value.
#[test]
fn the_mri_pack_stores_one_plain_word_a_value_and_reads_the_earlier_ones() {
    let pack = nils_pack::load(&common::shipped_mri(), None).expect("the MRI pack loads");
    for axis in ["technique", "base"] {
        let a = pack.axis(axis).unwrap();
        for i in 0..a.values.len() {
            let stored = a.stored(i);
            assert!(
                stored.chars().all(|c| c.is_ascii_alphanumeric()),
                "{axis}: {} stores {stored}",
                a.values[i].id
            );
        }
    }
    let contrast = pack.axis("post_contrast").unwrap();
    assert_eq!(contrast.stored_of("given"), Some("given"));
    assert_eq!(contrast.stored_of("not_given"), Some("not_given"));
    // (axis, a word rows held before, the value's identity, what a row stores)
    for (axis, earlier, id, stored) in [
        ("post_contrast", "1", "given", "given"),
        ("post_contrast", "0", "not_given", "not_given"),
        ("base", "T2*w", "T2starw", "T2starw"),
        ("technique", "RESOLVE", "MS-EPI", "rsEPI"),
        ("technique", "MAVRIC", "MAVRIC", "MSI"),
        ("technique", "HASTE", "SS-TSE", "SSTSE"),
        ("technique", "TIRM", "IR-TSE", "IRTSE"),
        ("technique", "RESTORE", "VFA-TSE", "DETSE"),
        ("technique", "MEDIC", "comb-ME-GRE", "combMEGRE"),
        ("technique", "CISS", "CISS", "pcbSSFP"),
        ("technique", "FIESTA", "bSSFP", "bSSFP"),
        ("technique", "PSIF", "SSFP", "SSFPecho"),
        ("technique", "VIBE", "VI-GRE", "VIGRE"),
        ("technique", "TurboFLASH", "FSP-GRE", "FSPGRE"),
        ("technique", "FLASH", "SP-GRE", "SPGRE"),
        ("technique", "FISP", "SS-GRE", "SSFPFID"),
        ("technique", "DWI-TSE", "DWI-TSE", "DWITSE"),
        ("technique", "DWI-EPI", "DWI-EPI", "DWIEPI"),
        ("technique", "DWI-STEAM", "DWI-STEAM", "DWISTEAM"),
        ("technique", "SE-EPI", "SE-EPI", "SEEPI"),
        ("technique", "GRE-EPI", "GRE-EPI", "GREEPI"),
        ("technique", "CE-MRA", "CE-MRA", "CEMRA"),
        ("technique", "VFA-GRE", "VFA-GRE", "VFAGRE"),
    ] {
        let a = pack.axis(axis).unwrap();
        assert_eq!(a.id_of(earlier), Some(id), "{axis} {earlier}");
        assert_eq!(a.stored_of(earlier), Some(stored), "{axis} {earlier}");
        assert_eq!(a.stored_of(id), Some(stored), "{axis} {id}");
    }
    // a person still reads the star
    assert_eq!(
        pack.axis("base").unwrap().words_of_stored("T2starw"),
        "T2*w"
    );
    // no name is shared by two values of an axis, so the order a text is
    // read in decides nothing
    for a in &pack.axes {
        let mut seen: std::collections::BTreeMap<String, &str> = Default::default();
        for v in &a.values {
            let names = std::iter::once(&v.id)
                .chain(v.aliases.iter())
                .chain(std::iter::once(&v.label))
                .chain(v.stored.iter());
            for name in names {
                let held = seen.entry(name.clone()).or_insert(v.id.as_str());
                assert_eq!(*held, v.id, "{}: {name} names two values", a.name);
            }
        }
    }
    // the pick model reads a row by the same names
    let picks = &pack.picks[0];
    assert_eq!(picks.stored("post_contrast", "1"), "given");
    assert_eq!(picks.stored("technique", "FLASH"), "SPGRE");
    assert_eq!(picks.stored("slice_thickness", "1"), "1");
}

/// One word for a value, in the registry and in a file's name: every name
/// token of the BIDS mapping is the word a row stores for its value, unless
/// its group says its tokens are words of their own; every technique has a
/// token; and a token that drifts from the stored word is found.
#[test]
fn a_name_token_is_the_word_a_row_stores() {
    let pack = nils_pack::load(&common::shipped_mri(), None).expect("the MRI pack loads");
    assert_eq!(pack.token_drift(), [], "nils pack validate refuses these");
    let technique = pack.axis("technique").unwrap();
    let tokens = pack
        .bids
        .acq
        .iter()
        .find(|g| g.from == "technique")
        .expect("the mapping names a technique");
    assert!(
        tokens.own_words.is_none(),
        "a technique's word is the stored one"
    );
    for (i, v) in technique.values.iter().enumerate() {
        assert_eq!(
            tokens.tokens.get(&v.id).map(String::as_str),
            Some(technique.stored(i)),
            "{}",
            v.id
        );
    }
    // the groups that keep words of their own say why
    for group in &pack.bids.acq {
        let Some(axis) = pack.axis(&group.from) else {
            continue;
        };
        let differs = group
            .tokens
            .iter()
            .any(|(value, token)| axis.stored_of(value) != Some(token.as_str()));
        assert_eq!(
            differs,
            group.own_words.is_some(),
            "{} {:?}: own_words is said where a token differs, and only there",
            group.from,
            group.modes
        );
    }
    // a token that is another word is found, with the word it should be
    let mut drifted = pack.clone();
    for group in &mut drifted.bids.acq {
        if group.from == "technique" {
            group.tokens.insert("SP-GRE".into(), "FLASH".into());
        }
    }
    let quad = |a: &str, b: &str, c: &str, d: &str| {
        (a.to_string(), b.to_string(), c.to_string(), d.to_string())
    };
    assert_eq!(
        drifted.token_drift(),
        [quad("technique", "SP-GRE", "FLASH", "SPGRE")]
    );
    // and excused where the group says its words are its own
    for group in &mut drifted.bids.acq {
        if group.from == "technique" {
            group.own_words = Some("a test's reason".into());
        }
    }
    assert_eq!(drifted.token_drift(), []);
}
