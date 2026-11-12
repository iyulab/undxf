//! The clip a block reference carries: a `SPATIAL_FILTER` object, reached
//! from the reference through its extension dictionary -- the reference's
//! `{ACAD_XDICTIONARY` handle (group 360) names a DICTIONARY, whose entry
//! `ACAD_FILTER` names a second DICTIONARY, whose entry `SPATIAL` names the
//! filter.
//!
//! The objects live in the OBJECTS section, after the entities that point
//! at them, so the reader keeps what it finds and settles each reference
//! once the section is in.

use crate::pairs::{Pair, ReadError};
use std::collections::BTreeMap;
use uncad_model::model::{InsertClip, Point2D, Point3D};

/// A DICTIONARY object's entries: each name with the handle (upper-case) it
/// maps to.
pub(crate) type Dictionary = BTreeMap<String, String>;

/// What the OBJECTS section said about a filter: the clip, or why the
/// record cannot be read as one.
pub(crate) type Filter = Result<InsertClip, String>;

/// The handle (upper-case) the extension dictionary group of an entity's
/// common part names, if it has one.
pub(crate) fn extension_dictionary(head: &[Pair<'_>]) -> Option<String> {
    let at = head
        .iter()
        .position(|p| p.code == 102 && p.value.trim() == "{ACAD_XDICTIONARY")?;
    let handle = head[at + 1..]
        .iter()
        .take_while(|p| !(p.code == 102 && p.value.trim() == "}"))
        .find(|p| p.code == 360)?
        .value
        .trim();
    (!handle.is_empty()).then(|| handle.to_ascii_uppercase())
}

/// A DICTIONARY object under its handle, with its entries. A name is
/// written (3) before the handle it maps to (350 for a soft owner, 360 for
/// a hard one); a name with no handle after it is not an entry.
pub(crate) fn dictionary(record: &[Pair<'_>]) -> Option<(String, Dictionary)> {
    let handle = record.iter().find(|p| p.code == 5)?.value.trim();
    if handle.is_empty() {
        return None;
    }
    let mut entries = Dictionary::new();
    let mut name: Option<&str> = None;
    for p in record {
        match p.code {
            3 => name = Some(p.value),
            350 | 360 => {
                if let Some(n) = name.take() {
                    let target = p.value.trim();
                    if !target.is_empty() {
                        entries.insert(n.to_string(), target.to_ascii_uppercase());
                    }
                }
            }
            _ => {}
        }
    }
    Some((handle.to_ascii_uppercase(), entries))
}

fn number(p: &Pair<'_>) -> Result<f64, ReadError> {
    p.value.trim().parse().map_err(|_| ReadError::BadNumber {
        line: p.line,
        code: p.code,
        text: p.value.to_string(),
    })
}

fn numbers(own: &[Pair<'_>], code: i32) -> Result<Vec<f64>, ReadError> {
    own.iter().filter(|p| p.code == code).map(number).collect()
}

fn first_or(own: &[Pair<'_>], code: i32, default: f64) -> Result<f64, ReadError> {
    own.iter()
        .find(|p| p.code == code)
        .map_or(Ok(default), number)
}

fn flag(own: &[Pair<'_>], code: i32) -> Result<bool, ReadError> {
    Ok(first_or(own, code, 0.0)? != 0.0)
}

fn point3(own: &[Pair<'_>], x: i32, default: [f64; 3]) -> Result<Point3D, ReadError> {
    Ok(Point3D {
        x: first_or(own, x, default[0])?,
        y: first_or(own, x + 10, default[1])?,
        z: first_or(own, x + 20, default[2])?,
    })
}

/// A SPATIAL_FILTER object under its handle, or `None` for one with no
/// handle, which nothing could point at. The filter is `Err` -- with what is
/// wrong -- when its record cannot be read as a clip: a clip that was
/// guessed at would leave the block looking whole.
///
/// After the `AcDbSpatialFilter` marker: the number of boundary vertices
/// (70) and the vertices (10, 20), the boundary plane's normal (210) and
/// origin (11), whether the clip is applied (71), whether it has a front
/// (72) and a back (73) plane and their distances (40, 41), then the two
/// matrices as twenty-four values of group 40.
pub(crate) fn spatial_filter(record: &[Pair<'_>]) -> Result<Option<(String, Filter)>, ReadError> {
    let Some(handle) = record
        .iter()
        .find(|p| p.code == 5)
        .map(|p| p.value.trim())
        .filter(|h| !h.is_empty())
    else {
        return Ok(None);
    };
    let handle = handle.to_ascii_uppercase();
    let Some(marker) = record
        .iter()
        .position(|p| p.code == 100 && p.value.trim() == "AcDbSpatialFilter")
    else {
        return Ok(Some((
            handle,
            Err("it has no AcDbSpatialFilter part".to_string()),
        )));
    };
    let own = &record[marker + 1..];

    let xs = numbers(own, 10)?;
    let ys = numbers(own, 20)?;
    let declared = first_or(own, 70, f64::NAN)?;
    if declared.is_nan() || declared < 2.0 || declared != xs.len() as f64 || xs.len() != ys.len() {
        return Ok(Some((
            handle,
            Err(format!(
                "it states {declared} boundary vertices (70) but has {} x and {} y values",
                xs.len(),
                ys.len()
            )),
        )));
    }
    let boundary = xs
        .iter()
        .zip(&ys)
        .map(|(&x, &y)| Point2D { x, y })
        .collect();

    let front = flag(own, 72)?;
    let back = flag(own, 73)?;
    let mut group40 = numbers(own, 40)?;
    let wanted = 24 + usize::from(front);
    if group40.len() != wanted {
        return Ok(Some((
            handle,
            Err(format!(
                "it has {} values of group 40 where its flags call for {wanted}",
                group40.len()
            )),
        )));
    }
    let front_distance = front.then(|| group40.remove(0));
    let back_distances = numbers(own, 41)?;
    if back && back_distances.is_empty() {
        return Ok(Some((
            handle,
            Err("it has a back clipping plane (73) but no distance (41)".to_string()),
        )));
    }
    let back_distance = back.then(|| back_distances[0]);

    let matrix = |from: usize| -> [f64; 12] {
        let mut m = [0.0; 12];
        m.copy_from_slice(&group40[from..from + 12]);
        m
    };
    Ok(Some((
        handle,
        Ok(InsertClip {
            boundary,
            extrusion: point3(own, 210, [0.0, 0.0, 1.0])?,
            origin: point3(own, 11, [0.0, 0.0, 0.0])?,
            enabled: first_or(own, 71, 1.0)? != 0.0,
            front_distance,
            back_distance,
            inverse_insert_matrix: matrix(0),
            clip_matrix: matrix(12),
            // Settled once the section is in: the record lives in another object.
            inverted: None,
        }),
    )))
}

/// What a reference's extension dictionary says about a clip.
pub(crate) enum Settled<'a> {
    /// No clip: the reference has no extension dictionary, or its dictionary
    /// holds no spatial filter.
    None,
    Clip(&'a InsertClip),
    /// A filter the reference points at that cannot be read as a clip.
    Unreadable(String),
}

/// The name of the record, under a filter's extension dictionary, that
/// carries what AutoCAD keeps of a clip beyond the filter's own fields.
const ROUNDTRIP_RECORD: &str = "ACAD_XREC_ROUNDTRIP";

/// The section of that record that marks an inverted clip (a group 102 whose
/// value is this name).
const INVERTED_SECTION: &str = "ACAD_INVERTEDCLIP_ROUNDTRIP";

/// Whether an XRECORD object holds the inverted-clip section: it does when
/// one of its group 102 values is the section's name.
pub(crate) fn has_inverted_section(record: &[Pair<'_>]) -> bool {
    record
        .iter()
        .any(|p| p.code == 102 && p.value.trim() == INVERTED_SECTION)
}

/// Settles `InsertClip::inverted` of every readable filter: the filter's own
/// extension dictionary names the roundtrip record, and the record says it.
/// A filter with no extension dictionary, or whose dictionary has no such
/// entry, is not inverted; a chain that names an object the section does not
/// hold is "not known" and stays `None`.
pub(crate) fn settle_inverted(
    filters: &mut BTreeMap<String, Filter>,
    filter_dictionaries: &BTreeMap<String, String>,
    dictionaries: &BTreeMap<String, Dictionary>,
    records: &BTreeMap<String, bool>,
) {
    for (handle, filter) in filters.iter_mut() {
        let Ok(clip) = filter else { continue };
        clip.inverted = (|| {
            let Some(xdict) = filter_dictionaries.get(handle) else {
                return Some(false);
            };
            let entries = dictionaries.get(xdict)?;
            let Some(record) = entries.get(ROUNDTRIP_RECORD) else {
                return Some(false);
            };
            records.get(record).copied()
        })();
    }
}

/// Follows `xdict` -> `ACAD_FILTER` -> `SPATIAL` -> the filter.
pub(crate) fn settle<'a>(
    xdict: &str,
    dictionaries: &BTreeMap<String, Dictionary>,
    filters: &'a BTreeMap<String, Filter>,
) -> Settled<'a> {
    let Some(filter_dictionary) = dictionaries.get(xdict).and_then(|d| d.get("ACAD_FILTER")) else {
        return Settled::None;
    };
    let Some(spatial) = dictionaries
        .get(filter_dictionary)
        .and_then(|d| d.get("SPATIAL"))
    else {
        return Settled::None;
    };
    match filters.get(spatial) {
        Some(Ok(clip)) => Settled::Clip(clip),
        Some(Err(why)) => Settled::Unreadable(format!("its SPATIAL_FILTER {spatial}: {why}")),
        None => Settled::Unreadable(format!(
            "its ACAD_FILTER dictionary names a SPATIAL_FILTER {spatial} that the OBJECTS section does not hold"
        )),
    }
}
