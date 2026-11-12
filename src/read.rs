//! Sections and records: HEADER, TABLES, BLOCKS, ENTITIES, OBJECTS and
//! ACDSDATA, then the references resolved against what the tables declare.

use crate::clip;
use crate::decode::string;
use crate::entity::{self, Space};
use crate::header::{Header, HeaderGroup};
use crate::pairs::{pairs_until_eof, Pair, ReadError};
use std::collections::{BTreeMap, BTreeSet};
use uncad_model::model::{
    Entity, EntityCommon, EntityId, EntityLinetype, LeaderLineType, LwPolylineEntity,
    MultiLeaderContent, Point2D, Point3D, PolylineEntity, PolylineVertex, Ref, Solid3DEntity,
    TableFlow,
};
use uncad_model::tables::{
    AngularUnitFormat, ArcSymbol, BlockRecord, DimStyleRecord, ExternalReference, FractionFormat,
    ImageDefinition, LayerRecord, LayoutRecord, LinearUnitFormat, PlotPaperUnits, PlotRotation,
    PlotSettings, ResolutionUnit, Tables,
};
use uncad_model::{CadDatabase, HeaderVariables, ReadDiagnostics};

const MODEL_SPACE: &str = "*Model_Space";
const PAPER_SPACE: &str = "*Paper_Space";

/// Reads an ASCII DXF text into the model.
///
/// The drawing's own entities (`entities`) are what the `*Model_Space` and
/// `*Paper_Space*` blocks own, in block order: entities written inside
/// those BLOCK definitions and entities of the ENTITIES section alike
/// (the latter placed by their space flag, DXF 67). The attributes that
/// follow an INSERT (DXF 66) are attached to it and listed after it as
/// well; the vertices that follow a POLYLINE become its vertices; their
/// SEQEND is structure, not an entity, and is not kept. An entity type this
/// crate does not interpret is kept as `Unknown` under its own name.
pub fn read_str(text: &str) -> Result<CadDatabase, ReadError> {
    read_text(text, Vec::new()).map(|(db, _)| db)
}

/// [`read_str`], with the variables the file's HEADER section states beside
/// the drawing -- read in the same pass.
pub fn read_str_with_header(text: &str) -> Result<(CadDatabase, Header), ReadError> {
    read_text(text, Vec::new())
}

/// Reads a DXF file's bytes into the model: the strings are decoded through
/// the code page the header declares when the file is from before R2007
/// and its bytes are not UTF-8, as UTF-8 otherwise. What could not be
/// decoded is reported in `read_diagnostics`, never dropped in silence.
pub fn read_bytes(bytes: &[u8]) -> Result<CadDatabase, ReadError> {
    read_bytes_with_header(bytes).map(|(db, _)| db)
}

/// [`read_bytes`], with the variables the file's HEADER section states
/// beside the drawing -- read in the same pass, their strings decoded the
/// same way.
pub fn read_bytes_with_header(bytes: &[u8]) -> Result<(CadDatabase, Header), ReadError> {
    if bytes.starts_with(crate::binary::SENTINEL) {
        let ascii = crate::binary::to_ascii(bytes)?;
        let (text, warnings) = crate::decode::decode(&ascii);
        return read_text(&text, warnings);
    }
    let (text, warnings) = crate::decode::decode(bytes);
    read_text(&text, warnings)
}

fn binary() -> ReadError {
    ReadError::Structure {
        line: 1,
        detail: "binary DXF is not text; read its bytes with read_bytes".to_string(),
    }
}

/// A table record's handle (group 5): upper-case, and none when the record
/// states none or states it empty -- an empty handle keys nothing, so a
/// reference with no value cannot find it.
fn record_handle(record: &[Pair<'_>]) -> Option<String> {
    let handle = record.iter().find(|p| p.code == 5)?.value.trim();
    (!handle.is_empty()).then(|| handle.to_ascii_uppercase())
}

fn read_text(text: &str, mut warnings: Vec<String>) -> Result<(CadDatabase, Header), ReadError> {
    if text.starts_with("AutoCAD Binary DXF") {
        return Err(binary());
    }
    let (pairs, after_eof) = pairs_until_eof(text)?;
    if let Some(after) = after_eof {
        warnings.push(format!(
            "TEXT_AFTER_EOF: {} line(s) after the 0/EOF on line {} are not read",
            after.lines, after.eof_line
        ));
    }
    let mut reader = Reader {
        pairs: &pairs,
        pos: 0,
        ordinal: 0,
        layers: BTreeMap::new(),
        layer_handles: BTreeMap::new(),
        linetypes: BTreeSet::new(),
        text_styles: BTreeSet::new(),
        text_style_handles: BTreeMap::new(),
        block_record_handles: BTreeMap::new(),
        dim_styles: BTreeMap::new(),
        mlinestyles: BTreeMap::new(),
        layouts: BTreeMap::new(),
        image_definitions: BTreeMap::new(),
        extension_dictionaries: BTreeMap::new(),
        dictionaries: BTreeMap::new(),
        spatial_filters: BTreeMap::new(),
        filter_dictionaries: BTreeMap::new(),
        xrecords_inverted: BTreeMap::new(),
        mleader_styles: BTreeMap::new(),
        line_type_groups: BTreeMap::new(),
        table_styles: BTreeMap::new(),
        table_style_refs: BTreeMap::new(),
        acis_bodies: BTreeMap::new(),
        blocks: BTreeMap::new(),
        block_spellings: BTreeMap::new(),
        warnings,
        handle_notes: BTreeMap::new(),
        version: None,
        header: Header::default(),
    };
    reader.file()?;
    Ok(reader.finish())
}

struct Reader<'a, 'b> {
    pairs: &'b [Pair<'a>],
    pos: usize,
    /// Numbers the entities read so far, for handle-less IDs.
    ordinal: u64,
    layers: BTreeMap<String, LayerRecord>,
    /// A LAYER record's handle (upper-case hex) -> its name: how a viewport
    /// names the layers it freezes.
    layer_handles: BTreeMap<String, String>,
    /// The LTYPE table's names, which a layer's linetype resolves against.
    linetypes: BTreeSet<String>,
    /// The STYLE table's names, which a text's style resolves against.
    text_styles: BTreeSet<String>,
    /// A STYLE record's handle -> its name: how a multileader's text names
    /// its style.
    text_style_handles: BTreeMap<String, String>,
    /// A BLOCK_RECORD's handle -> its name: how a layout names its block.
    block_record_handles: BTreeMap<String, String>,
    dim_styles: BTreeMap<String, DimStyleRecord>,
    /// MLINESTYLE name -> each line's offset, in the style's order.
    mlinestyles: BTreeMap<String, Vec<f64>>,
    /// LAYOUT name -> record, its block still named by handle.
    layouts: BTreeMap<String, LayoutRecord>,
    /// IMAGEDEF handle (upper-case hex) -> the file it names.
    image_definitions: BTreeMap<String, ImageDefinition>,
    /// An INSERT's extension dictionary, by the INSERT's ID.
    extension_dictionaries: BTreeMap<EntityId, String>,
    /// Every DICTIONARY object of the OBJECTS section, by handle.
    dictionaries: BTreeMap<String, clip::Dictionary>,
    /// Every SPATIAL_FILTER object of the OBJECTS section, by handle.
    spatial_filters: BTreeMap<String, clip::Filter>,
    /// A SPATIAL_FILTER's own extension dictionary, by the filter's handle.
    filter_dictionaries: BTreeMap<String, String>,
    /// Every XRECORD object of the OBJECTS section, by handle: whether it holds the
    /// inverted-clip section.
    xrecords_inverted: BTreeMap<String, bool>,
    /// MLEADERSTYLE handle (upper-case hex) -> its leader line type (173),
    /// if it states one.
    mleader_styles: BTreeMap<String, Option<i64>>,
    /// A MULTILEADER's line-type groups, until the styles are read.
    line_type_groups: BTreeMap<EntityId, entity::LineTypeGroups>,
    /// TABLESTYLE handle (upper-case hex) -> its flow direction (70), if it
    /// states one the format defines.
    table_styles: BTreeMap<String, Option<TableFlow>>,
    /// A table that states no flow of its own -> the TABLESTYLE it points
    /// at, until the styles are read.
    table_style_refs: BTreeMap<EntityId, String>,
    /// From R2013: a 3DSOLID's or a REGION's ACIS body (SAB bytes) from the
    /// ACDSDATA section, under the handle of the entity it belongs to.
    acis_bodies: BTreeMap<EntityId, Vec<u8>>,
    blocks: BTreeMap<String, BlockRecord>,
    /// Each block's name in capitals, to the spelling it is kept under in
    /// `blocks` -- so finding a name whatever its case is one lookup, not a
    /// pass over every block read so far.
    block_spellings: BTreeMap<String, String>,
    /// What the decoding reported, then what each entity reported, in the
    /// order they were read.
    warnings: Vec<String>,
    /// How many entities had a handle the reader could not use, by kind, and
    /// the first warning of each: said once for the file, not once an entity.
    handle_notes: BTreeMap<&'static str, (u32, String)>,
    /// `$ACADVER` from the HEADER section (`AC1015` for R2000), when the file
    /// has one. It says which variables the file's format has at all.
    version: Option<String>,
    /// Every variable the HEADER section states.
    header: Header,
}

impl<'a, 'b> Reader<'a, 'b> {
    /// Keeps what an entity reported. The warnings about a handle group are
    /// one line for the file -- the first, and how many there were -- so a file
    /// that has one on every entity does not make a warning for each.
    fn take_warnings(&mut self, warnings: Vec<String>) {
        for w in warnings {
            let kind = [entity::EMPTY_HANDLE, entity::HANDLE_OUT_OF_RANGE]
                .into_iter()
                .find(|k| w.starts_with(&format!("{k}:")));
            match kind {
                Some(k) => {
                    let n = self.handle_notes.entry(k).or_insert((0, w));
                    n.0 += 1;
                }
                None => self.warnings.push(w),
            }
        }
    }

    fn peek(&self) -> Option<&Pair<'a>> {
        self.pairs.get(self.pos)
    }

    fn next(&mut self) -> Option<Pair<'a>> {
        let p = self.pairs.get(self.pos).copied();
        if p.is_some() {
            self.pos += 1;
        }
        p
    }

    /// `true` when the next pair is `0/value`.
    fn at(&self, value: &str) -> bool {
        matches!(self.peek(), Some(p) if p.code == 0 && p.value == value)
    }

    fn structure(&self, detail: &str) -> ReadError {
        ReadError::Structure {
            line: self.peek().map_or(0, |p| p.line),
            detail: detail.to_string(),
        }
    }

    /// The pairs up to (not including) the next group 0.
    fn record(&mut self) -> &'b [Pair<'a>] {
        let start = self.pos;
        while let Some(p) = self.peek() {
            if p.code == 0 {
                break;
            }
            self.pos += 1;
        }
        &self.pairs[start..self.pos]
    }

    /// Skips pairs until a group 0 with `value`, consuming it.
    fn skip_to(&mut self, value: &str) -> Result<(), ReadError> {
        while let Some(p) = self.next() {
            if p.code == 0 && p.value == value {
                return Ok(());
            }
        }
        Err(self.structure(&format!("the text ends before 0/{value}")))
    }

    fn file(&mut self) -> Result<(), ReadError> {
        loop {
            let Some(p) = self.next() else {
                return Err(self.structure("the text ends before 0/EOF"));
            };
            match (p.code, p.value) {
                (0, "EOF") => return Ok(()),
                (0, "SECTION") => {
                    let name = match self.next() {
                        Some(n) if n.code == 2 => n.value,
                        _ => return Err(self.structure("0/SECTION without a 2/name")),
                    };
                    match name {
                        "HEADER" => self.header()?,
                        "TABLES" => self.tables()?,
                        "BLOCKS" => self.blocks()?,
                        "ENTITIES" => self.entities()?,
                        "OBJECTS" => self.objects()?,
                        "ACDSDATA" => self.acds_data()?,
                        // CLASSES, THUMBNAILIMAGE: nothing the model carries
                        // yet.
                        _ => self.skip_to("ENDSEC")?,
                    }
                }
                (0, other) => {
                    return Err(self.structure(&format!(
                        "expected 0/SECTION or 0/EOF at the top level, found 0/{other}"
                    )))
                }
                _ => {} // stray pairs between sections
            }
        }
    }

    /// The HEADER section: every variable with the groups that follow its
    /// group 9. A variable written twice keeps its second writing, and the
    /// repetition is reported.
    fn header(&mut self) -> Result<(), ReadError> {
        let mut current: Option<String> = None;
        loop {
            let Some(p) = self.next() else {
                return Err(self.structure("the text ends inside HEADER"));
            };
            match (p.code, p.value) {
                (0, "ENDSEC") => return Ok(()),
                (9, name) => {
                    let name = name.trim();
                    let name = name.strip_prefix('$').unwrap_or(name).to_string();
                    if self.header.variables.contains_key(&name) {
                        self.warnings.push(format!(
                            "HEADER_VARIABLE_REPEATED: ${name} is written more than once (line {}); its last writing is kept",
                            p.line
                        ));
                    }
                    self.header.variables.insert(name.clone(), Vec::new());
                    current = Some(name);
                }
                (code, value) => {
                    if let Some(name) = &current {
                        if name == "ACADVER" && self.version.is_none() {
                            self.version = Some(value.trim().to_string());
                        }
                        if let Some(groups) = self.header.variables.get_mut(name) {
                            groups.push(HeaderGroup::new(code, value));
                        }
                    }
                }
            }
        }
    }

    fn tables(&mut self) -> Result<(), ReadError> {
        loop {
            let Some(p) = self.next() else {
                return Err(self.structure("the text ends inside TABLES"));
            };
            match (p.code, p.value) {
                (0, "ENDSEC") => return Ok(()),
                (0, "TABLE") => {
                    let name = match self.next() {
                        Some(n) if n.code == 2 => n.value,
                        _ => return Err(self.structure("0/TABLE without a 2/name")),
                    };
                    match name {
                        "LAYER" => self.layer_table()?,
                        "DIMSTYLE" => self.dim_style_table()?,
                        "LTYPE" | "STYLE" | "BLOCK_RECORD" => self.named_table(name)?,
                        _ => self.skip_to("ENDTAB")?,
                    }
                }
                _ => {}
            }
        }
    }

    /// The OBJECTS section: of its objects, the model carries the
    /// multiline styles -- each style's line offsets (49), in its order --
    /// and the layouts.
    fn objects(&mut self) -> Result<(), ReadError> {
        loop {
            let Some(p) = self.next() else {
                return Err(self.structure("the text ends inside OBJECTS"));
            };
            match (p.code, p.value) {
                (0, "ENDSEC") => return Ok(()),
                (0, "MLINESTYLE") => {
                    let record = self.record();
                    let Some(name) = record.iter().find(|p| p.code == 2) else {
                        continue;
                    };
                    let offsets = record
                        .iter()
                        .filter(|p| p.code == 49)
                        .map(|p| {
                            p.value
                                .trim()
                                .parse::<f64>()
                                .map_err(|_| ReadError::BadNumber {
                                    line: p.line,
                                    code: 49,
                                    text: p.value.to_string(),
                                })
                        })
                        .collect::<Result<Vec<f64>, ReadError>>()?;
                    self.mlinestyles.insert(string(name.value), offsets);
                }
                (0, "LAYOUT") => {
                    let record = self.record();
                    if let Some(layout) = layout(record)? {
                        self.layouts.insert(layout.name.clone(), layout);
                    }
                }
                (0, "MLEADERSTYLE") => {
                    let record = self.record();
                    if let Some(handle) = record_handle(record) {
                        // 173, not the style's 170 (its content type).
                        self.mleader_styles
                            .insert(handle, value::<i64>(record, 173)?);
                    }
                }
                (0, "TABLESTYLE") => {
                    let record = self.record();
                    if let Some(handle) = record_handle(record) {
                        let flow = value::<i64>(record, 70)?.and_then(TableFlow::from_code);
                        self.table_styles.insert(handle, flow);
                    }
                }
                (0, "DICTIONARY") => {
                    let record = self.record();
                    if let Some((handle, entries)) = clip::dictionary(record) {
                        self.dictionaries.insert(handle, entries);
                    }
                }
                (0, "SPATIAL_FILTER") => {
                    let record = self.record();
                    if let Some((handle, filter)) = clip::spatial_filter(record)? {
                        if let Some(xdict) = clip::extension_dictionary(record) {
                            self.filter_dictionaries.insert(handle.clone(), xdict);
                        }
                        self.spatial_filters.insert(handle, filter);
                    }
                }
                (0, "XRECORD") => {
                    let record = self.record();
                    if let Some(handle) = record_handle(record) {
                        self.xrecords_inverted
                            .insert(handle, clip::has_inverted_section(record));
                    }
                }
                (0, "IMAGEDEF") => {
                    let record = self.record();
                    if let Some((handle, definition)) = image_definition(record)? {
                        self.image_definitions.insert(handle, definition);
                    }
                }
                _ => {}
            }
        }
    }

    /// The ACDSDATA section (R2013 on): of its records, the model carries
    /// the ACIS bodies -- a 3DSOLID's or a REGION's body is written here
    /// rather than in the entity's own record. Records of the other schemas
    /// (a thumbnail, the schemas' own bookkeeping) are passed over.
    fn acds_data(&mut self) -> Result<(), ReadError> {
        loop {
            let Some(p) = self.next() else {
                return Err(self.structure("the text ends inside ACDSDATA"));
            };
            match (p.code, p.value) {
                (0, "ENDSEC") => return Ok(()),
                (0, "ACDSRECORD") => {
                    let record = self.record();
                    match acis_body(record) {
                        Ok(Some((id, bytes))) => {
                            self.acis_bodies.insert(id, bytes);
                        }
                        Ok(None) => {}
                        Err(detail) => self.warnings.push(format!(
                            "ACIS_BODY_UNREADABLE: the ACDSRECORD at line {} {detail}; its entity stays unread",
                            p.line
                        )),
                    }
                }
                _ => {}
            }
        }
    }

    fn layer_table(&mut self) -> Result<(), ReadError> {
        loop {
            let Some(p) = self.next() else {
                return Err(self.structure("the text ends inside the LAYER table"));
            };
            match (p.code, p.value) {
                (0, "ENDTAB") => return Ok(()),
                (0, "LAYER") => {
                    let record = self.record();
                    let Some(layer) = layer(record)? else {
                        continue; // the table's own header record carries no name
                    };
                    if let Some(handle) = record_handle(record) {
                        self.layer_handles.insert(handle, layer.name.clone());
                    }
                    self.layers.insert(layer.name.clone(), layer);
                }
                _ => {}
            }
        }
    }

    /// A table the model carries only the names of -- LTYPE and STYLE, whose
    /// entries a layer's linetype and a text's style resolve against -- or
    /// the handles of -- BLOCK_RECORD, through which a layout names its
    /// block.
    fn named_table(&mut self, table: &str) -> Result<(), ReadError> {
        loop {
            let Some(p) = self.next() else {
                return Err(self.structure(&format!("the text ends inside the {table} table")));
            };
            match (p.code, p.value) {
                (0, "ENDTAB") => return Ok(()),
                (0, entry) if entry == table => {
                    let record = self.record();
                    let Some(name) = record.iter().find(|p| p.code == 2) else {
                        continue; // the table's own header record carries no name
                    };
                    let name = string(name.value);
                    match table {
                        "LTYPE" => {
                            self.linetypes.insert(name);
                        }
                        "STYLE" => {
                            if let Some(handle) = record_handle(record) {
                                self.text_style_handles.insert(handle, name.clone());
                            }
                            self.text_styles.insert(name);
                        }
                        _ => {
                            if let Some(handle) = record_handle(record) {
                                self.block_record_handles.insert(handle, name);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// The DIMSTYLE table. A style variable is written only when it differs
    /// from the value the application starts from. Where that value is the
    /// same whichever template a drawing started from (a tolerance of 0, a
    /// factor of 1, a switch that is off, the decimal unit format), an
    /// absent group is that value. Where the templates start differently
    /// (text height, decimal places, zero suppression), an absent group
    /// stays `None` rather than becoming a number this file never stated.
    ///
    /// Three of the variables (the linear unit format, the fraction format
    /// and an angle's decimal places) came with R2000; a file of an earlier
    /// version -- or one whose header does not say -- cannot have written
    /// them, so there an absent group is `None` too.
    fn dim_style_table(&mut self) -> Result<(), ReadError> {
        let r2000 = self.version.as_deref().is_some_and(|v| v >= "AC1015");
        let since_r2000 = |v: Option<i32>, starting: i32| v.or(r2000.then_some(starting));
        loop {
            let Some(p) = self.next() else {
                return Err(self.structure("the text ends inside the DIMSTYLE table"));
            };
            match (p.code, p.value) {
                (0, "ENDTAB") => return Ok(()),
                (0, "DIMSTYLE") => {
                    let record = self.record();
                    let Some(name) = record.iter().find(|p| p.code == 2) else {
                        continue; // the table's own header record carries no name
                    };
                    let name = string(name.value);
                    let text = |code: i32| {
                        record
                            .iter()
                            .find(|p| p.code == code)
                            .map(|p| string(p.value))
                    };
                    let number = |code: i32| -> Result<Option<f64>, ReadError> {
                        match record.iter().find(|p| p.code == code) {
                            Some(p) => Ok(Some(p.value.trim().parse::<f64>().map_err(|_| {
                                ReadError::BadNumber {
                                    line: p.line,
                                    code,
                                    text: p.value.to_string(),
                                }
                            })?)),
                            None => Ok(None),
                        }
                    };
                    let integer = |code: i32| -> Result<Option<i32>, ReadError> {
                        match record.iter().find(|p| p.code == code) {
                            Some(p) => Ok(Some(p.value.trim().parse::<i32>().map_err(|_| {
                                ReadError::BadNumber {
                                    line: p.line,
                                    code,
                                    text: p.value.to_string(),
                                }
                            })?)),
                            None => Ok(None),
                        }
                    };
                    // Before R2000 one variable, DIMUNIT (270), said both.
                    let dimunit = integer(270)?.map_or((None, None), dimunit);
                    let style = DimStyleRecord {
                        name: name.clone(),
                        post: Some(text(3).unwrap_or_default()),
                        scale: Some(number(40)?.unwrap_or(1.0)),
                        length_factor: Some(number(144)?.unwrap_or(1.0)),
                        tolerances: Some(integer(71)?.is_some_and(|v| v != 0)),
                        limits: Some(integer(72)?.is_some_and(|v| v != 0)),
                        tolerance_upper: Some(number(47)?.unwrap_or(0.0)),
                        tolerance_lower: Some(number(48)?.unwrap_or(0.0)),
                        decimal_places: integer(271)?,
                        tolerance_decimal_places: integer(272)?,
                        text_height: number(140)?,
                        arrow_size: number(41)?,
                        linear_unit_format: if r2000 {
                            since_r2000(integer(277)?, 2).and_then(LinearUnitFormat::from_code)
                        } else {
                            dimunit.0
                        },
                        zero_suppression: integer(78)?,
                        rounding: Some(number(45)?.unwrap_or(0.0)),
                        angular_unit_format: Some(integer(275)?.unwrap_or(0))
                            .and_then(AngularUnitFormat::from_code),
                        angular_decimal_places: since_r2000(integer(179)?, 0),
                        fraction_format: if r2000 {
                            since_r2000(integer(276)?, 0).and_then(FractionFormat::from_code)
                        } else {
                            dimunit.1
                        },
                        arc_symbol: since_r2000(integer(90)?, 0).and_then(ArcSymbol::from_code),
                        // DIMGAP: unwritten is the format's 0.09 (positive).
                        text_gap: Some(number(147)?.unwrap_or(0.09)),
                    };
                    self.dim_styles.insert(name, style);
                }
                _ => {}
            }
        }
    }

    fn blocks(&mut self) -> Result<(), ReadError> {
        loop {
            let Some(p) = self.next() else {
                return Err(self.structure("the text ends inside BLOCKS"));
            };
            match (p.code, p.value) {
                (0, "ENDSEC") => return Ok(()),
                (0, "BLOCK") => {
                    let header = self.record();
                    let name = header
                        .iter()
                        .find(|p| p.code == 2)
                        .map(|p| string(p.value))
                        .unwrap_or_default();
                    // The base point (10/20/30): the point of the definition
                    // a block reference puts on its insertion point.
                    let base_point = entity::point3_of(header)?;
                    // 70 bit 4: an external reference, to the drawing 1
                    // names; bit 8: attached as an overlay.
                    let flags = entity::int(header, 70)?.unwrap_or(0);
                    let external_reference = (flags & 4 != 0).then(|| ExternalReference {
                        path: header
                            .iter()
                            .find(|p| p.code == 1)
                            .map(|p| string(p.value))
                            .unwrap_or_default(),
                        overlay: flags & 8 != 0,
                    });
                    let mut entities = Vec::new();
                    loop {
                        if self.at("ENDBLK") {
                            self.next();
                            self.record();
                            break;
                        }
                        match self.peek() {
                            Some(p) if p.code == 0 => {
                                let (entity, _) = self.group()?;
                                entities.push(entity);
                            }
                            Some(_) => {
                                self.next();
                            }
                            None => return Err(self.structure("the text ends inside a BLOCK")),
                        }
                    }
                    let block = self.block(&name);
                    block.entities.extend(entities);
                    block.base_point = base_point;
                    block.external_reference = external_reference;
                }
                _ => {}
            }
        }
    }

    fn entities(&mut self) -> Result<(), ReadError> {
        // The space blocks as the BLOCKS section spelled them, looked up once.
        let model = self.block_key(MODEL_SPACE);
        let paper = self.block_key(PAPER_SPACE);
        loop {
            if self.at("ENDSEC") {
                self.next();
                return Ok(());
            }
            match self.peek() {
                Some(p) if p.code == 0 => {
                    let (entity, space) = self.group()?;
                    let name = match space {
                        Space::Model => &model,
                        Space::Paper => &paper,
                    };
                    self.block(name).entities.push(entity);
                }
                Some(_) => {
                    self.next();
                }
                None => return Err(self.structure("the text ends inside ENTITIES")),
            }
        }
    }

    /// Reads the entity at the current group 0 together with the chain
    /// that belongs to it: the ATTRIBs of an INSERT with attributes, the
    /// VERTEXes of a POLYLINE, up to and including their SEQEND.
    fn group(&mut self) -> Result<(Entity, Space), ReadError> {
        let head = self.next().expect("caller checked a group 0");
        let record = self.record();
        self.ordinal += 1;
        if head.value == "POLYLINE" {
            return self.polyline(record);
        }
        let read = entity::read(head.value, record, self.ordinal)?;
        self.take_warnings(read.warnings);
        let mut entity = read.entity;
        if let Some(groups) = read.line_type_groups {
            self.line_type_groups.insert(entity.common().id, groups);
        }
        if let Some(style) = read.table_style {
            self.table_style_refs.insert(entity.common().id, style);
        }
        if let Some(handle) = read.extension_dictionary {
            self.extension_dictionaries
                .insert(entity.common().id, handle);
        }
        if read.attribs_follow {
            let mut attribs = Vec::new();
            while self.at("ATTRIB") {
                if let Entity::Attrib(a) = self.entity()? {
                    attribs.push(a);
                }
            }
            self.seqend();
            if let Entity::Insert(i) = &mut entity {
                i.attribs = attribs;
            }
        }
        Ok((entity, read.space))
    }

    /// One entity, no chain.
    fn entity(&mut self) -> Result<Entity, ReadError> {
        let head = self.next().expect("caller checked a group 0");
        let record = self.record();
        self.ordinal += 1;
        let read = entity::read(head.value, record, self.ordinal)?;
        self.take_warnings(read.warnings);
        Ok(read.entity)
    }

    /// Consumes a `0/SEQEND` and its record when one is next.
    fn seqend(&mut self) {
        if self.at("SEQEND") {
            self.next();
            self.record();
        }
    }

    /// A POLYLINE and its VERTEX chain. A plain 2D or 3D polyline becomes
    /// the model's polyline with its vertices, a polygon mesh (flag 16) the
    /// wireframe of its grid, and a polyface mesh (flag 64) the wireframe of
    /// its faces.
    fn polyline(&mut self, record: &[Pair<'a>]) -> Result<(Entity, Space), ReadError> {
        let read = entity::read("POLYLINE", record, self.ordinal)?;
        let flags = record
            .iter()
            .find(|p| p.code == 70)
            .and_then(|p| p.value.trim().parse::<i64>().ok())
            .unwrap_or(0);
        let Entity::Unknown { common, .. } = read.entity else {
            unreachable!("POLYLINE is read as Unknown by entity::read")
        };
        self.take_warnings(read.warnings);
        // The widths a vertex that states none of its own takes: the
        // POLYLINE record's own 40 and 41.
        let default_start = entity::num_or(record, 40, 0.0)?;
        let default_end = entity::num_or(record, 41, 0.0)?;
        // Each VERTEX's position, its bulge (42 -- the segment to the next
        // vertex; absent is straight) and its segment's widths (40, 41). A
        // 3D polyline has no bulge.
        let mut vertices: Vec<(Point3D, PolylineVertex)> = Vec::new();
        // A polyface mesh's chain holds two kinds of VERTEX: positions
        // (70 has 64 and 128) and faces (128 alone), whose 71 to 74 index
        // the positions.
        let mut positions: Vec<Point3D> = Vec::new();
        let mut faces: Vec<[i64; 4]> = Vec::new();
        while self.at("VERTEX") {
            self.next();
            let vrec = self.record();
            self.ordinal += 1;
            let at = entity::point3_of(vrec)?;
            let vflags = entity::num_or(vrec, 70, 0.0)? as i64;
            if vflags & 128 == 128 {
                if vflags & 64 == 64 {
                    positions.push(at);
                } else {
                    let index = |code: i32| entity::num_or(vrec, code, 0.0).map(|v| v as i64);
                    faces.push([index(71)?, index(72)?, index(73)?, index(74)?]);
                }
            }
            vertices.push((
                at,
                PolylineVertex {
                    point: Point2D { x: at.x, y: at.y },
                    bulge: entity::num_or(vrec, 42, 0.0)?,
                    start_width: entity::num_or(vrec, 40, default_start)?,
                    end_width: entity::num_or(vrec, 41, default_end)?,
                },
            ));
        }
        self.seqend();
        let closed = flags & 1 == 1;
        let entity = if flags & 16 == 16 {
            let count = |code: i32| {
                entity::num_or(record, code, 0.0).map(|v| usize::try_from(v as i64).unwrap_or(0))
            };
            let (wireframe_edges, skipped_edges) = mesh_wireframe(
                &vertices.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
                count(71)?,
                count(72)?,
                closed,
                flags & 32 == 32,
            );
            Entity::PolylineMesh(Solid3DEntity {
                common,
                wireframe_edges,
                skipped_edges,
            })
        } else if flags & 64 == 64 {
            let (wireframe_edges, skipped_edges) = pface_wireframe(&positions, &faces);
            Entity::PolylinePFace(Solid3DEntity {
                common,
                wireframe_edges,
                skipped_edges,
            })
        } else if flags & 8 == 8 {
            Entity::Polyline3D(PolylineEntity {
                common,
                vertices: vertices.into_iter().map(|(p, _)| p).collect(),
                closed,
            })
        } else {
            Entity::Polyline2D(LwPolylineEntity {
                common,
                // The POLYLINE record's own point is a placeholder whose z is
                // the elevation of every vertex.
                elevation: entity::num_or(record, 30, 0.0)?,
                extrusion: entity::extrusion(record)?,
                vertices: vertices.into_iter().map(|(_, v)| v).collect(),
                closed,
                // A 2D POLYLINE's widths are its vertices'.
                const_width: 0.0,
            })
        };
        Ok((entity, read.space))
    }

    /// The block record of this name, made when there is none.
    ///
    /// A block's name is matched without regard to case, as the format's
    /// symbol tables match names: an R13 or R14 file defines `*MODEL_SPACE`
    /// in its BLOCKS section while its ENTITIES section places entities in
    /// model space by flag, and both are the one block -- named as the file
    /// first wrote it.
    fn block(&mut self, name: &str) -> &mut BlockRecord {
        // The usual case -- the name as already kept -- allocates nothing.
        if self.blocks.contains_key(name) {
            return self.blocks.get_mut(name).expect("checked above");
        }
        let key = self
            .block_spellings
            .entry(name.to_ascii_uppercase())
            .or_insert_with(|| name.to_string())
            .clone();
        self.blocks
            .entry(key.clone())
            .or_insert_with(|| BlockRecord {
                name: key,
                entities: Vec::new(),
                base_point: Default::default(),
                external_reference: None,
            })
    }

    /// The name a block of this name is kept under: the spelling already
    /// read, whatever its case, or this one.
    fn block_key(&self, name: &str) -> String {
        self.block_spellings
            .get(&name.to_ascii_uppercase())
            .cloned()
            .unwrap_or_else(|| name.to_string())
    }

    /// Resolves layer and block names against the tables and entity
    /// references against the entities read, lists what the space blocks
    /// own as the drawing's own entities, and assembles the drawing.
    fn finish(self) -> (CadDatabase, Header) {
        let Reader {
            mut layers,
            layer_handles,
            linetypes,
            text_styles,
            text_style_handles,
            block_record_handles,
            dim_styles,
            mlinestyles,
            mut layouts,
            image_definitions,
            extension_dictionaries,
            dictionaries,
            mut spatial_filters,
            filter_dictionaries,
            xrecords_inverted,
            mleader_styles,
            line_type_groups,
            table_styles,
            table_style_refs,
            acis_bodies,
            mut blocks,
            mut warnings,
            handle_notes,
            version,
            header,
            ..
        } = self;
        clip::settle_inverted(
            &mut spatial_filters,
            &filter_dictionaries,
            &dictionaries,
            &xrecords_inverted,
        );
        for (_, (count, first)) in handle_notes {
            warnings.push(if count > 1 {
                format!("{first} ({} more like it)", count - 1)
            } else {
                first
            });
        }
        let block_names: Vec<String> = blocks.keys().cloned().collect();
        for layer in layers.values_mut() {
            resolve_name(&mut layer.linetype, |n| linetypes.contains(n));
        }
        for layout in layouts.values_mut() {
            resolve_block_record(&mut layout.block_name, &block_record_handles, &block_names);
        }
        let names = Names {
            layers: &layers,
            layer_handles: &layer_handles,
            blocks: &block_names,
            dim_styles: &dim_styles,
            mlinestyles: &mlinestyles,
            text_styles: &text_styles,
            text_style_handles: &text_style_handles,
            block_record_handles: &block_record_handles,
            linetypes: &linetypes,
            image_definitions: &image_definitions,
            since_r2000: version.as_deref().is_some_and(|v| v >= "AC1015"),
            since_r2004: version.as_deref().is_some_and(|v| v >= "AC1018"),
        };
        let ids: BTreeSet<EntityId> = blocks
            .values()
            .flat_map(|b| &b.entities)
            .flat_map(|e| {
                let attribs = match e {
                    Entity::Insert(i) => i.attribs.as_slice(),
                    _ => &[],
                };
                std::iter::once(e.common().id).chain(attribs.iter().map(|a| a.common.id))
            })
            .collect();
        for block in blocks.values_mut() {
            for e in &mut block.entities {
                read_acis_body(e, &acis_bodies);
                settle_line_type(e, &line_type_groups, &mleader_styles);
                settle_clip(
                    e,
                    &extension_dictionaries,
                    &dictionaries,
                    &spatial_filters,
                    &mut warnings,
                );
                settle_table_flow(e, &table_style_refs, &table_styles);
                resolve_names(e, &names);
                resolve_entity_refs(e, &ids);
            }
        }
        for layout in layouts.values_mut() {
            resolve_active_viewport(layout, &ids);
        }
        let mut entities = Vec::new();
        for (name, block) in &blocks {
            if !is_space(name) {
                continue;
            }
            for e in &block.entities {
                entities.push(e.clone());
                if let Entity::Insert(i) = e {
                    entities.extend(i.attribs.iter().cloned().map(Entity::Attrib));
                }
            }
        }
        let variables = HeaderVariables {
            // Group 70 is 16-bit: a value outside it names no unit.
            insunits: header.int("INSUNITS").and_then(|v| u16::try_from(v).ok()),
            fingerprintguid: header.text("FINGERPRINTGUID"),
            versionguid: header.text("VERSIONGUID"),
            // Group 70 is 16-bit, like INSUNITS'.
            pdmode: header.int("PDMODE").and_then(|v| i16::try_from(v).ok()),
            pdsize: header.real("PDSIZE"),
        };
        let db = CadDatabase {
            entities,
            tables: Tables {
                layers,
                dim_styles,
                block_records: blocks,
                mlinestyles,
                layouts,
                image_definitions,
            },
            header: variables,
            read_diagnostics: ReadDiagnostics { warnings },
        };
        (db, header)
    }
}

/// A block reference's clip, found through its extension dictionary. A clip
/// the reference points at but the OBJECTS section does not state readably
/// is reported (`CLIP_UNREADABLE`) and the reference is left unclipped: the
/// model has no way to say "clipped, by something unknown".
fn settle_clip(
    e: &mut Entity,
    extension_dictionaries: &BTreeMap<EntityId, String>,
    dictionaries: &BTreeMap<String, clip::Dictionary>,
    filters: &BTreeMap<String, clip::Filter>,
    warnings: &mut Vec<String>,
) {
    let Entity::Insert(i) = e else {
        return;
    };
    let Some(xdict) = extension_dictionaries.get(&i.common.id) else {
        return;
    };
    match clip::settle(xdict, dictionaries, filters) {
        clip::Settled::None => {}
        clip::Settled::Clip(c) => i.clip = Some(c.clone()),
        clip::Settled::Unreadable(why) => {
            let who = match &i.common.source_handle {
                Ref::Resolved(h) => format!("INSERT {h}"),
                _ => "an INSERT with no handle".to_string(),
            };
            warnings.push(format!(
                "CLIP_UNREADABLE: {who} is clipped, but {why}; it is read as unclipped"
            ));
        }
    }
}

/// An ACDSRECORD's ACIS body and the handle of the entity it belongs to;
/// `None` for a record of another schema. The body's record names its
/// fields: `AcDbDs::ID` with the entity's handle (320), then `ASM_Data` with
/// the byte count (94) and the bytes, in hexadecimal over any number of 310s.
/// `Err` says what is wrong with a body record that cannot be read.
fn acis_body(record: &[Pair<'_>]) -> Result<Option<(EntityId, Vec<u8>)>, String> {
    let Some(data) = record
        .iter()
        .position(|p| p.code == 2 && p.value.trim() == "ASM_Data")
    else {
        return Ok(None);
    };
    let (head, body) = record.split_at(data);
    let handle = head
        .iter()
        .find(|p| p.code == 320)
        .ok_or("names no entity (no 320)")?
        .value
        .trim();
    let id = u64::from_str_radix(handle, 16)
        .map_err(|_| format!("names its entity by `{handle}`, not a handle"))?;
    let count: usize = body
        .iter()
        .find(|p| p.code == 94)
        .ok_or("gives no byte count (no 94)")?
        .value
        .trim()
        .parse()
        .map_err(|_| "gives a byte count (94) that is not a number".to_string())?;
    let mut bytes = Vec::with_capacity(count);
    for chunk in body.iter().filter(|p| p.code == 310) {
        let (pairs, rest) = chunk.value.trim().as_bytes().as_chunks::<2>();
        if !rest.is_empty() {
            return Err(format!("has an odd-length hex chunk (line {})", chunk.line));
        }
        for pair in pairs {
            let digits = std::str::from_utf8(pair).ok();
            let byte = digits
                .and_then(|d| u8::from_str_radix(d, 16).ok())
                .ok_or_else(|| {
                    format!(
                        "has a hex chunk that is not hexadecimal (line {})",
                        chunk.line
                    )
                })?;
            bytes.push(byte);
        }
    }
    if bytes.len() != count {
        return Err(format!(
            "holds {} bytes where its 94 says {count}",
            bytes.len()
        ));
    }
    Ok(Some((EntityId::new(id), bytes)))
}

/// Turns a 3DSOLID or a REGION read without its body (R2013 on: its record
/// has none, and it was kept as `Unknown`) into the solid its ACDSDATA body
/// describes. One whose body is missing or does not decode stays `Unknown`.
fn read_acis_body(e: &mut Entity, bodies: &BTreeMap<EntityId, Vec<u8>>) {
    let Entity::Unknown { common, type_name } = e else {
        return;
    };
    if type_name != "3DSOLID" && type_name != "REGION" {
        return;
    }
    let Some((wireframe_edges, skipped_edges)) = bodies
        .get(&common.id)
        .and_then(|sab| uncad_model::acis::wireframe_sab(sab))
    else {
        return;
    };
    let solid = Solid3DEntity {
        common: common.clone(),
        wireframe_edges,
        skipped_edges,
    };
    *e = if type_name == "REGION" {
        Entity::Region(solid)
    } else {
        Entity::Solid3D(solid)
    };
}

/// `*Model_Space` and every `*Paper_Space*` layout block.
fn is_space(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    n == MODEL_SPACE.to_ascii_uppercase() || n.starts_with(&PAPER_SPACE.to_ascii_uppercase())
}

/// A MULTILEADER's line type, from its groups and the style they name.
fn settle_line_type(
    e: &mut Entity,
    groups: &BTreeMap<EntityId, entity::LineTypeGroups>,
    styles: &BTreeMap<String, Option<i64>>,
) {
    let Entity::MultiLeader(m) = e else {
        return;
    };
    let Some(g) = groups.get(&m.common.id) else {
        return;
    };
    let style_type = g
        .style
        .as_ref()
        .and_then(|h| styles.get(h))
        .copied()
        .flatten();
    m.line_type =
        LeaderLineType::resolve(g.flags, g.entity_type, style_type, g.lines.iter().copied());
}

/// A table that states no flow of its own takes its style's -- unknown when
/// the style it points at is not in the drawing or states none.
fn settle_table_flow(
    e: &mut Entity,
    refs: &BTreeMap<EntityId, String>,
    styles: &BTreeMap<String, Option<TableFlow>>,
) {
    let Entity::AcadTable(t) = e else {
        return;
    };
    if let Some(style) = refs.get(&t.common.id) {
        t.flow = styles.get(style).copied().flatten();
    }
}

/// The names and handles the tables declare, which the entities' references
/// resolve against.
struct Names<'n> {
    layers: &'n BTreeMap<String, LayerRecord>,
    layer_handles: &'n BTreeMap<String, String>,
    blocks: &'n [String],
    dim_styles: &'n BTreeMap<String, DimStyleRecord>,
    mlinestyles: &'n BTreeMap<String, Vec<f64>>,
    text_styles: &'n BTreeSet<String>,
    text_style_handles: &'n BTreeMap<String, String>,
    block_record_handles: &'n BTreeMap<String, String>,
    linetypes: &'n BTreeSet<String>,
    image_definitions: &'n BTreeMap<String, ImageDefinition>,
    since_r2000: bool,
    since_r2004: bool,
}

/// A name the file wrote becomes a resolved reference when `declared` says
/// the tables declare it, and stays unresolved -- carrying the name -- when
/// they do not.
fn resolve_name(reference: &mut Ref<String>, declared: impl Fn(&str) -> bool) {
    if let Ref::Unresolved(name) = reference {
        if declared(name) {
            *reference = Ref::Resolved(std::mem::take(name));
        }
    }
}

/// A text's style (DXF 7), resolved against the STYLE table. The file names
/// no style when the text is in the reference's default one, the style named
/// `STANDARD`; that entry is looked up without regard to case, the way the
/// table names it, and a drawing that declares none leaves the reference
/// absent.
fn resolve_text_style(style: &mut Ref<String>, styles: &BTreeSet<String>) {
    match style {
        Ref::Absent => {
            if let Some(standard) = styles.iter().find(|s| s.eq_ignore_ascii_case("STANDARD")) {
                *style = Ref::Resolved(standard.clone());
            }
        }
        _ => resolve_name(style, |n| styles.contains(n)),
    }
}

/// A layout's block, named by its BLOCK_RECORD's handle: the record's name
/// when the table declares the handle -- resolved when a block of that name
/// was read, unresolved and carrying it when none was -- and the handle
/// itself, unresolved, when the table does not.
fn resolve_block_record(
    block: &mut Ref<String>,
    handles: &BTreeMap<String, String>,
    blocks: &[String],
) {
    if let Ref::Unresolved(handle) = block {
        if let Some(name) = handles.get(handle.as_str()) {
            *block = if blocks.iter().any(|b| b == name) {
                Ref::Resolved(name.clone())
            } else {
                Ref::Unresolved(name.clone())
            };
        }
    }
}

/// A name the file wrote becomes a resolved reference when the tables
/// declare it, and stays unresolved -- carrying the name -- when they do not.
fn resolve_names(e: &mut Entity, names: &Names<'_>) {
    resolve_common(e.common_mut(), names);
    match e {
        Entity::MLine(m) => resolve_name(&mut m.mlinestyle_name, |n| {
            names.mlinestyles.contains_key(n)
        }),
        Entity::Text(t) => resolve_text_style(&mut t.style_name, names.text_styles),
        Entity::Attrib(a) => resolve_text_style(&mut a.style_name, names.text_styles),
        Entity::Attdef(a) => resolve_text_style(&mut a.style_name, names.text_styles),
        Entity::MText(m) => resolve_text_style(&mut m.style_name, names.text_styles),
        // A multileader names its text's style and its block by their
        // records' handles: the style's name when the table declares the
        // handle (resolved against the table's names like any text's), the
        // block's like a layout's; the handle itself, unresolved, when the
        // table does not declare it.
        Entity::MultiLeader(m) => match &mut m.content {
            Some(MultiLeaderContent::MText(t)) => {
                if let Ref::Unresolved(handle) = &t.style_name {
                    if let Some(name) = names.text_style_handles.get(handle.as_str()) {
                        t.style_name = Ref::Unresolved(name.clone());
                        resolve_text_style(&mut t.style_name, names.text_styles);
                    }
                }
            }
            Some(MultiLeaderContent::Block(b)) => {
                resolve_block_record(&mut b.block_name, names.block_record_handles, names.blocks);
            }
            None => {}
        },
        // An image names its definition by the object's handle, and the
        // handle is the key the definition is kept under.
        Entity::Image(i) => resolve_name(&mut i.definition, |h| {
            names.image_definitions.contains_key(h)
        }),
        // A viewport names the layers it freezes by their records' handles.
        Entity::Viewport(v) => {
            for layer in &mut v.frozen_layers {
                if let Ref::Unresolved(handle) = layer {
                    if let Some(name) = names.layer_handles.get(handle.as_str()) {
                        *layer = Ref::Resolved(name.clone());
                    }
                }
            }
        }
        _ => {}
    }
    // Every entity that names a dimension style, not only the dimension: a
    // leader names one too, and resolving it for one entity and not the
    // other would make the same reference read differently depending on
    // which entity carries it.
    let style = match e {
        Entity::Dimension(d) => Some(&mut d.style_name),
        Entity::Leader(l) => Some(&mut l.style_name),
        Entity::Tolerance(t) => Some(&mut t.style_name),
        _ => None,
    };
    if let Some(style) = style {
        resolve_name(style, |n| names.dim_styles.contains_key(n));
    }
    let block = match e {
        Entity::Insert(i) => {
            for a in &mut i.attribs {
                resolve_common(&mut a.common, names);
                resolve_text_style(&mut a.style_name, names.text_styles);
            }
            Some(&mut i.block_name)
        }
        Entity::Dimension(d) => Some(&mut d.block_name),
        Entity::AcadTable(t) => Some(&mut t.block_name),
        _ => None,
    };
    if let Some(block) = block {
        resolve_name(block, |n| names.blocks.iter().any(|b| b == n));
    }
}

/// A handle the file wrote becomes a resolved reference when an entity of
/// the drawing carries it -- the ID minted the one way this reader mints
/// entity IDs, from the handle -- and stays unresolved, carrying the handle,
/// when none does.
fn resolve_entity_refs(e: &mut Entity, ids: &BTreeSet<EntityId>) {
    let Entity::Leader(l) = e else {
        return;
    };
    if let Ref::Unresolved(handle) = &l.annotation_id {
        if let Ok(value) = u64::from_str_radix(handle, 16) {
            let id = EntityId::new(value);
            if ids.contains(&id) {
                l.annotation_id = Ref::Resolved(id);
            }
        }
    }
}

/// A layout's last active viewport (331), against the entities read. A
/// model layout names a VPORT table record there, not an entity: absent.
fn resolve_active_viewport(layout: &mut LayoutRecord, ids: &BTreeSet<EntityId>) {
    let model =
        matches!(&layout.block_name, Ref::Resolved(b) if b.eq_ignore_ascii_case("*Model_Space"));
    if model {
        layout.active_viewport = Ref::Absent;
        return;
    }
    if let Ref::Unresolved(handle) = &layout.active_viewport {
        if let Ok(value) = u64::from_str_radix(handle, 16) {
            let id = EntityId::new(value);
            if ids.contains(&id) {
                layout.active_viewport = Ref::Resolved(id);
            }
        }
    }
}

/// An entity's layer, against the LAYER table, and a linetype it names,
/// against the LTYPE table. A lineweight or transparency the entity does not
/// state is BYLAYER in a drawing whose version has the property (R2000 and
/// R2004), and stays unstated in an older one -- or one whose header does not
/// say.
fn resolve_common(common: &mut EntityCommon, names: &Names<'_>) {
    if names.since_r2000 {
        common.lineweight.get_or_insert(-1);
    }
    if names.since_r2004 {
        common.transparency.get_or_insert(0);
    }
    if let Ref::Unresolved(name) = &mut common.layer {
        if names.layers.contains_key(name.as_str()) {
            common.layer = Ref::Resolved(std::mem::take(name));
        }
    }
    if let EntityLinetype::Named(linetype) = &mut common.linetype {
        resolve_name(linetype, |n| names.linetypes.contains(n));
    }
}

/// The first value of group `code` in `record`, parsed.
fn value<T: std::str::FromStr>(record: &[Pair<'_>], code: i32) -> Result<Option<T>, ReadError> {
    match record.iter().find(|p| p.code == code) {
        Some(p) => p
            .value
            .trim()
            .parse::<T>()
            .map(Some)
            .map_err(|_| ReadError::BadNumber {
                line: p.line,
                code,
                text: p.value.to_string(),
            }),
        None => Ok(None),
    }
}

/// A LAYER table entry, or `None` for a record without a name (the table's
/// own header record).
///
/// A DXF says a layer is off with the sign of its colour (62), and states
/// group 70 in its own bit layout: 1 frozen, 4 locked. The plot flag (290)
/// and the lineweight (370) exist from R2000 on and are `None` where the
/// file does not write them. The linetype (6) is carried by name and
/// resolved against the LTYPE table once the tables are in.
fn layer(record: &[Pair<'_>]) -> Result<Option<LayerRecord>, ReadError> {
    let Some(name) = record.iter().find(|p| p.code == 2) else {
        return Ok(None);
    };
    let color_index = value::<i16>(record, 62)?.unwrap_or(7);
    let flags = value::<i64>(record, 70)?.unwrap_or(0);
    Ok(Some(LayerRecord {
        name: string(name.value),
        color_index,
        off: color_index < 0,
        frozen: flags & 1 != 0,
        locked: flags & 4 != 0,
        plot: value::<i64>(record, 290)?.map(|v| v != 0),
        lineweight: value::<i16>(record, 370)?,
        linetype: match record.iter().find(|p| p.code == 6) {
            Some(p) if !p.value.is_empty() => Ref::Unresolved(string(p.value)),
            _ => Ref::Absent,
        },
    }))
}

/// An IMAGEDEF object under its handle (upper-case hex), or `None` for one
/// without a handle, which nothing could point at.
fn image_definition(record: &[Pair<'_>]) -> Result<Option<(String, ImageDefinition)>, ReadError> {
    let Some(handle) = record
        .iter()
        .find(|p| p.code == 5)
        .map(|p| p.value.trim())
        .filter(|h| !h.is_empty())
    else {
        return Ok(None);
    };
    let point = |x: i32| -> Result<Point2D, ReadError> {
        Ok(Point2D {
            x: value::<f64>(record, x)?.unwrap_or(0.0),
            y: value::<f64>(record, x + 10)?.unwrap_or(0.0),
        })
    };
    Ok(Some((
        handle.to_ascii_uppercase(),
        ImageDefinition {
            file_path: record.iter().find(|p| p.code == 1).map(|p| string(p.value)),
            size_pixels: point(10)?,
            pixel_size: point(11)?,
            loaded: value::<i64>(record, 280)?.map(|v| v != 0),
            resolution_unit: value::<i32>(record, 281)?.and_then(ResolutionUnit::from_code),
        },
    )))
}

/// A LAYOUT object, or `None` for one without a name. The object has two
/// parts that reuse each other's group codes: its plot settings
/// (`AcDbPlotSettings`) and the layout itself (`AcDbLayout`), which starts at
/// that marker. The block it shows is named by its BLOCK_RECORD's handle
/// (the layout part's 330; the object's first 330 is its owner) and
/// resolved once the tables are in. Every distance of the plot settings is
/// in millimetres, as the reference states them.
fn layout(record: &[Pair<'_>]) -> Result<Option<LayoutRecord>, ReadError> {
    let split = record
        .iter()
        .position(|p| p.code == 100 && p.value.trim() == "AcDbLayout")
        .unwrap_or(record.len());
    let (plot, own) = record.split_at(split);
    let Some(name) = own.iter().find(|p| p.code == 1) else {
        return Ok(None);
    };
    let number = |part: &[Pair<'_>], code: i32| -> Result<f64, ReadError> {
        Ok(value::<f64>(part, code)?.unwrap_or(0.0))
    };
    let point = |part: &[Pair<'_>], x: i32| -> Result<Point2D, ReadError> {
        Ok(Point2D {
            x: number(part, x)?,
            y: number(part, x + 10)?,
        })
    };
    let block_name = match own.iter().find(|p| p.code == 330).map(|p| p.value.trim()) {
        Some(handle) if !handle.is_empty() && handle != "0" => {
            Ref::Unresolved(handle.to_ascii_uppercase())
        }
        _ => Ref::Absent,
    };
    let flags = value::<i64>(own, 70)?.unwrap_or(0);
    let point3 = |x: i32| -> Result<Option<Point3D>, ReadError> {
        if !own.iter().any(|p| p.code == x) {
            return Ok(None);
        }
        Ok(Some(Point3D {
            x: number(own, x)?,
            y: number(own, x + 10)?,
            z: number(own, x + 20)?,
        }))
    };
    // Resolved against the entities once they are all read.
    let active_viewport = match own.iter().find(|p| p.code == 331).map(|p| p.value.trim()) {
        Some(handle) if !handle.is_empty() && handle != "0" => {
            Ref::Unresolved(handle.to_ascii_uppercase())
        }
        _ => Ref::Absent,
    };
    Ok(Some(LayoutRecord {
        paper_space_linetype_scaling: flags & 1 != 0,
        limits_check: flags & 2 != 0,
        extents_min: point3(14)?,
        extents_max: point3(15)?,
        active_viewport,
        name: string(name.value),
        tab_order: value::<i32>(own, 71)?.unwrap_or(0),
        block_name,
        limits_min: point(own, 10)?,
        limits_max: point(own, 11)?,
        plot_settings: PlotSettings {
            paper_name: plot
                .iter()
                .find(|p| p.code == 4)
                .map(|p| string(p.value))
                .unwrap_or_default(),
            paper_width: number(plot, 44)?,
            paper_height: number(plot, 45)?,
            margin_left: number(plot, 40)?,
            margin_bottom: number(plot, 41)?,
            margin_right: number(plot, 42)?,
            margin_top: number(plot, 43)?,
            plot_origin: Point2D {
                x: number(plot, 46)?,
                y: number(plot, 47)?,
            },
            paper_units: value::<i64>(plot, 72)?.and_then(|v| match v {
                0 => Some(PlotPaperUnits::Inches),
                1 => Some(PlotPaperUnits::Millimeters),
                2 => Some(PlotPaperUnits::Pixels),
                _ => None,
            }),
            rotation: value::<i64>(plot, 73)?.and_then(|v| match v {
                0 => Some(PlotRotation::Unrotated),
                1 => Some(PlotRotation::Counterclockwise90),
                2 => Some(PlotRotation::UpsideDown),
                3 => Some(PlotRotation::Clockwise90),
                _ => None,
            }),
            scale_numerator: number(plot, 142)?,
            scale_denominator: number(plot, 143)?,
        },
    }))
}

/// A polyface mesh's faces as wireframe edges, face by face in file order:
/// each face's corners in order and back to the first. An index is 1-based,
/// negative for an edge drawn invisible (the sign says nothing else and is
/// dropped) and 0 for an unused corner; a face with fewer than two corners
/// has no edge. An edge to a position the chain does not hold cannot be
/// drawn: it is counted, not drawn.
fn pface_wireframe(positions: &[Point3D], faces: &[[i64; 4]]) -> (Vec<[Point3D; 2]>, usize) {
    let mut edges = Vec::new();
    let mut skipped = 0;
    for face in faces {
        let corners: Vec<usize> = face
            .iter()
            .filter_map(|&i| usize::try_from(i.unsigned_abs()).ok()?.checked_sub(1))
            .collect();
        if corners.len() < 2 {
            continue;
        }
        for w in 0..corners.len() {
            let (a, b) = (corners[w], corners[(w + 1) % corners.len()]);
            match (positions.get(a), positions.get(b)) {
                (Some(&pa), Some(&pb)) => edges.push([pa, pb]),
                _ => skipped += 1,
            }
        }
    }
    (edges, skipped)
}

/// A polygon mesh's grid lines, in the order the model states for
/// `Entity::PolylineMesh`: `m` rows of `n` vertices, stored row by row (vertex
/// `i * n + j` is row `i`, column `j`); first the edges `(i, j)-(i + 1, j)` row
/// by row, then `(i, j)-(i, j + 1)` row by row, the closing edges included
/// where the grid wraps (`closed_m` -- group 70 bit 1 -- and `closed_n`, bit
/// 32).
///
/// Returns the edges and how many the grid's definition promises but could
/// not be drawn: unless exactly `m * n` vertices were written, no grid shape
/// is guessed -- a smoothed mesh writes spline control points beside the
/// approximated ones -- and every edge the definition implies is reported
/// as skipped, so the mesh reads as "not read" rather than as an empty one.
fn mesh_wireframe(
    positions: &[Point3D],
    m: usize,
    n: usize,
    closed_m: bool,
    closed_n: bool,
) -> (Vec<[Point3D; 2]>, usize) {
    let rows_joined = if closed_m { m } else { m.saturating_sub(1) };
    let columns_joined = if closed_n { n } else { n.saturating_sub(1) };
    let edge_count = rows_joined
        .saturating_mul(n)
        .saturating_add(m.saturating_mul(columns_joined));
    if positions.is_empty() || positions.len() != m.saturating_mul(n) {
        return (Vec::new(), edge_count);
    }
    let at = |i: usize, j: usize| positions[i * n + j];
    let mut edges = Vec::with_capacity(edge_count);
    for i in 0..rows_joined {
        for j in 0..n {
            edges.push([at(i, j), at((i + 1) % m, j)]);
        }
    }
    for i in 0..m {
        for j in 0..columns_joined {
            edges.push([at(i, j), at(i, (j + 1) % n)]);
        }
    }
    (edges, 0)
}

/// What a pre-R2000 dimension style's DIMUNIT (DXF 270) says: the linear
/// unit format, and -- where the value says it -- the fraction format. 4
/// and 5 are the architectural and fractional formats with stacked
/// fractions, which the variable does not say how to stack; 6 and 7 are the
/// same without stacking. R2000 split the variable into DIMLUNIT and
/// DIMFRAC.
fn dimunit(value: i32) -> (Option<LinearUnitFormat>, Option<FractionFormat>) {
    match value {
        1 => (Some(LinearUnitFormat::Scientific), None),
        2 => (Some(LinearUnitFormat::Decimal), None),
        3 => (Some(LinearUnitFormat::Engineering), None),
        4 => (Some(LinearUnitFormat::Architectural), None),
        5 => (Some(LinearUnitFormat::Fractional), None),
        6 => (
            Some(LinearUnitFormat::Architectural),
            Some(FractionFormat::NotStacked),
        ),
        7 => (
            Some(LinearUnitFormat::Fractional),
            Some(FractionFormat::NotStacked),
        ),
        8 => (Some(LinearUnitFormat::WindowsDesktop), None),
        _ => (None, None),
    }
}
