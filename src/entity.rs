//! One entity from its pairs. The pairs of an entity are everything after
//! its `0` line up to the next `0` line; which of them mean what is the DXF
//! reference's table for that type.

use crate::decode::string;
use crate::pairs::{Pair, ReadError};
use std::collections::BTreeMap;
use uncad_model::model::{
    AcadTableEntity, ArcEntity, AttdefEntity, AttribEntity, AttributeFlags, CircleEntity,
    Confidence, DimensionEntity, DimensionKind, DimensionPoints, Dogleg, EllipseEntity, Entity,
    EntityCommon, EntityId, EntityLinetype, Face3DEntity, HatchEntity, HorizontalJustification,
    ImageEntity, InsertArray, InsertEntity, LeaderAnnotation, LeaderEntity, LeaderPath, LeaderRoot,
    LightEntity, LightType, LineEntity, LwPolylineEntity, MLineEntity, MLineVertex,
    MTextAttachment, MTextEntity, MultiLeaderBlock, MultiLeaderContent, MultiLeaderEntity,
    MultiLeaderText, OrdinateAxis, Origin, OverrideValue, Point2D, Point3D, PointEntity,
    PolylineVertex, RayEntity, Ref, Solid3DEntity, SolidEntity, SplineEntity, StyleOverride,
    TableCell, TableCellKind, TableFlow, TableGrid, TableRow, TextEntity, TextOverride,
    ToleranceEntity, VerticalJustification, ViewportEntity, ViewportView, WipeoutEntity,
};

/// Where the IDs of handle-less entities live: above every possible handle
/// value, so they can never collide with a handle-derived ID. The same rule
/// as the other reader of this model, so both name a handle-less entity the
/// same way.
const HANDLELESS_ID_BASE: u64 = 1 << 63;

/// What the reader says about an entity's handle group, when it has to.
enum HandleNote {
    /// The group is there with no value.
    Empty { line: usize },
    /// The value is not below 2^63, where the IDs of handle-less entities start.
    OutOfRange { line: usize },
}

/// The start of the warning for a handle group with no value.
pub(crate) const EMPTY_HANDLE: &str = "EMPTY_HANDLE";
/// The start of the warning for a handle that cannot be told from a
/// handle-less entity's ID.
pub(crate) const HANDLE_OUT_OF_RANGE: &str = "HANDLE_OUT_OF_RANGE";

/// Which space an entity of the ENTITIES section belongs to (DXF 67).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    Model,
    Paper,
}

/// An entity as read, before its references are resolved against the
/// tables: layer and block names are carried as the file wrote them.
pub struct Read {
    pub entity: Entity,
    pub space: Space,
    /// A MULTILEADER's line-type groups, which settle its
    /// [`line_type`](uncad_model::model::MultiLeaderEntity::line_type) once
    /// the style it names is known; `None` for every other type.
    pub line_type_groups: Option<LineTypeGroups>,
    /// An ACAD_TABLE that states no flow direction of its own: the handle
    /// (upper-case) of the TABLESTYLE it points at (DXF 342), whose flow
    /// settles the table's [`flow`](uncad_model::model::AcadTableEntity::flow)
    /// once the styles are read. `None` for every other entity.
    pub table_style: Option<String>,
    /// `true` for an INSERT whose attributes follow (DXF 66).
    pub attribs_follow: bool,
    /// An INSERT's extension dictionary (the handle of its `{ACAD_XDICTIONARY`
    /// group 360, upper-case), where a clip is kept; `None` for every other
    /// entity and for an INSERT that has none.
    pub extension_dictionary: Option<String>,
    /// What this reader had to substitute for something the file did not
    /// say, where the substitute is not a reading the format supports.
    ///
    /// Most absent groups have an answer: a flag word that is not there
    /// means no bit is set, an absent colour means ByLayer, an absent scale
    /// means one. Those are readings, and they are silent because there is
    /// nothing to report. What lands here is the other kind -- a group the
    /// entity cannot be understood without, where filling a value would let
    /// a damaged file read as an intact one.
    pub warnings: Vec<String>,
}

fn number(p: &Pair<'_>) -> Result<f64, ReadError> {
    p.value.trim().parse().map_err(|_| ReadError::BadNumber {
        line: p.line,
        code: p.code,
        text: p.value.to_string(),
    })
}

fn integer(p: &Pair<'_>) -> Result<i64, ReadError> {
    p.value.trim().parse().map_err(|_| ReadError::BadNumber {
        line: p.line,
        code: p.code,
        text: p.value.to_string(),
    })
}

/// The first value of group `code`, as a number.
fn num(pairs: &[Pair<'_>], code: i32) -> Result<Option<f64>, ReadError> {
    pairs
        .iter()
        .find(|p| p.code == code)
        .map(number)
        .transpose()
}

pub(crate) fn num_or(pairs: &[Pair<'_>], code: i32, default: f64) -> Result<f64, ReadError> {
    Ok(num(pairs, code)?.unwrap_or(default))
}

pub(crate) fn int(pairs: &[Pair<'_>], code: i32) -> Result<Option<i64>, ReadError> {
    pairs
        .iter()
        .find(|p| p.code == code)
        .map(integer)
        .transpose()
}

fn text<'a>(pairs: &[Pair<'a>], code: i32) -> Option<&'a str> {
    pairs.iter().find(|p| p.code == code).map(|p| p.value)
}

/// The dimension-style variables an entity sets for itself: the `DSTYLE`
/// list in its extended data under the `ACAD` application -- `1000 DSTYLE`,
/// `1002 {`, then (1070 variable, value) pairs, `1002 }`. The value's group
/// says its kind: 1040 a real, 1070 or 1071 an integer, 1000 a string, 1005
/// a handle. Empty when the entity carries no such list; a list cut short
/// by the end of the entity keeps the pairs it has.
fn style_overrides(pairs: &[Pair<'_>]) -> Result<Vec<StyleOverride>, ReadError> {
    let mut overrides = Vec::new();
    let mut app = "";
    let mut i = 0;
    while i < pairs.len() {
        let p = &pairs[i];
        match p.code {
            1001 => app = p.value.trim(),
            1000 if app == "ACAD" && p.value.trim() == "DSTYLE" => {
                i += 1;
                // The opening brace, then pairs up to the closing one.
                if pairs
                    .get(i)
                    .is_some_and(|b| b.code == 1002 && b.value.trim() == "{")
                {
                    i += 1;
                }
                while let [variable, value, ..] = &pairs[i..] {
                    if variable.code != 1070 {
                        break;
                    }
                    let value = match value.code {
                        1040 => OverrideValue::Real(number(value)?),
                        1070 | 1071 => {
                            OverrideValue::Integer(integer(value)?.try_into().map_err(|_| {
                                ReadError::BadNumber {
                                    line: value.line,
                                    code: value.code,
                                    text: value.value.to_string(),
                                }
                            })?)
                        }
                        1000 => OverrideValue::Text(value.value.to_string()),
                        1005 => OverrideValue::Handle(value.value.trim().to_string()),
                        _ => break,
                    };
                    let variable =
                        u16::try_from(integer(variable)?).map_err(|_| ReadError::BadNumber {
                            line: variable.line,
                            code: variable.code,
                            text: variable.value.to_string(),
                        })?;
                    overrides.push(StyleOverride { variable, value });
                    i += 2;
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    Ok(overrides)
}

/// The 10/20/30 point of a record (a VERTEX's position), for the reader.
pub fn point3_of(pairs: &[Pair<'_>]) -> Result<Point3D, ReadError> {
    point3(pairs, 10)
}

fn point3(pairs: &[Pair<'_>], x: i32) -> Result<Point3D, ReadError> {
    Ok(Point3D {
        x: num_or(pairs, x, 0.0)?,
        y: num_or(pairs, x + 10, 0.0)?,
        z: num_or(pairs, x + 20, 0.0)?,
    })
}

fn point2(pairs: &[Pair<'_>], x: i32) -> Result<Point2D, ReadError> {
    Ok(Point2D {
        x: num_or(pairs, x, 0.0)?,
        y: num_or(pairs, x + 10, 0.0)?,
    })
}

/// The extrusion direction (DXF 210), written only when it is not the
/// default Z axis.
pub(crate) fn extrusion(pairs: &[Pair<'_>]) -> Result<Point3D, ReadError> {
    Ok(optional_point3(pairs, 210)?.unwrap_or(Point3D {
        x: 0.0,
        y: 0.0,
        z: 1.0,
    }))
}

fn radians(pairs: &[Pair<'_>], code: i32) -> Result<f64, ReadError> {
    Ok(num_or(pairs, code, 0.0)?.to_radians())
}

/// The `common` block of an entity, and the line of a handle group (5) that
/// is written empty. `ordinal` numbers handle-less entities.
///
/// A handle group with no value states no handle -- the same fact as no
/// group -- so the entity is read as handle-less, and the caller says so.
/// Any other text that is not a hexadecimal number is still an error.
fn common(
    pairs: &[Pair<'_>],
    ordinal: u64,
) -> Result<(EntityCommon, Option<HandleNote>), ReadError> {
    // The first handle group decides, the same one for what is read from it
    // and for what is said about it.
    let first = pairs.iter().find(|p| p.code == 5);
    let mut note = None;
    let handle = match first {
        Some(p) if p.value.trim().is_empty() => {
            note = Some(HandleNote::Empty { line: p.line });
            None
        }
        Some(p) => Some(p.value),
        None => None,
    };
    let handleless = || (EntityId::new(HANDLELESS_ID_BASE | ordinal), Ref::Absent);
    let (id, source_handle) = match handle {
        Some(h) => {
            let line = first.map_or(0, |p| p.line);
            let value = u64::from_str_radix(h.trim(), 16).map_err(|_| ReadError::BadNumber {
                line,
                code: 5,
                text: h.to_string(),
            })?;
            if value >= HANDLELESS_ID_BASE {
                // A handle this large would be the ID of a handle-less entity.
                note = Some(HandleNote::OutOfRange { line });
                handleless()
            } else {
                (
                    EntityId::new(value),
                    Ref::Resolved(h.trim().to_ascii_uppercase()),
                )
            }
        }
        None => handleless(),
    };
    // The layer is carried by name here and resolved against the LAYER
    // table by the reader once every table is in.
    let layer = match text(pairs, 8) {
        Some(name) => Ref::Unresolved(string(name)),
        None => Ref::Absent,
    };
    let color_index = int(pairs, 62)?.map_or(256, |c| c as i16);
    let true_color = int(pairs, 420)?.map(|c| (c as u32) & 0xff_ffff);
    let common = EntityCommon {
        id,
        origin: Origin::Vector,
        confidence: Confidence::High,
        source_handle,
        layer,
        color_index,
        true_color,
        // Written only when set: no group 60 is a visible entity.
        invisible: int(pairs, 60)? == Some(1),
        linetype: linetype(text(pairs, 6)),
        linetype_scale: num_or(pairs, 48, 1.0)?,
        // Carried as stated; an absent group becomes BYLAYER once the
        // drawing's version is known to have the property (`Reader::finish`).
        lineweight: int(pairs, 370)?.map(|w| w as i16),
        transparency: int(pairs, 440)?.map(|t| t as u32),
    };
    Ok((common, note))
}

/// An entity's linetype (DXF 6): absent, or the pseudo-names BYLAYER and
/// BYBLOCK in any case, are not a table entry; any other name is carried
/// and resolved against the LTYPE table with the rest of the drawing.
fn linetype(name: Option<&str>) -> EntityLinetype {
    match name.map(str::trim) {
        None => EntityLinetype::ByLayer,
        Some(n) if n.eq_ignore_ascii_case("BYLAYER") => EntityLinetype::ByLayer,
        Some(n) if n.eq_ignore_ascii_case("BYBLOCK") => EntityLinetype::ByBlock,
        Some(n) => EntityLinetype::Named(Ref::Unresolved(string(n))),
    }
}

/// Groups an entity cannot be understood without: `(type, group, what the
/// group is, what this reader keeps in its place)`.
///
/// Two conditions put a group here, and both must hold. The DXF reference
/// lists it without "optional" -- its convention for a group that always
/// appears -- and no drawing this reader has been measured against leaves
/// it out. The second condition is not a formality: writers do omit some
/// groups the reference lists as always present, when their value is zero.
/// Those are rotations and flags (a text's rotation away from its default
/// direction, a leader's arrowhead flag), and reporting them would call an
/// intact file damaged, so they are read or carried as unstated instead and
/// are not listed. What is listed are the values an entity's size and shape
/// rest on, which were never seen missing.
///
/// An attribute's tag is here for a different reason: it is how a consumer
/// asks for the attribute and how a block definition and its references
/// line up, so an attribute without one is an entity nothing can place.
const REQUIRED_GROUPS: &[(&str, i32, &str, &str)] = &[
    ("ATTRIB", 2, "tag", "an empty one"),
    ("ATTDEF", 2, "tag", "an empty one"),
    ("ATTRIB", 40, "text height", "0"),
    ("ATTDEF", 40, "text height", "0"),
    ("TEXT", 40, "text height", "0"),
    ("CIRCLE", 40, "radius", "0"),
    ("ARC", 40, "radius", "0"),
    ("ARC", 50, "start angle", "0"),
    ("ARC", 51, "end angle", "0"),
    ("ELLIPSE", 11, "major axis", "a zero-length one"),
    ("ELLIPSE", 40, "axis ratio", "0"),
    ("ELLIPSE", 41, "start parameter", "0"),
    ("ELLIPSE", 42, "end parameter", "a full turn"),
    ("SPLINE", 71, "degree", "0"),
    ("TOLERANCE", 10, "insertion point", "the origin"),
    ("WIPEOUT", 10, "insertion point", "the origin"),
    ("ACAD_TABLE", 10, "insertion point", "the origin"),
    ("IMAGE", 10, "insertion point", "the origin"),
    ("IMAGE", 11, "pixel width vector", "the zero vector"),
    ("IMAGE", 12, "pixel height vector", "the zero vector"),
    ("IMAGE", 13, "size in pixels", "0 by 0"),
    ("MTEXT", 10, "insertion point", "the origin"),
    ("MTEXT", 40, "text height", "0"),
    ("DIMENSION", 11, "text position", "the origin"),
    ("ARC_DIMENSION", 11, "text position", "the origin"),
    ("POINT", 10, "position", "the origin"),
    ("SOLID", 10, "first corner", "the origin"),
    ("SOLID", 11, "second corner", "the origin"),
    ("SOLID", 12, "third corner", "the origin"),
    ("TRACE", 10, "first corner", "the origin"),
    ("TRACE", 11, "second corner", "the origin"),
    ("TRACE", 12, "third corner", "the origin"),
    ("3DFACE", 10, "first corner", "the origin"),
    ("3DFACE", 11, "second corner", "the origin"),
    ("3DFACE", 12, "third corner", "the origin"),
    ("RAY", 10, "base point", "the origin"),
    ("RAY", 11, "direction", "the zero vector"),
    ("XLINE", 10, "base point", "the origin"),
    ("XLINE", 11, "direction", "the zero vector"),
    ("VIEWPORT", 10, "center", "the origin"),
    ("VIEWPORT", 40, "width", "0"),
    ("VIEWPORT", 41, "height", "0"),
];

/// What this reader had to substitute for a required group of `type_name`
/// (see [`REQUIRED_GROUPS`]), one line per group, in the table's order.
/// Reporting is not refusing: the entity is kept, and the reader says what
/// it made up.
fn missing_required_groups(type_name: &str, pairs: &[Pair<'_>]) -> Vec<String> {
    REQUIRED_GROUPS
        .iter()
        .filter(|(t, code, ..)| *t == type_name && text(pairs, *code).is_none_or(str::is_empty))
        .map(|(t, code, what, kept)| {
            format!(
                "MISSING_REQUIRED_GROUP: {t} carries no {what} (group {code}); the entity is kept with {kept}"
            )
        })
        .collect()
}

/// The groups every entity carries: everything before the first subclass
/// marker after `AcDbEntity`. A type's own subclass may reuse their codes --
/// a section object's group 62 is its indicator colour, not the entity's --
/// so they are not looked for past it. A record without subclass markers
/// (before R13) is all common part and type part at once.
fn common_part<'p, 'a>(pairs: &'p [Pair<'a>]) -> &'p [Pair<'a>] {
    let end = pairs
        .iter()
        .position(|p| p.code == 100 && p.value.trim() != "AcDbEntity")
        .unwrap_or(pairs.len());
    &pairs[..end]
}

/// The entity's own groups: everything before an embedded object. A
/// multi-line attribute, for one, carries an MTEXT after a group 101 marker,
/// and that object writes its own insertion point, height and text under
/// the same codes as the attribute -- they are not the attribute's.
fn own_part<'p, 'a>(pairs: &'p [Pair<'a>]) -> &'p [Pair<'a>] {
    let end = pairs
        .iter()
        .position(|p| p.code == 101)
        .unwrap_or(pairs.len());
    &pairs[..end]
}

/// What a MULTILEADER states about how its lines are drawn, as the inputs
/// of [`uncad_model::model::LeaderLineType::resolve`]: the entity's override
/// flags (90), type (170) and style handle (340) -- the entity's own, which
/// follow its context data, not the like-numbered groups inside it -- and
/// each line's override flags (93) and type (170) inside its
/// `LEADER_LINE{` block, for the lines the model keeps (those with a point).
pub struct LineTypeGroups {
    pub flags: Option<u32>,
    pub entity_type: Option<i64>,
    pub style: Option<String>,
    pub lines: Vec<(Option<u32>, Option<i64>)>,
}

/// A MULTILEADER's line groups: what [`LineTypeGroups`] says, and the size
/// its arrowheads are drawn at, as
/// [`MultiLeaderEntity::resolve_arrow_size`] settles it from the context
/// data's arrowhead size (140, outside its leader roots) and each kept
/// line's override flags (93) and size (40) inside its `LEADER_LINE{` block.
fn multileader_line_groups(pairs: &[Pair<'_>]) -> Result<(LineTypeGroups, Option<f64>), ReadError> {
    // A flag word is a 32-bit pattern; a file may write it signed.
    let flags = |p: &Pair<'_>| integer(p).map(|v| v as u32);
    let mut groups = LineTypeGroups {
        flags: None,
        entity_type: None,
        style: None,
        lines: Vec::new(),
    };
    let mut context_arrow_size = None;
    let mut line_arrow_sizes = Vec::new();
    let mut in_context = false;
    let mut in_root = false;
    /// The line being read: whether it has a point, and its groups.
    #[derive(Default)]
    struct Line {
        has_point: bool,
        flags: Option<u32>,
        line_type: Option<i64>,
        arrow_size: Option<f64>,
    }
    let mut line: Option<Line> = None;
    for p in pairs {
        let value = p.value.trim();
        match (p.code, value) {
            (300, "CONTEXT_DATA{") => in_context = true,
            (301, "}") => in_context = false,
            (302, "LEADER{") if in_context => in_root = true,
            (303, "}") if in_context => in_root = false,
            (305, "}") if in_context => {
                if let Some(l) = line.take().filter(|l| l.has_point) {
                    groups.lines.push((l.flags, l.line_type));
                    line_arrow_sizes.push((l.flags, l.arrow_size));
                }
            }
            (304, "LEADER_LINE{") if in_context => line = Some(Line::default()),
            _ if in_context => match line.as_mut() {
                Some(l) => match p.code {
                    10 => l.has_point = true,
                    93 => l.flags = Some(flags(p)?),
                    170 => l.line_type = Some(integer(p)?),
                    40 => l.arrow_size = Some(number(p)?),
                    _ => {}
                },
                None if !in_root && p.code == 140 && context_arrow_size.is_none() => {
                    context_arrow_size = Some(number(p)?);
                }
                None => {}
            },
            (90, _) if groups.flags.is_none() => groups.flags = Some(flags(p)?),
            (170, _) if groups.entity_type.is_none() => groups.entity_type = Some(integer(p)?),
            (340, _) if groups.style.is_none() && !value.trim().is_empty() => {
                groups.style = Some(value.to_ascii_uppercase())
            }
            _ => {}
        }
    }
    let arrow_size = MultiLeaderEntity::resolve_arrow_size(context_arrow_size, line_arrow_sizes);
    Ok((groups, arrow_size))
}

/// Builds the entity `type_name` from its pairs.
pub fn read(type_name: &str, pairs: &[Pair<'_>], ordinal: u64) -> Result<Read, ReadError> {
    let pairs = own_part(pairs);
    let head = common_part(pairs);
    let (common, handle_note) = common(head, ordinal)?;
    let space = match int(head, 67)? {
        Some(1) => Space::Paper,
        _ => Space::Model,
    };
    let mut attribs_follow = false;
    let extension_dictionary = if type_name == "INSERT" {
        crate::clip::extension_dictionary(head)
    } else {
        None
    };
    let mut line_type_groups = None;
    let mut table_style = None;
    let mut warnings = missing_required_groups(type_name, pairs);
    match handle_note {
        Some(HandleNote::Empty { line }) => warnings.push(format!(
            "{EMPTY_HANDLE}: the handle group (5) of this {type_name} on line {line} has no value; it is read as an entity with no handle"
        )),
        Some(HandleNote::OutOfRange { line }) => warnings.push(format!(
            "{HANDLE_OUT_OF_RANGE}: the handle group (5) of this {type_name} on line {line} is not below 2^63; it is read as an entity with no handle"
        )),
        None => {}
    }
    let entity = match type_name {
        "LINE" => read_line(common, pairs)?,
        "CIRCLE" => read_circle(common, pairs)?,
        "ARC" => read_arc(common, pairs)?,
        "LWPOLYLINE" => read_lwpolyline(common, pairs)?,
        "POINT" => read_point(common, pairs)?,
        "SOLID" | "TRACE" => read_solid(common, pairs, type_name)?,
        "3DFACE" => read_face3d(common, pairs)?,
        "TEXT" => read_text(common, pairs, type_name, &mut warnings)?,
        "ATTRIB" => read_attrib(common, pairs, type_name, &mut warnings)?,
        "ATTDEF" => read_attdef(common, pairs, type_name, &mut warnings)?,
        "INSERT" => {
            attribs_follow = int(pairs, 66)? == Some(1);
            read_insert(common, pairs, &mut warnings)?
        }
        "ACAD_TABLE" => read_acad_table(common, pairs, &mut warnings, &mut table_style)?,
        "DIMENSION" | "ARC_DIMENSION" => read_dimension(common, pairs, type_name)?,
        "TOLERANCE" => read_tolerance(common, pairs)?,
        "MLINE" => read_mline(common, pairs)?,
        "WIPEOUT" => read_wipeout(common, pairs)?,
        "IMAGE" => read_image(common, pairs)?,
        "LEADER" => read_leader(common, pairs)?,
        "ELLIPSE" => read_ellipse(common, pairs)?,
        "MTEXT" => read_mtext(common, pairs)?,
        "SPLINE" => read_spline(common, pairs)?,
        "MULTILEADER" => read_multileader(common, pairs, &mut line_type_groups)?,
        "LIGHT" => read_light(common, pairs)?,
        "RAY" => read_ray(common, pairs)?,
        "XLINE" => read_xline(common, pairs)?,
        "VIEWPORT" => read_viewport(common, pairs)?,
        "HATCH" => read_hatch(common, pairs, &mut warnings)?,
        "3DSOLID" | "REGION" if pairs.iter().any(|p| p.code == 1) => {
            read_solid3d(common, pairs, type_name)?
        }
        other => Entity::Unknown {
            common,
            type_name: other.to_string(),
        },
    };
    Ok(Read {
        entity,
        space,
        line_type_groups,
        table_style,
        attribs_follow,
        extension_dictionary,
        warnings,
    })
}

/// A table's grid from the pairs after its `AcDbTable` marker.
///
/// The table's own groups come first -- rows (91), columns (92), a height
/// per row (141), a width per column (142) -- and then its cells, row by
/// row, each one starting at its kind (171). From R2007 a cell carries its
/// value as a `CELL_VALUE` list that reuses 90 to 94, so the table's 91 and
/// 92 are read only before the first cell.
///
/// `None`, reported as `TABLE_GRID`, when the counts do not agree -- a
/// partial grid would put cells in the wrong rows. `None` without a report
/// when the record states no rows or columns at all. `None`, reported as
/// `TABLE_CELL_TEXT` with the count, when a cell holds a value whose text
/// cannot be read: a grid that lists such a cell as empty would be read
/// by a sum or a count as a table with nothing there.
fn table_grid(
    table: &[Pair<'_>],
    warnings: &mut Vec<String>,
) -> Result<Option<TableGrid>, ReadError> {
    let first_cell = table
        .iter()
        .position(|p| p.code == 171)
        .unwrap_or(table.len());
    let (head, body) = table.split_at(first_cell);
    let (Some(rows), Some(columns)) = (int(head, 91)?, int(head, 92)?) else {
        return Ok(None);
    };
    let heights = head
        .iter()
        .filter(|p| p.code == 141)
        .map(number)
        .collect::<Result<Vec<_>, _>>()?;
    let column_widths = head
        .iter()
        .filter(|p| p.code == 142)
        .map(number)
        .collect::<Result<Vec<_>, _>>()?;
    let mut starts: Vec<usize> = body
        .iter()
        .enumerate()
        .filter(|(_, p)| p.code == 171)
        .map(|(i, _)| i)
        .collect();
    starts.push(body.len());
    let cells: Vec<&[Pair<'_>]> = starts.windows(2).map(|w| &body[w[0]..w[1]]).collect();
    let whole = usize::try_from(rows).ok() == Some(heights.len())
        && usize::try_from(columns).ok() == Some(column_widths.len())
        && cells.len() == heights.len() * column_widths.len();
    if !whole {
        warnings.push(format!(
            "TABLE_GRID: an ACAD_TABLE states {rows} rows and {columns} columns (groups 91 and 92) but {} row heights, {} column widths and {} cells; its cells are not read",
            heights.len(),
            column_widths.len(),
            cells.len()
        ));
        return Ok(None);
    }
    let mut cells = cells.into_iter();
    let mut unread = 0usize;
    let mut grid_rows = Vec::with_capacity(heights.len());
    for (row, height) in heights.into_iter().enumerate() {
        let mut row_cells = Vec::with_capacity(column_widths.len());
        for column in 0..column_widths.len() {
            let pairs = cells.next().expect("the counts were checked");
            let Some(cell) = table_cell(pairs, row, column, &mut unread, warnings)? else {
                return Ok(None);
            };
            row_cells.push(cell);
        }
        grid_rows.push(TableRow {
            height,
            cells: row_cells,
        });
    }
    if unread > 0 {
        warnings.push(format!(
            "TABLE_CELL_TEXT: an ACAD_TABLE has {unread} cells whose value is not a text this reader joins (a value of another kind, or a text continued over several groups); its cells are not read"
        ));
        return Ok(None);
    }
    Ok(Some(TableGrid {
        column_widths,
        rows: grid_rows,
    }))
}

/// One cell, from its kind (171) up to the next cell.
///
/// The text is the cell's first group 1, written either directly in the
/// cell (to R2004) or inside its `CELL_VALUE` list (from R2007), where 90
/// says the value's kind: 4 a string, 0 no value. An empty string and no
/// value are the same empty cell and both read as no text. A value of
/// another kind, or a text continued over several groups (2, 3, 303), has
/// no text read: it is counted in `unread`, for the table to leave no grid.
///
/// `None`, reported as `TABLE_GRID`, when a span is not a count.
fn table_cell(
    pairs: &[Pair<'_>],
    row: usize,
    column: usize,
    unread: &mut usize,
    warnings: &mut Vec<String>,
) -> Result<Option<TableCell>, ReadError> {
    let kind = match int(pairs, 171)? {
        Some(1) => Some(TableCellKind::Text),
        Some(2) => Some(TableCellKind::Block),
        _ => None,
    };
    let span = |code: i32| -> Result<Option<u32>, ReadError> {
        Ok(match int(pairs, code)? {
            None => Some(1),
            Some(n) => u32::try_from(n).ok(),
        })
    };
    let (Some(span_columns), Some(span_rows)) = (span(175)?, span(176)?) else {
        warnings.push(format!(
            "TABLE_GRID: an ACAD_TABLE cell (row {row}, column {column}) states a span (groups 175 and 176) that is not a count; its cells are not read"
        ));
        return Ok(None);
    };
    let text = if kind == Some(TableCellKind::Block) {
        None
    } else if pairs.iter().any(|p| matches!(p.code, 2 | 3 | 303)) {
        *unread += 1;
        None
    } else {
        let value = match pairs
            .iter()
            .position(|p| p.code == 301 && p.value.trim() == "CELL_VALUE")
        {
            None => text(pairs, 1),
            Some(at) => {
                let value = &pairs[at..];
                match int(value, 90)? {
                    Some(0) => None,
                    Some(4) => text(value, 1),
                    _ => {
                        *unread += 1;
                        None
                    }
                }
            }
        };
        value.filter(|v| !v.is_empty()).map(string)
    };
    Ok(Some(TableCell {
        kind,
        text,
        covered: int(pairs, 173)?.is_some_and(|v| v != 0),
        span_columns,
        span_rows,
    }))
}

/// What the dimension measures, from the three places the format states it,
/// in the order the format means them.
///
/// An arc-length dimension is its own entity and still carries a group 70
/// saying 5 (a three-point angular one), so the entity name comes first.
/// Then group 70's low three bits. Then the subclass markers (group 100),
/// which a file may state while omitting group 70 entirely -- 18 of the 19
/// such dimensions in the corpus do exactly that, and reading only group 70
/// would throw away what those files said. `None` means all three were
/// silent, which happens in drawings old enough to have no markers either.
fn dimension_kind(type_name: &str, flag: Option<i64>, pairs: &[Pair<'_>]) -> Option<DimensionKind> {
    if type_name == "ARC_DIMENSION" {
        return Some(DimensionKind::ArcLength);
    }
    if let Some(flag) = flag {
        if let Some(kind) = kind_of_flag(flag) {
            return Some(kind);
        }
    }
    kind_of_markers(pairs)
}

/// The low three bits of DXF 70. A value outside the seven the format
/// defines is not a subtype this reader knows, and says so with `None`
/// rather than picking the nearest one.
fn kind_of_flag(flag: i64) -> Option<DimensionKind> {
    Some(match flag & 7 {
        0 => DimensionKind::Rotated,
        1 => DimensionKind::Aligned,
        2 => DimensionKind::Angular2Line,
        3 => DimensionKind::Diameter,
        4 => DimensionKind::Radius,
        5 => DimensionKind::Angular3Point,
        6 => DimensionKind::Ordinate,
        _ => return None,
    })
}

/// The last subclass marker (group 100) that names a dimension subtype. A
/// rotated dimension carries both `AcDbAlignedDimension` and
/// `AcDbRotatedDimension`, in that order, so the most specific one is last.
fn kind_of_markers(pairs: &[Pair<'_>]) -> Option<DimensionKind> {
    let mut kind = None;
    for p in pairs.iter().filter(|p| p.code == 100) {
        kind = match p.value {
            "AcDbRotatedDimension" => Some(DimensionKind::Rotated),
            "AcDbAlignedDimension" => Some(DimensionKind::Aligned),
            "AcDb2LineAngularDimension" => Some(DimensionKind::Angular2Line),
            "AcDbDiametricDimension" => Some(DimensionKind::Diameter),
            "AcDbRadialDimension" => Some(DimensionKind::Radius),
            "AcDb3PointAngularDimension" => Some(DimensionKind::Angular3Point),
            "AcDbOrdinateDimension" => Some(DimensionKind::Ordinate),
            "AcDbArcDimension" => Some(DimensionKind::ArcLength),
            _ => continue,
        };
    }
    kind
}

/// DXF 1 folded to one value per meaning: the group absent, empty, or `<>`
/// all say "show the measurement"; a single space says "show nothing".
fn text_override(value: Option<&str>) -> TextOverride {
    match value {
        None | Some("") | Some("<>") => TextOverride::Measured,
        Some(" ") => TextOverride::Suppressed,
        Some(other) => TextOverride::Literal(string(other)),
    }
}

/// How a TEXT, ATTRIB or ATTDEF is placed beyond its start point: the
/// groups the three share.
struct Placement {
    horizontal: HorizontalJustification,
    vertical: VerticalJustification,
    alignment_point: Option<Point2D>,
    width_factor: f64,
    oblique_angle: f64,
    style_name: Ref<String>,
}

/// Reads a TEXT's, ATTRIB's or ATTDEF's [`Placement`].
///
/// - The justifications are 72 and `vertical` -- 73 for a TEXT, 74 for an
///   attribute, whose 73 is its field length. An absent group is the
///   default; a value outside the format's range is reported, and read as
///   the default rather than refused.
/// - The alignment point (11) is kept only for a justification other than
///   left and baseline -- the only case in which the format writes it.
/// - The width factor (41) is a ratio whose default is 1; a 0 is no width
///   at all, which is what a writer that leaves the group empty means, so
///   it is 1 too.
/// - The oblique angle (51) is written in degrees.
/// - The style (7) is carried by name and resolved against the STYLE table
///   once the tables are in; an absent group is the reference's default,
///   the style named `STANDARD`, which the reader resolves the same way.
fn placement(
    type_name: &str,
    pairs: &[Pair<'_>],
    vertical: i32,
    warnings: &mut Vec<String>,
) -> Result<Placement, ReadError> {
    let horizontal = match int(pairs, 72)? {
        None | Some(0) => HorizontalJustification::Left,
        Some(1) => HorizontalJustification::Center,
        Some(2) => HorizontalJustification::Right,
        Some(3) => HorizontalJustification::Aligned,
        Some(4) => HorizontalJustification::Middle,
        Some(5) => HorizontalJustification::Fit,
        Some(other) => {
            warnings.push(format!(
                "TEXT_ALIGNMENT: a {type_name} states horizontal alignment {other} (group 72), outside 0 to 5; it is read as left"
            ));
            HorizontalJustification::Left
        }
    };
    let vertical_justification = match int(pairs, vertical)? {
        None | Some(0) => VerticalJustification::Baseline,
        Some(1) => VerticalJustification::Bottom,
        Some(2) => VerticalJustification::Middle,
        Some(3) => VerticalJustification::Top,
        Some(other) => {
            warnings.push(format!(
                "TEXT_ALIGNMENT: a {type_name} states vertical alignment {other} (group {vertical}), outside 0 to 3; it is read as baseline"
            ));
            VerticalJustification::Baseline
        }
    };
    let justified = horizontal != HorizontalJustification::Left
        || vertical_justification != VerticalJustification::Baseline;
    Ok(Placement {
        horizontal,
        vertical: vertical_justification,
        alignment_point: if justified {
            optional_point2(pairs, 11)?
        } else {
            None
        },
        width_factor: num(pairs, 41)?.filter(|w| *w != 0.0).unwrap_or(1.0),
        oblique_angle: radians(pairs, 51)?,
        style_name: name_ref(text(pairs, 7)),
    })
}

/// An ATTRIB's or ATTDEF's flags (70), one per bit as the reference names
/// them: 1 invisible, 2 constant, 4 verify, 8 preset. An absent group is no
/// flag set.
fn attribute_flags(pairs: &[Pair<'_>]) -> Result<AttributeFlags, ReadError> {
    let flags = int(pairs, 70)?.unwrap_or(0);
    Ok(AttributeFlags {
        invisible: flags & 1 != 0,
        constant: flags & 2 != 0,
        verify: flags & 4 != 0,
        preset: flags & 8 != 0,
    })
}

/// A polyline's vertices as the model carries them: a file that states the
/// constant width again on every vertex, at both ends, draws the same
/// polyline as one that states it only as the constant width, and the two
/// read the same -- vertices with no width of their own.
pub(crate) fn without_restated_widths(
    mut vertices: Vec<PolylineVertex>,
    const_width: f64,
) -> Vec<PolylineVertex> {
    let restated = const_width != 0.0
        && vertices
            .iter()
            .all(|v| v.start_width == const_width && v.end_width == const_width);
    if restated {
        for v in &mut vertices {
            v.start_width = 0.0;
            v.end_width = 0.0;
        }
    }
    vertices
}

/// Whether a viewport is on. From R2000 on the record states it as bit
/// 0x20000 of its status flags (90), set when it is off -- the same bit the
/// binary format keeps. Group 68 is its place in the stack of active
/// viewports, and 0 there is also what a viewport of a layout that is not
/// the current one is written with, on or not, so it is read only where
/// there are no status flags: 0 off, -1 or a place in the stack on.
fn viewport_on(pairs: &[Pair<'_>]) -> Result<Option<bool>, ReadError> {
    if let Some(flags) = int(pairs, 90)? {
        return Ok(Some(flags & 0x20000 == 0));
    }
    Ok(int(pairs, 68)?.map(|on| on != 0))
}

/// What a viewport shows of the model (12, 45, 17, 16, 51, 42). A record
/// that writes no view centre carries no view -- a viewport older than R2000
/// keeps it in extended data, which is not read. A zero view direction is
/// not a direction and reads as a plan view.
fn viewport_view(pairs: &[Pair<'_>]) -> Result<Option<ViewportView>, ReadError> {
    let Some(center) = optional_point2(pairs, 12)? else {
        return Ok(None);
    };
    let direction = optional_point3(pairs, 16)?
        .filter(|d| d.x != 0.0 || d.y != 0.0 || d.z != 0.0)
        .unwrap_or(Point3D {
            x: 0.0,
            y: 0.0,
            z: 1.0,
        });
    Ok(Some(ViewportView {
        center,
        height: num_or(pairs, 45, 0.0)?,
        target: point3(pairs, 17)?,
        direction,
        twist: radians(pairs, 51)?,
        lens_length: num_or(pairs, 42, 50.0)?,
    }))
}

/// A 2D point the file may leave out: absent when its x group is.
fn optional_point2(pairs: &[Pair<'_>], x: i32) -> Result<Option<Point2D>, ReadError> {
    if num(pairs, x)?.is_none() {
        return Ok(None);
    }
    Ok(Some(point2(pairs, x)?))
}

/// A point the file carries only for some dimension subtypes. Its absence is
/// the x group's absence: a subtype that does not use the point writes none
/// of its three groups.
/// A MULTILEADER's leader roots: each `LEADER{` ... `}` block (groups 302
/// and 303) of the record's context data, in file order, with the lines of
/// its `LEADER_LINE{` ... `}` blocks (groups 304 and 305) -- a line's points
/// (10/20/30), a line with no point being no line -- and, outside them, the
/// root's last leader line point (10/20/30, stated when 290 is 1) and dogleg
/// (direction 11/21/31 and length 40, stated when 291 is 1). A flag the root
/// sets to 0 leaves its value `None`; so does a flag set with the value left
/// out, which is not guessed.
fn multileader_leaders(pairs: &[Pair<'_>]) -> Result<Vec<LeaderRoot>, ReadError> {
    /// The root being read: its lines, flags and stated values.
    #[derive(Default)]
    struct Open {
        lines: Vec<Vec<Point3D>>,
        has_last: Option<bool>,
        last: Option<Point3D>,
        has_dogleg: Option<bool>,
        direction: Option<Point3D>,
        length: Option<f64>,
    }
    // The point whose x is at `i`, its y and z in the two pairs after it.
    let point_at = |i: usize, x: i32| -> Result<Point3D, ReadError> {
        let at = |offset: usize, code: i32| {
            pairs
                .get(i + offset)
                .filter(|q| q.code == code)
                .map(number)
                .transpose()
        };
        Ok(Point3D {
            x: number(&pairs[i])?,
            y: at(1, x + 10)?.unwrap_or(0.0),
            z: at(2, x + 20)?.unwrap_or(0.0),
        })
    };
    let flag = |p: &Pair<'_>| -> Result<bool, ReadError> { Ok(number(p)? != 0.0) };
    let mut leaders = Vec::new();
    let mut root: Option<Open> = None;
    let mut line: Option<Vec<Point3D>> = None;
    for (i, p) in pairs.iter().enumerate() {
        let value = p.value.trim();
        if p.code == 302 && value == "LEADER{" {
            root = Some(Open::default());
            continue;
        }
        let Some(open) = root.as_mut() else {
            continue;
        };
        // Inside a line: its points, until it closes.
        if let Some(points) = line.as_mut() {
            match (p.code, value) {
                (10, _) => points.push(point_at(i, 10)?),
                (305, "}") => {
                    if let Some(points) = line.take().filter(|l| !l.is_empty()) {
                        open.lines.push(points);
                    }
                }
                _ => {}
            }
            continue;
        }
        // The root's own groups.
        match (p.code, value) {
            (304, "LEADER_LINE{") => line = Some(Vec::new()),
            (10, _) => open.last = Some(point_at(i, 10)?),
            (11, _) => open.direction = Some(point_at(i, 11)?),
            (40, _) => open.length = Some(number(p)?),
            (290, _) => open.has_last = Some(flag(p)?),
            (291, _) => open.has_dogleg = Some(flag(p)?),
            (303, "}") => {
                let open = root.take().unwrap_or_default();
                leaders.push(LeaderRoot {
                    lines: open.lines,
                    last_point: open.last.filter(|_| open.has_last != Some(false)),
                    dogleg: match (open.has_dogleg, open.direction, open.length) {
                        (Some(false), _, _) => None,
                        (_, Some(direction), Some(length)) => Some(Dogleg { direction, length }),
                        _ => None,
                    },
                });
            }
            _ => {}
        }
    }
    Ok(leaders)
}

/// What a MULTILEADER points out: the groups of its context data
/// (`CONTEXT_DATA{` ... `}`, groups 300 and 301) outside its `LEADER{`
/// blocks -- a text when 290 is 1 (304 the text, 12 where it is, 41 its
/// height; 340 its style and 11 · 13 · 42 · 43 · 171 its plane, direction,
/// rotation, width and attachment), a block when 296 is 1 (341 the block
/// record, 15 where it goes; 14 · 16 · 46 its plane, scale and rotation).
/// The text style and the block are left as the handles the file names,
/// for the reader to resolve. A content the record says it has but does
/// not place -- no text, location or height for a text, no block or
/// location for a block -- is not guessed: `None`. Groups the format
/// writes only when they differ from their defaults take those: content
/// scale 1, direction +X, plane normal +Z, rotation 0, width 0, block
/// scale 1.
fn multileader_content(pairs: &[Pair<'_>]) -> Result<Option<MultiLeaderContent>, ReadError> {
    let point_at = |i: usize, x: i32| -> Result<Point3D, ReadError> {
        let at = |offset: usize, code: i32| {
            pairs
                .get(i + offset)
                .filter(|q| q.code == code)
                .map(number)
                .transpose()
        };
        Ok(Point3D {
            x: number(&pairs[i])?,
            y: at(1, x + 10)?.unwrap_or(0.0),
            z: at(2, x + 20)?.unwrap_or(0.0),
        })
    };
    let mut in_context = false;
    let mut in_root = false;
    let mut found: BTreeMap<i32, usize> = BTreeMap::new();
    for (i, p) in pairs.iter().enumerate() {
        let value = p.value.trim();
        match (p.code, value) {
            (300, "CONTEXT_DATA{") => in_context = true,
            (301, "}") => in_context = false,
            (302, "LEADER{") => in_root = true,
            (303, "}") => in_root = false,
            (code, _) if in_context && !in_root => {
                found.entry(code).or_insert(i);
            }
            _ => {}
        }
    }
    let at = |code: i32| found.get(&code).map(|&i| &pairs[i]);
    let num_at = |code: i32| at(code).map(number).transpose();
    let point = |code: i32| found.get(&code).map(|&i| point_at(i, code)).transpose();
    let handle = |code: i32| {
        at(code)
            .filter(|p| !p.value.trim().is_empty())
            .map(|p| Ref::Unresolved(p.value.trim().to_ascii_uppercase()))
    };
    let set =
        |code: i32| -> Result<bool, ReadError> { Ok(num_at(code)?.is_some_and(|v| v != 0.0)) };
    const X: Point3D = Point3D {
        x: 1.0,
        y: 0.0,
        z: 0.0,
    };
    const Z: Point3D = Point3D {
        x: 0.0,
        y: 0.0,
        z: 1.0,
    };
    if set(290)? {
        let (Some(text), Some(location), Some(height)) = (at(304), point(12)?, num_at(41)?) else {
            return Ok(None);
        };
        return Ok(Some(MultiLeaderContent::MText(MultiLeaderText {
            text: string(text.value),
            style_name: handle(340).unwrap_or(Ref::Absent),
            location,
            direction: point(13)?.unwrap_or(X),
            extrusion: point(11)?.unwrap_or(Z),
            height,
            line_spacing_factor: num_at(45)?.unwrap_or(1.0),
            rotation: num_at(42)?.unwrap_or(0.0),
            width: num_at(43)?.unwrap_or(0.0),
            scale: num_at(40)?.unwrap_or(1.0),
            attachment: num_at(171)?
                .map(|v| v as i64)
                .and_then(MTextAttachment::from_code),
        })));
    }
    if set(296)? {
        let (Some(block_name), Some(location)) = (handle(341), point(15)?) else {
            return Ok(None);
        };
        return Ok(Some(MultiLeaderContent::Block(MultiLeaderBlock {
            block_name,
            location,
            scale: point(16)?.unwrap_or(Point3D {
                x: 1.0,
                y: 1.0,
                z: 1.0,
            }),
            rotation: num_at(46)?.unwrap_or(0.0),
            extrusion: point(14)?.unwrap_or(Z),
        })));
    }
    Ok(None)
}

fn read_line(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::Line(LineEntity {
        common,
        start_point: point3(pairs, 10)?,
        end_point: point3(pairs, 11)?,
    }))
}

fn read_circle(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::Circle(CircleEntity {
        common,
        center: point3(pairs, 10)?,
        radius: num_or(pairs, 40, 0.0)?,
        extrusion: extrusion(pairs)?,
    }))
}

fn read_arc(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::Arc(ArcEntity {
        common,
        center: point3(pairs, 10)?,
        radius: num_or(pairs, 40, 0.0)?,
        start_angle: radians(pairs, 50)?,
        end_angle: radians(pairs, 51)?,
        extrusion: extrusion(pairs)?,
    }))
}

fn read_lwpolyline(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    // Vertices are the 10/20 pairs in order; a 10 opens a vertex,
    // and a 42 that follows it (before the next 10) is that vertex's
    // bulge, a 40 and a 41 its segment's start and end widths. An
    // absent 42 is a straight segment, an absent width none of the
    // vertex's own.
    let mut vertices: Vec<PolylineVertex> = Vec::new();
    let mut i = 0;
    while i < pairs.len() {
        match pairs[i].code {
            10 => {
                let x = number(&pairs[i])?;
                let y = match pairs.get(i + 1) {
                    Some(p) if p.code == 20 => {
                        i += 1;
                        number(p)?
                    }
                    _ => 0.0,
                };
                vertices.push(PolylineVertex::straight(Point2D { x, y }));
            }
            code @ 40..=42 => {
                if let Some(last) = vertices.last_mut() {
                    let value = number(&pairs[i])?;
                    match code {
                        40 => last.start_width = value,
                        41 => last.end_width = value,
                        _ => last.bulge = value,
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    let flags = int(pairs, 70)?.unwrap_or(0);
    let const_width = num_or(pairs, 43, 0.0)?;
    Ok(Entity::LwPolyline(LwPolylineEntity {
        common,
        vertices: without_restated_widths(vertices, const_width),
        closed: flags & 1 == 1,
        const_width,
        elevation: num_or(pairs, 38, 0.0)?,
        extrusion: extrusion(pairs)?,
    }))
}

fn read_point(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::Point(PointEntity {
        common,
        position: point3(pairs, 10)?,
    }))
}

fn read_solid(
    common: EntityCommon,
    pairs: &[Pair<'_>],
    type_name: &str,
) -> Result<Entity, ReadError> {
    let corner3 = point2(pairs, 12)?;
    // A three-cornered one leaves the fourth corner out, or writes
    // it equal to the third; the reference says the two are the
    // same.
    let solid = SolidEntity {
        common,
        corner1: point2(pairs, 10)?,
        corner2: point2(pairs, 11)?,
        corner3,
        corner4: match text(pairs, 13) {
            Some(_) => point2(pairs, 13)?,
            None => corner3,
        },
        // The corners share one z in their own plane; the first
        // corner's is the one every writer states.
        elevation: num_or(pairs, 30, 0.0)?,
        extrusion: extrusion(pairs)?,
    };
    Ok(if type_name == "SOLID" {
        Entity::Solid(solid)
    } else {
        Entity::Trace(solid)
    })
}

fn read_face3d(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    let corner3 = point3(pairs, 12)?;
    Ok(Entity::Face3D(Face3DEntity {
        common,
        corner1: point3(pairs, 10)?,
        corner2: point3(pairs, 11)?,
        corner3,
        corner4: match text(pairs, 13) {
            Some(_) => point3(pairs, 13)?,
            None => corner3,
        },
        invisible_edges: Face3DEntity::invisible_edges_from_bits(
            int(pairs, 70)?.unwrap_or(0) as u32
        ),
    }))
}

fn read_text(
    common: EntityCommon,
    pairs: &[Pair<'_>],
    type_name: &str,
    warnings: &mut Vec<String>,
) -> Result<Entity, ReadError> {
    let placement = placement(type_name, pairs, 73, warnings)?;
    Ok(Entity::Text(TextEntity {
        common,
        start_point: point2(pairs, 10)?,
        text_height: num_or(pairs, 40, 0.0)?,
        text: string(text(pairs, 1).unwrap_or("")),
        rotation: radians(pairs, 50)?,
        horizontal_justification: placement.horizontal,
        vertical_justification: placement.vertical,
        alignment_point: placement.alignment_point,
        width_factor: placement.width_factor,
        oblique_angle: placement.oblique_angle,
        style_name: placement.style_name,
        elevation: num_or(pairs, 30, 0.0)?,
        extrusion: extrusion(pairs)?,
    }))
}

fn read_attrib(
    common: EntityCommon,
    pairs: &[Pair<'_>],
    type_name: &str,
    warnings: &mut Vec<String>,
) -> Result<Entity, ReadError> {
    let placement = placement(type_name, pairs, 74, warnings)?;
    Ok(Entity::Attrib(AttribEntity {
        common,
        start_point: point2(pairs, 10)?,
        text_height: num_or(pairs, 40, 0.0)?,
        tag: string(text(pairs, 2).unwrap_or("")),
        flags: attribute_flags(pairs)?,
        text: string(text(pairs, 1).unwrap_or("")),
        rotation: radians(pairs, 50)?,
        horizontal_justification: placement.horizontal,
        vertical_justification: placement.vertical,
        alignment_point: placement.alignment_point,
        width_factor: placement.width_factor,
        oblique_angle: placement.oblique_angle,
        style_name: placement.style_name,
        elevation: num_or(pairs, 30, 0.0)?,
        extrusion: extrusion(pairs)?,
    }))
}

fn read_attdef(
    common: EntityCommon,
    pairs: &[Pair<'_>],
    type_name: &str,
    warnings: &mut Vec<String>,
) -> Result<Entity, ReadError> {
    let placement = placement(type_name, pairs, 74, warnings)?;
    Ok(Entity::Attdef(AttdefEntity {
        common,
        start_point: point2(pairs, 10)?,
        text_height: num_or(pairs, 40, 0.0)?,
        tag: string(text(pairs, 2).unwrap_or("")),
        flags: attribute_flags(pairs)?,
        default_value: string(text(pairs, 1).unwrap_or("")),
        rotation: radians(pairs, 50)?,
        horizontal_justification: placement.horizontal,
        vertical_justification: placement.vertical,
        alignment_point: placement.alignment_point,
        width_factor: placement.width_factor,
        oblique_angle: placement.oblique_angle,
        style_name: placement.style_name,
        elevation: num_or(pairs, 30, 0.0)?,
        extrusion: extrusion(pairs)?,
    }))
}

fn read_insert(
    common: EntityCommon,
    pairs: &[Pair<'_>],
    warnings: &mut Vec<String>,
) -> Result<Entity, ReadError> {
    // A multiple insert (MINSERT) places its block in a grid: the columns
    // and rows (70, 71) and the distances between them (44, 45). A grid of
    // one cell is the single placement an INSERT is.
    let array = read_array(pairs, warnings)?;
    Ok(Entity::Insert(InsertEntity {
        common,
        block_name: name_ref(text(pairs, 2)),
        insertion_point: point3(pairs, 10)?,
        scale: Point3D {
            x: num_or(pairs, 41, 1.0)?,
            y: num_or(pairs, 42, 1.0)?,
            z: num_or(pairs, 43, 1.0)?,
        },
        rotation: radians(pairs, 50)?,
        attribs: Vec::new(),
        extrusion: extrusion(pairs)?,
        array,
        // The clip is kept in an object of the OBJECTS section; the reader
        // settles it once the section is in.
        clip: None,
    }))
}

/// The grid of a multiple insert, or `None` for a single placement.
///
/// Counts are 16-bit in the format, so one that is not in `1..=32767` is not
/// a grid a drawing can state: the INSERT is read as a single placement and
/// the warning says what the file wrote.
fn read_array(
    pairs: &[Pair<'_>],
    warnings: &mut Vec<String>,
) -> Result<Option<InsertArray>, ReadError> {
    let columns = int(pairs, 70)?.unwrap_or(1);
    let rows = int(pairs, 71)?.unwrap_or(1);
    let in_range = |n: i64| (1..=i64::from(i16::MAX)).contains(&n);
    if !in_range(columns) || !in_range(rows) {
        warnings.push(format!(
            "MINSERT: an INSERT states {columns} columns and {rows} rows (groups 70 and 71), which is not a grid; it is read as a single placement"
        ));
        return Ok(None);
    }
    if columns == 1 && rows == 1 {
        return Ok(None);
    }
    Ok(Some(InsertArray {
        columns: columns as u32,
        rows: rows as u32,
        column_spacing: num_or(pairs, 44, 0.0)?,
        row_spacing: num_or(pairs, 45, 0.0)?,
    }))
}

/// A table is a block reference (AcDbBlockReference: its block, 2, and
/// insertion point, 10) with the table's own part after the
/// AcDbTable marker, which reuses group codes. The text format writes
/// no scale for a table, so the block-reference part's 41-43 are
/// read if present and are 1 otherwise; it writes a horizontal
/// direction (the table part's 11) in place of a rotation, and the
/// rotation is that direction's angle in the XY plane.
fn read_acad_table(
    common: EntityCommon,
    pairs: &[Pair<'_>],
    warnings: &mut Vec<String>,
    table_style: &mut Option<String>,
) -> Result<Entity, ReadError> {
    let split = pairs
        .iter()
        .position(|p| p.code == 100 && p.value.trim() == "AcDbTable")
        .unwrap_or(pairs.len());
    let (reference, table) = pairs.split_at(split);
    let rotation = match optional_point3(table, 11)? {
        Some(d) if d.x != 0.0 || d.y != 0.0 => d.y.atan2(d.x),
        _ => 0.0,
    };
    // The table's own flow direction is an override among its
    // table-level groups, which come before the row heights (141);
    // without one, the style it points at (342) says.
    let table_level = &table[..table
        .iter()
        .position(|p| p.code == 141)
        .unwrap_or(table.len())];
    let flow = match int(table_level, 70)? {
        Some(code) => {
            let flow = TableFlow::from_code(code);
            if flow.is_none() {
                warnings.push(format!(
                    "TABLE_FLOW: an ACAD_TABLE states a flow direction (group 70) of {code}, which the format does not define; its flow is not read"
                ));
            }
            flow
        }
        None => {
            *table_style = text(table, 342)
                .map(|h| h.trim().to_ascii_uppercase())
                .filter(|h| !h.is_empty());
            None
        }
    };
    Ok(Entity::AcadTable(AcadTableEntity {
        common,
        block_name: name_ref(text(reference, 2)),
        insertion_point: point3(reference, 10)?,
        scale: Point3D {
            x: num_or(reference, 41, 1.0)?,
            y: num_or(reference, 42, 1.0)?,
            z: num_or(reference, 43, 1.0)?,
        },
        rotation,
        grid: table_grid(table, warnings)?,
        flow,
    }))
}

fn read_dimension(
    common: EntityCommon,
    pairs: &[Pair<'_>],
    type_name: &str,
) -> Result<Entity, ReadError> {
    let flag = int(pairs, 70)?;
    let kind = dimension_kind(type_name, flag, pairs);
    Ok(Entity::Dimension(DimensionEntity {
        common,
        block_name: name_ref(text(pairs, 2)),
        kind,
        measurement: num(pairs, 42)?,
        text_override: text_override(text(pairs, 1)),
        definition_point: Some(point3(pairs, 10)?),
        text_midpoint: point2(pairs, 11)?,
        points: DimensionPoints {
            extension1: optional_point3(pairs, 13)?,
            extension2: optional_point3(pairs, 14)?,
            radial: optional_point3(pairs, 15)?,
            arc: optional_point3(pairs, 16)?,
        },
        rotation: radians(pairs, 50)?,
        text_rotation: radians(pairs, 53)?,
        style_name: name_ref(text(pairs, 3)),
        // Bit 64 of group 70 says which coordinate an ordinate dimension
        // measures; on any other kind it means nothing.
        ordinate_axis: (kind == Some(DimensionKind::Ordinate)).then(|| {
            if flag.unwrap_or(0) & 64 != 0 {
                OrdinateAxis::X
            } else {
                OrdinateAxis::Y
            }
        }),
        style_overrides: Some(style_overrides(pairs)?),
    }))
}

/// A feature control frame: its text is the frame's contents, symbol
/// codes and all, as the file wrote it.
fn read_tolerance(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::Tolerance(ToleranceEntity {
        common,
        insertion_point: point3(pairs, 10)?,
        // The frame's height is its dimension style's; the record
        // states one only in old files.
        text_height: num(pairs, 40)?.filter(|h| *h != 0.0),
        text_value: string(text(pairs, 1).unwrap_or("")),
        // Written only when the frame is turned from the world x axis;
        // absent, it is not turned. A zero vector is no direction.
        direction: Some(optional_point3(pairs, 11)?.unwrap_or(Point3D {
            x: 1.0,
            y: 0.0,
            z: 0.0,
        }))
        .filter(|d| d.x != 0.0 || d.y != 0.0 || d.z != 0.0),
        style_name: name_ref(text(pairs, 3)),
    }))
}

/// Each vertex writes its point (11), its segment's direction (12)
/// and its miter (13), then its elements' parameters; the model
/// carries the point and the miter.
fn read_mline(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::MLine(MLineEntity {
        common,
        vertices: repeated_point3(pairs, 11)?
            .into_iter()
            .zip(repeated_point3(pairs, 13)?)
            .map(|(point, miter_direction)| MLineVertex {
                point,
                miter_direction,
            })
            .collect(),
        // 71 bit 2: closed.
        closed: int(pairs, 71)?.is_some_and(|f| f & 2 != 0),
        mlinestyle_name: name_ref(text(pairs, 2)),
        scale: num(pairs, 40)?,
    }))
}

fn read_wipeout(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::Wipeout(WipeoutEntity {
        common,
        boundary: wipeout_boundary(pairs)?,
    }))
}

/// The frame as the file states it, the definition by its handle
/// (resolved once the OBJECTS section is in), and the clip boundary
/// through that frame, as a WIPEOUT's is.
fn read_image(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    let insertion_point = point3(pairs, 10)?;
    let u_vector = point3(pairs, 11)?;
    let v_vector = point3(pairs, 12)?;
    let size_pixels = Point2D {
        x: num_or(pairs, 13, 0.0)?,
        y: num_or(pairs, 23, 0.0)?,
    };
    Ok(Entity::Image(ImageEntity {
        common,
        insertion_point,
        u_vector,
        v_vector,
        size_pixels,
        definition: match text(pairs, 340).map(str::trim) {
            Some(h) if !h.is_empty() && h != "0" => Ref::Unresolved(h.to_ascii_uppercase()),
            _ => Ref::Absent,
        },
        display_flags: int(pairs, 70)?.and_then(|v| u16::try_from(v).ok()),
        clipping: int(pairs, 280)?.map(|v| v != 0),
        brightness: int(pairs, 281)?.and_then(|v| u8::try_from(v).ok()),
        contrast: int(pairs, 282)?.and_then(|v| u8::try_from(v).ok()),
        fade: int(pairs, 283)?.and_then(|v| u8::try_from(v).ok()),
        clip_outside: int(pairs, 290)?.map(|v| v != 0),
        boundary: clip_boundary(pairs, insertion_point, u_vector, v_vector, size_pixels)?,
    }))
}

fn read_leader(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::Leader(LeaderEntity {
        common,
        vertices: repeated_point3(pairs, 10)?,
        // Group 71 is a flag: drawn or not. A text drawing may omit it,
        // and a value outside the two is not one this reader can read.
        has_arrowhead: match int(pairs, 71)? {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        },
        // 0 straight, 1 spline. The format does not say what an absent
        // group means here, so an absent one is nothing.
        path_type: match int(pairs, 72)? {
            Some(0) => Some(LeaderPath::Straight),
            Some(1) => Some(LeaderPath::Spline),
            _ => None,
        },
        // 0 text, 1 tolerance, 2 insert, 3 none -- and 3 is the value the
        // format falls back to, so anything else reads as "nothing".
        annotation: match int(pairs, 73)? {
            Some(0) => LeaderAnnotation::MText,
            Some(1) => LeaderAnnotation::Tolerance,
            Some(2) => LeaderAnnotation::Insert,
            _ => LeaderAnnotation::Nothing,
        },
        annotation_id: handle_ref(pairs, 340),
        style_name: name_ref(text(pairs, 3)),
        style_overrides: Some(style_overrides(pairs)?),
    }))
}

fn read_ellipse(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::Ellipse(EllipseEntity {
        common,
        center: point3(pairs, 10)?,
        major_axis_endpoint: point3(pairs, 11)?,
        axis_ratio: num_or(pairs, 40, 0.0)?,
        // Parameters of the ellipse, already in radians -- not the
        // degrees ARC and TEXT write.
        start_angle: num_or(pairs, 41, 0.0)?,
        end_angle: num_or(pairs, 42, std::f64::consts::TAU)?,
        extrusion: extrusion(pairs)?,
    }))
}

fn read_mtext(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::MText(MTextEntity {
        common,
        insertion_point: point3(pairs, 10)?,
        text: mtext_string(pairs),
        text_height: num_or(pairs, 40, 0.0)?,
        // The rotation is written as the text's X-axis direction (11),
        // or -- by older writers -- as an angle (50); neither means
        // the text is not turned.
        rotation: match optional_point3(pairs, 11)? {
            Some(d) => d.y.atan2(d.x),
            None => radians(pairs, 50)?,
        },
        // A fraction of the default spacing: absent is 1.
        line_spacing_factor: num_or(pairs, 44, 1.0)?,
        // No box to wrap in: absent is 0.
        reference_width: num_or(pairs, 41, 0.0)?,
        // A measurement the writing application made; a zero measures no
        // text.
        extents_width: num(pairs, 42)?.filter(|w| *w != 0.0),
        extents_height: num(pairs, 43)?.filter(|h| *h != 0.0),
        style_name: name_ref(text(pairs, 7)),
        attachment: int(pairs, 71)?.and_then(MTextAttachment::from_code),
    }))
}

fn read_spline(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    // Bits 1 closed, 2 periodic. No group 70 is a record that does
    // not say, which is not the same as saying no.
    let flags = int(pairs, 70)?;
    Ok(Entity::Spline(SplineEntity {
        common,
        degree: u32::try_from(int(pairs, 71)?.unwrap_or(0)).unwrap_or(0),
        closed: flags.map(|f| f & 1 != 0),
        periodic: flags.map(|f| f & 2 != 0),
        knots: repeated_number(pairs, 40)?,
        // Written for every control point or for none; none means
        // every weight is 1.
        weights: repeated_number(pairs, 41)?,
        fit_points: repeated_point3(pairs, 11)?,
        control_points: repeated_point3(pairs, 10)?,
        start_tangent: optional_point3(pairs, 12)?,
        end_tangent: optional_point3(pairs, 13)?,
    }))
}

/// The leader roots, each with the lines that run to it, and what
/// they point out.
fn read_multileader(
    common: EntityCommon,
    pairs: &[Pair<'_>],
    line_type_groups: &mut Option<LineTypeGroups>,
) -> Result<Entity, ReadError> {
    let (groups, arrow_size) = multileader_line_groups(pairs)?;
    *line_type_groups = Some(groups);
    Ok(Entity::MultiLeader(MultiLeaderEntity {
        common,
        leaders: multileader_leaders(pairs)?,
        // Settled by the reader once the styles are read.
        line_type: None,
        arrow_size,
        content: multileader_content(pairs)?,
    }))
}

/// A light: where it is, what it aims at (11 -- a point light states
/// it too), and which kind it is. Whether it aims follows from the
/// kind and is left to whoever needs it.
fn read_light(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    let position = point3(pairs, 10)?;
    Ok(Entity::Light(LightEntity {
        common,
        position,
        // The same stand-in the other reader uses when there is none.
        target: optional_point3(pairs, 11)?.unwrap_or(position),
        light_type: match int(pairs, 70)? {
            Some(1) => Some(LightType::Distant),
            Some(2) => Some(LightType::Point),
            Some(3) => Some(LightType::Spot),
            _ => None,
        },
    }))
}

fn read_ray(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::Ray(RayEntity {
        common,
        point: point3(pairs, 10)?,
        vector: point3(pairs, 11)?,
    }))
}

fn read_xline(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::XLine(RayEntity {
        common,
        point: point3(pairs, 10)?,
        vector: point3(pairs, 11)?,
    }))
}

/// A paper-space viewport: its frame on the sheet, and the view of
/// the model it shows through it.
fn read_viewport(common: EntityCommon, pairs: &[Pair<'_>]) -> Result<Entity, ReadError> {
    Ok(Entity::Viewport(ViewportEntity {
        common,
        center: point3(pairs, 10)?,
        width: num_or(pairs, 40, 0.0)?,
        height: num_or(pairs, 41, 0.0)?,
        view: viewport_view(pairs)?,
        on: viewport_on(pairs)?,
        viewport_id: int(pairs, 69)?.map(|id| id as i32),
        // The frozen layers by their LAYER records' handles (341, or 331
        // as a DXF from R2004 on writes them), resolved to names once the
        // tables are in.
        frozen_layers: pairs
            .iter()
            .filter(|p| (p.code == 341 || p.code == 331) && !p.value.trim().is_empty())
            .map(|p| Ref::Unresolved(p.value.trim().to_ascii_uppercase()))
            .collect(),
    }))
}

fn read_hatch(
    common: EntityCommon,
    pairs: &[Pair<'_>],
    warnings: &mut Vec<String>,
) -> Result<Entity, ReadError> {
    let hatch = crate::hatch::read(pairs, warnings)?;
    Ok(Entity::Hatch(HatchEntity {
        common,
        boundary_paths: hatch.boundary_paths,
        solid_fill: hatch.solid_fill,
        gradient: hatch.gradient,
        pattern_lines: hatch.pattern_lines,
        elevation: hatch.elevation,
        extrusion: hatch.extrusion,
        style: hatch.style,
    }))
}

/// The ACIS body's wireframe, when the record holds the body's text
/// (up to R2010). From R2013 the body is in the ACDSDATA section, as
/// SAB bytes: the entity is kept UNKNOWN here, and the reader turns it
/// into its solid once that section has been read.
fn read_solid3d(
    common: EntityCommon,
    pairs: &[Pair<'_>],
    type_name: &str,
) -> Result<Entity, ReadError> {
    let sat = crate::acis::sat_text(pairs).unwrap_or_default();
    let (wireframe_edges, skipped_edges) = uncad_model::acis::wireframe(&sat);
    let solid = Solid3DEntity {
        common,
        wireframe_edges,
        skipped_edges,
    };
    Ok(if type_name == "REGION" {
        Entity::Region(solid)
    } else {
        Entity::Solid3D(solid)
    })
}

fn optional_point3(pairs: &[Pair<'_>], x: i32) -> Result<Option<Point3D>, ReadError> {
    if num(pairs, x)?.is_none() {
        return Ok(None);
    }
    Ok(Some(point3(pairs, x)?))
}

/// An MTEXT's text: a long one is written as 250-character pieces in
/// group 3, in order, and ends with its last piece in group 1.
fn mtext_string(pairs: &[Pair<'_>]) -> String {
    let mut out: String = pairs
        .iter()
        .filter(|p| p.code == 3)
        .map(|p| p.value)
        .collect();
    out.push_str(text(pairs, 1).unwrap_or(""));
    // Undone after the pieces are joined: a piece boundary can fall inside
    // an escape.
    string(&out)
}

/// Every value of a group a record repeats (a spline's knots, its weights),
/// in the order the file writes them.
fn repeated_number(pairs: &[Pair<'_>], code: i32) -> Result<Vec<f64>, ReadError> {
    pairs
        .iter()
        .filter(|p| p.code == code)
        .map(number)
        .collect()
}

/// Every 10/20/30 triple in a record, in the order the file writes them.
///
/// Unlike [`point3`], which finds one point by its group code, a leader
/// writes its vertices as repeats of the same three codes -- so they are
/// read positionally: a 10 opens a vertex and the 20/30 that follow it
/// belong to it. A missing 20 or 30 is zero, the same reading the
/// single-point helper gives.
/// A WIPEOUT's clip boundary in the entity's local space. The clip
/// vertices (14) are in its image's pixel space, which runs from the
/// image's upper left corner with each pixel's center on a whole number: a
/// vertex `(x, y)` lies at `10 + (x + 0.5) * 11 + (h - 0.5 - y) * 12`, `h`
/// being the image's height in pixels (23). A two-vertex rectangle (71 = 1)
/// is its opposite corners; no vertices at all is the whole image. A first
/// vertex repeated at the end is dropped: the loop is closed without it.
fn wipeout_boundary(pairs: &[Pair<'_>]) -> Result<Vec<Point2D>, ReadError> {
    let origin = point3(pairs, 10)?;
    let u = optional_point3(pairs, 11)?.unwrap_or(Point3D {
        x: 1.0,
        y: 0.0,
        z: 0.0,
    });
    let v = optional_point3(pairs, 12)?.unwrap_or(Point3D {
        x: 0.0,
        y: 1.0,
        z: 0.0,
    });
    let size = Point2D {
        x: num_or(pairs, 13, 1.0)?,
        y: num_or(pairs, 23, 1.0)?,
    };
    clip_boundary(pairs, origin, u, v, size)
}

/// The clip boundary (71, 91, 14) of a raster entity -- an IMAGE, or the
/// WIPEOUT that shares its layout -- put through the entity's frame, as
/// [`wipeout_boundary`] describes.
fn clip_boundary(
    pairs: &[Pair<'_>],
    origin: Point3D,
    u: Point3D,
    v: Point3D,
    size: Point2D,
) -> Result<Vec<Point2D>, ReadError> {
    let vertices: Vec<Point2D> = repeated_point3(pairs, 14)?
        .into_iter()
        .map(|p| Point2D { x: p.x, y: p.y })
        .collect();
    let rect =
        |a: Point2D, b: Point2D| vec![a, Point2D { x: b.x, y: a.y }, b, Point2D { x: a.x, y: b.y }];
    let mut vertices = vertices;
    // A polygon written closed repeats its first vertex at the end; the loop
    // is closed either way, and the repeat is not a vertex.
    if vertices.len() > 2 && vertices.first() == vertices.last() {
        vertices.pop();
    }
    let pixels = if int(pairs, 71)? == Some(1) && vertices.len() == 2 {
        rect(vertices[0], vertices[1])
    } else if !vertices.is_empty() {
        vertices
    } else {
        rect(
            Point2D { x: -0.5, y: -0.5 },
            Point2D {
                x: size.x - 0.5,
                y: size.y - 0.5,
            },
        )
    };
    Ok(pixels
        .into_iter()
        .map(|p| {
            let (a, b) = (p.x + 0.5, size.y - 0.5 - p.y);
            Point2D {
                x: origin.x + a * u.x + b * v.x,
                y: origin.y + a * u.y + b * v.y,
            }
        })
        .collect())
}

fn repeated_point3(pairs: &[Pair<'_>], x: i32) -> Result<Vec<Point3D>, ReadError> {
    let mut points = Vec::new();
    let mut i = 0;
    while i < pairs.len() {
        if pairs[i].code != x {
            i += 1;
            continue;
        }
        let mut point = Point3D {
            x: number(&pairs[i])?,
            y: 0.0,
            z: 0.0,
        };
        if let Some(p) = pairs.get(i + 1).filter(|p| p.code == x + 10) {
            point.y = number(p)?;
            i += 1;
            if let Some(p) = pairs.get(i + 1).filter(|p| p.code == x + 20) {
                point.z = number(p)?;
                i += 1;
            }
        }
        points.push(point);
        i += 1;
    }
    Ok(points)
}

/// A reference to another entity, by the handle the file writes, carried
/// unresolved until the reader has seen every entity: the target may come
/// later in the file than the entity that names it.
///
/// No group, or the null handle `0`, is a file that names nothing. Anything
/// else is kept as the file wrote it (upper-case hex, the form an entity's
/// own handle takes) -- including text that is not a hexadecimal number,
/// which is a reference nothing can answer to rather than no reference.
fn handle_ref(pairs: &[Pair<'_>], code: i32) -> Ref<EntityId> {
    let Some(handle) = text(pairs, code).map(str::trim) else {
        return Ref::Absent;
    };
    match u64::from_str_radix(handle, 16) {
        Ok(0) => Ref::Absent,
        _ if handle.is_empty() => Ref::Absent,
        _ => Ref::Unresolved(handle.to_ascii_uppercase()),
    }
}

/// A block name as the file wrote it, to be resolved against the BLOCKS
/// section by the reader. No name at all is [`Ref::Absent`].
fn name_ref(name: Option<&str>) -> Ref<String> {
    match name {
        Some(n) if !n.is_empty() => Ref::Unresolved(string(n)),
        _ => Ref::Absent,
    }
}
