//! A block reference's clip: the boundary a SPATIAL_FILTER object keeps,
//! reached through the reference's extension dictionary (`ACAD_FILTER` then
//! `SPATIAL`), is carried by InsertEntity::clip as the file states it. A
//! reference without one is unclipped; a clip the file points at but does
//! not state readably is reported, not guessed.

use uncad_model::model::{Entity, InsertClip, InsertEntity};
use undxf::read_str;

/// Pairs as DXF text: a group code right-aligned in three columns, then the value.
fn dxf(groups: &[(i32, &str)]) -> String {
    groups
        .iter()
        .map(|(code, value)| format!("{code:>3}\n{value}\n"))
        .collect()
}

/// An INSERT (handle 2A) whose extension dictionary is `D1`, in the ENTITIES section.
fn entities(xdict: Option<&str>) -> String {
    let mut g = vec![(0, "INSERT"), (5, "2A")];
    if let Some(handle) = xdict {
        g.extend([(102, "{ACAD_XDICTIONARY"), (360, handle), (102, "}")]);
    }
    g.extend([(8, "0"), (2, "PLATE"), (10, "5"), (20, "5"), (30, "0")]);
    format!(
        "{}{}{}",
        dxf(&[(0, "SECTION"), (2, "ENTITIES")]),
        dxf(&g),
        dxf(&[(0, "ENDSEC")])
    )
}

fn dictionary(handle: &str, entries: &[(&str, &str)]) -> String {
    let mut g = vec![(0, "DICTIONARY"), (5, handle), (100, "AcDbDictionary")];
    for (name, target) in entries {
        g.push((3, name));
        g.push((350, target));
    }
    dxf(&g)
}

/// A SPATIAL_FILTER object: `vertices`, then the flags and distances, then
/// `matrix_values` values of group 40.
fn filter(
    handle: &str,
    vertices: &[(&str, &str)],
    enabled: &str,
    front: Option<&str>,
    back: Option<&str>,
    matrix_values: usize,
) -> String {
    let count = vertices.len().to_string();
    let mut g = vec![
        (0, "SPATIAL_FILTER"),
        (5, handle),
        (100, "AcDbFilter"),
        (100, "AcDbSpatialFilter"),
        (70, count.as_str()),
    ];
    for (x, y) in vertices {
        g.push((10, x));
        g.push((20, y));
    }
    g.extend([
        (210, "0"),
        (220, "0"),
        (230, "1"),
        (11, "0"),
        (21, "0"),
        (31, "0"),
        (71, enabled),
    ]);
    match front {
        Some(d) => g.extend([(72, "1"), (40, d)]),
        None => g.push((72, "0")),
    }
    match back {
        Some(d) => g.extend([(73, "1"), (41, d)]),
        None => g.push((73, "0")),
    }
    // 1, 2, 3 ... so that every value of the two matrices is told apart
    let numbers: Vec<String> = (1..=matrix_values).map(|n| n.to_string()).collect();
    for n in &numbers {
        g.push((40, n));
    }
    dxf(&g)
}

fn objects(parts: &[String]) -> String {
    format!(
        "{}{}{}",
        dxf(&[(0, "SECTION"), (2, "OBJECTS")]),
        parts.concat(),
        dxf(&[(0, "ENDSEC"), (0, "EOF")])
    )
}

fn read_one(text: &str) -> (InsertEntity, Vec<String>) {
    let db = read_str(text).unwrap();
    let warnings = db.read_diagnostics.warnings.clone();
    match &db.entities[..] {
        [Entity::Insert(i)] => (i.clone(), warnings),
        other => panic!("one INSERT expected: {other:?}"),
    }
}

fn chain(spatial: &str) -> Vec<String> {
    vec![
        dictionary("D1", &[("ACAD_FILTER", "D2")]),
        dictionary("D2", &[("SPATIAL", spatial)]),
    ]
}

fn clipped(filter_text: String) -> (InsertEntity, Vec<String>) {
    let mut parts = chain("F1");
    parts.push(filter_text);
    read_one(&format!("{}{}", entities(Some("D1")), objects(&parts)))
}

#[test]
fn a_rectangle_clip_is_read_as_the_file_states_it() {
    let (i, warnings) = clipped(filter(
        "F1",
        &[("7.5", "2.25"), ("10", "13")],
        "1",
        None,
        None,
        24,
    ));
    assert!(warnings.is_empty(), "{warnings:?}");
    let c: InsertClip = i.clip.expect("a clip");
    assert_eq!(c.boundary.len(), 2);
    assert_eq!((c.boundary[0].x, c.boundary[0].y), (7.5, 2.25));
    assert_eq!((c.boundary[1].x, c.boundary[1].y), (10.0, 13.0));
    assert_eq!(
        (c.extrusion.x, c.extrusion.y, c.extrusion.z),
        (0.0, 0.0, 1.0)
    );
    assert_eq!((c.origin.x, c.origin.y, c.origin.z), (0.0, 0.0, 0.0));
    assert!(c.enabled);
    assert_eq!((c.front_distance, c.back_distance), (None, None));
    // the twenty-four values of group 40 fall into the two matrices, in order
    assert_eq!(
        c.inverse_insert_matrix,
        [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0]
    );
    assert_eq!(
        c.clip_matrix,
        [13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 20.0, 21.0, 22.0, 23.0, 24.0]
    );
}

#[test]
fn a_polygon_with_both_planes_and_the_clip_switched_off_is_read_as_such() {
    let (i, warnings) = clipped(filter(
        "F1",
        &[("0", "0"), ("4", "0"), ("2", "3")],
        "0",
        Some("1.5"),
        Some("-2"),
        24,
    ));
    assert!(warnings.is_empty(), "{warnings:?}");
    let c = i.clip.expect("a clip");
    assert_eq!(c.boundary.len(), 3);
    assert!(!c.enabled);
    assert_eq!(c.front_distance, Some(1.5));
    assert_eq!(c.back_distance, Some(-2.0));
    // the front distance is the first 40 and is not a matrix value
    assert_eq!(c.inverse_insert_matrix[0], 1.0);
    assert_eq!(c.clip_matrix[11], 24.0);
}

#[test]
fn a_reference_without_an_extension_dictionary_is_unclipped() {
    let (i, warnings) = read_one(&format!(
        "{}{}",
        entities(None),
        objects(&[filter("F1", &[("0", "0"), ("1", "1")], "1", None, None, 24)])
    ));
    assert_eq!(i.clip, None);
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn an_extension_dictionary_with_no_filter_leaves_the_reference_unclipped() {
    let (i, warnings) = read_one(&format!(
        "{}{}",
        entities(Some("D1")),
        objects(&[dictionary("D1", &[("ACAD_GROUP", "D9")])])
    ));
    assert_eq!(i.clip, None);
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn a_filter_with_too_few_matrix_values_is_reported_and_the_reference_is_read_unclipped() {
    let (i, warnings) = clipped(filter("F1", &[("0", "0"), ("1", "1")], "1", None, None, 20));
    assert_eq!(i.clip, None);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with("CLIP_UNREADABLE: INSERT 2A is clipped"),
        "{}",
        warnings[0]
    );
    assert!(
        warnings[0].contains("20 values of group 40"),
        "{}",
        warnings[0]
    );
}

#[test]
fn a_filter_the_objects_section_does_not_hold_is_reported() {
    let (i, warnings) = read_one(&format!(
        "{}{}",
        entities(Some("D1")),
        objects(&chain("F7"))
    ));
    assert_eq!(i.clip, None);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("F7"), "{}", warnings[0]);
}

#[test]
fn a_clip_on_a_reference_inside_a_block_is_read_too() {
    let blocks = format!(
        "{}{}{}{}{}{}",
        dxf(&[(0, "SECTION"), (2, "BLOCKS")]),
        dxf(&[
            (0, "BLOCK"),
            (5, "B1"),
            (8, "0"),
            (2, "OUTER"),
            (70, "0"),
            (10, "0"),
            (20, "0"),
            (30, "0")
        ]),
        dxf(&[
            (0, "INSERT"),
            (5, "3C"),
            (102, "{ACAD_XDICTIONARY"),
            (360, "D1"),
            (102, "}"),
            (8, "0"),
            (2, "PLATE"),
            (10, "0"),
            (20, "0"),
            (30, "0"),
        ]),
        dxf(&[(0, "ENDBLK"), (5, "B2"), (8, "0")]),
        dxf(&[(0, "ENDSEC")]),
        dxf(&[(0, "SECTION"), (2, "ENTITIES")]),
    );
    let mut parts = chain("F1");
    parts.push(filter("F1", &[("0", "0"), ("2", "2")], "1", None, None, 24));
    let text = format!("{blocks}{}{}", dxf(&[(0, "ENDSEC")]), objects(&parts));
    let db = read_str(&text).unwrap();
    let block = db
        .tables
        .block_records
        .get("OUTER")
        .expect("the block the file defines");
    let inserts: Vec<&InsertEntity> = block
        .entities
        .iter()
        .filter_map(|e| match e {
            Entity::Insert(i) => Some(i),
            _ => None,
        })
        .collect();
    assert_eq!(inserts.len(), 1);
    assert!(inserts[0].clip.is_some());
}

/// The filter's own extension dictionary `X1`, which names a roundtrip record `R1`.
fn with_extension_dictionary(filter_text: String) -> String {
    filter_text.replacen(
        "  5\nF1\n",
        "  5\nF1\n102\n{ACAD_XDICTIONARY\n360\nX1\n102\n}\n",
        1,
    )
}

fn xrecord(handle: &str, sections: &[&str]) -> String {
    let mut g = vec![
        (0, "XRECORD"),
        (5, handle),
        (100, "AcDbXrecord"),
        (280, "1"),
    ];
    for name in sections {
        g.push((102, name));
        g.push((10, "399.7"));
        g.push((20, "233.4"));
        g.push((30, "0.0"));
    }
    dxf(&g)
}

fn clip_with_record(extra: Vec<String>) -> InsertClip {
    let mut parts = chain("F1");
    parts.push(with_extension_dictionary(filter(
        "F1",
        &[("0", "0"), ("4", "3")],
        "1",
        None,
        None,
        24,
    )));
    parts.extend(extra);
    let (i, warnings) = read_one(&format!("{}{}", entities(Some("D1")), objects(&parts)));
    assert!(warnings.is_empty(), "{warnings:?}");
    i.clip.expect("a clip")
}

#[test]
fn a_filter_with_no_extension_dictionary_is_not_inverted() {
    let (i, _) = clipped(filter("F1", &[("0", "0"), ("4", "3")], "1", None, None, 24));
    assert_eq!(i.clip.expect("a clip").inverted, Some(false));
}

#[test]
fn the_inverted_section_of_the_roundtrip_record_marks_an_inverted_clip() {
    let clip = clip_with_record(vec![
        dictionary("X1", &[("ACAD_XREC_ROUNDTRIP", "R1")]),
        xrecord(
            "R1",
            &[
                "ACAD_INVERTEDCLIP_ROUNDTRIP",
                "ACAD_INVERTEDCLIP_ROUNDTRIP_COMPARE",
            ],
        ),
    ]);
    assert_eq!(clip.inverted, Some(true));
}

#[test]
fn a_roundtrip_record_without_the_inverted_section_is_not_inverted() {
    let clip = clip_with_record(vec![
        dictionary("X1", &[("ACAD_XREC_ROUNDTRIP", "R1")]),
        xrecord("R1", &["ACAD_SOMETHING_ELSE"]),
    ]);
    assert_eq!(clip.inverted, Some(false));
    // a dictionary that holds no roundtrip record says nothing of inversion either
    let clip = clip_with_record(vec![dictionary("X1", &[("OTHER", "R9")])]);
    assert_eq!(clip.inverted, Some(false));
}

#[test]
fn a_chain_that_names_an_object_the_file_does_not_hold_is_not_known() {
    // the filter's extension dictionary is not in the OBJECTS section
    assert_eq!(clip_with_record(vec![]).inverted, None);
    // the dictionary names a record that is not there
    let clip = clip_with_record(vec![dictionary("X1", &[("ACAD_XREC_ROUNDTRIP", "R1")])]);
    assert_eq!(clip.inverted, None);
}
