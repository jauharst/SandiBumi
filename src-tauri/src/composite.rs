//! Composite log plot (composite-plot equivalent). Renders a `Layout`
//! at a TRUE print scale (1:200 / 1:500 / 1:1000) as one page per depth window — a header
//! block, a depth axis, curve tracks (linear/log with grids, curve polylines and edge
//! fills), formation-top lines, and zone bands.
//!
//! Each page is first built as a backend-neutral list of `DrawOp`s in millimetre space
//! (top-left origin), then serialized to either SVG (screen preview / vector export) or a
//! dependency-free multi-page PDF (base-14 Helvetica, so no font files are embedded). The
//! SVG declares its size in mm with a matching viewBox, so 1 user unit == 1 mm and the
//! print scale is physically exact — at 1:200, one metre of formation is 1000/200 = 5 mm.

use crate::equations;
use crate::layout::{Layout, ScaleType};
use crate::plotting::{apply_plot_channel_policy, DisplayRange, PlotChannelPolicy};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use duckdb::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Write as _;

// Page geometry (mm).
const MARGIN_L: f64 = 12.0;
const MARGIN_R: f64 = 10.0;
const MARGIN_T: f64 = 10.0;
const MARGIN_B: f64 = 10.0;
const HEADER_H_FIRST: f64 = 18.0; // the well block of page 1
const HEADER_H_RUN: f64 = 8.0; // running header on later pages
const TRACK_HEADER_H: f64 = 12.0; // per-page track title + scale strip, for one scale line
const HEADER_LINE_H: f64 = 3.0; // pitch of the lines a track header lists under its title
const HEADER_TITLE_H: f64 = 6.0; // the title cell of a header that lists lines, down to its rule
const UPRIGHT_BELOW: f64 = 9.0; // a track narrower than this that lists nothing is titled up its header
const TITLE_LINE_H: f64 = 3.2; // pitch of the lines of a track title that wraps
const TITLE_MAX_LINES: usize = 3; // the most lines a title wraps onto; what is left is then cut
const HEADER_MAX_LINES: usize = 14; // the most lines one header lists; the last then counts the rest
const EDGE_FILL_OPACITY: f32 = 0.25; // strength of a shading to a track edge when the curve states none
const CROSSOVER_FILL_OPACITY: f32 = 0.3; // strength of a shading between two curves when the curve states none
const DEPTH_TRACK_W: f64 = 14.0; // depth-label column width

const PT_PER_MM: f64 = 72.0 / 25.4; // PDF user-space unit is 1 pt = 1/72 in

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageSize {
    A4,
    A3,
    Letter,
}

impl PageSize {
    /// Portrait (width, height) in mm.
    fn dims(self) -> (f64, f64) {
        match self {
            PageSize::A4 => (210.0, 297.0),
            PageSize::A3 => (297.0, 420.0),
            PageSize::Letter => (215.9, 279.4),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CompositeSpec {
    pub well_id: String,
    pub layout: Layout,
    /// Depth window; when omitted, the well's full logged interval is used.
    #[serde(default)]
    pub depth_top: Option<f32>,
    #[serde(default)]
    pub depth_bottom: Option<f32>,
    /// Print scale denominator: 200, 500, or 1000 (others allowed; these are the presets).
    pub scale: u32,
    pub page_size: PageSize,
    /// The unit temperatures are SHOWN in (`degF` or `degC`), the screen's display choice. It
    /// changes only the scale numbers printed in a track header whose scale curve declares a
    /// temperature unit - the curve is drawn from its stored values against its stored scale, so
    /// the trace itself cannot move. Absent, the header prints the stored scale as it always did.
    #[serde(default)]
    pub temp_display: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompositePage {
    pub svg: String,
    pub top_depth: f32,
    pub bottom_depth: f32,
    pub index: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompositeResult {
    pub pages: Vec<CompositePage>,
    pub page_width_mm: f64,
    pub page_height_mm: f64,
    pub scale: u32,
    pub well_name: String,
    /// Complete ancestry for every current computed curve carried by this well's
    /// number-bearing composite deliverable. The same JSON is embedded in SVG/PDF
    /// exports so it survives outside the application.
    pub ancestry: Vec<crate::ancestry::CurveAncestryDisclosure>,
}

pub(crate) struct WellHeader {
    pub(crate) name: String,
    pub(crate) field: Option<String>,
    pub(crate) td: Option<f32>,
    pub(crate) kb: Option<f32>,
    /// Surface position and the zone of its grid, as the Field Map holds them.
    pub(crate) x: Option<f64>,
    pub(crate) y: Option<f64>,
    pub(crate) zone: Option<String>,
    /// The project's own lines for the head of a printed page (`PrintHeaderDoc`): none of the
    /// three is a property of the well.
    pub(crate) company: Option<String>,
    pub(crate) project: Option<String>,
    pub(crate) author: Option<String>,
    /// Label of the unit the project stores its depths in. TD, KB and the page interval are
    /// stored depths, so the header prints them with this label - it used to print "m" on every
    /// project, which on a foot project put metres beside foot numbers.
    pub(crate) depth_unit: &'static str,
}

// ---------------------------------------------------------------------------
// Backend-neutral drawing primitives (millimetre space, top-left origin).
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Anchor {
    Start,
    Middle,
    End,
}

/// One picture prepared for printing: the stored bytes plus what the two back-ends need to
/// place them without decoding. `id` is dense across a whole render so the PDF can name each
/// XObject `/Im{id}` and the resources dictionary can be built from the ops alone.
pub(crate) struct PrintImage {
    pub(crate) id: usize,
    pub(crate) mime: String,
    pub(crate) data: Vec<u8>,
    pub(crate) px_w: u32,
    pub(crate) px_h: u32,
    /// JPEG colour components (1 grey / 3 RGB / 4 CMYK) — decides the PDF colour space.
    pub(crate) components: u8,
    /// The plate's own name, so a serializer that cannot embed it can say WHICH plate is
    /// standing behind the frame it drew instead.
    pub(crate) name: String,
}

impl PrintImage {
    /// Whether the PDF exporter can carry this picture's bytes. Only a JPEG can: they go in
    /// untouched under `/DCTDecode`, and there is no other format this writer encodes.
    ///
    /// AUDIT-2026-08-20 finding 42. This is a PDF constraint and it now lives with the PDF
    /// writer, not in the shared draw-op list. It used to be decided when the ops were BUILT,
    /// so the SVG export — which inlines any MIME as a data URI and had no such limit —
    /// printed a red "not embeddable" frame over a plate it could have shown perfectly well.
    /// Everything the store can hold is JPEG, PNG, GIF or WebP (`images::browser_decodable`
    /// gates the import), so every plate is embeddable in the SVG and only JPEG in the PDF.
    pub(crate) fn pdf_embeddable(&self) -> bool {
        self.mime == "image/jpeg"
    }
}

pub(crate) enum DrawOp {
    Rect { x: f64, y: f64, w: f64, h: f64, fill: Option<String>, stroke: Option<String>, sw: f64 },
    /// A raster placed in the given millimetre box. `cover = false` means the box IS the
    /// picture (already fitted to its aspect ratio by the caller, so nothing is distorted);
    /// `cover = true` means fill the box and crop the overhang, which both back-ends do by
    /// clipping to the box rather than by squashing the image.
    Image { x: f64, y: f64, w: f64, h: f64, img: std::sync::Arc<PrintImage>, cover: bool },
    Line { x1: f64, y1: f64, x2: f64, y2: f64, stroke: String, sw: f64 },
    /// Open polyline (a curve run). `dash` is (drawn, gap) in millimetres; None is solid.
    Poly { pts: Vec<(f64, f64)>, stroke: String, sw: f64, dash: Option<(f64, f64)> },
    /// Closed filled polygon (a curve edge fill / shading).
    Fill { pts: Vec<(f64, f64)>, fill: String, opacity: f64 },
    /// A hatch over a shading: the same closed polygon as the `Fill` it follows, painted with a
    /// repeating tile (`layout::FILL_PATTERNS`, by name). Always a second shape AFTER the plain
    /// fill, so a shading with no hatch writes exactly what it always wrote.
    Hatch { pts: Vec<(f64, f64)>, pattern: &'static str },
    Text { x: f64, y: f64, size: f64, anchor: Anchor, color: String, bold: bool, s: String },
    /// A text turned a quarter turn, read from the bottom of the page upwards: the title of a
    /// track too narrow to carry it across. `x` is its baseline and `y` where it starts.
    TextUp { x: f64, y: f64, size: f64, color: String, bold: bool, s: String },
}

pub(crate) struct PageOps {
    pub(crate) ops: Vec<DrawOp>,
    pub(crate) top: f32,
    pub(crate) bot: f32,
    pub(crate) idx: usize,
}

/// What a project keeps for the head of its printed pages: three lines of text and up to two
/// logos. Stored as ONE document (`PRINT_HEADER_DOC`), written by the Composite pane. A logo is
/// kept as the JPEG the pane made of the chosen picture, because a JPEG is the one format the
/// PDF writer can carry; its pixel size rides beside it so neither writer has to decode it.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct PrintHeaderDoc {
    #[serde(default)]
    company: String,
    #[serde(default)]
    project: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    logos: Vec<PrintLogo>,
}

#[derive(Debug, Deserialize)]
struct PrintLogo {
    #[serde(default)]
    name: String,
    mime: String,
    width: u32,
    height: u32,
    /// The picture's bytes, base64.
    data: String,
}

/// The document type and name the print header is stored under.
pub(crate) const PRINT_HEADER_DOC: (&str, &str) = ("print_header", "default");
/// A well block carries at most this many logos, side by side.
const MAX_LOGOS: usize = 2;

/// The project's print header, or an empty one: a project that never set one, and a document
/// that cannot be read, print the well block with no logo and no extra line.
pub(crate) fn print_header_doc(conn: &Connection) -> PrintHeaderDoc {
    conn.query_row(
        "SELECT json FROM documents WHERE doc_type = ?1 AND name = ?2",
        params![PRINT_HEADER_DOC.0, PRINT_HEADER_DOC.1],
        |row| row.get::<_, String>(0),
    )
    .ok()
    .and_then(|json| serde_json::from_str(&json).ok())
    .unwrap_or_default()
}

/// The logos of a print header, ready for both writers. A logo whose bytes cannot be read, or
/// that states no size, is left out: a frame where a logo should be is worse than no logo.
fn header_logos(doc: &PrintHeaderDoc, next_id: &mut usize) -> Vec<std::sync::Arc<PrintImage>> {
    doc.logos
        .iter()
        .filter_map(|logo| {
            let data = B64.decode(logo.data.trim()).ok()?;
            if data.is_empty() || logo.width == 0 || logo.height == 0 {
                return None;
            }
            let components = crate::images::sniff(&data).map(|m| m.components).unwrap_or(3);
            let img = std::sync::Arc::new(PrintImage {
                id: *next_id,
                mime: logo.mime.clone(),
                data,
                px_w: logo.width,
                px_h: logo.height,
                components: if components == 0 { 3 } else { components },
                name: logo.name.clone(),
            });
            *next_id += 1;
            Some(img)
        })
        .take(MAX_LOGOS)
        .collect()
}

pub(crate) fn fetch_header(conn: &Connection, well_id: &str) -> Result<WellHeader, String> {
    let depth_unit = crate::units::project_depth_unit(conn).map_err(|e| e.to_string())?.unwrap_or_default().label();
    let mut header = conn
        .query_row(
            "SELECT well_name, field_name, td, kb, surface_x, surface_y, utm_zone FROM wells WHERE well_id = ?1",
            params![well_id],
            |row| {
                Ok(WellHeader {
                    name: row.get(0)?,
                    field: row.get(1)?,
                    td: row.get::<_, Option<f32>>(2)?,
                    kb: row.get::<_, Option<f32>>(3)?,
                    x: row.get(4)?,
                    y: row.get(5)?,
                    zone: row.get::<_, Option<String>>(6)?.map(|z| z.trim().to_string()).filter(|z| !z.is_empty()),
                    company: None,
                    project: None,
                    author: None,
                    depth_unit,
                })
            },
        )
        .map_err(|e| e.to_string())?;
    let doc = print_header_doc(conn);
    let line = |text: String| Some(text.trim().to_string()).filter(|text| !text.is_empty());
    header.company = line(doc.company);
    header.project = line(doc.project);
    header.author = line(doc.author);
    Ok(header)
}

/// XML-escapes text for safe inclusion in SVG element bodies/attributes.
fn esc(s: &str) -> String {
    // A control character is not allowed in XML at all, escaped or not: one in a typed name
    // would make the whole page unreadable.
    let s: String = s.chars().filter(|ch| !ch.is_control()).collect();
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A "nice" round step near `target` (1/2/5 × 10^n) — for depth-grid major spacing.
fn nice_step(target: f64) -> f64 {
    if target <= 0.0 {
        return 1.0;
    }
    let exp = target.log10().floor();
    let base = 10f64.powf(exp);
    let f = target / base;
    let nice = if f < 1.5 { 1.0 } else if f < 3.5 { 2.0 } else if f < 7.5 { 5.0 } else { 10.0 };
    nice * base
}

/// Maps a curve value to an x fraction [0,1] across a track for the given scale, honoring
/// reversed min/max (min > max ⇒ the axis runs the other way, e.g. porosity). Returns
/// None for a value or scale end that is not finite, and for non-positive values on a log scale.
fn value_frac(v: f32, min: f32, max: f32, scale: ScaleType) -> Option<f64> {
    // Infinity is not a reading. The screen (`plotCanvas.ts::valueFrac`) has refused it since
    // finding 21; the print clamped an infinite sample to the track edge until the 2026-09-02
    // review of that finding's residual caught the two disagreeing.
    if !v.is_finite() || !min.is_finite() || !max.is_finite() {
        return None;
    }
    let (v, min, max) = (v as f64, min as f64, max as f64);
    match scale {
        ScaleType::Linear => {
            if (max - min).abs() < 1e-12 {
                return None;
            }
            Some((v - min) / (max - min))
        }
        ScaleType::Log => {
            if v <= 0.0 || min <= 0.0 || max <= 0.0 {
                return None;
            }
            let (lv, lmin, lmax) = (v.ln(), min.ln(), max.ln());
            if (lmax - lmin).abs() < 1e-12 {
                return None;
            }
            Some((lv - lmin) / (lmax - lmin))
        }
    }
}

/// Builds every page's draw-op list once (shared by the SVG and PDF serializers).
pub(crate) fn render_pages(conn: &Connection, spec: &CompositeSpec) -> Result<(Vec<PageOps>, f64, f64, String), String> {
    let header = fetch_header(conn, &spec.well_id)?;

    let curve_requests: Vec<equations::TrackCurveRequest> = spec
        .layout
        .tracks
        .iter()
        .flat_map(|track| {
            track.curves.iter().map(|curve| equations::TrackCurveRequest {
                curve_name: curve.curve_name.clone(),
                set_name: curve.set_name.clone(),
                // The print reads through `fetch_track_frames`, which never decimated, so this
                // changes nothing here. Set truthfully anyway: a field that says "not a class
                // curve" about the FACIES track would be a false statement waiting for the
                // first reader who believes it.
                class_curve: curve.is_class_display(),
            })
        })
        .collect();
    let frames = equations::fetch_track_frames(conn, &spec.well_id, &curve_requests, None, None)
        .map_err(|error| error.to_string())?;
    let mut data_top = f32::INFINITY;
    let mut data_bot = f32::NEG_INFINITY;
    for frame in &frames {
        for depth in &frame.depth {
            if depth.is_finite() {
                data_top = data_top.min(*depth);
                data_bot = data_bot.max(*depth);
            }
        }
    }
    // Curve-free point/image/diagram layouts historically inherit the well's standard depth
    // interval. Keep that behavior without using it to resolve any set-qualified curve.
    if !data_top.is_finite() || !data_bot.is_finite() {
        let (fallback_depth, _) =
            equations::fetch_curve_frame(conn, &spec.well_id, &[]).map_err(|error| error.to_string())?;
        for depth in fallback_depth {
            if depth.is_finite() {
                data_top = data_top.min(depth);
                data_bot = data_bot.max(depth);
            }
        }
    }
    if !data_top.is_finite() || !data_bot.is_finite() {
        return Err("no curve data for this well".into());
    }
    let curve_frames: HashMap<String, equations::TrackCurveFrame> = frames
        .into_iter()
        .map(|frame| (frame.curve_name.clone(), frame))
        .collect();
    let top = spec.depth_top.unwrap_or(data_top).max(data_top);
    let bottom = spec.depth_bottom.unwrap_or(data_bot).min(data_bot);
    if !(bottom > top) {
        return Err("empty depth range".into());
    }

    let tops = crate::db::list_tops(conn, &spec.well_id).map_err(|e| e.to_string())?;
    let zones = crate::db::list_zones(conn, &spec.well_id).map_err(|e| e.to_string())?;
    // Well-diagram tracks (if any) draw these; absent datasets simply yield an empty diagram.
    let has_diagram = spec.layout.tracks.iter().any(|t| t.kind == crate::layout::TrackKind::WellDiagram);
    let completion = if has_diagram {
        crate::db::list_aux_data(conn, &spec.well_id, Some("COMPLETION")).unwrap_or_default()
    } else {
        Vec::new()
    };
    let perforations = if has_diagram {
        crate::db::list_aux_data(conn, &spec.well_id, Some("PERFORATION")).unwrap_or_default()
    } else {
        Vec::new()
    };
    // Point-data tracks (if any) draw measured samples. Fetched once for the whole render;
    // both readers are active-set filtered, so this is one delivery of each.
    let has_points = spec.layout.tracks.iter().any(|t| track_draws_points(t.kind) && !t.points.is_empty());
    let core: Vec<(String, f32, f32)> = if has_points {
        crate::db::get_core_point_series(conn, &spec.well_id).unwrap_or_default()
    } else {
        Vec::new()
    };
    let aux = if has_points {
        crate::db::list_aux_data(conn, &spec.well_id, None).unwrap_or_default()
    } else {
        Vec::new()
    };

    // Array logs (a distribution at every depth) for any array track, fetched once for the whole
    // render and keyed by upper-cased curve name. Read whole rather than page by page: a page
    // boundary must not change which realizations a band was computed from.
    let mut arrays: HashMap<String, Vec<crate::db::ArrayRow>> = HashMap::new();
    for track in spec.layout.tracks.iter().filter(|t| t.kind == crate::layout::TrackKind::ArrayLog) {
        for a in &track.arrays {
            let key = a.curve_name.trim().to_uppercase();
            if key.is_empty() || arrays.contains_key(&key) {
                continue;
            }
            let rows = crate::db::read_array_log(conn, &spec.well_id, a.set_name.as_deref(), &key)
                .unwrap_or_default();
            arrays.insert(key, rows);
        }
    }

    // Depth-registered pictures for any image track, fetched once for the whole render and
    // keyed by dataset. Read whole rather than page by page for the same reason as the array
    // logs — and because a plate that straddles a page break must be placeable on both.
    let mut images: HashMap<String, Vec<PrintEntry>> = HashMap::new();
    let mut next_image_id = 0usize;
    for track in spec.layout.tracks.iter().filter(|t| t.kind == crate::layout::TrackKind::Image) {
        for st in &track.images {
            let key = st.dataset.trim().to_uppercase();
            if key.is_empty() || images.contains_key(&key) {
                continue;
            }
            // NOT unwrap_or_default. CLAUDE.md's rule for this store is that a plate the PDF
            // cannot embed prints a NAMED FRAME, never a silent gap, so a deliverable can be
            // checked against the delivery list - and swallowing the read turned a refused or
            // failed dataset into an empty track that reads as "no plates in this interval".
            // The layout ASKED for this track; if it cannot be honoured the export says why.
            let rows = crate::db::read_images_for_print(conn, &spec.well_id, &key, top, bottom)
                .map_err(|e| format!("cannot print the {key} pictures: {e}"))?;
            let entries = rows
                .into_iter()
                .map(|(info, data)| {
                    let components = crate::images::sniff(&data).map(|m| m.components).unwrap_or(3);
                    let img = std::sync::Arc::new(PrintImage {
                        id: next_image_id,
                        mime: info.mime.clone(),
                        px_w: info.width.max(1) as u32,
                        px_h: info.height.max(1) as u32,
                        components: if components == 0 { 3 } else { components },
                        name: info.name.clone(),
                        data,
                    });
                    next_image_id += 1;
                    // Whether a plate can be EMBEDDED is each serializer's own limit, asked at
                    // write time (`PrintImage::pdf_embeddable`) rather than baked into the ops.
                    PrintEntry { info, img }
                })
                .collect();
            images.insert(key, entries);
        }
    }

    // The project's logos, numbered after the plates: one numbering for every picture of a render.
    let logos = header_logos(&print_header_doc(conn), &mut next_image_id);

    let (pw, ph) = spec.page_size.dims();
    // A named print scale is a ratio of ROCK to PAPER, so it depends on how long a stored depth
    // unit actually is. This used to be `1000.0 / scale` unconditionally and then added the
    // resulting metre count straight onto a stored depth: on a foot project a 100 ft interval
    // printed as if it were 100 m, so the sheet was 3.28084x too long, the stated 1:500 was
    // physically about 1:152, and the page breaks landed in the wrong rock. Metre projects are
    // unchanged — `mm_per_stored_unit(Metres)` is exactly 1000.
    let stored_unit = crate::units::project_depth_unit(conn)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let mm_per_unit = crate::units::mm_per_stored_unit(stored_unit) / spec.scale as f64;

    let mut pages = Vec::new();
    let mut d0 = top as f64;
    let bottom = bottom as f64;
    // Header scales to print in the display temperature unit, by the POSITION of the track and of
    // the curve in it - a name is not enough, the same curve may be listed twice on two scales
    // and two tracks may share a title. Resolved
    // here, once, because this is where the connection is: the unit comes from the same resolver
    // the module runner uses, so it is the unit of the curve the track actually draws. Every
    // curve a header lists is resolved, not only the first: two temperature curves in one track
    // must not print one scale converted and the other as stored.
    let mut shown_scales: HashMap<(usize, usize), (f32, f32)> = HashMap::new();
    if let Some(display) = spec.temp_display.as_deref() {
        for (track_index, track) in spec.layout.tracks.iter().enumerate() {
            for (curve_index, curve) in track.curves.iter().enumerate().filter(|(_, c)| !c.is_class_display()) {
                let declared = crate::workflow::resolved_module_input_unit(
                    conn, &spec.well_id, &curve.curve_name, curve.set_name.as_deref(), None,
                )
                .ok()
                .flatten();
                if let Some(shown) = crate::units::shown_temperature_scale(curve.min, curve.max, declared.as_deref(), display) {
                    shown_scales.insert((track_index, curve_index), shown);
                }
            }
        }
    }
    // The key of each class track whose numbers have names, for the interval this print covers.
    // Made here, once, for the same reason as the converted scales: the header band is measured
    // with it and every page is drawn with it.
    let class_keys = class_keys(conn, &spec.well_id, &spec.layout, &curve_frames, top as f64, bottom);
    // After the converted scales, because the header band is measured with them: two curves on
    // one stored scale share a scale line until one of them is shown in another unit.
    let track_header_h = track_header_h(&spec.layout, pw - MARGIN_L - MARGIN_R - DEPTH_TRACK_W, &|track_index, curve_index| shown_scales.get(&(track_index, curve_index)).copied(), &class_keys);
    let track_h_first = ph - MARGIN_T - MARGIN_B - well_block_h(&header, spec) - track_header_h;
    let track_h_run = ph - MARGIN_T - MARGIN_B - HEADER_H_RUN - track_header_h;
    let units_per_page_first = track_h_first / mm_per_unit;
    let units_per_page_run = track_h_run / mm_per_unit;
    // The unit each depth scale is numbered in, by track title. The print shows a reference's
    // values as stored, so the header has to say what they are: the unit the curve itself
    // records (the resolver the module runner uses), or the project's for a survey-derived TVD
    // or TVDSS and for measured depth. A reference that is not a depth states none.
    let mut scale_units: HashMap<String, String> = HashMap::new();
    for track in spec.layout.tracks.iter().filter(|t| t.kind == crate::layout::TrackKind::Depth) {
        let unit = match track.depth_reference() {
            None => Some(header.depth_unit.to_string()),
            Some(reference) => crate::workflow::resolved_module_input_unit(
                conn, &spec.well_id, &reference.curve_name, reference.set_name.as_deref(), None,
            )
            .ok()
            .flatten()
            .map(|unit| unit.trim().to_string())
            .filter(|unit| !unit.is_empty())
            .or_else(|| {
                matches!(reference.curve_name.trim().to_uppercase().as_str(), "TVD" | "TVDSS").then(|| header.depth_unit.to_string())
            }),
        };
        if let Some(unit) = unit {
            scale_units.insert(track.title.clone(), unit);
        }
    }
    let mut idx = 0;
    while d0 < bottom - 1e-6 {
        let first = idx == 0;
        let span_this = if first { units_per_page_first } else { units_per_page_run };
        let d1 = (d0 + span_this).min(bottom);
        let ops = build_page(
            spec, &header, &curve_frames, &tops, &zones, &completion, &perforations, &core, &aux,
            &arrays, &images, &logos, pw, ph, mm_per_unit, first, d0 as f32, d1 as f32, idx, &shown_scales, &class_keys, &scale_units,
        );
        pages.push(PageOps { ops, top: d0 as f32, bot: d1 as f32, idx });
        d0 = d1;
        idx += 1;
    }

    Ok((pages, pw, ph, header.name))
}

/// The on-screen preview of a composite: the same pages as [`render_composite`], as drawings
/// only. No page carries the ancestry record and the result's `ancestry` is empty.
///
/// The record is what makes a FILE traceable once it has left the application, so every file is
/// written through [`render_composite`] or [`render_composite_pdf`], which embed it. A preview
/// never leaves the application - the pane shows it, and saving goes back through those two -
/// and nothing on screen reads the record. It is not small: it holds the full run record of
/// every computed curve of the well, once per page, so on a well carrying a long workflow one
/// previewed page was 156 million characters against 4.5 million of drawing, and a whole well
/// was past two gigabytes. `report::render_report` made the same choice for the same reason.
pub fn render_composite_preview(conn: &Connection, spec: &CompositeSpec) -> Result<CompositeResult, String> {
    let (pages, pw, ph, well_name) = render_pages(conn, spec)?;
    let pages = pages
        .into_iter()
        .map(|p| CompositePage { svg: svg_page(&p.ops, pw, ph), top_depth: p.top, bottom_depth: p.bot, index: p.idx })
        .collect();
    Ok(CompositeResult { pages, page_width_mm: pw, page_height_mm: ph, scale: spec.scale, well_name, ancestry: Vec::new() })
}

/// Renders the composite to one vector SVG per page, each carrying the ancestry record: the
/// form a file is written from. The on-screen preview is [`render_composite_preview`].
pub fn render_composite(conn: &Connection, spec: &CompositeSpec) -> Result<CompositeResult, String> {
    let (pages, pw, ph, well_name) = render_pages(conn, spec)?;
    let ancestry =
        crate::ancestry::curve_ancestry_disclosures(conn, std::slice::from_ref(&spec.well_id), None)?;
    let ancestry_json = serde_json::to_string(&ancestry).map_err(|error| error.to_string())?;
    let out = pages
        .into_iter()
        .map(|p| -> Result<CompositePage , String> {
            let mut svg= svg_page(&p.ops, pw, ph);
            if !ancestry.is_empty() {
                svg = embed_ancestry_json_in_svg(&svg, &ancestry_json)?;
            }
            Ok(CompositePage {
                svg,
            top_depth: p.top,
            bottom_depth: p.bot,
            index: p.idx,
        })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(CompositeResult { pages: out, page_width_mm: pw, page_height_mm: ph, scale: spec.scale, well_name,
        ancestry,
    })
}

/// Renders the composite to a single multi-page PDF (bytes).
pub fn render_composite_pdf(conn: &Connection, spec: &CompositeSpec) -> Result<Vec<u8>, String> {
    let (pages, pw, ph, _) = render_pages(conn, spec)?;
    let ancestry =
        crate::ancestry::curve_ancestry_disclosures(conn, std::slice::from_ref(&spec.well_id), None)?;
    let streams: Vec<String> = pages.iter().map(|p| pdf_content(&p.ops, pw, ph)).collect();
    let op_pages: Vec<&[DrawOp]> = pages.iter().map(|p| p.ops.as_slice()).collect();
    let mut pdf = assemble_pdf_with_images(&streams, pw, ph, &collect_images(&op_pages));
    if !ancestry.is_empty() {
        let json = serde_json::to_string(&ancestry).map_err(|error| error.to_string())?;
        pdf = embed_ancestry_json_in_pdf(pdf, &json)?;
    }
    Ok(pdf)
}

/// Embeds the complete record inside SVG bytes. The metadata is machine-readable and does not
/// alter the rendered chart; XML escaping keeps arbitrary source notes from breaking the file.
fn embed_json_in_svg(
    svg: &str,
    metadata_id: &str,
    json: &str,
    subject: &str,
) -> Result<String, String> {
    let insert_at = svg
        .find('>')
        .map(|index| index + 1)
        .ok_or_else(|| format!("cannot embed {subject}: SVG has no root element"))?;
    let mut out = svg.to_string();
    out.insert_str(
        insert_at,
        &format!("<metadata id=\"{metadata_id}\">{}</metadata>", esc(json)),
    );
    Ok(out)
}

pub(crate) fn embed_ancestry_json_in_svg(svg: &str, ancestry_json: &str) -> Result<String, String> {
    embed_json_in_svg(
        svg,
        "sandibumi-curve-ancestry-v1",
        ancestry_json,
        "ancestry",
    )
}

pub(crate) fn embed_plot_bindings_json_in_svg(
    svg: &str,
    bindings_json: &str,
) -> Result<String, String> {
    embed_json_in_svg(
        svg,
        "sandibumi-plot-bindings-v1",
        bindings_json,
        "plot bindings",
    )
}

pub(crate) fn embed_chart_render_record_json_in_svg(
    svg: &str,
    chart_record_json: &str,
) -> Result<String, String> {
    embed_json_in_svg(
        svg,
        "sandibumi-chart-render-record-v1",
        chart_record_json,
        "chart render record",
    )
}

pub(crate) fn embed_paper_export_record_json_in_svg(
    svg: &str,
    paper_record_json: &str,
) -> Result<String, String> {
    embed_json_in_svg(
        svg,
        "sandibumi-paper-export-validated-v1",
        paper_record_json,
        "paper export record",
    )
}

/// Embeds the complete record in a PDF comment immediately before EOF. This preserves every xref
/// offset in the already-assembled document and is the same durable marker used by composites.
fn embed_json_in_pdf(
    mut pdf: Vec<u8>,
    marker_name: &str,
    json: &str,
    subject: &str,
) -> Result<Vec<u8>, String> {
    let marker = format!(
        "% {marker_name}:{}\n",
        B64.encode(json.as_bytes())
    );
    let eof = pdf
        .windows(5)
        .rposition(|window| window == b"%%EOF")
        .ok_or_else(|| format!("cannot embed {subject}: generated PDF has no EOF marker"))?;
    pdf.splice(eof..eof, marker.bytes());
    Ok(pdf)
}

pub(crate) fn embed_ancestry_json_in_pdf(
    pdf: Vec<u8>,
    ancestry_json: &str,
) -> Result<Vec<u8>, String> {
    embed_json_in_pdf(
        pdf,
        "SANDIBUMI_CURVE_ANCESTRY_V1_BASE64",
        ancestry_json,
        "ancestry",
    )
}

pub(crate) fn embed_plot_bindings_json_in_pdf(
    pdf: Vec<u8>,
    bindings_json: &str,
) -> Result<Vec<u8>, String> {
    embed_json_in_pdf(
        pdf,
        "SANDIBUMI_PLOT_BINDINGS_V1_BASE64",
        bindings_json,
        "plot bindings",
    )
}

pub(crate) fn embed_chart_render_record_json_in_pdf(
    pdf: Vec<u8>,
    chart_record_json: &str,
) -> Result<Vec<u8>, String> {
    embed_json_in_pdf(
        pdf,
        "SANDIBUMI_CHART_RENDER_RECORD_V1_BASE64",
        chart_record_json,
        "chart render record",
    )
}

pub(crate) fn embed_paper_export_record_json_in_pdf(
    pdf: Vec<u8>,
    paper_record_json: &str,
) -> Result<Vec<u8>, String> {
    embed_json_in_pdf(
        pdf,
        "SANDIBUMI_PAPER_EXPORT_V1_BASE64",
        paper_record_json,
        "paper export record",
    )
}

fn png_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in bytes {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Adds one standards-compliant PNG `tEXt` chunk before IEND. A raster export therefore keeps the
/// complete record even when copied into a slide or detached from the project database.
fn embed_json_in_png(
    png: &[u8],
    keyword: &[u8],
    json: &str,
    subject: &str,
) -> Result<Vec<u8>, String> {
    const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if png.get(..8) != Some(SIGNATURE) {
        return Err(format!("cannot embed {subject}: payload is not a PNG"));
    }
    let mut iend = None;
    let mut offset = 8usize;
    while offset + 12 <= png.len() {
        let length = u32::from_be_bytes(png[offset..offset + 4].try_into().unwrap()) as usize;
        let end = offset
            .checked_add(12 + length)
            .filter(|end| *end <= png.len())
            .ok_or_else(|| format!("cannot embed {subject}: malformed PNG chunk length"))?;
        if &png[offset + 4..offset + 8] == b"IEND" {
            iend = Some(offset);
            break;
        }
        offset = end;
    }
    let iend = iend.ok_or_else(|| format!("cannot embed {subject}: PNG has no IEND chunk"))?;
    let mut data = keyword.to_vec();
    data.push(0);
    data.extend_from_slice(json.as_bytes());
    let length: u32 = data
        .len()
        .try_into()
        .map_err(|_| format!("cannot embed {subject}: PNG metadata is too large"))?;
    let mut chunk = Vec::with_capacity(data.len() + 12);
    chunk.extend_from_slice(&length.to_be_bytes());
    chunk.extend_from_slice(b"tEXt");
    chunk.extend_from_slice(&data);
    let mut crc_bytes = b"tEXt".to_vec();
    crc_bytes.extend_from_slice(&data);
    chunk.extend_from_slice(&png_crc32(&crc_bytes).to_be_bytes());

    let mut out = Vec::with_capacity(png.len() + chunk.len());
    out.extend_from_slice(&png[..iend]);
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&png[iend..]);
    Ok(out)
}

pub(crate) fn embed_ancestry_json_in_png(
    png: &[u8],
    ancestry_json: &str,
) -> Result<Vec<u8>, String> {
    embed_json_in_png(png, b"SandiBumiCurveAncestry", ancestry_json, "ancestry")
}

pub(crate) fn embed_plot_bindings_json_in_png(
    png: &[u8],
    bindings_json: &str,
) -> Result<Vec<u8>, String> {
    embed_json_in_png(
        png,
        b"SandiBumiPlotBindings",
        bindings_json,
        "plot bindings",
    )
}

pub(crate) fn embed_chart_render_record_json_in_png(
    png: &[u8],
    chart_record_json: &str,
) -> Result<Vec<u8>, String> {
    embed_json_in_png(
        png,
        b"SandiBumiChartRecord",
        chart_record_json,
        "chart render record",
    )
}

pub(crate) fn embed_paper_export_record_json_in_png(
    png: &[u8],
    paper_record_json: &str,
) -> Result<Vec<u8>, String> {
    embed_json_in_png(
        png,
        b"SandiBumiPaperExport",
        paper_record_json,
        "paper export record",
    )
}

/// Writes the rendered pages to disk as SVG. A single page goes to `dest_path` as given;
/// multiple pages get a zero-padded `_pNN` suffix inserted before the extension. Returns
/// the paths actually written.
pub fn export_svg_files(result: &CompositeResult, dest_path: &str) -> Result<Vec<String>, String> {
    use std::path::Path;
    let mut written = Vec::new();
    if result.pages.len() == 1 {
        std::fs::write(dest_path, &result.pages[0].svg).map_err(|e| e.to_string())?;
        written.push(dest_path.to_string());
        return Ok(written);
    }
    let p = Path::new(dest_path);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("composite");
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("svg");
    let dir = p.parent();
    for page in &result.pages {
        let name = format!("{stem}_p{:02}.{ext}", page.index + 1);
        let full = match dir {
            Some(d) => d.join(&name),
            None => Path::new(&name).to_path_buf(),
        };
        std::fs::write(&full, &page.svg).map_err(|e| e.to_string())?;
        written.push(full.to_string_lossy().into_owned());
    }
    Ok(written)
}

// ---------------------------------------------------------------------------
// Page builder (produces DrawOps) — backend-independent geometry.
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_page(
    spec: &CompositeSpec,
    header: &WellHeader,
    curve_frames: &HashMap<String, equations::TrackCurveFrame>,
    tops: &[crate::db::TopEntry],
    zones: &[crate::db::ZoneEntry],
    completion: &[crate::db::AuxRow],
    perforations: &[crate::db::AuxRow],
    core: &[(String, f32, f32)],
    aux: &[crate::db::AuxRow],
    arrays: &HashMap<String, Vec<crate::db::ArrayRow>>,
    images: &HashMap<String, Vec<PrintEntry>>,
    logos: &[std::sync::Arc<PrintImage>],
    pw: f64,
    ph: f64,
    // Paper millimetres per STORED depth unit — never per metre. See `render_pages`.
    mm_per_unit: f64,
    first: bool,
    page_top: f32,
    page_bot: f32,
    idx: usize,
    shown_scales: &HashMap<(usize, usize), (f32, f32)>,
    class_keys: &ClassKeys,
    scale_units: &HashMap<String, String>,
) -> Vec<DrawOp> {
    let mut ops: Vec<DrawOp> = Vec::new();

    let header_h = if first { well_block_h(header, spec) } else { HEADER_H_RUN };
    let header_bottom = MARGIN_T + header_h;
    draw_header(&mut ops, header, spec, pw, first, page_top, page_bot, idx, logos);

    let area_x0 = MARGIN_L;
    let area_x1 = pw - MARGIN_R;
    let tracks_x0 = area_x0 + DEPTH_TRACK_W;
    let track_top = header_bottom;
    let (band, title_cell) = header_band(&spec.layout, area_x1 - tracks_x0, &|track_index, curve_index| shown_scales.get(&(track_index, curve_index)).copied(), class_keys);
    let titles_ruled = layout_rules_titles(&spec.layout, &|track_index, curve_index| shown_scales.get(&(track_index, curve_index)).copied(), class_keys);
    let grid_top = track_top + band;
    let grid_bot = ph - MARGIN_B;

    let y_of = |d: f32| grid_top + (d - page_top) as f64 * mm_per_unit;

    // Track x spans from width weights.
    let xs = track_spans(&spec.layout, tracks_x0, area_x1 - tracks_x0);
    let header_boxed = layout_keys_a_hatch(&spec.layout);

    // Zone bands (behind everything).
    for (zi, z) in zones.iter().enumerate() {
        let zt = z.top_depth.max(page_top);
        let zb = z.bottom_depth.min(page_bot);
        if zb <= zt {
            continue;
        }
        let (y0, y1) = (y_of(zt), y_of(zb));
        let shade = if zi % 2 == 0 { "#f4f1ea" } else { "#eef2f4" };
        ops.push(DrawOp::Rect {
            x: tracks_x0,
            y: y0,
            w: area_x1 - tracks_x0,
            h: y1 - y0,
            fill: Some(shade.into()),
            stroke: None,
            sw: 0.0,
        });
    }

    // The depth column's header cell. It was left with no frame and no words, so the first
    // column of every page had a blank above it and nothing said what its numbers count in.
    draw_depth_column_header(&mut ops, header, spec, area_x0, track_top, grid_top);

    // Depth-track frame.
    ops.push(DrawOp::Rect {
        x: area_x0,
        y: grid_top,
        w: DEPTH_TRACK_W,
        h: grid_bot - grid_top,
        fill: None,
        stroke: Some("#333333".into()),
        sw: 0.2,
    });

    // Depth grid + labels.
    // 22 mm is the minimum readable spacing between labelled depth ticks, so the step it implies
    // is in STORED units and comes out coarser on a foot project — which is right: the ticks are
    // labelled with stored depths.
    let major = nice_step(22.0 / mm_per_unit);
    let minor = major / 5.0;
    let first_minor = (page_top as f64 / minor).ceil() * minor;
    let mut d = first_minor;
    while d <= page_bot as f64 + 1e-6 {
        let y = y_of(d as f32);
        let is_major = ((d / major).round() * major - d).abs() < 1e-6;
        let (stroke, w) = if is_major { ("#c9c9c9", 0.25) } else { ("#ececec", 0.15) };
        ops.push(DrawOp::Line { x1: tracks_x0, y1: y, x2: area_x1, y2: y, stroke: stroke.into(), sw: w });
        if is_major {
            ops.push(DrawOp::Line {
                x1: area_x0 + DEPTH_TRACK_W - 1.5,
                y1: y,
                x2: area_x0,
                y2: y,
                stroke: "#333333".into(),
                sw: 0.25,
            });
            ops.push(DrawOp::Text {
                x: area_x0 + DEPTH_TRACK_W / 2.0,
                y: y - 0.6,
                size: 2.6,
                anchor: Anchor::Middle,
                color: "#222222".into(),
                bold: false,
                s: (d.round() as i64).to_string(),
            });
        }
        d += minor;
    }

    // Tracks: frame, vgrid, curves, header.
    for (ti, track) in spec.layout.tracks.iter().enumerate() {
        let (tx0, tx1) = xs[ti];
        ops.push(DrawOp::Rect {
            x: tx0,
            y: grid_top,
            w: tx1 - tx0,
            h: grid_bot - grid_top,
            fill: None,
            stroke: Some("#333333".into()),
            sw: 0.2,
        });
        if track.kind == crate::layout::TrackKind::ArrayLog {
            for a in &track.arrays {
                let rows = arrays.get(&a.curve_name.trim().to_uppercase()).map(Vec::as_slice).unwrap_or(&[]);
                draw_array_series(
                    &mut ops, a, track.scale_type, rows, tx0, tx1, page_top, page_bot, &y_of,
                );
            }
        } else if track.kind == crate::layout::TrackKind::Image {
            for st in &track.images {
                let entries =
                    images.get(&st.dataset.trim().to_uppercase()).map(Vec::as_slice).unwrap_or(&[]);
                draw_image_series(&mut ops, st, entries, tx0, tx1, page_top, page_bot, &y_of);
            }
        } else if track.kind == crate::layout::TrackKind::PointData {
            draw_track_points(&mut ops, track, core, aux, tx0, tx1, page_top, page_bot, &y_of);
        } else if track.kind == crate::layout::TrackKind::WellDiagram {
            draw_well_diagram(&mut ops, completion, perforations, tx0, tx1, page_top, page_bot, &y_of);
        } else if track.kind == crate::layout::TrackKind::Depth {
            let reference = track.depth_reference().and_then(|style| {
                curve_frames.get(&equations::track_curve_key(&equations::TrackCurveRequest {
                    curve_name: style.curve_name.clone(),
                    set_name: style.set_name.clone(),
                    class_curve: false,
                }))
            });
            draw_depth_scale(
                &mut ops,
                track,
                reference.map(|frame| (frame.depth.as_slice(), frame.value.as_slice())),
                tx0,
                tx1,
                grid_top,
                grid_bot,
                page_top,
                page_bot,
                &y_of,
            );
        } else {
            draw_vgrid(&mut ops, track, tx0, tx1, grid_top, grid_bot);
            let frame_of = |style: &crate::layout::CurveStyle| {
                curve_frames.get(&equations::track_curve_key(&equations::TrackCurveRequest {
                    curve_name: style.curve_name.clone(),
                    set_name: style.set_name.clone(),
                    class_curve: style.is_class_display(),
                }))
            };
            let stack: Vec<&crate::layout::CurveStyle> =
                track.curves.iter().filter(|style| style.fill.as_deref() == Some("stack")).collect();
            // Every coloured shading of the track goes down first, as the screen draws all its
            // fills before any line: drawn curve by curve, a shading hid the line of every curve
            // listed before it - and the curve that colours a shading is usually one of those.
            for cs in track.curves.iter().filter(|cs| cs.colour_by().is_some()) {
                let Some(frame) = frame_of(cs) else { continue };
                let Some((by_style, by_frame)) = colouring_curve(track, cs, &frame_of) else { continue };
                draw_colour_fill(
                    &mut ops,
                    cs,
                    cs.scale_in(track.scale_type),
                    &frame.value,
                    &frame.depth,
                    (&by_frame.value, &by_frame.depth, by_style.min, by_style.max, by_style.scale_in(track.scale_type)),
                    tx0,
                    tx1,
                    page_top,
                    page_bot,
                    &y_of,
                );
            }
            for cs in &track.curves {
                let request = equations::TrackCurveRequest {
                    curve_name: cs.curve_name.clone(),
                    set_name: cs.set_name.clone(),
                    class_curve: cs.is_class_display(),
                };
                let Some(frame) = curve_frames.get(&equations::track_curve_key(&request)) else { continue;
                };
                if let Some(position) = stack.iter().position(|layer| std::ptr::eq(*layer, cs)) {
                    let below: Vec<(&[f32], &[f32])> = stack[..position]
                        .iter()
                        .filter_map(|layer| frame_of(layer))
                        .map(|below| (below.depth.as_slice(), below.value.as_slice()))
                        .collect();
                    draw_stack_layer(
                        &mut ops,
                        cs,
                        (stack[0].min, stack[0].max),
                        stack[0].scale_in(track.scale_type),
                        &below,
                        &frame.depth,
                        &frame.value,
                        tx0,
                        tx1,
                        page_top,
                        page_bot,
                        &y_of,
                    );
                    continue;
                }
                // Crossover shading needs the reference curve's samples AND its own min/max,
                // taken from the same track — compatible scaling is the whole point.
                //
                // A shading to a FIXED VALUE is the same shading, against a reference that holds
                // that value at every depth of this curve and sits on this curve's own scale.
                let base_line: Vec<f32>;
                let xover = if let Some(base) = cs.baseline() {
                    base_line = vec![base; frame.depth.len()];
                    Some((base_line.as_slice(), frame.depth.as_slice(), cs.min, cs.max, cs.scale_in(track.scale_type)))
                } else { cs.fill_to.as_deref().and_then(|to| {
                    let key = to.trim().to_uppercase();
                    let matches: Vec<&crate::layout::CurveStyle> = track
                        .curves
                        .iter()
                        .filter(|other| other.curve_name.trim().to_uppercase() == key)
                        .collect();
                    let source_set = cs.set_name.as_deref().map(str::trim).filter(|set| !set.is_empty());
                    let rs = matches
                        .iter()
                        .copied()
                        .find(|other| {
                            other.set_name.as_deref().map(str::trim).filter(|set| !set.is_empty()) == source_set
                        })
                        .or_else(|| matches.first().copied())?;
                    let request = equations::TrackCurveRequest {
                        curve_name: rs.curve_name.clone(),
                        set_name: rs.set_name.clone(),
                        class_curve: rs.is_class_display(),
                    };
                    let reference = curve_frames.get(&equations::track_curve_key(&request))?;
                    Some((
                        reference.value.as_slice(),
                        reference.depth.as_slice(),
                        rs.min,
                        rs.max,
                        rs.scale_in(track.scale_type),
                    ))
                }) };
                // A shading coloured by a curve's value was drawn before any line of this track
                // (above), so the line is drawn here without a shading of its own. A colouring
                // curve that is not in this track colours nothing - it is never drawn in one
                // plain colour, which would read as an ordinary shading.
                let line_only;
                let cs = if cs.colour_by().is_some() {
                    line_only = crate::layout::CurveStyle { fill: None, ..cs.clone() };
                    &line_only
                } else {
                    cs
                };
                draw_curve(
                    &mut ops,
                    cs,
                    cs.scale_in(track.scale_type),
                    &frame.value,
                    &frame.depth,
                    xover,
                    tx0,
                    tx1,
                    page_top,
                    page_bot,
                    &y_of,
                );
            }
            // Point series of a curve track go on last, so the marks sit over the curves.
            draw_track_points(&mut ops, track, core, aux, tx0, tx1, page_top, page_bot, &y_of);
        }
        draw_track_header(
            &mut ops,
            track,
            tx0,
            tx1,
            track_top,
            grid_top,
            &|curve_index| shown_scales.get(&(ti, curve_index)).copied(),
            scale_units.get(&track.title).map(String::as_str),
            header_boxed,
            class_keys.get(&ti).map_or(&[][..], Vec::as_slice),
            title_cell,
            titles_ruled,
        );
    }

    // Formation tops.
    let mut last_label: Option<f64> = None;
    for t in tops {
        if t.depth < page_top || t.depth > page_bot {
            continue;
        }
        let y = y_of(t.depth);
        let color = t.color.as_deref().unwrap_or("#b0413e").to_string();
        ops.push(DrawOp::Line { x1: tracks_x0, y1: y, x2: area_x1, y2: y, stroke: color.clone(), sw: 0.5 });
        ops.push(DrawOp::Text {
            x: tracks_x0 + 1.0,
            y: {
                let label = top_label_y(y, grid_top, last_label);
                last_label = Some(label);
                label
            },
            size: 2.6,
            anchor: Anchor::Start,
            color,
            bold: false,
            s: t.top_name.clone(),
        });
    }

    ops
}

/// Where a formation top's name is written: just above its line, and just under it for a top
/// at the head of a page - above, the name would be printed over the track headers' last line.
/// `previous` is where the name of the top before was written: a name moved under its line sits
/// where the next top's name would go, so a name that would land on it goes under its own line
/// too, clear of the one before.
fn top_label_y(line_y: f64, grid_top: f64, previous: Option<f64>) -> f64 {
    let own = if line_y - 0.8 - 2.6 < grid_top { line_y + 2.8 } else { line_y - 0.8 };
    match previous {
        Some(previous) if (own - previous).abs() < 2.8 => (line_y + 2.8).max(previous + 2.8),
        _ => own,
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_header(
    ops: &mut Vec<DrawOp>,
    header: &WellHeader,
    spec: &CompositeSpec,
    pw: f64,
    first: bool,
    page_top: f32,
    page_bot: f32,
    idx: usize,
    logos: &[std::sync::Arc<PrintImage>],
) {
    let x0 = MARGIN_L;
    let y0 = MARGIN_T;
    let w = pw - MARGIN_L - MARGIN_R;
    if first {
        let block_h = well_block_h(header, spec);
        ops.push(DrawOp::Rect {
            x: x0,
            y: y0,
            w,
            h: block_h,
            fill: None,
            stroke: Some("#333333".into()),
            sw: 0.3,
        });
        // The project's logos stand at the left, side by side, as tall as the block's text and
        // never wider than `LOGO_MAX_W` each; the name and the columns start after them. Each is
        // placed by its own proportions - a logo is never stretched.
        const LOGO_MAX_W: f64 = 45.0;
        let logo_h = block_h - 4.0;
        let mut left0 = x0 + 3.0;
        for logo in logos {
            let lw = (logo_h * logo.px_w as f64 / logo.px_h.max(1) as f64).min(LOGO_MAX_W);
            let lh = lw * logo.px_h as f64 / logo.px_w.max(1) as f64;
            ops.push(DrawOp::Image { x: left0, y: y0 + 2.0 + (logo_h - lh) / 2.0, w: lw, h: lh, img: logo.clone(), cover: false });
            left0 += lw + 3.0;
        }
        let room = x0 + w - 3.0 - left0;
        // The well block: the well's name, then three short columns of "label: value" lines in
        // small type, the value in bold. A property the well does not hold is left out WITH its
        // label - a label beside a dash reads as a value that was looked for and not found. The
        // block is as tall as its lines need and no taller: the 14 mm it used to leave empty
        // came off the log on every first page.
        ops.push(DrawOp::Text { x: left0, y: y0 + 6.4, size: 5.0, anchor: Anchor::Start, color: "#111111".into(), bold: true, s: header.name.clone() });
        ops.push(DrawOp::Text { x: x0 + w - 3.0, y: y0 + 4.2, size: 2.2, anchor: Anchor::End, color: "#888888".into(), bold: false, s: "Made in SandiBumi".into() });
        for (column, lines) in well_block_lines(header, spec, page_top, page_bot).into_iter().enumerate() {
            let left = left0 + room * [0.0, 0.34, 0.62][column];
            let right = left0 + room * [0.34, 0.62, 1.0][column] - 2.0;
            for (row, line) in lines.into_iter().enumerate() {
                const SIZE: f64 = 2.6;
                let y = y0 + 10.8 + WELL_BLOCK_ROW_H * row as f64;
                let mut x = left;
                for (label, value) in line {
                    let label = format!("{label}: ");
                    let Some((value, size)) = fit_text(&value, SIZE, right - x - text_w(&label, SIZE, false), 1.6, true) else { break;
                    };
                    ops.push(DrawOp::Text { x, y, size: SIZE, anchor: Anchor::Start, color: "#555555".into(), bold: false, s: label.clone() });
                    x += text_w(&label, SIZE, false);
                    ops.push(DrawOp::Text { x, y, size, anchor: Anchor::Start, color: "#111111".into(), bold: true, s: value.clone() });
                    x += text_w(&value, size, true) + 3.0;
                }
            }
        }
    } else {
        ops.push(DrawOp::Text {
            x: x0,
            y: y0 + 5.0,
            size: 3.2,
            anchor: Anchor::Start,
            color: "#111111".into(),
            bold: true,
            s: format!("{}  \u{2014}  1:{}  (p.{})", header.name, spec.scale, idx + 1),
        });
    }
}

/// The lines of the well block, column by column: each line one or more (label, value) pairs.
/// Only what the well holds: a pair whose value is missing is not a pair, and a line left with
/// no pair is not a line.
fn well_block_lines(header: &WellHeader, spec: &CompositeSpec, page_top: f32, page_bot: f32) -> [Vec<Vec<(String, String)>>; 3] {
    let unit = header.depth_unit;
    let pair = |label: String, value: Option<String>| value.map(|value| (label, value));
    let lines = |lines: Vec<Vec<Option<(String, String)>>>| -> Vec<Vec<(String, String)>> {
        lines.into_iter().map(|line| line.into_iter().flatten().collect::<Vec<_>>()).filter(|line| !line.is_empty()).collect()
    };
    [
        lines(vec![
            vec![pair("Field".into(), header.field.clone())],
            vec![pair("Company".into(), header.company.clone())],
            vec![pair("Project".into(), header.project.clone())],
        ]),
        lines(vec![
            vec![pair(format!("KB elevation ({unit})"), header.kb.map(|v| format!("{v:.1}")))],
            vec![pair(format!("Total depth ({unit})"), header.td.map(|v| format!("{v:.1}")))],
            vec![pair("Author".into(), header.author.clone())],
        ]),
        lines(vec![
            vec![pair("X / Y (m)".into(), header.x.zip(header.y).map(|(x, y)| format!("{x:.0} / {y:.0}"))), pair("Zone".into(), header.zone.clone())],
            vec![pair("Scale".into(), Some(format!("1:{}", spec.scale))), pair(format!("Interval ({unit})"), Some(format!("{page_top:.1}\u{2013}{page_bot:.1}")))],
            vec![pair("Layout".into(), Some(spec.layout.name.clone()))],
        ]),
    ]
}

/// Pitch of the lines of the well block.
const WELL_BLOCK_ROW_H: f64 = 3.8;

/// The height of the well block: `HEADER_H_FIRST` for two lines, and one pitch more for each
/// line the fullest column holds past two. Which lines there are does not depend on the page's
/// interval, so the page arithmetic asks with none.
fn well_block_h(header: &WellHeader, spec: &CompositeSpec) -> f64 {
    let rows = well_block_lines(header, spec, 0.0, 0.0).iter().map(Vec::len).max().unwrap_or(0);
    HEADER_H_FIRST + WELL_BLOCK_ROW_H * rows.saturating_sub(2) as f64
}

/// Well-diagram track (Track kind = well_diagram): schematic casing/tubing strings with shoe
/// markers + perforation ticks, from COMPLETION (value_num = OD in inches) and PERFORATION aux.
#[allow(clippy::too_many_arguments)]
fn draw_well_diagram(
    ops: &mut Vec<DrawOp>,
    casing: &[crate::db::AuxRow],
    perfs: &[crate::db::AuxRow],
    tx0: f64,
    tx1: f64,
    page_top: f32,
    page_bot: f32,
    y_of: &impl Fn(f32) -> f64,
) {
    let cx = (tx0 + tx1) / 2.0;
    let span = tx1 - tx0;
    let max_half = span * 0.36;
    let max_od = casing.iter().filter_map(|c| c.value_num).fold(1.0_f32, f32::max).max(1.0);

    for c in casing {
        let top_d = c.depth_top;
        let base_d = c.depth_base.unwrap_or(page_bot);
        if base_d < page_top || top_d > page_bot {
            continue;
        }
        let od = c.value_num.unwrap_or(max_od);
        let half = ((od / max_od) as f64 * max_half).max(0.8);
        let yt = y_of(top_d.clamp(page_top, page_bot));
        let yb = y_of(base_d.clamp(page_top, page_bot));
        for sx in [cx - half, cx + half] {
            ops.push(DrawOp::Line { x1: sx, y1: yt, x2: sx, y2: yb, stroke: "#5a5a5a".into(), sw: 0.4 });
        }
        // Shoe markers (small filled squares) at the casing base.
        if c.depth_base.is_some() && base_d >= page_top && base_d <= page_bot {
            for sx in [cx - half, cx + half] {
                ops.push(DrawOp::Rect {
                    x: sx - 0.6,
                    y: yb - 1.2,
                    w: 1.2,
                    h: 1.2,
                    fill: Some("#333333".into()),
                    stroke: None,
                    sw: 0.0,
                });
            }
        }
        // OD label at the top of the string (only when its top is on this page).
        if top_d >= page_top && top_d <= page_bot {
            let label = c
                .value_text
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| c.value_num.map(|od| format!("{od}\"")).unwrap_or_else(|| c.item.clone()));
            ops.push(DrawOp::Text {
                x: cx,
                y: yt - 0.8,
                size: 2.2,
                anchor: Anchor::Middle,
                color: "#333333".into(),
                bold: false,
                s: label,
            });
        }
    }

    // Perforations: red ticks radiating from the well centre over each perf interval.
    let tick_half = (span * 0.28).min(max_half);
    for p in perfs {
        let d_top = p.depth_top;
        let d_bot = p.depth_base.unwrap_or(p.depth_top);
        if d_top > page_bot || d_bot < page_top {
            continue;
        }
        let ylo = y_of(d_top.min(d_bot).clamp(page_top, page_bot));
        let yhi = y_of(d_top.max(d_bot).clamp(page_top, page_bot));
        let mut yy = ylo;
        loop {
            ops.push(DrawOp::Line {
                x1: cx - tick_half,
                y1: yy,
                x2: cx - tick_half * 0.4,
                y2: yy,
                stroke: "#c0392b".into(),
                sw: 0.4,
            });
            ops.push(DrawOp::Line {
                x1: cx + tick_half * 0.4,
                y1: yy,
                x2: cx + tick_half,
                y2: yy,
                stroke: "#c0392b".into(),
                sw: 0.4,
            });
            yy += 1.5;
            if yy > yhi {
                break;
            }
        }
    }
}

fn draw_vgrid(ops: &mut Vec<DrawOp>, track: &crate::layout::Track, tx0: f64, tx1: f64, top: f64, bot: f64) {
    match track.scale_type {
        ScaleType::Linear => {
            for k in 1..4 {
                let x = tx0 + (tx1 - tx0) * k as f64 / 4.0;
                ops.push(DrawOp::Line { x1: x, y1: top, x2: x, y2: bot, stroke: "#ececec".into(), sw: 0.15 });
            }
        }
        ScaleType::Log => {
            if let Some(cs) = track.curves.first() {
                let (mut lo, mut hi) = (cs.min.min(cs.max), cs.min.max(cs.max));
                if lo <= 0.0 {
                    lo = 0.01;
                }
                if hi <= lo {
                    hi = lo * 10.0;
                }
                // A scale end that is not a number has no decades to draw, and an infinite one
                // would be drawn for ever.
                if !lo.is_finite() || !hi.is_finite() {
                    return;
                }
                let (llo, lhi) = ((lo as f64).ln(), (hi as f64).ln());
                let mut dec = lo.log10().floor();
                loop {
                    let val = 10f64.powf(dec as f64);
                    if val > hi as f64 * 1.0001 {
                        break;
                    }
                    if val >= lo as f64 * 0.9999 {
                        let frac = (val.ln() - llo) / (lhi - llo);
                        let x = tx0 + (tx1 - tx0) * frac;
                        ops.push(DrawOp::Line { x1: x, y1: top, x2: x, y2: bot, stroke: "#e2e2e2".into(), sw: 0.2 });
                    }
                    dec += 1.0;
                }
            }
        }
    }
}

/// Where the segment between two samples meets a page boundary.
///
/// AUDIT-2026-08-20 finding 41. A sample outside the page used to END the run, so an interval
/// whose two endpoints straddle a page break satisfied NEITHER page's test and was drawn by
/// neither — a hairline at ordinary sampling, and a white stripe a whole sample interval wide on
/// a blocked curve. The run now reaches the boundary from both sides, so consecutive pages meet.
///
/// Interpolated in DRAWN space (x), never in value space: the renderer joins two mapped points
/// with a straight line, so on a LOG axis a value-space interpolation would land somewhere the
/// unclipped line never passed through. Clipping must be invisible — the pixels inside the page
/// have to be the ones the unclipped line would have put there.
///
/// A `step` curve is not interpolated at all; its caller passes the held value, because a step
/// curve has no slope to cut. That is the same statement `hold_to` already makes on the way out.
fn segment_boundary(
    (d_a, x_a): (f32, f64),
    (d_b, x_b): (f32, f64),
    boundary: f32,
    y_of: &dyn Fn(f32) -> f64,
) -> Option<(f64, f64)> {
    let span = d_b - d_a;
    if !span.is_finite() || span == 0.0 {
        return None;
    }
    let t = ((boundary - d_a) / span) as f64;
    if !(0.0..=1.0).contains(&t) {
        return None;
    }
    Some((x_a + t * (x_b - x_a), y_of(boundary)))
}

/// The curve's on-page runs, each already carried to the page boundary at both ends.
///
/// AUDIT-2026-08-20 finding 41. One producer for both the shaded polygon and the line, which
/// differ in what they DO with a run and never in where the runs are — two copies of this would
/// be two chances for the fill and the stroke it outlines to disagree about a page break.
#[allow(clippy::too_many_arguments)]
fn page_clipped_runs(
    vals: &[f32],
    depth: &[f32],
    x_at: &dyn Fn(f32) -> Option<f64>,
    step: bool,
    page_top: f32,
    page_bot: f32,
    y_of: &dyn Fn(f32) -> f64,
) -> Vec<Vec<(f64, f64)>> {
    let hold_to = |i: usize| -> Option<f64> {
        let d = *depth.get(i + 1)?;
        Some(y_of(d.clamp(page_top, page_bot)))
    };
    let mut out: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut run: Vec<(f64, f64)> = Vec::new();
    // The last sample that HAD a position, on the page or off it — the off-page one is what a
    // boundary point is interpolated from, so it cannot simply be skipped.
    let mut prev: Option<(f32, f64)> = None;
    for (i, &v) in vals.iter().enumerate() {
        let d = depth[i];
        let here = x_at(v);
        let on_page = d >= page_top && d <= page_bot;
        match (here, on_page) {
            (Some(x), true) => {
                // Entering: begin at the boundary the previous sample lies beyond.
                if run.is_empty() {
                    if let Some((pd, px)) = prev {
                        if pd < page_top || pd > page_bot {
                            let edge = if pd < page_top { page_top } else { page_bot };
                            // A step curve holds the PREVIOUS value down to here, so its boundary
                            // point is that value; interpolating would invent a slope the display
                            // does not have.
                            let point = if step {
                                Some((px, y_of(edge)))
                            } else {
                                segment_boundary((pd, px), (d, x), edge, y_of)
                            };
                            if let Some(point) = point {
                                run.push(point);
                            }
                        }
                    }
                }
                run.push((x, y_of(d)));
                if step {
                    if let Some(y) = hold_to(i) {
                        run.push((x, y));
                    }
                }
            }
            (Some(x), false) => {
                // Leaving: finish at the boundary before the run ends. A step curve already
                // reaches it through `hold_to`, which clamps, so only the sloped case adds one.
                if !run.is_empty() && !step {
                    if let Some((pd, px)) = prev {
                        if pd >= page_top && pd <= page_bot {
                            let edge = if d < page_top { page_top } else { page_bot };
                            if let Some(point) = segment_boundary((pd, px), (d, x), edge, y_of) {
                                run.push(point);
                            }
                        }
                    }
                }
                if run.len() >= 2 {
                    out.push(std::mem::take(&mut run));
                }
                run.clear();
            }
            (None, _) => {
                if run.len() >= 2 {
                    out.push(std::mem::take(&mut run));
                }
                run.clear();
            }
        }
        prev = here.map(|x| (d, x));
    }
    if run.len() >= 2 {
        out.push(run);
    }
    out
}

/// The standard curve line on paper, in millimetres. A curve's own `line_width` multiplies it.
const CURVE_LINE_MM: f64 = 0.35;

#[allow(clippy::too_many_arguments)]
fn draw_curve(
    ops: &mut Vec<DrawOp>,
    cs: &crate::layout::CurveStyle,
    scale: ScaleType,
    vals: &[f32],
    depth: &[f32],
    xover: Option<(&[f32], &[f32], f32, f32, ScaleType)>,
    tx0: f64,
    tx1: f64,
    page_top: f32,
    page_bot: f32,
    y_of: &dyn Fn(f32) -> f64,
) {
    let tw = tx1 - tx0;
    let x_at = |v: f32| value_frac(v, cs.min, cs.max, scale).map(|f| tx0 + f.clamp(0.0, 1.0) * tw);
    // "step" holds each sample's value down to the next sample's depth, so a run gains a
    // second point at the same x — the blocky display. Kept in sync with the viewer's
    // LogCanvasRenderer, which builds the identical corner.
    let step = cs.draw_style.as_deref() == Some("step");

    match cs.fill.as_deref() {
        // Discrete class blocks: full-track-width colored rectangles per contiguous
        // same-class run — the print equivalent of the viewer's facies track.
        Some("blocks") => {
            let colour = |class: i64| Some(facies_color(class).to_string());
            draw_class_blocks(ops, cs, &colour, vals, depth, tx0, tx1, page_top, page_bot, y_of);
            return;
        }
        // A yes/no curve: one colour wherever it is not zero. Same runs as the facies blocks,
        // so a flag and a facies track cut their intervals by one rule.
        Some("flag") => {
            let colour = |class: i64| flag_color(cs, class);
            draw_class_blocks(ops, cs, &colour, vals, depth, tx0, tx1, page_top, page_bot, y_of);
            return;
        }
        // Crossover shading against another curve in the same track.
        Some("curve") => {
            if let Some(reference) = xover {
                draw_crossover(
                    ops, cs, scale, vals, depth, reference, tx0, tx1, page_top, page_bot, y_of,
                );
            }
        }
        // Edge fill: closed polygon between the curve run and the chosen track edge. Matched
        // explicitly so a style saved with fill = "none" (what the properties dialog writes
        // when you pick None) prints unshaded, exactly as the viewer draws it.
        Some(side @ ("left" | "right")) => {
            let edge_x = if side == "right" { tx1 } else { tx0 };
            let fill_color = cs.fill_color.clone().unwrap_or_else(|| cs.color.clone());
            let opacity = cs.fill_opacity.unwrap_or(EDGE_FILL_OPACITY) as f64;
            for run in page_clipped_runs(vals, depth, &x_at, step, page_top, page_bot, y_of) {
                let mut pts = Vec::with_capacity(run.len() + 2);
                pts.push((edge_x, run[0].1));
                pts.extend_from_slice(&run);
                pts.push((edge_x, run.last().unwrap().1));
                push_shading(ops, pts, fill_color.clone(), opacity, cs.pattern());
            }
        }
        _ => {}
    }

    // Curve line: contiguous runs, breaking at NaN and carried to the page edge at a page break.
    // Rounded to a tenth of a micron so the file reads 1.05, not 1.0499999999999998; the
    // standard line stays exactly the number it always was.
    let (sw, dash) = line_stroke(cs);
    for run in page_clipped_runs(vals, depth, &x_at, step, page_top, page_bot, y_of) {
        ops.push(DrawOp::Poly { pts: run, stroke: cs.color.clone(), sw, dash });
    }
}

/// The thickness of a curve's line in millimetres and its dash, drawn and gap. Stated once: the
/// track draws the line with it and the track header draws the line's mark with it.
fn line_stroke(cs: &crate::layout::CurveStyle) -> (f64, Option<(f64, f64)>) {
    let sw = (CURVE_LINE_MM * cs.line_width_factor() * 1e4).round() / 1e4;
    (sw, cs.dash_px().map(|(on, off)| (on * crate::layout::MM_PER_CSS_PX, off * crate::layout::MM_PER_CSS_PX)))
}

/// `fill = "curve"`: shading between this curve and a reference curve in the same track —
/// the neutron-density separation display. Each sample interval contributes one quad
/// between the two curves; where the pair actually crosses INSIDE an interval the quad is
/// split at the crossing point, so the two colours meet on the crossover instead of one
/// bleeding a whole sample past it. A NaN on either curve simply leaves that interval
/// unshaded — a crossover is never inferred across a gap.
#[allow(clippy::too_many_arguments)]
fn draw_crossover(
    ops: &mut Vec<DrawOp>,
    cs: &crate::layout::CurveStyle,
    scale: ScaleType,
    vals: &[f32],
    depth: &[f32],
    reference: (&[f32], &[f32], f32, f32, ScaleType),
    tx0: f64,
    tx1: f64,
    page_top: f32,
    page_bot: f32,
    y_of: &dyn Fn(f32) -> f64,
) {
    // The reference is placed on ITS OWN min, max and axis, exactly as its own line is drawn.
    let (rvals, rdepth, rmin, rmax, rscale) = reference;
    let tw = tx1 - tx0;
    let x_a = |v: f32| value_frac(v, cs.min, cs.max, scale).map(|f| tx0 + f.clamp(0.0, 1.0) * tw);
    let x_b = |v: f32| value_frac(v, rmin, rmax, rscale).map(|f| tx0 + f.clamp(0.0, 1.0) * tw);
    let left = cs.fill_color.clone().unwrap_or_else(|| cs.color.clone());
    let right = cs.fill_color2.clone().unwrap_or_else(|| left.clone());
    let opacity = cs.fill_opacity.unwrap_or(CROSSOVER_FILL_OPACITY) as f64;
    let step = cs.draw_style.as_deref() == Some("step");

    // The hatch is ONE shape for each unbroken stretch of the shading - this curve's side going
    // down, the reference's side coming back - and not one per sample interval: a column of
    // thirteen minerals would otherwise carry its shapes twice. Where the two curves cross, the
    // shape crosses itself and both halves are still painted, because the fill rule of both
    // files counts a crossing either way. A gap ends a stretch, as it ends the shading.
    let pattern = cs.pattern();
    let mut hatch_a: Vec<(f64, f64)> = Vec::new();
    let mut hatch_b: Vec<(f64, f64)> = Vec::new();
    let mut hatch_last: Option<usize> = None;
    let flush_hatch = |ops: &mut Vec<DrawOp>, a: &mut Vec<(f64, f64)>, b: &mut Vec<(f64, f64)>| {
        if let (Some(pattern), true) = (pattern, a.len() >= 2) {
            let mut pts = std::mem::take(a);
            pts.extend(b.drain(..).rev());
            ops.push(DrawOp::Hatch { pts, pattern: pattern.name });
        }
        a.clear();
        b.clear();
    };

    let aligned_reference = interpolate_display_series(rdepth, rvals, depth);
    let n = vals.len().min(depth.len()).min(aligned_reference.len());
    for i in 0..n.saturating_sub(1) {
        let (d0, d1) = (depth[i], depth[i + 1]);
        // AUDIT-2026-08-20 finding 41: CLIP the interval to the page rather than drop it. An
        // interval straddling a page break failed both pages' tests and was shaded by neither,
        // leaving an unshaded stripe a whole sample interval wide across the separation — the
        // one place a reader is most likely to read white as "no crossover here".
        if d1 < page_top || d0 > page_bot || !(d1 > d0) {
            continue;
        }
        let (c0, c1) = (d0.max(page_top), d1.min(page_bot));
        let (Some(a_top), Some(b_top)) = (x_a(vals[i]), x_b(aligned_reference[i])) else { continue;
        };
        // A stepped curve holds its value across the interval, so both edges stay vertical
        // and the pair can never cross inside one interval.
        let (a_bot, b_bot) = if step {
            (a_top, b_top)
        } else {
            let (Some(a1), Some(b1)) = (x_a(vals[i + 1]), x_b(aligned_reference[i + 1])) else { continue;
            };
            (a1, b1)
        };
        // Interpolated in DRAWN space, like the curve line's own boundary point: a straight edge
        // between two mapped positions is what the renderer draws, so cutting it anywhere else
        // would move the shading off the separation it describes. A step curve is unaffected —
        // both ends carry the same x, so every cut lands on the same vertical.
        let span = (d1 - d0) as f64;
        let at = |t: f64, u: f64, v: f64| u + (v - u) * t;
        let (t0, t1) = (((c0 - d0) as f64) / span, ((c1 - d0) as f64) / span);
        let (a0, b0) = (at(t0, a_top, a_bot), at(t0, b_top, b_bot));
        let (a1, b1) = (at(t1, a_top, a_bot), at(t1, b_top, b_bot));
        let (y0, y1) = (y_of(c0), y_of(c1));
        if pattern.is_some() {
            if i == 0 || hatch_last != Some(i - 1) {
                flush_hatch(ops, &mut hatch_a, &mut hatch_b);
            }
            hatch_a.extend([(a0, y0), (a1, y1)]);
            hatch_b.extend([(b0, y0), (b1, y1)]);
            hatch_last = Some(i);
        }
        let (s0, s1) = (a0 - b0, a1 - b1);
        let side = |s: f64| if s < 0.0 { left.clone() } else { right.clone() };
        if (s0 < 0.0) != (s1 < 0.0) && s0 != s1 {
            let t = s0 / (s0 - s1);
            let (ym, xm) = (y0 + (y1 - y0) * t, a0 + (a1 - a0) * t);
            ops.push(DrawOp::Fill {
                pts: vec![(a0, y0), (b0, y0), (xm, ym)],
                fill: side(s0),
                opacity,
            });
            ops.push(DrawOp::Fill {
                pts: vec![(xm, ym), (b1, y1), (a1, y1)],
                fill: side(s1),
                opacity,
            });
        } else {
            ops.push(DrawOp::Fill {
                pts: vec![(a0, y0), (b0, y0), (b1, y1), (a1, y1)],
                fill: side(s0),
                opacity,
            });
        }
    }
    flush_hatch(ops, &mut hatch_a, &mut hatch_b);
}

/// The colours one ramp is cut into. A shading coloured by a curve takes one of these per
/// sample interval - the same number on screen (`PALETTE_STEPS` in `plotCanvas.ts`), where each
/// colour is one draw, so the two renderers paint a value the same colour and not merely a
/// similar one.
pub(crate) const PALETTE_STEPS: usize = 32;

/// Viridis, dark to light. The same anchors as `VIRIDIS` in `plotCanvas.ts`.
const PALETTE_VIRIDIS: [[u8; 3]; 10] = [
    [68, 1, 84], [72, 40, 120], [62, 74, 137], [49, 104, 142], [38, 130, 142],
    [31, 158, 137], [53, 183, 121], [109, 205, 89], [180, 222, 44], [253, 231, 37],
];

/// Pale sand to dark shale. Lightness falls by an even step from one anchor to the next
/// (OKLab L 0.956 down to 0.305), which is what lets more read as more. The same anchors as
/// `EARTH` in `plotCanvas.ts`.
const PALETTE_EARTH: [[u8; 3]; 8] = [
    [251, 241, 199], [240, 217, 137], [223, 184, 90], [201, 146, 67],
    [169, 111, 56], [132, 83, 47], [95, 60, 39], [61, 42, 32],
];

/// Which of the `PALETTE_STEPS` colours a position along the colouring curve's scale takes.
/// A position past either end takes the end colour: a colour is not a place, and a colour bar
/// ends in its last colour. Mirrored by `paletteBin` in `plotCanvas.ts`.
pub(crate) fn palette_bin(t: f64) -> usize {
    ((t.clamp(0.0, 1.0) * PALETTE_STEPS as f64) as usize).min(PALETTE_STEPS - 1)
}

/// The colour of one step of a named ramp, read at the middle of the step. An unknown or
/// missing name is viridis. Mirrored by `paletteHex` in `plotCanvas.ts`, and the two are pinned
/// to the same colours.
pub(crate) fn palette_hex(name: Option<&str>, bin: usize) -> String {
    let anchors: &[[u8; 3]] = if name == Some("earth") { &PALETTE_EARTH } else { &PALETTE_VIRIDIS };
    let t = (bin.min(PALETTE_STEPS - 1) as f64 + 0.5) / PALETTE_STEPS as f64;
    let f = t * (anchors.len() - 1) as f64;
    let i = (f.floor() as usize).min(anchors.len() - 2);
    let u = f - i as f64;
    let channel = |k: usize| (anchors[i][k] as f64 + (anchors[i + 1][k] as f64 - anchors[i][k] as f64) * u).round() as u8;
    format!("#{:02x}{:02x}{:02x}", channel(0), channel(1), channel(2))
}

/// A series read at another series' depths, for COLOURING a shading. Unlike
/// `interpolate_display_series`, a depth that is exactly one of the series' own samples gives
/// that sample's value and nothing else: the shared reader answers such a depth from the pair
/// of samples ABOVE it, so a sample just below a gap read as missing and the first interval
/// after every gap went unshaded. Between two samples the value is the straight line, never
/// across a missing one and never past either end. Mirrored by `sampleAtDepths` in
/// `stackLayers.ts`.
fn sample_at_depths(by_depth: &[f32], by_vals: &[f32], depth: &[f32]) -> Vec<f32> {
    let n = by_depth.len().min(by_vals.len());
    let mut j = 0usize;
    depth
        .iter()
        .map(|&at| {
            if j > 0 && by_depth[j - 1] > at {
                j = 0;
            }
            while j < n && by_depth[j] < at {
                j += 1;
            }
            if j >= n {
                return f32::NAN;
            }
            if by_depth[j] == at {
                return by_vals[j];
            }
            if j == 0 {
                return f32::NAN;
            }
            let (v0, v1) = (by_vals[j - 1] as f64, by_vals[j] as f64);
            if v0.is_nan() || v1.is_nan() {
                return f32::NAN;
            }
            (v0 + (v1 - v0) * (at as f64 - by_depth[j - 1] as f64) / (by_depth[j] as f64 - by_depth[j - 1] as f64)) as f32
        })
        .collect()
}

/// The curve of this track that colours `cs`'s shading: its style (for its own min, max and
/// axis) and its samples. A curve's own name is ITSELF - with one curve twice in a track (a
/// second copy on a backup scale) the first of that name is another scale - and of two other
/// curves of one name the one in `cs`'s own set is taken. A name that is not in the track finds
/// nothing, and so does a curve that asks for no colouring.
fn colouring_curve<'a>(
    track: &'a crate::layout::Track,
    cs: &crate::layout::CurveStyle,
    frame_of: &dyn Fn(&crate::layout::CurveStyle) -> Option<&'a equations::TrackCurveFrame>,
) -> Option<(&'a crate::layout::CurveStyle, &'a equations::TrackCurveFrame)> {
    let key = cs.colour_by()?.to_uppercase();
    let set_of = |style: &crate::layout::CurveStyle| style.set_name.as_deref().map(str::trim).filter(|set| !set.is_empty()).map(str::to_string);
    let named: Vec<&crate::layout::CurveStyle> =
        track.curves.iter().filter(|other| other.curve_name.trim().to_uppercase() == key).collect();
    let itself = track.curves.iter().find(|other| std::ptr::eq(*other, cs) && other.curve_name.trim().to_uppercase() == key);
    let style = itself.or_else(|| named.iter().copied().find(|other| set_of(other) == set_of(cs))).or_else(|| named.first().copied())?;
    frame_of(style).map(|frame| (style, frame))
}

/// Opacity of a shading coloured by a curve when its style names none: the colour is the
/// reading, so it is drawn solid enough to be told from its neighbours. Same value on screen
/// (`COLOUR_FILL_OPACITY` in `plotCanvas.ts`).
const COLOUR_FILL_OPACITY: f32 = 0.85;

/// A shading to a track edge whose colour follows a curve's value (`CurveStyle::colour_by`).
/// Each sample interval is shaded in the colour the ramp gives the colouring curve there: the
/// mean of its two ends, or the upper end alone on a stepped curve, read on the colouring
/// curve's OWN min, max and axis. An interval where the colouring curve is missing, or has no
/// place on its axis, is not shaded - missing is never painted. Neighbouring intervals of one
/// colour are one shape, so a page is a few hundred shapes and not a few thousand.
#[allow(clippy::too_many_arguments)]
fn draw_colour_fill(
    ops: &mut Vec<DrawOp>,
    cs: &crate::layout::CurveStyle,
    scale: ScaleType,
    vals: &[f32],
    depth: &[f32],
    by: (&[f32], &[f32], f32, f32, ScaleType),
    tx0: f64,
    tx1: f64,
    page_top: f32,
    page_bot: f32,
    y_of: &dyn Fn(f32) -> f64,
) {
    let (by_vals, by_depth, by_min, by_max, by_scale) = by;
    let tw = tx1 - tx0;
    let x_at = |v: f32| value_frac(v, cs.min, cs.max, scale).map(|f| tx0 + f.clamp(0.0, 1.0) * tw);
    let t_at = |v: f32| value_frac(v, by_min, by_max, by_scale).map(|f| f.clamp(0.0, 1.0));
    let edge_x = if cs.fill.as_deref() == Some("right") { tx1 } else { tx0 };
    let opacity = cs.fill_opacity.unwrap_or(COLOUR_FILL_OPACITY) as f64;
    let step = cs.draw_style.as_deref() == Some("step");
    let colouring = sample_at_depths(by_depth, by_vals, depth);
    let n = vals.len().min(depth.len()).min(colouring.len());

    // The run being built: its colour step, and the curve's side of it from the top down.
    let mut run: Option<(usize, Vec<(f64, f64)>)> = None;
    let close = |ops: &mut Vec<DrawOp>, run: &mut Option<(usize, Vec<(f64, f64)>)>| {
        let Some((bin, side)) = run.take() else { return };
        let mut pts = Vec::with_capacity(side.len() + 2);
        pts.push((edge_x, side[0].1));
        pts.extend_from_slice(&side);
        pts.push((edge_x, side[side.len() - 1].1));
        ops.push(DrawOp::Fill { pts, fill: palette_hex(cs.fill_palette.as_deref(), bin), opacity });
    };
    for i in 0..n.saturating_sub(1) {
        let (d0, d1) = (depth[i], depth[i + 1]);
        let interval = if d1 < page_top || d0 > page_bot || !(d1 > d0) {
            None
        } else {
            x_at(vals[i]).zip(t_at(colouring[i])).and_then(|(a_top, t_top)| {
                if step {
                    Some((a_top, a_top, palette_bin(t_top)))
                } else {
                    let (a_bot, t_bot) = x_at(vals[i + 1]).zip(t_at(colouring[i + 1]))?;
                    Some((a_top, a_bot, palette_bin((t_top + t_bot) / 2.0)))
                }
            })
        };
        let Some((a_top, a_bot, bin)) = interval else {
            close(ops, &mut run);
            continue;
        };
        // Cut at the page's edges in DRAWN space, as the curve's own line is.
        let (c0, c1) = (d0.max(page_top), d1.min(page_bot));
        let span = (d1 - d0) as f64;
        let at = |d: f32| a_top + (a_bot - a_top) * ((d - d0) as f64 / span);
        let (near, far) = ((at(c0), y_of(c0)), (at(c1), y_of(c1)));
        let carries_on = matches!(&run, Some((held, side)) if *held == bin && side.last().is_some_and(|last| last.1 == near.1));
        if !carries_on {
            close(ops, &mut run);
            run = Some((bin, vec![near]));
        }
        if let Some((_, side)) = run.as_mut() {
            // A stepped curve jumps sideways between intervals: the corner is part of the shape.
            if side.last().is_some_and(|last| last.0 != near.0) {
                side.push(near);
            }
            side.push(far);
        }
    }
    close(ops, &mut run);
}

/// Opacity of a stack layer when its style names none: a volume column is read as solid
/// colour, unlike an edge fill that has to let the grid show through. Same value on screen
/// (`STACK_OPACITY` in `stackLayers.ts`).
const STACK_OPACITY: f32 = 0.85;

/// Where one layer of a stack sits: `lower` is the running total of the layers below it,
/// `upper` is that plus the layer itself, both on the layer's OWN depths. A layer below that
/// is missing at a depth adds nothing there, so the layers above carry on from the last total
/// instead of the whole column vanishing in every zone whose model lacks one mineral. The
/// layer's own missing sample stays missing - it draws nothing there. Mirrored by
/// `stackLayerBounds` in `stackLayers.ts`; the two are pinned to the same numbers.
pub(crate) fn stack_layer_bounds(below: &[(&[f32], &[f32])], depth: &[f32], vals: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let n = depth.len().min(vals.len());
    let mut lower = vec![0.0f32; n];
    for (below_depth, below_value) in below {
        let aligned = interpolate_display_series(below_depth, below_value, &depth[..n]);
        for (total, value) in lower.iter_mut().zip(aligned) {
            if value.is_finite() {
                *total += value;
            }
        }
    }
    let upper = (0..n).map(|i| if vals[i].is_finite() { lower[i] + vals[i] } else { f32::NAN }).collect();
    (lower, upper)
}

/// `fill = "stack"`: draws one layer between the running total below it and its own. It is the
/// crossover shading with the layer's line as one side and the total below as the other, in one
/// colour, so page clipping and the step display are the code that already draws a separation.
#[allow(clippy::too_many_arguments)]
fn draw_stack_layer(
    ops: &mut Vec<DrawOp>,
    cs: &crate::layout::CurveStyle,
    stack_scale: (f32, f32),
    scale: ScaleType,
    below: &[(&[f32], &[f32])],
    depth: &[f32],
    vals: &[f32],
    tx0: f64,
    tx1: f64,
    page_top: f32,
    page_bot: f32,
    y_of: &dyn Fn(f32) -> f64,
) {
    let (lower, upper) = stack_layer_bounds(below, depth, vals);
    let mut layer = cs.clone();
    layer.min = stack_scale.0;
    layer.max = stack_scale.1;
    layer.fill = Some("curve".into());
    layer.fill_color2 = None;
    layer.fill_opacity = Some(cs.fill_opacity.unwrap_or(STACK_OPACITY));
    let reference = (lower.as_slice(), &depth[..lower.len()], stack_scale.0, stack_scale.1, scale);
    draw_curve(ops, &layer, scale, &upper, &depth[..upper.len()], Some(reference), tx0, tx1, page_top, page_bot, y_of);
}

/// One piece of a depth-scale reference inside a depth window: two neighbouring samples that are
/// both present, cut at the window's edges.
struct ScalePiece {
    d0: f64,
    v0: f64,
    d1: f64,
    v1: f64,
    /// The two samples hold one value. Read off the samples themselves, before any cut, so a
    /// sliver left by a window edge is never mistaken for a level stretch.
    flat: bool,
    /// This piece is the first of a run - nothing arrives at its near end - and the window's
    /// top did not cut it, so its near end is the first sample the reference has there. (A
    /// sample exactly on the window's top needs no case of its own: the piece above ends there,
    /// is kept as a sliver, and marks it if it climbs or falls to it and not if it held it.)
    starts: bool,
    /// The window's top cut this piece, so its near end is a point INSIDE the piece.
    cut: bool,
}

/// The pieces of a depth-scale reference that lie inside a depth window, edges included. A
/// piece needs two neighbouring samples that are both present, so nothing here crosses a gap
/// and nothing reaches past the first or last sample.
fn depth_scale_pieces(depth: &[f32], value: &[f32], top: f64, bottom: f64) -> Vec<ScalePiece> {
    let n = depth.len().min(value.len());
    let whole = |i: usize| {
        i + 1 < n
            && depth[i].is_finite()
            && depth[i + 1].is_finite()
            && value[i].is_finite()
            && value[i + 1].is_finite()
            && depth[i + 1] > depth[i]
    };
    let mut pieces = Vec::new();
    for i in 0..n.saturating_sub(1) {
        if !whole(i) {
            continue;
        }
        let (mut d0, mut d1) = (depth[i] as f64, depth[i + 1] as f64);
        let (mut v0, mut v1) = (value[i] as f64, value[i + 1] as f64);
        if d1 < top || d0 > bottom {
            continue;
        }
        let slope = (v1 - v0) / (d1 - d0);
        let flat = v1 == v0;
        let cut = d0 < top;
        let starts = !cut && (i == 0 || !whole(i - 1));
        if cut {
            v0 += slope * (top - d0);
            d0 = top;
        }
        if d1 > bottom {
            v1 -= slope * (d1 - bottom);
            d1 = bottom;
        }
        pieces.push(ScalePiece { d0, v0, d1, v1, flat, starts, cut });
    }
    pieces
}

/// What a depth-scale reference covers inside a depth window: its smallest and largest value,
/// and the first and last depth it has a value at - `(lo, hi, first, last)`. `None` where the
/// window holds none of it. The step is taken over `first..last`, not over the whole window, so
/// a reference that fills a tenth of the page is not marked ten times too finely. Mirrored by
/// `depthScaleSpan` in `depthScale.ts`.
pub(crate) fn depth_scale_span(depth: &[f32], value: &[f32], top: f64, bottom: f64) -> Option<(f64, f64, f64, f64)> {
    let pieces = depth_scale_pieces(depth, value, top, bottom);
    let (first, last) = (pieces.first()?.d0, pieces.last()?.d1);
    let mut span = (f64::INFINITY, f64::NEG_INFINITY);
    for piece in &pieces {
        span = (span.0.min(piece.v0).min(piece.v1), span.1.max(piece.v0).max(piece.v1));
    }
    Some((span.0, span.1, first, last))
}

/// Most marks one depth scale may have. A reference that needs more is not a depth - a curve
/// that goes up and down with the rock crosses every round value again and again - and the
/// caller says so instead of drawing the part that fitted.
pub(crate) const DEPTH_SCALE_MAX_TICKS: usize = 2000;

/// Where a depth scale puts its marks: `(measured depth, value)` for every multiple of `step`
/// the reference takes inside the window, in depth order - or `None` when there would be more
/// than `DEPTH_SCALE_MAX_TICKS`. Each mark sits where the reference REACHES that value, by a
/// straight line between two neighbouring samples. The rules, each pinned by
/// `a_depth_scale_marks_the_depth_where_the_reference_reaches_each_round_value`:
/// a mark is never placed across a gap or past the reference's first or last sample; a value
/// the reference reaches more than once (a well that turns upward) is marked every time; a
/// value that falls exactly on a sample is marked once; a value the reference HOLDS over
/// several samples is marked where it first gets there, never where it leaves and never where
/// a window happens to open inside the hold. The number of marks in a piece is counted before
/// any is made, so a value too large to step through (an undeclared 1e30 null) ends the work
/// instead of never ending it. Mirrored by `depthScaleTicks` in `depthScale.ts`, and the two
/// are pinned to the same numbers.
pub(crate) fn depth_scale_ticks(depth: &[f32], value: &[f32], top: f64, bottom: f64, step: f64) -> Option<Vec<(f64, f64)>> {
    let mut ticks: Vec<(f64, f64)> = Vec::new();
    if !(step.is_finite() && step > 0.0) {
        return Some(ticks);
    }
    let tol = step * 1e-9;
    for piece in depth_scale_pieces(depth, value, top, bottom) {
        let ScalePiece { d0, v0, d1, v1, flat, starts, cut } = piece;
        let (lo, hi) = (v0.min(v1), v0.max(v1));
        let first = ((lo - tol) / step).ceil();
        let count = ((hi + tol) / step).floor() - first + 1.0;
        if !(count >= 1.0) {
            continue;
        }
        if count > DEPTH_SCALE_MAX_TICKS as f64 {
            return None;
        }
        for j in 0..count as usize {
            let u = (first + j as f64) * step;
            if flat || (u - v0).abs() <= tol {
                // The near end. The piece that arrived here has marked it already, and a level
                // piece only holds a value. It is marked here only when the reference gets to
                // it at this very sample, or the window's top cut a sloping piece on the value.
                if starts || (cut && !flat) {
                    ticks.push((d0, u));
                }
            } else {
                ticks.push(((d0 + (u - v0) / (v1 - v0) * (d1 - d0)).clamp(d0, d1), u));
            }
        }
        if ticks.len() > DEPTH_SCALE_MAX_TICKS {
            return None;
        }
    }
    ticks.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    // A sample on the window's top is handed over by the sliver above it and, where a run
    // starts there, by the piece below; two samples at one depth do the same.
    ticks.dedup();
    Some(ticks)
}

/// The step between labelled marks of a depth scale: round, and wide enough that two labels
/// are at least `gap` apart on a scale `length` long (both in the same unit - millimetres in
/// print, pixels on screen). Mirrored by `depthScaleStep` in `depthScale.ts`.
pub(crate) fn depth_scale_step(span: f64, length: f64, gap: f64) -> f64 {
    if !(span.is_finite() && span > 0.0 && length > 0.0) {
        return 1.0;
    }
    nice_step(span * gap / length)
}

/// A depth-scale label: whole numbers for a step of one or more, and as many decimals as the
/// step needs below that.
fn depth_scale_label(value: f64, step: f64) -> String {
    let decimals = if step >= 1.0 { 0 } else { (-step.log10().floor()) as usize };
    // A mark at zero is "0", never "-0".
    let value = if value.abs() < step * 1e-6 { 0.0 } else { value };
    format!("{value:.decimals$}")
}

/// `kind = "depth"`: a depth scale among the tracks. Marks at round values of the reference,
/// short ones between; a label on each labelled mark unless it would sit on the one before.
/// A named reference with nothing to read prints "no" and its name, never measured depth under
/// another title; one that is not a depth at all prints that it has too many marks.
#[allow(clippy::too_many_arguments)]
fn draw_depth_scale(
    ops: &mut Vec<DrawOp>,
    track: &crate::layout::Track,
    reference: Option<(&[f32], &[f32])>,
    tx0: f64,
    tx1: f64,
    grid_top: f64,
    grid_bot: f64,
    page_top: f32,
    page_bot: f32,
    y_of: &dyn Fn(f32) -> f64,
) {
    // The measured-depth grid of the page runs behind every track; on a scale that counts in
    // something else those lines would read as its own marks, so the column is cleared first.
    ops.push(DrawOp::Rect {
        x: tx0,
        y: grid_top,
        w: tx1 - tx0,
        h: grid_bot - grid_top,
        fill: Some("#ffffff".into()),
        stroke: Some("#333333".into()),
        sw: 0.2,
    });
    // A note in place of the marks, sized down to stay inside a narrow column.
    let note = |ops: &mut Vec<DrawOp>, s: String| {
        if let Some((s, size)) = fit_text(&s, 2.2, tx1 - tx0 - 0.6, 1.2, false) {
            ops.push(DrawOp::Text { x: (tx0 + tx1) / 2.0, y: grid_top + 4.0, size, anchor: Anchor::Middle, color: "#777777".into(), bold: false, s });
        }
    };
    let measured = [page_top, page_bot];
    let (depth, value): (&[f32], &[f32]) = match (track.depth_reference(), reference) {
        (None, _) => (&measured, &measured),
        (Some(_), Some(found)) if found.1.iter().any(|v| v.is_finite()) => found,
        (Some(named), _) => {
            note(ops, format!("no {}", named.curve_name.trim().to_uppercase()));
            return;
        }
    };
    let (top, bottom) = (page_top as f64, page_bot as f64);
    let Some((lo, hi, first, last)) = depth_scale_span(depth, value, top, bottom) else {
        return;
    };
    // The step comes from the length the reference covers, so a part-filled last page is
    // marked as finely as a full one - and a measured-depth scale as the page's own column.
    let major = depth_scale_step(hi - lo, (y_of(last as f32) - y_of(first as f32)).abs(), 22.0);
    let minor = major / 5.0;
    let Some(ticks) = depth_scale_ticks(depth, value, top, bottom, minor) else {
        note(ops, "too many marks".into());
        return;
    };
    // A long mark stops short of the digits: in a narrow column it takes the room the widest
    // label leaves, so the two never run into each other. 0.556 of the size is a digit's width.
    let widest = depth_scale_label(lo, major).chars().count().max(depth_scale_label(hi, major).chars().count());
    let long = (((tx1 - tx0) - widest as f64 * 2.6 * 0.556) / 2.0 - 0.3).clamp(0.4, 1.6);
    let mut last_label_y = f64::NEG_INFINITY;
    for (md, u) in ticks {
        let y = y_of(md as f32);
        let is_major = ((u / major).round() * major - u).abs() < minor * 1e-6;
        let reach = if is_major { long } else { long / 2.0 };
        for (x1, x2) in [(tx0, tx0 + reach), (tx1 - reach, tx1)] {
            ops.push(DrawOp::Line { x1, y1: y, x2, y2: y, stroke: "#333333".into(), sw: if is_major { 0.25 } else { 0.15 } });
        }
        if is_major && (y - last_label_y).abs() >= 3.2 {
            last_label_y = y;
            ops.push(DrawOp::Text {
                x: (tx0 + tx1) / 2.0,
                y: y + 0.9,
                size: 2.6,
                anchor: Anchor::Middle,
                color: "#222222".into(),
                bold: false,
                s: depth_scale_label(u, major),
            });
        }
    }
}

/// Display-only linear interpolation mirrored by `LogCanvasRenderer.makeSampler`. It never
/// writes a re-framed curve: the reference is sampled in memory at the styled curve's native
/// depths, returns missing outside its extent, and does not bridge a missing endpoint.
fn interpolate_display_series(reference_depth: &[f32], reference_value: &[f32], target_depth: &[f32]) -> Vec<f32> {
    let n = reference_depth.len().min(reference_value.len());
    if n < 2 {
        return vec![f32::NAN; target_depth.len()];
    }
    let mut cursor = 0usize;
    target_depth
        .iter()
        .map(|target| {
            if *target < reference_depth[0] || *target > reference_depth[n - 1] {
                return f32::NAN;
            }
            if cursor > n - 2 || reference_depth[cursor] > *target {
                cursor = 0;
            }
            while cursor < n - 2 && reference_depth[cursor + 1] < *target {
                cursor += 1;
            }
            let d0 = reference_depth[cursor];
            let d1 = reference_depth[cursor + 1];
            let v0 = reference_value[cursor];
            let v1 = reference_value[cursor + 1];
            if v0.is_nan() || v1.is_nan() {
                return f32::NAN;
            }
            if d1 == d0 {
                v0
            } else {
                v0 + (v1 - v0) * (*target - d0) / (d1 - d0)
            }
        })
        .collect()
}

/// Gathers one point series' samples for the print path. Core reads the ACTIVE core set's
/// plug property; aux reads one item of one point dataset. An interval sample (depth_base
/// present) is anchored at its middle, where the measurement actually applies. Mirrors
/// `logViewPanel.pointSamples` — keep the two gathering the same rows.
fn point_samples(
    ps: &crate::layout::PointStyle,
    core: &[(String, f32, f32)],
    aux: &[crate::db::AuxRow],
) -> (Vec<f32>, Vec<f32>, Vec<String>) {
    let item = ps.item.trim().to_uppercase();
    let (mut d, mut v, mut t) = (Vec::new(), Vec::new(), Vec::new());
    if ps.source == "core" {
        for (name, depth, value) in core {
            if name.as_str() != item {
                continue;
            }
            d.push(*depth);
            v.push(*value);
            t.push(String::new());
        }
        return (d, v, t);
    }
    let dataset = ps.dataset.as_deref().map(|s| s.trim().to_uppercase());
    for r in aux {
        if dataset.as_deref().is_some_and(|ds| r.dataset.to_uppercase() != ds) {
            continue;
        }
        if r.item.to_uppercase() != item {
            continue;
        }
        d.push(r.depth_base.map_or(r.depth_top, |b| (r.depth_top + b) / 2.0));
        v.push(r.value_num.unwrap_or(f32::NAN));
        t.push(r.value_text.clone().unwrap_or_default());
    }
    (d, v, t)
}

/// One picture as the print path carries it: its registration and its bytes. Deliberately no
/// "can this be printed" flag — that is a question about a FORMAT, and each back-end answers
/// it for itself when it writes (AUDIT-2026-08-20 finding 42).
pub(crate) struct PrintEntry {
    pub(crate) info: crate::db::ImageInfo,
    pub(crate) img: std::sync::Arc<PrintImage>,
}

/// The millimetre box one picture occupies, computed identically here and in the viewer.
struct ImageBox {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    /// True when the box is the requested frame and the picture overfills it (fit = cover);
    /// false when the box has already been fitted to the picture's own aspect ratio.
    cover: bool,
}

/// Places one picture in a track.
///
/// Two placements, and the difference is petrophysical rather than cosmetic. **anchor**
/// centres a fixed-size plate on its sample depth — a thin section is cut from one plug and
/// has no thickness, so stretching it over a guessed interval would invent one. **depth**
/// draws the picture across its own `depth_top..depth_base`, which is what a core photograph
/// of a measured run genuinely occupies; without a base depth it falls back to anchor.
///
/// Aspect ratio is never distorted. `contain` fits the whole picture inside the box (so a
/// deep interval in a narrow track simply leaves white space); `cover` fills the box and
/// crops the overhang. There is deliberately no stretch option — a squashed thin section
/// misstates grain shape, which is the one thing the plate is there to show.
fn image_box(style: &crate::layout::ImageStyle, e: &PrintEntry, tx0: f64, tx1: f64, y_of: &dyn Fn(f32) -> f64) -> ImageBox {
    let track_w = tx1 - tx0;
    let box_w = track_w * style.width_frac() as f64;
    let x = match style.align_kind() {
        "left" => tx0,
        "right" => tx1 - box_w,
        _ => tx0 + (track_w - box_w) / 2.0,
    };
    let aspect = e.img.px_h as f64 / e.img.px_w.max(1) as f64;

    let interval = e.info.depth_base.filter(|b| *b > e.info.depth_top);
    if style.mode_kind() == "depth" {
        if let Some(base) = interval {
            let y0 = y_of(e.info.depth_top);
            let y1 = y_of(base);
            let box_h = (y1 - y0).max(0.3);
            if style.fit_kind() == "cover" {
                return ImageBox { x, y: y0, w: box_w, h: box_h, cover: true };
            }
            if style.fit_kind() == "stretch" {
                // The box IS the picture: `cover: false` makes every back-end draw the image
                // exactly into it. See `ImageStyle::fit` for why this is honest here and nowhere
                // else — a depth strip has no aspect ratio of its own to preserve.
                return ImageBox { x, y: y0, w: box_w, h: box_h, cover: false };
            }
            // contain: shrink the wider dimension until the whole picture fits, centred.
            let (mut w, mut h) = (box_w, box_w * aspect);
            if h > box_h {
                h = box_h;
                w = box_h / aspect.max(1e-6);
            }
            return ImageBox { x: x + (box_w - w) / 2.0, y: y0 + (box_h - h) / 2.0, w, h, cover: false };
        }
    }
    // anchor: the picture's own aspect ratio sets the height, centred on the sample depth.
    let h = box_w * aspect;
    let yc = y_of(e.info.depth_base.map_or(e.info.depth_top, |b| (e.info.depth_top + b) / 2.0));
    ImageBox { x, y: yc - h / 2.0, w: box_w, h, cover: false }
}

/// An `image` track's pictures in print. Mirrors `drawImageTracks` in
/// `src/ui/logViewPanel.ts` — the two must agree, and both take their geometry from
/// [`image_box`].
#[allow(clippy::too_many_arguments)]
fn draw_image_series(
    ops: &mut Vec<DrawOp>,
    style: &crate::layout::ImageStyle,
    entries: &[PrintEntry],
    tx0: f64,
    tx1: f64,
    page_top: f32,
    page_bot: f32,
    y_of: &dyn Fn(f32) -> f64,
) {
    let label = style.label.unwrap_or(true);
    let border = style.border.unwrap_or(true);
    let grid_top = y_of(page_top);
    let grid_bot = y_of(page_bot);
    // Where the previous plate ended, so an overlapping one can be SKIPPED rather than
    // nudged: a thin section moved to make room is a thin section attributed to the wrong
    // sand. Zooming in on screen (or printing at a larger scale) reveals the skipped ones.
    let mut last_bottom = f64::NEG_INFINITY;

    for e in entries {
        let sample_depth = e.info.depth_base.map_or(e.info.depth_top, |b| (e.info.depth_top + b) / 2.0);
        if e.info.depth_top > page_bot || e.info.depth_base.unwrap_or(e.info.depth_top) < page_top {
            continue;
        }
        let mut b = image_box(style, e, tx0, tx1, y_of);
        let true_y = y_of(sample_depth);
        let tick = |ops: &mut Vec<DrawOp>| {
            ops.push(DrawOp::Line {
                x1: tx0,
                y1: true_y,
                x2: tx0 + (tx1 - tx0) * 0.15,
                y2: true_y,
                stroke: "#8a7f70".into(),
                sw: 0.25,
            });
        };
        // DEC-090 (Jauhar, 2026-08-20: "Nudge it, but give caller things, like excel"). A plate
        // is still never CLIPPED - half a photograph across a page break reads as a different
        // picture - but one that does not fit is now slid until it does, and a LEADER is drawn
        // back to a tick at its true depth. That is what earns the nudge: the objection to
        // moving a plate was that a thin section moved to make room is attributed to the wrong
        // sand, and a callout pointing at the depth is exactly the answer to it. Before this the
        // plate was dropped from the page and no later page ever reconsidered it, so roughly a
        // twentieth of a petrography delivery was silently absent from the PDF while the screen
        // showed it in full.
        //
        // The box height is PAPER, not rock - an anchored plate is cut from one plug and has no
        // thickness at all - so sliding it costs nothing a reader can misread once the leader
        // states where the plug is.
        let want_y = b.y;
        // Touching is not overlap: build_core_strips delivers adjacent barrels whose depth
        // boxes share an edge EXACTLY, at every scale, so a floor at last_bottom + 0.4 would
        // slide the middle barrel of every core delivery and hang a leader on it. The 0.4
        // breathing gap applies only to a plate being moved off a genuine collision; one
        // already clear of its neighbour keeps last_bottom itself as its floor, which still
        // stops a page-bottom clamp from pushing it up over the plate before it.
        let floor = if want_y < last_bottom - 0.01 { last_bottom + 0.4 } else { last_bottom };
        let lo = grid_top.max(floor);
        let hi = grid_bot - b.h;
        if b.h > (grid_bot - grid_top) + 0.01 || lo > hi + 0.01 {
            // Taller than a whole page, or this page is already full: there is nothing to slide
            // it into, so the depth tick stands alone exactly as it used to.
            tick(ops);
            continue;
        }
        // max/min, not `clamp`: the guard above tolerates lo past hi by a hundredth of a
        // millimetre, and f64::clamp PANICS on min > max - which a shipped build (panic =
        // "abort") turns into a closed window. Here the page bottom wins by that hair.
        b.y = b.y.max(lo).min(hi);
        if (b.y - want_y).abs() > 0.01 {
            // Moved to fit, so it is a CALLOUT now: the tick stays at the true depth and a leader
            // runs down the margin to the plate's own centre. The centre, not the nearest edge -
            // a page-bottom clamp moves a plate by at most half its height, so it usually still
            // overlaps its own depth and an edge-seeking leader would collapse to nothing in the
            // very case it exists for. What moved is where the picture is CENTRED, and that is
            // what the leader has to restate. Drawn in the margin so it never crosses the plate.
            tick(ops);
            let lx = tx0 + (tx1 - tx0) * 0.15;
            ops.push(DrawOp::Line {
                x1: lx,
                y1: true_y,
                x2: lx,
                y2: b.y + b.h / 2.0,
                stroke: "#8a7f70".into(),
                sw: 0.25,
            });
        }
        last_bottom = b.y + b.h;

        // The plate is DRAWN unconditionally. A back-end that cannot carry this format
        // substitutes the named frame as it writes — see `unembeddable_frame` — so the SVG,
        // which inlines any MIME as a data URI, no longer inherits the PDF's JPEG-only limit.
        ops.push(DrawOp::Image {
            x: b.x,
            y: b.y,
            w: b.w,
            h: b.h,
            img: e.img.clone(),
            cover: b.cover,
        });
        if border {
            ops.push(DrawOp::Rect {
                x: b.x,
                y: b.y,
                w: b.w,
                h: b.h,
                fill: None,
                stroke: Some("#5a5148".into()),
                sw: 0.15,
            });
        }
        // Depth leader: the plate is somewhere in the track, its depth is on the left edge.
        ops.push(DrawOp::Line {
            x1: tx0,
            y1: y_of(sample_depth),
            x2: b.x,
            y2: y_of(sample_depth),
            stroke: "#8a7f70".into(),
            sw: 0.2,
        });
        if label && b.y - 1.0 > grid_top {
            ops.push(DrawOp::Text {
                x: b.x,
                y: b.y - 0.8,
                size: 2.2,
                anchor: Anchor::Start,
                color: "#4a4038".into(),
                bold: false,
                s: e.info.name.clone(),
            });
        }
    }
}

/// Whether a track of this kind draws point series: a point-data track, and a curve track,
/// where they sit over the curves. Mirrored by `trackDrawsPoints` in `plotCanvas.ts`.
fn track_draws_points(kind: crate::layout::TrackKind) -> bool {
    matches!(kind, crate::layout::TrackKind::PointData | crate::layout::TrackKind::Curves)
}

/// How a point series is drawn in a track of this kind. A point-data track gives it the display
/// it asks for. A curve track draws it as POINTS over the curves whatever it asks for: a box or a
/// histogram per depth bin takes the whole track width and would bury the curves, and a text
/// label has no value to place it by. Mirrored by `pointDisplayIn` in `plotCanvas.ts`.
fn point_display_in(kind: crate::layout::TrackKind, display: Option<&str>) -> &str {
    if kind == crate::layout::TrackKind::PointData {
        display.unwrap_or("points")
    } else {
        "points"
    }
}

/// Every point series of one track, each in the display its track gives it.
#[allow(clippy::too_many_arguments)]
fn draw_track_points(
    ops: &mut Vec<DrawOp>,
    track: &crate::layout::Track,
    core: &[(String, f32, f32)],
    aux: &[crate::db::AuxRow],
    tx0: f64,
    tx1: f64,
    page_top: f32,
    page_bot: f32,
    y_of: &dyn Fn(f32) -> f64,
) {
    if !track_draws_points(track.kind) {
        return;
    }
    for ps in &track.points {
        let shown = crate::layout::PointStyle { display: Some(point_display_in(track.kind, ps.display.as_deref()).to_string()), ..ps.clone() };
        draw_point_series(ops, &shown, track.scale_type, core, aux, tx0, tx1, page_top, page_bot, y_of);
    }
}

/// A `point_data` track's series in print: measured samples rather than a continuous log.
/// Four displays matching the viewer — points, box plot per depth bin, value-axis histogram
/// per depth bin, and text labels. Statistics come from the shared `distribution` module, so
/// the printed box is the same box the screen drew.
#[allow(clippy::too_many_arguments)]
fn draw_point_series(
    ops: &mut Vec<DrawOp>,
    ps: &crate::layout::PointStyle,
    scale: ScaleType,
    core: &[(String, f32, f32)],
    aux: &[crate::db::AuxRow],
    tx0: f64,
    tx1: f64,
    page_top: f32,
    page_bot: f32,
    y_of: &dyn Fn(f32) -> f64,
) {
    use crate::distribution::{bin_by_depth, box_stats, default_bin_height, histogram};
    let (depth, value, text) = point_samples(ps, core, aux);
    if depth.is_empty() {
        return;
    }
    let tw = tx1 - tx0;
    // None (not a clamped edge) for anything off-scale — a clamped sample would print at a
    // value it never had.
    let x_at = |v: f32| {
        value_frac(v, ps.min, ps.max, scale).and_then(|f| (0.0..=1.0).contains(&f).then(|| tx0 + f * tw))
    };

    match ps.display.as_deref().unwrap_or("points") {
        "text" => {
            let mut last_y = f64::NEG_INFINITY;
            for i in 0..depth.len().min(text.len()) {
                let d = depth[i];
                if d < page_top || d > page_bot || text[i].is_empty() {
                    continue;
                }
                let y = y_of(d);
                // One label per 3 mm, or a densely described core prints as a black smear.
                if y - last_y < 3.0 {
                    continue;
                }
                last_y = y;
                ops.push(DrawOp::Text {
                    x: tx0 + 0.8,
                    y: y + 0.8,
                    size: 2.2,
                    anchor: Anchor::Start,
                    color: "#333333".into(),
                    bold: false,
                    s: text[i].chars().take(28).collect(),
                });
            }
        }
        "box" | "histogram" => {
            // The default is a property of the SERIES, never of the page — see
            // distribution::default_bin_height. `depth` here is the whole series, not the
            // page's slice of it, which is what lets both renderers reach the same answer.
            let bin = ps.bin.filter(|b| *b > 0.0).unwrap_or_else(|| default_bin_height(&depth));
            let is_hist = ps.display.as_deref() == Some("histogram");
            for (b_top, b_base, vals) in bin_by_depth(&depth, &value, bin) {
                if b_base < page_top || b_top > page_bot {
                    continue;
                }
                let (y0, y1) = (y_of(b_top.max(page_top)), y_of(b_base.min(page_bot)));
                let h = y1 - y0;
                if h <= 0.0 {
                    continue;
                }
                let mid = (y0 + y1) / 2.0;
                if is_hist {
                    let counts = histogram(&vals, ps.min, ps.max, ps.hist_bins.unwrap_or(12) as usize);
                    let peak = counts.iter().copied().max().unwrap_or(0);
                    if peak == 0 {
                        continue;
                    }
                    let bar_w = tw / counts.len() as f64;
                    for (i, c) in counts.iter().enumerate() {
                        if *c == 0 {
                            continue;
                        }
                        let bar_h = (*c as f64 / peak as f64) * h;
                        ops.push(DrawOp::Rect {
                            x: tx0 + i as f64 * bar_w,
                            y: y1 - bar_h,
                            w: bar_w * 0.92,
                            h: bar_h,
                            fill: Some(ps.color.clone()),
                            stroke: None,
                            sw: 0.0,
                        });
                    }
                    continue;
                }
                let (blo, bhi) = ps.box_edges();
                let Some(st) = box_stats(&vals, blo, bhi, ps.whisker_rule()) else { continue;
                };
                let box_h = (h * 0.6).clamp(1.0, 4.0);
                if let (Some(wl), Some(wh)) = (x_at(st.whisker_lo), x_at(st.whisker_hi)) {
                    ops.push(DrawOp::Line { x1: wl, y1: mid, x2: wh, y2: mid, stroke: "#555555".into(), sw: 0.2 });
                    for x in [wl, wh] {
                        ops.push(DrawOp::Line {
                            x1: x, y1: mid - box_h / 3.0, x2: x, y2: mid + box_h / 3.0,
                            stroke: "#555555".into(), sw: 0.2,
                        });
                    }
                }
                if let (Some(lo), Some(hi)) = (x_at(st.lo), x_at(st.hi)) {
                    ops.push(DrawOp::Fill {
                        pts: vec![
                            (lo.min(hi), mid - box_h / 2.0), (lo.max(hi), mid - box_h / 2.0),
                            (lo.max(hi), mid + box_h / 2.0), (lo.min(hi), mid + box_h / 2.0),
                        ],
                        fill: ps.color.clone(),
                        opacity: 0.5,
                    });
                    ops.push(DrawOp::Rect {
                        x: lo.min(hi), y: mid - box_h / 2.0, w: (hi - lo).abs(), h: box_h,
                        fill: None, stroke: Some(ps.color.clone()), sw: 0.15,
                    });
                }
                if let Some(m) = x_at(st.med) {
                    ops.push(DrawOp::Line {
                        x1: m, y1: mid - box_h / 2.0, x2: m, y2: mid + box_h / 2.0,
                        stroke: ps.color.clone(), sw: 0.4,
                    });
                }
                // Outliers are the whole reason to prefer Tukey — print every one.
                for o in &st.outliers {
                    if let Some(x) = x_at(*o) {
                        ops.push(DrawOp::Rect {
                            x: x - 0.25, y: mid - 0.25, w: 0.5, h: 0.5,
                            fill: Some(ps.color.clone()), stroke: None, sw: 0.0,
                        });
                    }
                }
                // The individual plugs behind the summary. The field's own doc says it: on a
                // sparse cored interval seeing them is often the point - which makes it a
                // deliberate choice the reader made, and the print was silently dropping it
                // from the deliverable while the screen honoured it. Ticks sit ABOVE the box
                // so they never obscure the median, matching the viewer.
                if ps.show_samples.unwrap_or(false) {
                    let tick = box_h / 3.0;
                    let top = mid - box_h / 2.0;
                    for v in &vals {
                        let Some(x) = x_at(*v) else { continue };
                        ops.push(DrawOp::Fill {
                            pts: vec![
                                (x - 0.15, top - tick),
                                (x + 0.15, top - tick),
                                (x + 0.15, top),
                                (x - 0.15, top),
                            ],
                            fill: ps.color.clone(),
                            opacity: 0.55,
                        });
                    }
                }
            }
        }
        _ => {
            for i in 0..depth.len().min(value.len()) {
                let d = depth[i];
                if d < page_top || d > page_bot {
                    continue;
                }
                let Some(x) = x_at(value[i]) else { continue };
                let y = y_of(d);
                // A small diamond, matching the viewer's glyph.
                ops.push(DrawOp::Fill {
                    pts: vec![(x, y - POINT_R), (x + POINT_R, y), (x, y + POINT_R), (x - POINT_R, y)],
                    fill: ps.color.clone(),
                    opacity: 1.0,
                });
            }
        }
    }
}

/// Draws one array log — a whole distribution at every depth — as a band, a spaghetti overlay
/// or a density heat map. Mirrors `drawArrayTracks` in `src/ui/logViewPanel.ts`; the two must
/// stay in agreement, and both take their statistics from `crate::distribution` so a band and
/// a point-track box plot answer the same question the same way.
#[allow(clippy::too_many_arguments)]
fn draw_array_series(
    ops: &mut Vec<DrawOp>,
    as_: &crate::layout::ArrayStyle,
    scale: ScaleType,
    rows: &[crate::db::ArrayRow],
    tx0: f64,
    tx1: f64,
    page_top: f32,
    page_bot: f32,
    y_of: &dyn Fn(f32) -> f64,
) {
    use crate::distribution::{band, even_indices, histogram};
    let tw = tx1 - tx0;
    // CLAMPED at the track edge, like `draw_curve` and unlike `draw_point_series`. The rule is
    // about what the data is, not about tidiness: a discrete plug drawn at a value it never had
    // is a lie, whereas a continuous reading running past the scale is the ordinary log-display
    // convention and clipping it is what every log viewer does.
    let x_at = |v: f32| value_frac(v, as_.min, as_.max, scale).map(|f| tx0 + f.clamp(0.0, 1.0) * tw);
    let visible: Vec<&crate::db::ArrayRow> =
        rows.iter().filter(|r| r.depth >= page_top && r.depth <= page_bot).collect();
    if visible.is_empty() {
        return;
    }
    let color = as_.color.clone();

    match as_.display_kind() {
        "spaghetti" => {
            let width = visible.iter().map(|r| r.samples.len()).max().unwrap_or(0);
            let traces = even_indices(width, as_.traces.unwrap_or(40) as usize);
            let mut source = Vec::with_capacity(traces.len() * visible.len());
            for r_idx in &traces {
                for row in &visible {
                    source.push(row.samples.get(*r_idx).copied().unwrap_or(f32::NAN));
                }
            }
            let policy = apply_plot_channel_policy(
                &source,
                PlotChannelPolicy::ArrayWaveform {
                    log_axis: scale == ScaleType::Log,
                    display: DisplayRange { low: as_.min, high: as_.max },
                },
            );
            let mut display_index = 0usize;
            for _r_idx in traces {
                let mut run: Vec<(f64, f64)> = Vec::new();
                for row in &visible {
                    let x = policy
                        .included
                        .get(display_index)
                        .copied()
                        .unwrap_or(false)
                        .then(|| policy.values[display_index])
                        .and_then(x_at);
                    display_index += 1;
                    match x {
                        Some(x) => run.push((x, y_of(row.depth))),
                        // A realization that produced nothing here BREAKS its own trace. Bridging
                        // the gap would draw a path down the well that this realization never took.
                        None => {
                            if run.len() > 1 {
                                ops.push(DrawOp::Poly {
                                    pts: std::mem::take(&mut run),
                                    stroke: color.clone(),
                                    sw: 0.08,
                                    dash: None,
                                });
                            } else {
                                run.clear();
                            }
                        }
                    }
                }
                if run.len() > 1 {
                    ops.push(DrawOp::Poly { pts: run, stroke: color.clone(), sw: 0.08, dash: None });
                }
            }
            ops.push(DrawOp::Text {
                x: tx0 + 0.8,
                y: y_of(page_top) + 2.5,
                size: 2.1,
                anchor: Anchor::Start,
                color: "#555555".into(),
                bold: false,
                s: format!(
                    "waveform clamped={} · non-finite excluded={} · log-domain excluded={}",
                    policy.clamped, policy.non_finite_excluded, policy.log_domain_excluded
                ),
            });
        }
        "heatmap" => {
            let bins = as_.hist_bins.unwrap_or(32).max(1) as usize;
            let bw = tw / bins as f64;
            for (i, row) in visible.iter().enumerate() {
                // `histogram` DROPS out-of-range values rather than clamping them, which is right
                // here for the same reason it is right on a point track: a heat-map cell is a
                // count AT a value, and a clamped sample would invent a count the data never had.
                let counts = histogram(&row.samples, as_.min, as_.max, bins);
                let peak = counts.iter().copied().max().unwrap_or(0);
                if peak == 0 {
                    continue;
                }
                // Cell extent = half-way to each neighbour, so the column tiles seamlessly at
                // whatever depth sampling the array happens to have been stored at.
                let yc = y_of(row.depth);
                let y_prev = i.checked_sub(1).map(|j| y_of(visible[j].depth));
                let y_next = visible.get(i + 1).map(|n| y_of(n.depth));
                let top = match y_prev {
                    Some(p) => (p + yc) / 2.0,
                    None => yc - y_next.map_or(0.5, |n| (n - yc) / 2.0),
                };
                let bot = match y_next {
                    Some(n) => (n + yc) / 2.0,
                    None => yc + y_prev.map_or(0.5, |p| (yc - p) / 2.0),
                };
                if bot <= top {
                    continue;
                }
                for (b, c) in counts.iter().enumerate() {
                    if *c == 0 {
                        continue;
                    }
                    // Opacity is normalised to THIS depth's peak, matching the point track's
                    // per-bin histogram scaling: it reads the shape of the distribution at each
                    // depth rather than letting one high-count interval flatten the rest.
                    ops.push(DrawOp::Fill {
                        pts: vec![
                            (tx0 + b as f64 * bw, top),
                            (tx0 + (b + 1) as f64 * bw, top),
                            (tx0 + (b + 1) as f64 * bw, bot),
                            (tx0 + b as f64 * bw, bot),
                        ],
                        fill: color.clone(),
                        opacity: *c as f64 / peak as f64,
                    });
                }
            }
        }
        // "band"
        _ => {
            let (lo_p, hi_p) = as_.band_edges();
            let opacity = as_.fill_opacity.unwrap_or(0.3) as f64;
            // Runs of consecutive summarisable depths. A depth with nothing finite is a GAP, so
            // the shading stops there instead of spanning an interval the study said nothing about.
            let mut runs: Vec<Vec<(f64, f64, f64, f64)>> = Vec::new(); // (y, x_lo, x_mid, x_hi)
            let mut run: Vec<(f64, f64, f64, f64)> = Vec::new();
            for row in &visible {
                let point = band(&row.samples, lo_p, hi_p)
                    .and_then(|(lo, med, hi)| Some((x_at(lo)?, x_at(med)?, x_at(hi)?)));
                match point {
                    Some((xl, xm, xh)) => run.push((y_of(row.depth), xl, xm, xh)),
                    None => {
                        if run.len() > 1 {
                            runs.push(std::mem::take(&mut run));
                        } else {
                            run.clear();
                        }
                    }
                }
            }
            if run.len() > 1 {
                runs.push(run);
            }
            for r in &runs {
                // Down the high edge, back up the low edge — one closed polygon per run.
                let mut pts: Vec<(f64, f64)> = r.iter().map(|(y, _, _, xh)| (*xh, *y)).collect();
                pts.extend(r.iter().rev().map(|(y, xl, _, _)| (*xl, *y)));
                ops.push(DrawOp::Fill { pts, fill: color.clone(), opacity });
                if as_.show_median.unwrap_or(true) {
                    ops.push(DrawOp::Poly {
                        pts: r.iter().map(|(y, _, xm, _)| (*xm, *y)).collect(),
                        stroke: color.clone(),
                        sw: 0.25,
                        dash: None,
                    });
                }
            }
        }
    }
}

/// Qualitative palette for discrete facies/cluster blocks.
/// Keep in sync with FACIES_PALETTE in src/ui/plotCanvas.ts.
pub(crate) const FACIES_PALETTE: [&str; 12] = [
    // Ordered as a NESTED FAMILY - see the note on the TypeScript twin. The order is part of
    // the contract, not presentation: class i takes slot i, so slots 0..K-1 are what a run
    // with K classes actually shows.
    "#edc948", "#2a78d6", "#e34948", "#76b7b2", "#b07aa1", "#f28e2b",
    "#8cd17d", "#9c755f", "#4e79a7", "#d37295", "#59a14f", "#ff9da7",
];

/// Neutral grey for a REJECTED sample (SB-MLA-021), deliberately outside the qualitative palette.
/// Keep in sync with `REJECT_COLOR` in src/ui/plotCanvas.ts.
const FACIES_REJECT_COLOR: &str = "#9aa0a6";

/// The print path's class colour, reachable from `ml.rs`'s SB-MLA-021 test. Exposed rather than
/// duplicating the palette in the test, which would pin a copy instead of the thing that draws.
#[cfg(test)]
pub(crate) fn facies_color_for_test(class: i64) -> &'static str {
    facies_color(class)
}

fn facies_color(class: i64) -> &'static str {
    // SB-MLA-021. A negative class is one the algorithm REJECTED, not one of the clusters — and the
    // wrap below would otherwise fold it back onto a real cluster's colour, printing an outlier as a
    // legitimate facies. Any negative, not just CLUSTER_REJECT: a code this renderer does not
    // recognise must not be painted as rock it is not.
    if class < 0 {
        return FACIES_REJECT_COLOR;
    }
    let n = FACIES_PALETTE.len() as i64;
    FACIES_PALETTE[(((class % n) + n) % n) as usize]
}

/// `fill = "blocks"`: contiguous same-class runs drawn as full-track-width rectangles.
/// NaN and off-page samples break runs; the class value line itself is not drawn.
#[allow(clippy::too_many_arguments)]
fn draw_class_blocks(
    ops: &mut Vec<DrawOp>,
    cs: &crate::layout::CurveStyle,
    colour_of: &dyn Fn(i64) -> Option<String>,
    vals: &[f32],
    depth: &[f32],
    tx0: f64,
    tx1: f64,
    page_top: f32,
    page_bot: f32,
    y_of: &dyn Fn(f32) -> f64,
) {
    let opacity = cs.fill_opacity.unwrap_or(0.85) as f64;
    let push_rect = |ops: &mut Vec<DrawOp>, class: i64, top: f32, bot: f32| {
        let (y0, y1) = (y_of(top.max(page_top)), y_of(bot.min(page_bot)));
        if y1 <= y0 {
            return;
        }
        // A class with no colour is one this display does not paint - a flag that is off.
        let Some(fill) = colour_of(class) else { return };
        ops.push(DrawOp::Fill { pts: vec![(tx0, y0), (tx1, y0), (tx1, y1), (tx0, y1)], fill, opacity });
    };

    let n = vals.len().min(depth.len());
    let mut run_class: Option<i64> = None;
    let mut run_top = 0f32;
    for i in 0..n {
        let d = depth[i];
        let v = vals[i];
        // AUDIT-2026-08-20 finding 43. `floor(v + 0.5)`, not `f32::round` — the viewer's rule,
        // and see `plotCanvas::classRuns` for why the two used to disagree at exactly −0.5.
        //
        // The page no longer enters here (finding 41's class, in the blocks path). Nulling the
        // class for an off-page sample BROKE the run at the boundary, so a block straddling a
        // page break began at its first on-page sample and left a white stripe above it.
        // `push_rect` already clamps to the page and drops anything with no height, which is
        // the whole page's worth of work and none of the run's.
        let class = if v.is_finite() { Some((v + 0.5).floor() as i64) } else { None };
        if class == run_class {
            continue;
        }
        if let Some(c) = run_class {
            push_rect(ops, c, run_top, d);
        }
        run_class = class;
        run_top = d;
    }
    if let (Some(c), true) = (run_class, n > 1) {
        // The last run extends one average sample step past its final sample. With ONE sample
        // there is no measured step to extend by, and the viewer no longer invents one.
        let avg_step = (depth[n - 1] - depth[0]) / (n as f32 - 1.0);
        push_rect(ops, c, run_top, depth[n - 1] + avg_step);
    }
}

/// Half the height of the diamond a point sample is printed as, in the track and in its header.
const POINT_R: f64 = 0.7;

/// What the colour mark of a header entry is drawn as: the thing the reader will look for in
/// the track. A header that marks a line, an area and a sample alike with one box says what
/// colour an entry is and not what it is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    /// A curve read by its line: a stroke of that line's thickness and dash.
    Line { sw: f64, dash: Option<(f64, f64)> },
    /// An entry read by its area - a stack layer, a class, a box plot, a histogram: a filled box.
    Area,
    /// A point series drawn as points: the diamond its samples are printed as.
    Point,
}

/// One entry of a printed track header: a curve that has a value axis, or a point series drawn
/// by value.
#[derive(Clone)]
struct HeaderRow {
    name: String,
    mark: Mark,
    /// The colour the reader sees it in: the line's, or for a stack layer the fill's at the
    /// strength the layer is printed.
    color: String,
    /// The ends of the scale it is drawn on. A stack is ONE quantity, so every layer carries
    /// the first layer's scale and axis - a layer's own min and max place nothing.
    scale: (f32, f32),
    log: bool,
    /// The ramp its shading is coloured with, when the shading is coloured by a curve's value:
    /// the header then shows the ramp where the plain swatch would be.
    ramp: Option<String>,
    /// The shading it is hatched with - colour, strength and tile - when its shading carries a
    /// hatch: the header then shows the shading itself, as the track shows it.
    hatch: Option<(String, f64, &'static crate::layout::FillPattern)>,
    /// A stack layer is read by its shading alone, so its hatched shading stands where its plain
    /// swatch would. Any other curve keeps the swatch of its LINE before it: the line's colour
    /// and the shading's are two statements.
    layer: bool,
}

/// The steps of a ramp a header shows, low to high: the same seven the screen's header shows.
const HEADER_RAMP_BINS: [usize; 7] = [0, 5, 10, 16, 21, 26, 31];

/// What a track header lists, in the track's order. Curves are listed only in a CURVE track -
/// no other kind draws them, and a track switched to another kind keeps its old curves in the
/// saved layout. A class display (facies blocks, a flag) has no value axis and is not listed;
/// neither is a point series shown as text. `shown` gives a curve's scale converted for
/// display, by its position in the track's curve list.
fn header_rows(track: &crate::layout::Track, shown: &dyn Fn(usize) -> Option<(f32, f32)>) -> Vec<HeaderRow> {
    use crate::layout::TrackKind;
    let mut rows = Vec::new();
    if track.kind == TrackKind::Curves {
        let stack_base = track.curves.iter().position(|c| c.fill.as_deref() == Some("stack"));
        for (index, c) in track.curves.iter().enumerate().filter(|(_, c)| !c.is_class_display()) {
            let stacked = c.fill.as_deref() == Some("stack");
            let axis = if stacked { stack_base.unwrap_or(index) } else { index };
            let on = &track.curves[axis];
            rows.push(HeaderRow {
                name: c.curve_name.trim().to_string(),
                mark: if stacked {
                    Mark::Area
                } else {
                    let (sw, dash) = line_stroke(c);
                    Mark::Line { sw, dash }
                },
                color: if stacked {
                    let (r, g, b) = blend_white(hex_rgb(c.fill_color.as_deref().unwrap_or(&c.color)), c.fill_opacity.unwrap_or(STACK_OPACITY) as f64);
                    format!("#{:02x}{:02x}{:02x}", (r * 255.0).round() as u8, (g * 255.0).round() as u8, (b * 255.0).round() as u8)
                } else {
                    c.color.clone()
                },
                scale: shown(axis).unwrap_or((on.min, on.max)),
                log: on.scale_in(track.scale_type) == ScaleType::Log,
                ramp: c.colour_by().map(|_| c.fill_palette.clone().unwrap_or_default()),
                // A shading between two curves whose reference is not in the track shades
                // nothing, so its header has no shading to show (the screen's `headerHatch`
                // makes the same refusal).
                hatch: c.pattern().filter(|_| {
                    c.fill.as_deref() != Some("curve")
                        || c.baseline().is_some()
                        || c.fill_to.as_deref().is_some_and(|to| track.curves.iter().any(|other| other.curve_name.trim().eq_ignore_ascii_case(to.trim())))
                }).map(|pattern| {
                    let strength = match c.fill.as_deref() {
                        Some("stack") => STACK_OPACITY,
                        Some("curve") => CROSSOVER_FILL_OPACITY,
                        _ => EDGE_FILL_OPACITY,
                    };
                    (c.fill_color.clone().unwrap_or_else(|| c.color.clone()), c.fill_opacity.unwrap_or(strength) as f64, pattern)
                }),
                layer: stacked,
            });
        }
    }
    if track_draws_points(track.kind) {
        for p in track.points.iter().filter(|p| point_display_in(track.kind, p.display.as_deref()) != "text") {
            rows.push(HeaderRow {
                name: p.item.trim().to_string(),
                mark: if point_display_in(track.kind, p.display.as_deref()) == "points" { Mark::Point } else { Mark::Area },
                color: p.color.clone(),
                scale: (p.min, p.max),
                log: track.scale_type == ScaleType::Log,
                ramp: None,
                hatch: None,
                layer: false,
            });
        }
    }
    rows
}

/// The key of each class track that has one, by the track's position in the layout: a line for
/// each named class, with the colour of its blocks.
type ClassKeys = HashMap<usize, Vec<HeaderRow>>;

/// The class keys of a layout for one well and one printed interval.
///
/// A class track draws blocks and, until this, said only "class blocks": on paper nothing told a
/// reader which formation a colour was. A track gets a key where all of this holds, and each part
/// is a refusal to print a name that might be wrong or a list that is not the page's:
///
/// - **The track lists no value entry.** Its header is otherwise empty, so the key has the band
///   to itself. A class curve beside value curves keeps the header those curves always printed.
/// - **The curve's numbers have names** (`formation::class_labels`: a curve Formation Code wrote,
///   read from the well's own store). A facies track, a flag and a curve read from a named
///   imported set have none and print as they did.
/// - **The names are not marked as written before a rebuild of the order.** A deliverable has no
///   room for "these names may not fit", so such a curve prints its blocks and no names, as the
///   crossplot's legend does.
/// - **Only the classes the printed interval holds are listed**, shallow code first. A key of
///   every formation of the project over a page that shows four is not that page's key.
///
/// The colour is the block's, at the strength the blocks are printed.
fn class_keys(
    conn: &Connection,
    well_id: &str,
    layout: &Layout,
    curve_frames: &HashMap<String, equations::TrackCurveFrame>,
    top: f64,
    bottom: f64,
) -> ClassKeys {
    let mut keys = ClassKeys::new();
    for (track_index, track) in layout.tracks.iter().enumerate() {
        if track.kind != crate::layout::TrackKind::Curves || !header_rows(track, &|_| None).is_empty() {
            continue;
        }
        let mut rows = Vec::new();
        for curve in track.curves.iter().filter(|c| c.fill.as_deref() == Some("blocks") && c.set_name.as_deref().map_or(true, |set| set.trim().is_empty())) {
            let Ok(Some(named)) = crate::formation::class_labels(conn, well_id, &curve.curve_name) else { continue };
            if named.stale {
                continue;
            }
            let request = equations::TrackCurveRequest { curve_name: curve.curve_name.clone(), set_name: None, class_curve: true };
            let Some(frame) = curve_frames.get(&equations::track_curve_key(&request)) else { continue };
            let mut present: Vec<i64> = frame
                .depth
                .iter()
                .zip(&frame.value)
                .filter(|(depth, value)| value.is_finite() && (**depth as f64) >= top && (**depth as f64) <= bottom)
                // The blocks' own rounding (`draw_class_blocks`), so the key names what is drawn.
                .map(|(_, value)| (*value + 0.5).floor() as i64)
                .collect();
            present.sort_unstable();
            present.dedup();
            let opacity = curve.fill_opacity.unwrap_or(0.85) as f64;
            for class in present {
                let Some(name) = usize::try_from(class).ok().and_then(|index| named.labels.get(index)) else { continue };
                let (r, g, b) = blend_white(hex_rgb(facies_color(class)), opacity);
                rows.push(HeaderRow {
                    name: name.clone(),
                    mark: Mark::Area,
                    color: format!("#{:02x}{:02x}{:02x}", (r * 255.0).round() as u8, (g * 255.0).round() as u8, (b * 255.0).round() as u8),
                    scale: (0.0, 0.0),
                    log: false,
                    ramp: None,
                    hatch: None,
                    layer: false,
                });
            }
        }
        if !rows.is_empty() {
            keys.insert(track_index, rows);
        }
    }
    keys
}

/// The widths of a header's colour marks and the gap after one. At module level because the
/// shape of a class key is worked out from them before any header is drawn.
const HATCH_W: f64 = 4.4;
const SWATCH_W: f64 = 2.0;
const SWATCH_GAP: f64 = 0.6;

/// How a class key is laid in a track of this width: the lines of a column, and the columns.
///
/// A key is a list read downwards, so a short one is one column. A long one in one column makes
/// the header band of the WHOLE layout as tall as the list - twelve formations took 41 mm off
/// every page - so past `SPLIT_FROM` names it takes as many columns as the track holds with
/// every name whole at the standard size, and no more than it needs. Filled downwards, so the
/// key keeps the order of the rock, as the screen's does. A narrow track stays one column and
/// fits its names as any header fits a name.
fn class_key_shape(key: &[HeaderRow], width: f64, boxed: bool) -> (usize, usize) {
    const SPLIT_FROM: usize = 4;
    if key.is_empty() {
        return (0, 0);
    }
    let widest = key.iter().map(|row| text_w(&row.name, 2.4, false)).fold(0.0, f64::max);
    let need = 0.8 + if boxed { HATCH_W } else { SWATCH_W } + SWATCH_GAP + widest + 1.2;
    let most = ((width / need).floor() as usize).clamp(1, key.len());
    let lines = key.len().div_ceil(most).max(key.len().min(SPLIT_FROM)).min(HEADER_MAX_LINES);
    (lines, key.len().div_ceil(lines).min(most))
}

/// The columns of a class key in its track: left edge, right edge and lines of each. A line is a
/// name and no scale - a class has no scale. Where the key is longer than its columns hold, the
/// last line counts the classes left out, as a header of value entries does.
fn class_key_columns(key: &[HeaderRow], tx0: f64, tx1: f64, boxed: bool) -> Vec<(f64, f64, Vec<HeaderLine<'_>>)> {
    let (lines, columns) = class_key_shape(key, tx1 - tx0, boxed);
    let held = lines * columns;
    let names = if key.len() > held { held - 1 } else { key.len() };
    let width = (tx1 - tx0) / columns.max(1) as f64;
    (0..columns)
        .map(|column| {
            let from = (column * lines).min(names);
            let to = ((column + 1) * lines).min(names);
            let mut listed: Vec<HeaderLine<'_>> = key[from..to].iter().map(HeaderLine::Name).collect();
            if column + 1 == columns && names < key.len() {
                listed.push(HeaderLine::More(key.len() - names));
            }
            (tx0 + width * column as f64, tx0 + width * (column + 1) as f64, listed)
        })
        .collect()
}

/// One line of a header that lists several entries.
enum HeaderLine<'a> {
    /// A swatch of the entry's colour and its name.
    Name(&'a HeaderRow),
    /// The scale of the names above it, back to the scale line before.
    Scale(&'a HeaderRow),
    /// How many entries the header had no room to list.
    More(usize),
}

/// The lines under the title of a header that lists SEVERAL entries: the names, each followed
/// by its scale on a line of its own - and where neighbours are drawn on the same scale and
/// axis, their names first and that scale ONCE under them. So a scale line is always the scale
/// of the names above it, back to the scale line before; the layers of a stack and five gas
/// curves on one scale take a line each and one more, not two each. The scale has its own line
/// because beside the name an ordinary track has no room left for the name. Past the limit the
/// last line counts the entries left out, and a name is never listed without its scale.
///
/// A long list is listed here like any other: the names of a mineral column stand in its own
/// track header, where the column is. For one day they stood in a legend band under the well
/// block instead; it was taken out again (Jauhar, 2027-01-02).
fn header_lines(rows: &[HeaderRow]) -> Vec<HeaderLine<'_>> {
    let groups: Vec<&[HeaderRow]> = scale_runs(rows).into_iter().map(|run| &rows[run]).collect();
    let total: usize = groups.iter().map(|group| group.len() + 1).sum();
    let limit = if total > HEADER_MAX_LINES { HEADER_MAX_LINES - 1 } else { total };
    let mut lines = Vec::new();
    let mut listed = 0;
    for group in groups {
        // Room for this group's names, less the one line its scale needs.
        let names = group.len().min((limit - lines.len()).saturating_sub(1));
        if names == 0 {
            break;
        }
        lines.extend(group[..names].iter().map(HeaderLine::Name));
        lines.push(HeaderLine::Scale(&group[0]));
        listed += names;
        if names < group.len() {
            break;
        }
    }
    if listed < rows.len() {
        lines.push(HeaderLine::More(rows.len() - listed));
    }
    lines
}

/// The runs of neighbours drawn on one scale and axis, as ranges of `rows`: the header gives
/// each run one scale line.
fn scale_runs(rows: &[HeaderRow]) -> Vec<std::ops::Range<usize>> {
    let same_scale = |a: &HeaderRow, b: &HeaderRow| a.scale.0.to_bits() == b.scale.0.to_bits() && a.scale.1.to_bits() == b.scale.1.to_bits() && a.log == b.log;
    let mut runs = Vec::new();
    let mut start = 0;
    for index in 1..=rows.len() {
        if index == rows.len() || !same_scale(&rows[index], &rows[start]) {
            runs.push(start..index);
            start = index;
        }
    }
    runs
}

/// The part of the depth column's header cell left to the page's first depth number: the number
/// is printed 0.6 mm above its tick at a size of 2.6 mm, and the tick of a page that starts on a
/// round depth is the cell's lower edge. The rest is clear space.
const DEPTH_NUMBER_ROOM: f64 = 4.2;

/// The header cell of the page's own depth column: the same frame a track header has, and up
/// it what the column counts in, its unit and the print scale ("MD (ft)  1:500"). The column
/// is too narrow for that across, so it is written up the cell, as a narrow track's title is,
/// and in the middle of the part ABOVE the page's first depth number, which stands on the cell's
/// lower edge (`DEPTH_NUMBER_ROOM`): written over that number neither can be read. The scale is
/// left out before the depth is cut.
fn draw_depth_column_header(ops: &mut Vec<DrawOp>, header: &WellHeader, spec: &CompositeSpec, x0: f64, top: f64, bot: f64) {
    ops.push(DrawOp::Rect { x: x0, y: top, w: DEPTH_TRACK_W, h: bot - top, fill: Some("#fafafa".into()), stroke: Some("#333333".into()), sw: 0.2 });
    const SIZE: f64 = 3.0;
    let (lo, hi) = (top + 1.0, bot - DEPTH_NUMBER_ROOM);
    let room = hi - lo;
    let depth = if header.depth_unit.is_empty() { "MD".to_string() } else { format!("MD ({})", header.depth_unit) };
    let whole = format!("{depth}  1:{}", spec.scale);
    let text = if text_w(&whole, SIZE, true) <= room { whole } else { depth };
    if let Some((text, size)) = fit_text(&text, SIZE, room, 1.5, true) {
        let y = (lo + hi) / 2.0 + text_w(&text, size, true) / 2.0;
        ops.push(DrawOp::TextUp { x: x0 + DEPTH_TRACK_W / 2.0 + size * 0.35, y, size, color: "#111111".into(), bold: true, s: text });
    }
}

/// The height of the track-header band of a layout: the standard band while every track lists
/// one entry or none, and otherwise room for the title and every line of the fullest track.
/// One height for the whole layout, so every track's grid starts at the same place. `shown` is
/// the converted scale of a curve by the position of its track and its own - the SAME scales
/// the headers are then drawn with, because which names share a scale line depends on them.
/// `avail` is the width all the tracks share: a title wraps by its track's width.
fn track_header_h(layout: &crate::layout::Layout, avail: f64, shown: &dyn Fn(usize, usize) -> Option<(f32, f32)>, keys: &ClassKeys) -> f64 {
    header_band(layout, avail, shown, keys).0
}

/// Whether the headers of this layout have a rule under their titles: some track lists several
/// entries or a class key, so its title stands over a list. Then EVERY header written across
/// has the rule, at the one height `header_band` gives, and the line runs unbroken across the
/// page; stopped at each track with one curve it read as an outline that was still not level.
/// A layout in which no header lists anything has no rule anywhere and prints as it always did.
fn layout_rules_titles(layout: &crate::layout::Layout, shown: &dyn Fn(usize, usize) -> Option<(f32, f32)>, keys: &ClassKeys) -> bool {
    layout.tracks.iter().enumerate().any(|(track_index, track)| {
        keys.get(&track_index).is_some_and(|key| !key.is_empty()) || header_rows(track, &|curve_index| shown(track_index, curve_index)).len() > 1
    })
}

/// The height of the track-header band and the number of lines its TITLE CELL has. The title
/// cell is one height for the layout too: as many lines as the longest title written across
/// takes at the width its track will have, so the rule under the titles is at one height in
/// every track and does not step up under each one-line title. The band is the fullest list
/// under that cell - the lines of a header stand on the band's lower edge, so a long list under
/// a one-line title needs the room of its neighbour's second title line as well. A layout whose
/// titles all take the same number of lines has the band it always had. ONE statement, for the
/// page arithmetic and for the drawing.
fn header_band(layout: &crate::layout::Layout, avail: f64, shown: &dyn Fn(usize, usize) -> Option<(f32, f32)>, keys: &ClassKeys) -> (f64, usize) {
    let spans = track_spans(layout, 0.0, avail);
    let boxed = layout_keys_a_hatch(layout);
    let (mut fullest, mut title_cell) = (TRACK_HEADER_H, 0usize);
    for (track_index, track) in layout.tracks.iter().enumerate() {
        let rows = header_rows(track, &|curve_index| shown(track_index, curve_index));
        // A class key takes a line for each class, and the band is still ONE height for the
        // layout: a track with a key of twelve makes every track's band that tall.
        let (x0, x1) = spans[track_index];
        let lines = match keys.get(&track_index) {
            Some(key) => class_key_shape(key, x1 - x0, boxed).0,
            None if rows.len() < 2 => 0,
            None => header_lines(&rows).len(),
        };
        if lines > 0 {
            fullest = fullest.max(HEADER_TITLE_H + HEADER_LINE_H * lines as f64);
        }
        // A title written up its header takes no line across it.
        let keyed = keys.get(&track_index).is_some_and(|key| !key.is_empty());
        if !title_is_upright(track, x1 - x0, rows.is_empty() && !keyed) {
            title_cell = title_cell.max(title_lines(&track.title, (x1 - x0) - 0.6).len());
        }
    }
    (fullest + TITLE_LINE_H * title_cell.saturating_sub(1) as f64, title_cell)
}

/// Whether a track's title is written UP its header and not across it: a narrow track that
/// lists nothing - a flag, a block of classes with no names, a column of test labels. Across,
/// such a title wrapped onto two or three lines or was cut, under a note ("flag") that said
/// less than the title. A depth scale keeps its own header.
fn title_is_upright(track: &crate::layout::Track, width: f64, lists_nothing: bool) -> bool {
    width < UPRIGHT_BELOW && lists_nothing && track.kind != crate::layout::TrackKind::Depth
}

/// The left and right edge of every track, from the width weights: the tracks share `avail`
/// from `x0` on. ONE statement of it, for the page that draws the tracks and for the header
/// band that is measured before any is drawn - a title wraps by the width its track will have.
fn track_spans(layout: &crate::layout::Layout, x0: f64, avail: f64) -> Vec<(f64, f64)> {
    let total_w: f32 = layout.tracks.iter().map(|t| t.width_weight.max(0.05)).sum();
    let mut cx = x0;
    layout
        .tracks
        .iter()
        .map(|t| {
            let w = avail * (t.width_weight.max(0.05) / total_w) as f64;
            cx += w;
            (cx - w, cx)
        })
        .collect()
}

/// A track title on the lines it needs, each with its type size: broken at word spaces only,
/// a line begun where the next word would run past the track. A title that fits is one line at
/// the standard size, as it always printed. A single word wider than the track is made smaller
/// and then cut, as a whole title used to be - a word broken in the middle reads as two. Past
/// the limit of lines the rest stays on the last one, which is then fitted the same way.
fn title_lines(title: &str, width: f64) -> Vec<(String, f64)> {
    const SIZE: f64 = 2.9;
    let mut lines: Vec<String> = Vec::new();
    for word in title.split_whitespace() {
        let at_limit = lines.len() == TITLE_MAX_LINES;
        match lines.last_mut() {
            Some(last) if at_limit || text_w(&format!("{last} {word}"), SIZE, true) <= width => {
                last.push(' ');
                last.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines.iter().filter_map(|line| fit_text(line, SIZE, width, 2.0, true)).collect()
}

/// Advance widths of Helvetica and of Helvetica-Bold for the printable ASCII characters (space
/// to tilde), in thousandths of the type size, in the Windows character set the PDF declares.
/// From Adobe's font metric files for the 14 PDF core fonts (Helvetica.afm, Helvetica-Bold.afm),
/// Copyright (c) 1985, 1987, 1989, 1990, 1997 Adobe Systems Incorporated. All Rights Reserved.
/// Helvetica is a trademark of Linotype-Hell AG and/or its subsidiaries. Registered in
/// `docs/IP_PROVENANCE.md` section 2.6; keep this notice with the tables. The SVG asks for
/// Helvetica and falls back to Arial, which was drawn to the same widths.
#[rustfmt::skip]
const HELVETICA_W: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556,
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556,
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];
#[rustfmt::skip]
const HELVETICA_BOLD_W: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611,
    975, 722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 333, 278, 333, 584, 556,
    333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611,
    611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584,
];

/// How wide a text prints, in the unit `size` is given in. ONE rule for the two places that
/// need it - fitting a text to its track, and placing a centred or right-aligned text in the
/// PDF, which has to be told where a text starts. With two rules a text "fitted" by one is
/// placed by the other and still runs past the edge. A character outside the table counts a
/// full type size: wider than nearly any glyph, so a text is cut early and never late. (The
/// SVG prints such a character as it is; the PDF writes a hyphen in its place and measures the
/// hyphen, so there the text is only fitted more tightly than it needed.)
pub(crate) fn text_w(s: &str, size: f64, bold: bool) -> f64 {
    let table = if bold { &HELVETICA_BOLD_W } else { &HELVETICA_W };
    let thousandths: u32 = s.chars().map(|ch| match ch as u32 { code @ 32..=126 => table[(code - 32) as usize] as u32, _ => 1000 }).sum();
    thousandths as f64 / 1000.0 * size
}

/// Fits a text into `width`: as it is when it fits, then smaller down to `floor`, then cut with
/// two dots at the floor size. None when not even one character fits.
pub(crate) fn fit_text(s: &str, size: f64, width: f64, floor: f64, bold: bool) -> Option<(String, f64)> {
    let s = s.trim();
    if s.is_empty() || width <= 0.0 {
        return None;
    }
    let full = text_w(s, size, bold);
    if full <= width {
        return Some((s.to_string(), size));
    }
    let fitted = size * width / full;
    if fitted >= floor {
        return Some((s.to_string(), fitted));
    }
    let chars: Vec<char> = s.chars().collect();
    (1..chars.len()).rev().find_map(|keep| {
        let cut = format!("{}..", chars[..keep].iter().collect::<String>().trim_end());
        (text_w(&cut, floor, bold) <= width).then_some((cut, floor))
    })
}

/// The two ends of a scale on one line, the low end at the left edge and the high end at the
/// right, and after the high end the note that the axis is a log one. At the standard size
/// while they fit side by side; in a track too narrow for that both are made smaller together.
/// The note is left out before the ends drop under a readable size - the ends and the decades
/// of the grid still say what the axis is, and two numbers nobody can read say nothing - and
/// where even the bare ends would be unreadably small they are left out rather than printed
/// over each other.
fn draw_scale_ends(ops: &mut Vec<DrawOp>, lo: String, hi: String, log: bool, tx0: f64, tx1: f64, y: f64) {
    const SIZE: f64 = 2.4;
    let room = (tx1 - tx0) - 1.6;
    let size_for = |hi: &str| {
        let need = text_w(&lo, SIZE, false) + text_w(hi, SIZE, false) + 1.0;
        if need <= room { SIZE } else { SIZE * room / need }
    };
    let noted = format!("{hi} (log)");
    let (hi, size) = if log && size_for(&noted) >= 1.7 { let size = size_for(&noted); (noted, size) } else { let size = size_for(&hi); (hi, size) };
    if size < 1.2 {
        return;
    }
    ops.push(DrawOp::Text { x: tx0 + 0.8, y, size, anchor: Anchor::Start, color: "#555555".into(), bold: false, s: lo });
    ops.push(DrawOp::Text { x: tx1 - 0.8, y, size, anchor: Anchor::End, color: "#555555".into(), bold: false, s: hi });
}

/// `fill = "flag"`: the colour of one class of a yes/no curve. Not zero is ON and takes the
/// fill colour (the curve's own when none is given); zero is OFF and takes the second fill
/// colour, or nothing when none is given. A missing sample never reaches here - the run cutter
/// gives it no class - so "not evaluated" cannot be painted as "off". Mirrored by `flagColor`
/// in `plotCanvas.ts`.
fn flag_color(cs: &crate::layout::CurveStyle, class: i64) -> Option<String> {
    if class != 0 {
        Some(cs.fill_color.clone().unwrap_or_else(|| cs.color.clone()))
    } else {
        cs.fill_color2.clone()
    }
}

/// Whether some track header of a layout keys a hatched shading. The colour marks of every
/// header of that layout are then one size, the hatch box's (`draw_track_header`). A header
/// that lists one entry keys nothing.
fn layout_keys_a_hatch(layout: &crate::layout::Layout) -> bool {
    layout.tracks.iter().any(|track| {
        let rows = header_rows(track, &|_| None);
        rows.len() > 1 && rows.iter().any(|row| row.hatch.is_some())
    })
}

fn draw_track_header(
    ops: &mut Vec<DrawOp>,
    track: &crate::layout::Track,
    tx0: f64,
    tx1: f64,
    top: f64,
    bot: f64,
    shown: &dyn Fn(usize) -> Option<(f32, f32)>,
    scale_unit: Option<&str>,
    boxed: bool,
    key: &[HeaderRow],
    title_cell: usize,
    ruled: bool,
) {
    ops.push(DrawOp::Rect {
        x: tx0,
        y: top,
        w: tx1 - tx0,
        h: bot - top,
        fill: Some("#fafafa".into()),
        stroke: Some("#333333".into()),
        sw: 0.2,
    });
    // Every text of a header is fitted to its track. Run past the edge it prints over the next
    // track's and neither can be read. The title wraps onto further lines first; any other
    // text is made smaller and then cut.
    let rows = header_rows(track, shown);
    let keyed = rows.is_empty() && !key.is_empty();
    if title_is_upright(track, tx1 - tx0, rows.is_empty() && !keyed) {
        const SIZE: f64 = 2.6;
        if let Some((title, size)) = fit_text(&track.title, SIZE, (bot - top) - 2.4, 1.5, true) {
            ops.push(DrawOp::TextUp { x: (tx0 + tx1) / 2.0 + size * 0.35, y: bot - 1.2, size, color: "#111111".into(), bold: true, s: title });
        }
        return;
    }
    let titled = title_lines(&track.title, (tx1 - tx0) - 0.6);
    // The title has a cell of its own: a rule under it, so a header that lists several entries
    // reads as a title over a list and not as one more name above them. The cell is as many
    // lines as the longest title of the LAYOUT (`header_band`), so the rule is at one height in
    // every track; a title of fewer lines starts on the first line, where it always printed.
    // The rule is never above the track's own last line, so a header drawn alone may pass 0.
    let rule = top + 5.0 + TITLE_LINE_H * title_cell.max(titled.len()).saturating_sub(1) as f64;
    for (index, (title, size)) in titled.into_iter().enumerate() {
        ops.push(DrawOp::Text {
            x: (tx0 + tx1) / 2.0,
            y: top + 4.0 + TITLE_LINE_H * index as f64,
            size,
            anchor: Anchor::Middle,
            color: "#111111".into(),
            bold: true,
            s: title,
        });
    }
    // `ruled`: some header of the layout has the rule, so this one has it too and the line is
    // unbroken across the page (`layout_rules_titles`).
    if rows.len() > 1 || keyed || ruled {
        ops.push(DrawOp::Line { x1: tx0, y1: rule, x2: tx1, y2: rule, stroke: "#333333".into(), sw: 0.15 });
    }
    let dim = |ops: &mut Vec<DrawOp>, y: f64, s: String| {
        if let Some((s, size)) = fit_text(&s, 2.4, (tx1 - tx0) - 0.6, 1.4, false) {
            ops.push(DrawOp::Text { x: (tx0 + tx1) / 2.0, y, size, anchor: Anchor::Middle, color: "#555555".into(), bold: false, s });
        }
    };
    // A depth scale has no value axis either: its header names what it counts in, and the unit
    // when it is known - the numbers below are the reference's stored values. The unit has a
    // line of its own because a scale column is narrow and the two together do not fit one.
    if track.kind == crate::layout::TrackKind::Depth {
        let name = track.depth_reference().map_or_else(|| "MD".to_string(), |c| c.curve_name.trim().to_uppercase());
        match scale_unit {
            Some(unit) => {
                dim(ops, bot - 4.4, name);
                dim(ops, bot - 1.2, format!("({unit})"));
            }
            None => dim(ops, bot - 1.2, name),
        }
        return;
    }
    // A class-blocks curve has no value axis - the blocks always span the track - so it must
    // neither print one nor stand in for a real curve's scale: the display is named only when
    // nothing in the track has a scale.
    // A class track whose numbers have names lists them instead: the key is the track's own
    // lines below, drawn by the routine that draws every other name and colour mark.
    if rows.is_empty() && !keyed {
        if track.kind == crate::layout::TrackKind::Curves && !track.curves.is_empty() {
            let s = if track.curves.iter().all(|c| c.fill.as_deref() == Some("flag")) { "flag" } else { "class blocks" };
            dim(ops, bot - 1.2, s.into());
        }
        return;
    }
    let ends = |ops: &mut Vec<DrawOp>, row: &HeaderRow, y: f64| {
        draw_scale_ends(ops, fmt_num(row.scale.0), fmt_num(row.scale.1), row.log, tx0, tx1, y);
    };
    // One entry: the two ends and nothing else, the title names the track. This is the header
    // every single-curve track has always printed.
    if rows.len() == 1 {
        ends(ops, &rows[0], bot - 1.2);
        return;
    }
    // Several: the lines run down to the header's bottom edge. A name is printed in ink beside
    // a swatch of the colour, never in the colour itself, so a pale curve can still be read. A
    // shading coloured by a curve's value shows its ramp there instead, low to high, where the
    // track has room for it - the key the reader needs to tell a high value from a low one.
    // A hatched shading shows itself in a box, drawn by the routine that draws the shading: two
    // minerals in one colour are told apart by the hatch, and a key in colour alone cannot say
    // which is which. The box is as tall as a line allows - a whole tile of the small patterns,
    // most of a large one.
    //
    // The colour marks of a layout are ONE size. `boxed` says some header of the layout keys a
    // hatched shading: every colour mark of every header is then a box of the hatch box's size
    // - a layer with or without a hatch, a curve read by its line, a point series - so a track
    // with no hatch does not sit beside the others with marks half their size. A track takes
    // the boxes whole or not at all: it takes them where a box leaves a name at least the
    // box's own width (a track of 11 mm or more), and a narrower track keeps the small marks,
    // where a hatch box is drawn only if the WHOLE name still fits beside it. A layout with no
    // hatch keeps the small marks everywhere. A name beside a box is made smaller before it is
    // cut, like any other.
    //
    // One size is the size of the mark's BOX. What is drawn in it is by the entry's kind
    // (`push_mark`): a stroke for a curve read by its line, a diamond for points, the filled box
    // for an entry read by its area.
    const HATCH_H: f64 = 2.4;
    const NAME_FLOOR: f64 = 1.5; // the smallest size a name is printed before it is cut
    const RAMP_STEP_W: f64 = 0.9;
    const RAMP_W: f64 = RAMP_STEP_W * HEADER_RAMP_BINS.len() as f64;
    // The lines are drawn in columns: one, the whole track, for value entries; a class key in as
    // many as it is laid in. Every column starts at the same line, so a shorter last column
    // ends early and does not hang from the bottom edge.
    let columns: Vec<(f64, f64, Vec<(usize, HeaderLine<'_>)>)> = if keyed {
        class_key_columns(key, tx0, tx1, boxed).into_iter().map(|(x0, x1, lines)| (x0, x1, lines.into_iter().enumerate().collect())).collect()
    } else {
        vec![(tx0, tx1, header_lines(&rows).into_iter().enumerate().collect())]
    };
    let count = columns.iter().map(|(_, _, lines)| lines.len()).max().unwrap_or(0);
    // The marks of a name: its ramp, its hatch, the width of the mark before the hatch and of
    // all its marks together. `big` says the plain mark of this track is a box of the hatch
    // box's size and not the small swatch.
    fn marks(row: &HeaderRow, room: f64, big: bool) -> (Option<&str>, Option<&(String, f64, &'static crate::layout::FillPattern)>, f64, f64) {
        let ramp = row.ramp.as_deref().filter(|_| room >= RAMP_W + SWATCH_GAP + 4.0);
        let box_fits = |before: f64| text_w(&row.name, NAME_FLOOR, false) <= room - before - HATCH_W - SWATCH_GAP;
        // A layer's hatch stands where its mark would, so among boxes it costs nothing more. A
        // curve read by its line shows its hatch in a SECOND box, drawn only where the whole
        // name still fits; where two boxes are too many, the line's mark gives way first.
        let (hatch, plain) = match (row.hatch.as_ref(), if big { HATCH_W } else { SWATCH_W }) {
            (Some(hatch), plain) if row.layer && (big || box_fits(0.0)) => (Some(hatch), plain),
            (Some(hatch), plain) if !row.layer && box_fits(plain + SWATCH_GAP) => (Some(hatch), plain),
            (Some(hatch), _) if !row.layer && box_fits(SWATCH_W + SWATCH_GAP) => (Some(hatch), SWATCH_W),
            (_, plain) => (None, plain),
        };
        let lead_w = if ramp.is_some() {
            RAMP_W
        } else if hatch.is_some() && row.layer {
            0.0
        } else {
            plain
        };
        (ramp, hatch, lead_w, lead_w + hatch.map_or(0.0, |_| HATCH_W + if lead_w > 0.0 { SWATCH_GAP } else { 0.0 }))
    }
    for (tx0, column_x1, lines) in columns {
        let room = (column_x1 - tx0) - 1.6;
        // Marks and names start at the left edge, and the names of a track start in ONE column,
        // after the widest marks of the track: a list read down its left edge, as a legend is. A
        // name too long for that column starts after its own marks instead, so lining the names up
        // never cuts one that fitted.
        let big = boxed && room - HATCH_W - SWATCH_GAP >= HATCH_W;
        let column = lines.iter().filter_map(|(_, line)| if let HeaderLine::Name(row) = line { Some(marks(row, room, big).3) } else { None }).fold(0.0, f64::max);
        for (index, line) in lines {
            let y = bot - 1.2 - HEADER_LINE_H * (count - 1 - index) as f64;
            match line {
                HeaderLine::Name(row) => {
                    if room < SWATCH_W {
                        continue;
                    }
                    let (ramp, hatch, lead_w, swatch_w) = marks(row, room, big);
                    let lead = if text_w(&row.name, NAME_FLOOR, false) <= room - column - SWATCH_GAP { column } else { swatch_w };
                    let name = fit_text(&row.name, 2.4, room - lead - SWATCH_GAP, NAME_FLOOR, false);
                    let x0 = tx0 + 0.8;
                    match ramp {
                        Some(palette) => {
                            for (step, bin) in HEADER_RAMP_BINS.iter().enumerate() {
                                let fill = palette_hex(Some(palette).filter(|name| !name.is_empty()), *bin);
                                ops.push(DrawOp::Rect { x: x0 + RAMP_STEP_W * step as f64, y: y - 1.6, w: RAMP_STEP_W, h: 1.5, fill: Some(fill), stroke: None, sw: 0.0 });
                            }
                            ops.push(DrawOp::Rect { x: x0, y: y - 1.6, w: RAMP_W, h: 1.5, fill: None, stroke: Some("#333333".into()), sw: 0.1 });
                        }
                        None if lead_w > 0.0 => {
                            let (w, h, top) = if lead_w > SWATCH_W { (HATCH_W, HATCH_H, y - 0.1 - HATCH_H) } else { (SWATCH_W, 1.5, y - 1.6) };
                            push_mark(ops, row, x0, top, w, h);
                        }
                        None => {}
                    }
                    if let Some((fill, opacity, pattern)) = hatch {
                        let (bx, by) = (x0 + swatch_w - HATCH_W, y - 0.1 - HATCH_H);
                        let pts = vec![(bx, by), (bx + HATCH_W, by), (bx + HATCH_W, by + HATCH_H), (bx, by + HATCH_H)];
                        push_shading(ops, pts, fill.clone(), *opacity, Some(*pattern));
                        ops.push(DrawOp::Rect { x: bx, y: by, w: HATCH_W, h: HATCH_H, fill: None, stroke: Some("#333333".into()), sw: 0.1 });
                    }
                    if let Some((text, size)) = name {
                        ops.push(DrawOp::Text { x: x0 + lead + SWATCH_GAP, y, size, anchor: Anchor::Start, color: "#111111".into(), bold: false, s: text });
                    }
                }
                HeaderLine::Scale(row) => ends(ops, row, y),
                HeaderLine::More(left_out) => dim(ops, y, format!("+{left_out} more")),
            }
        }
    }
}

/// The colour mark of a header entry, in the box every mark of its track has. A curve read by
/// its line is a stroke of that line across the box - its colour, thickness and dash; a point
/// series is the diamond its samples are printed as; an entry read by its area is the filled
/// box. The box is the same for all three, so the names beside them still start in one column.
fn push_mark(ops: &mut Vec<DrawOp>, row: &HeaderRow, x: f64, top: f64, w: f64, h: f64) {
    let mid = top + h / 2.0;
    match row.mark {
        Mark::Line { sw, dash } => ops.push(DrawOp::Poly { pts: vec![(x, mid), (x + w, mid)], stroke: row.color.clone(), sw: sw.min(h), dash }),
        Mark::Point => {
            let (cx, r) = (x + w / 2.0, POINT_R.min(h / 2.0));
            ops.push(DrawOp::Fill { pts: vec![(cx, mid - r), (cx + r, mid), (cx, mid + r), (cx - r, mid)], fill: row.color.clone(), opacity: 1.0 });
        }
        Mark::Area => ops.push(DrawOp::Rect { x, y: top, w, h, fill: Some(row.color.clone()), stroke: Some("#333333".into()), sw: 0.1 }),
    }
}

fn fmt_num(v: f32) -> String {
    if v == 0.0 {
        "0".into()
    } else if v.abs() >= 100.0 || v.fract().abs() < 1e-6 {
        format!("{v:.0}")
    } else if v.abs() < 0.01 {
        // Two decimals would print a permeability scale that starts at 0.001 as "0.00", an end
        // a log axis cannot have. As many decimals as the value needs, up to six.
        let text = format!("{v:.6}");
        text.trim_end_matches('0').to_string()
    } else {
        format!("{v:.2}")
    }
}

// ---------------------------------------------------------------------------
// SVG serializer.
// ---------------------------------------------------------------------------

/// A shading and, when the curve asks for one, its hatch over it.
fn push_shading(ops: &mut Vec<DrawOp>, pts: Vec<(f64, f64)>, fill: String, opacity: f64, pattern: Option<&'static crate::layout::FillPattern>) {
    match pattern {
        Some(pattern) => {
            ops.push(DrawOp::Fill { pts: pts.clone(), fill, opacity });
            ops.push(DrawOp::Hatch { pts, pattern: pattern.name });
        }
        None => ops.push(DrawOp::Fill { pts, fill, opacity }),
    }
}

/// The name a hatch tile has inside a PDF: this and the pattern's own name.
const PDF_PATTERN_PREFIX: &str = "SBP_";

/// The hatch tiles a page uses, as SVG patterns in millimetres. Empty when the page has none,
/// so a page with no hatch is the text it always was.
fn svg_pattern_defs(ops: &[DrawOp]) -> String {
    let k = crate::layout::MM_PER_CSS_PX;
    let ink = crate::layout::PATTERN_INK;
    let alpha = crate::layout::PATTERN_INK_OPACITY;
    let mut defs = String::new();
    for pattern in crate::layout::FILL_PATTERNS {
        if !ops.iter().any(|op| matches!(op, DrawOp::Hatch { pattern: name, .. } if *name == pattern.name)) {
            continue;
        }
        let _ = write!(defs, r##"<pattern id="sbpat-{}" patternUnits="userSpaceOnUse" width="{:.4}" height="{:.4}">"##, pattern.name, pattern.w * k, pattern.h * k);
        for [x1, y1, x2, y2] in pattern.segs {
            let _ = write!(defs, r##"<line x1="{:.4}" y1="{:.4}" x2="{:.4}" y2="{:.4}" stroke="{ink}" stroke-opacity="{alpha}" stroke-width="{:.4}" stroke-linecap="round"/>"##, x1 * k, y1 * k, x2 * k, y2 * k, crate::layout::PATTERN_STROKE_PX * k);
        }
        for [x, y, r] in pattern.dots {
            let _ = write!(defs, r##"<circle cx="{:.4}" cy="{:.4}" r="{:.4}" fill="{ink}" fill-opacity="{alpha}"/>"##, x * k, y * k, r * k);
        }
        defs.push_str("</pattern>");
    }
    if defs.is_empty() { defs } else { format!("<defs>{defs}</defs>") }
}

/// One hatch tile as a PDF tiling pattern. It is drawn in screen pixels and its matrix places
/// it on the page: one pixel is 0.75 point, and the tile counts down from the TOP of the page
/// (`page_h_pt`), as every other shape of the page does. A PDF fill has no transparency here
/// (see `blend_white`), so the ink is the colour the screen's ink has over white.
fn pdf_pattern_object(pattern: &crate::layout::FillPattern, page_h_pt: f64) -> String {
    let s = crate::layout::MM_PER_CSS_PX * PT_PER_MM;
    let (r, g, b) = blend_white(hex_rgb(crate::layout::PATTERN_INK), crate::layout::PATTERN_INK_OPACITY);
    let mut body = format!("{r:.3} {g:.3} {b:.3} RG\n{r:.3} {g:.3} {b:.3} rg\n1 J\n{:.2} w\n", crate::layout::PATTERN_STROKE_PX);
    for [x1, y1, x2, y2] in pattern.segs {
        let _ = write!(body, "{x1:.2} {y1:.2} m\n{x2:.2} {y2:.2} l\nS\n");
    }
    // A dot is a stroke of no length with round ends, which a PDF paints as a filled circle.
    for [x, y, radius] in pattern.dots {
        let _ = write!(body, "{:.2} w\n{x:.2} {y:.2} m\n{x:.2} {y:.2} l\nS\n", radius * 2.0);
    }
    format!(
        "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 {w:.2} {h:.2}] /XStep {w:.2} /YStep {h:.2} /Resources << >> /Matrix [{s:.4} 0 0 -{s:.4} 0 {page_h_pt:.2}] /Length {} >>\nstream\n{body}endstream",
        body.len(),
        w = pattern.w,
        h = pattern.h,
    )
}

pub(crate) fn svg_page(ops: &[DrawOp], pw: f64, ph: f64) -> String {
    let mut s = String::with_capacity(16 * 1024);
    let _ = write!(
        s,
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{pw}mm" height="{ph}mm" viewBox="0 0 {pw} {ph}" font-family="Helvetica, Arial, sans-serif">"##,
    );
    let _ = write!(s, r##"<rect x="0" y="0" width="{pw}" height="{ph}" fill="#ffffff"/>"##);
    s.push_str(&svg_pattern_defs(ops));
    for op in ops {
        match op {
            DrawOp::Rect { x, y, w, h, fill, stroke, sw } => {
                let fill = fill.as_deref().unwrap_or("none");
                let _ = write!(s, r##"<rect x="{x:.2}" y="{y:.2}" width="{w:.2}" height="{h:.2}" fill="{}""##, esc(fill));
                if let Some(st) = stroke {
                    let _ = write!(s, r##" stroke="{}" stroke-width="{sw}""##, esc(st));
                }
                s.push_str("/>");
            }
            DrawOp::Line { x1, y1, x2, y2, stroke, sw } => {
                let _ = write!(
                    s,
                    r##"<line x1="{x1:.2}" y1="{y1:.2}" x2="{x2:.2}" y2="{y2:.2}" stroke="{}" stroke-width="{sw}"/>"##,
                    esc(stroke),
                );
            }
            DrawOp::Image { x, y, w, h, img, cover } => {
                // Self-contained: the pixels ride in the file as a data URI, so an SVG handed
                // to a client opens with its plates intact rather than as broken links.
                // `slice` is SVG's own cover — it fills the box and clips, no clip path
                // needed; `none` is exact because the caller already fitted the box to the
                // picture's aspect ratio.
                let par = if *cover { "xMidYMid slice" } else { "none" };
                let b64 = B64.encode(&img.data);
                let _ = write!(
                    s,
                    r##"<image x="{x:.2}" y="{y:.2}" width="{w:.2}" height="{h:.2}" preserveAspectRatio="{par}" href="data:{0};base64,{b64}" xlink:href="data:{0};base64,{b64}"/>"##,
                    esc(&img.mime),
                );
            }
            DrawOp::Poly { pts, stroke, sw, dash } => {
                let mut d = String::new();
                for (i, (x, y)) in pts.iter().enumerate() {
                    let _ = write!(d, "{}{x:.2},{y:.2}", if i == 0 { "M" } else { " L" });
                }
                // A solid line writes exactly what it always did; the dash is one more attribute.
                let dashed = dash.map(|(on, off)| format!(r##" stroke-dasharray="{on:.2} {off:.2}""##)).unwrap_or_default();
                let _ = write!(
                    s,
                    r##"<path d="{d}" fill="none" stroke="{}" stroke-width="{sw}" stroke-linejoin="round"{dashed}/>"##,
                    esc(stroke),
                );
            }
            DrawOp::Fill { pts, fill, opacity } => {
                let mut d = String::new();
                for (i, (x, y)) in pts.iter().enumerate() {
                    let _ = write!(d, "{}{x:.2},{y:.2}", if i == 0 { "M" } else { " L" });
                }
                d.push_str(" Z");
                let _ = write!(s, r##"<path d="{d}" fill="{}" fill-opacity="{opacity:.3}" stroke="none"/>"##, esc(fill));
            }
            DrawOp::Hatch { pts, pattern } => {
                let mut d = String::new();
                for (i, (x, y)) in pts.iter().enumerate() {
                    let _ = write!(d, "{}{x:.2},{y:.2}", if i == 0 { "M" } else { " L" });
                }
                d.push_str(" Z");
                let _ = write!(s, r##"<path d="{d}" fill="url(#sbpat-{pattern})" stroke="none"/>"##);
            }
            DrawOp::Text { x, y, size, anchor, color, bold, s: txt } => {
                let anc = match anchor {
                    Anchor::Start => "start",
                    Anchor::Middle => "middle",
                    Anchor::End => "end",
                };
                let weight = if *bold { r##" font-weight="bold""## } else { "" };
                let _ = write!(
                    s,
                    r##"<text x="{x:.2}" y="{y:.2}" font-size="{size}" text-anchor="{anc}"{weight} fill="{}">{}</text>"##,
                    esc(color),
                    esc(txt),
                );
            }
            DrawOp::TextUp { x, y, size, color, bold, s: txt } => {
                let weight = if *bold { r##" font-weight="bold""## } else { "" };
                let _ = write!(
                    s,
                    r##"<text x="{x:.2}" y="{y:.2}" font-size="{size}" transform="rotate(-90 {x:.2} {y:.2})"{weight} fill="{}">{}</text>"##,
                    esc(color),
                    esc(txt),
                );
            }
        }
    }
    s.push_str("</svg>");
    s
}

// ---------------------------------------------------------------------------
// PDF serializer (hand-rolled, base-14 Helvetica — no font files embedded).
// ---------------------------------------------------------------------------

/// Parses "#rgb" / "#rrggbb" to normalized (r,g,b). Defaults to black on bad input.
fn hex_rgb(c: &str) -> (f64, f64, f64) {
    let h = c.trim_start_matches('#');
    // A typed colour that is not plain hex prints black. It is sliced by bytes below, and a byte
    // position inside a character would stop the whole export.
    if !h.is_ascii() {
        return (0.0, 0.0, 0.0);
    }
    let (r, g, b) = match h.len() {
        3 => {
            let p = |i: usize| u8::from_str_radix(&h[i..i + 1].repeat(2), 16).unwrap_or(0);
            (p(0), p(1), p(2))
        }
        6 => {
            let p = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(0);
            (p(0), p(2), p(4))
        }
        _ => (0, 0, 0),
    };
    (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0)
}

/// Alpha-blends a colour toward white (PDF fill without an ExtGState alpha channel).
fn blend_white((r, g, b): (f64, f64, f64), opacity: f64) -> (f64, f64, f64) {
    let o = opacity.clamp(0.0, 1.0);
    (r * o + (1.0 - o), g * o + (1.0 - o), b * o + (1.0 - o))
}

fn pdf_escape(s: &str) -> String {
    // Keep it to ASCII (Helvetica/WinAnsi); replace non-ASCII with '-'.
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            c if c.is_ascii() => out.push(c),
            _ => out.push('-'),
        }
    }
    out
}

/// What a back-end draws in place of a picture it cannot carry: a framed box naming the plate.
///
/// Never a silent gap — a client deliverable has to be checkable against the delivery list, and
/// an empty space reads as "no plate at this depth" rather than as "your PDF writer cannot take
/// a PNG". Kept as draw-ops rather than as content-stream text so it goes through the very same
/// Rect and Text emitters every other frame does.
fn unembeddable_frame(x: f64, y: f64, w: f64, h: f64, name: &str) -> [DrawOp; 2] {
    [
        DrawOp::Rect {
            x,
            y,
            w,
            h,
            fill: Some("#f2efe9".into()),
            stroke: Some("#b0413e".into()),
            sw: 0.25,
        },
        DrawOp::Text {
            x: x + w / 2.0,
            y: y + h / 2.0,
            size: 2.2,
            anchor: Anchor::Middle,
            color: "#b0413e".into(),
            bold: false,
            s: format!("{name} — not embeddable"),
        },
    ]
}

/// Builds one page's PDF content stream from its draw-ops. mm→pt with a top-left→bottom-left
/// y-flip so the page reads the same as the SVG.
pub(crate) fn pdf_content(ops: &[DrawOp], _pw: f64, ph: f64) -> String {
    let mut s = String::with_capacity(16 * 1024);
    let tx = |x: f64| x * PT_PER_MM;
    let ty = |y: f64| (ph - y) * PT_PER_MM;

    for op in ops {
        match op {
            DrawOp::Rect { x, y, w, h, fill, stroke, sw } => {
                // PDF rect origin is the lower-left corner.
                let x0 = tx(*x);
                let y0 = ty(*y + *h);
                let (wp, hp) = (w * PT_PER_MM, h * PT_PER_MM);
                if let Some(f) = fill {
                    let (r, g, b) = hex_rgb(f);
                    let _ = write!(s, "{r:.3} {g:.3} {b:.3} rg\n{x0:.2} {y0:.2} {wp:.2} {hp:.2} re f\n");
                }
                if let Some(st) = stroke {
                    let (r, g, b) = hex_rgb(st);
                    let _ = write!(
                        s,
                        "{r:.3} {g:.3} {b:.3} RG\n{:.3} w\n{x0:.2} {y0:.2} {wp:.2} {hp:.2} re S\n",
                        sw * PT_PER_MM,
                    );
                }
            }
            DrawOp::Line { x1, y1, x2, y2, stroke, sw } => {
                let (r, g, b) = hex_rgb(stroke);
                let _ = write!(
                    s,
                    "{r:.3} {g:.3} {b:.3} RG\n{:.3} w\n{:.2} {:.2} m {:.2} {:.2} l S\n",
                    sw * PT_PER_MM,
                    tx(*x1),
                    ty(*y1),
                    tx(*x2),
                    ty(*y2),
                );
            }
            DrawOp::Image { x, y, w, h, img, .. } if !img.pdf_embeddable() => {
                // This writer encodes JPEG and nothing else, so the plate becomes a named
                // frame HERE — the SVG back-end, which has no such limit, still gets the
                // picture. Recursed through the same emitters so the frame cannot drift from
                // the ordinary Rect and Text it is made of.
                s.push_str(&pdf_content(&unembeddable_frame(*x, *y, *w, *h, &img.name), _pw, ph));
            }
            DrawOp::Image { x, y, w, h, img, cover } => {
                // An image XObject is drawn into the UNIT square, so the `cm` matrix carries
                // the whole placement: width, height, and the lower-left corner in points.
                let (bx, by) = (tx(*x), ty(*y + *h));
                let (bw, bh) = (w * PT_PER_MM, h * PT_PER_MM);
                s.push_str("q\n");
                let (dw, dh, dx, dy) = if *cover {
                    // Clip to the box, then overscale the picture until it covers, centred —
                    // the same crop SVG's `slice` produces, so the two exports agree.
                    let _ = write!(s, "{bx:.2} {by:.2} {bw:.2} {bh:.2} re W n\n");
                    let aspect = img.px_h as f64 / img.px_w.max(1) as f64;
                    let (mut dw, mut dh) = (bw, bw * aspect);
                    if dh < bh {
                        dh = bh;
                        dw = bh / aspect.max(1e-6);
                    }
                    (dw, dh, bx + (bw - dw) / 2.0, by + (bh - dh) / 2.0)
                } else {
                    (bw, bh, bx, by)
                };
                let _ = write!(s, "{dw:.2} 0 0 {dh:.2} {dx:.2} {dy:.2} cm\n/Im{} Do\nQ\n", img.id);
            }
            DrawOp::Poly { pts, stroke, sw, dash } => {
                if pts.len() < 2 {
                    continue;
                }
                let (r, g, b) = hex_rgb(stroke);
                let _ = write!(s, "{r:.3} {g:.3} {b:.3} RG\n{:.3} w\n1 j\n", sw * PT_PER_MM);
                // The dash is graphics state, so it is set for this path and cleared after it;
                // a solid line writes neither operator and the page is what it always was.
                if let Some((on, off)) = dash {
                    let _ = write!(s, "[{:.2} {:.2}] 0 d\n", on * PT_PER_MM, off * PT_PER_MM);
                }
                for (i, (x, y)) in pts.iter().enumerate() {
                    let _ = write!(s, "{:.2} {:.2} {}\n", tx(*x), ty(*y), if i == 0 { "m" } else { "l" });
                }
                s.push_str("S\n");
                if dash.is_some() {
                    s.push_str("[] 0 d\n");
                }
            }
            DrawOp::Fill { pts, fill, opacity } => {
                if pts.len() < 3 {
                    continue;
                }
                let (r, g, b) = blend_white(hex_rgb(fill), *opacity);
                let _ = write!(s, "{r:.3} {g:.3} {b:.3} rg\n");
                for (i, (x, y)) in pts.iter().enumerate() {
                    let _ = write!(s, "{:.2} {:.2} {}\n", tx(*x), ty(*y), if i == 0 { "m" } else { "l" });
                }
                s.push_str("f\n");
            }
            DrawOp::Hatch { pts, pattern } => {
                if pts.len() < 3 {
                    continue;
                }
                // The tile is a pattern object of the file (see `assemble_pdf_with_images`); the
                // fill colour after it is set again by the next shape's own `rg`.
                let _ = write!(s, "/Pattern cs /{PDF_PATTERN_PREFIX}{pattern} scn\n");
                for (i, (x, y)) in pts.iter().enumerate() {
                    let _ = write!(s, "{:.2} {:.2} {}\n", tx(*x), ty(*y), if i == 0 { "m" } else { "l" });
                }
                s.push_str("f\n");
            }
            DrawOp::Text { x, y, size, anchor, color, bold, s: txt } => {
                let (r, g, b) = hex_rgb(color);
                let size_pt = size * PT_PER_MM;
                // The PDF has to be told where a text starts, so a centred or right-aligned one
                // needs its width: the face's own, by the rule the header fit uses, over the
                // characters this writer really emits (a character outside ASCII goes out as a
                // hyphen, see `pdf_escape`).
                let emitted: String = txt.chars().map(|ch| if ch.is_ascii() { ch } else { '-' }).collect();
                let width = text_w(&emitted, size_pt, *bold);
                let x_pt = match anchor {
                    Anchor::Start => tx(*x),
                    Anchor::Middle => tx(*x) - width / 2.0,
                    Anchor::End => tx(*x) - width,
                };
                let font = if *bold { "/F2" } else { "/F1" };
                let _ = write!(
                    s,
                    "BT {font} {size_pt:.2} Tf\n{r:.3} {g:.3} {b:.3} rg\n{x_pt:.2} {:.2} Td\n({}) Tj\nET\n",
                    ty(*y),
                    pdf_escape(txt),
                );
            }
            DrawOp::TextUp { x, y, size, color, bold, s: txt } => {
                // The same quarter turn as the SVG's: a text matrix that sends the writing
                // direction up the page, placed where the text starts.
                let (r, g, b) = hex_rgb(color);
                let size_pt = size * PT_PER_MM;
                let font = if *bold { "/F2" } else { "/F1" };
                let _ = write!(
                    s,
                    "BT {font} {size_pt:.2} Tf\n{r:.3} {g:.3} {b:.3} rg\n0 1 -1 0 {:.2} {:.2} Tm\n({}) Tj\nET\n",
                    tx(*x),
                    ty(*y),
                    pdf_escape(txt),
                );
            }
        }
    }
    s
}

/// Gathers every distinct picture referenced by a render's pages, ordered by the id the
/// content streams already wrote (`/Im{id}`), so the resources dictionary can be built from
/// the draw-ops alone rather than threaded through every caller.
pub(crate) fn collect_images(pages: &[&[DrawOp]]) -> Vec<std::sync::Arc<PrintImage>> {
    let mut seen: HashMap<usize, std::sync::Arc<PrintImage>> = HashMap::new();
    for ops in pages {
        for op in ops.iter() {
            if let DrawOp::Image { img, .. } = op {
                // Only what the content stream actually referenced: `pdf_content` draws a
                // named frame for anything else, so an XObject for it would be an unreferenced
                // object carrying the whole picture's bytes.
                if img.pdf_embeddable() {
                    seen.entry(img.id).or_insert_with(|| img.clone());
                }
            }
        }
    }
    let mut out: Vec<_> = seen.into_values().collect();
    out.sort_by_key(|i| i.id);
    out
}

/// Assembles per-page content streams into a single multi-page PDF document.
pub(crate) fn assemble_pdf(streams: &[String], pw: f64, ph: f64) -> Vec<u8> {
    assemble_pdf_with_images(streams, pw, ph, &[])
}

/// As [`assemble_pdf`], plus image XObjects for any picture the pages draw.
///
/// The object bodies are BYTES rather than a String: a JPEG stream is not valid UTF-8, and
/// re-encoding it (base64, hex) would inflate a photographed core by a third for nothing.
/// JPEG bytes go in untouched under `/DCTDecode` — the PDF reader runs the same decoder the
/// camera's file already expects, so nothing is recompressed and nothing is lost.
pub(crate) fn assemble_pdf_with_images(
    streams: &[String],
    pw: f64,
    ph: f64,
    images: &[std::sync::Arc<PrintImage>],
) -> Vec<u8> {
    let wp = pw * PT_PER_MM;
    let hp = ph * PT_PER_MM;
    let n = streams.len();

    // Object ids: 1 catalog, 2 pages, 3 F1, 4 F2, then one per image, then per page
    // (content, page). Images come before the pages so a page can reference them by id.
    let n_fixed = 4;
    let mut objects: Vec<Vec<u8>> = Vec::new(); // body of each object, in id order

    // 1: Catalog
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());

    // 2: Pages (kids filled below)
    let first_page_obj = n_fixed + images.len() + 1;
    let mut kids = String::new();
    for i in 0..n {
        let page_id = first_page_obj + 2 * i + 1; // content then page
        let _ = write!(kids, "{page_id} 0 R ");
    }
    objects.push(format!("<< /Type /Pages /Kids [ {}] /Count {} >>", kids.trim_end(), n).into_bytes());

    // 3, 4: fonts
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec());
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>".to_vec());

    // Image XObjects, in id order, so object id = n_fixed + 1 + position.
    let mut xobjects = String::new();
    for (pos, img) in images.iter().enumerate() {
        let obj_id = n_fixed + 1 + pos;
        let _ = write!(xobjects, "/Im{} {obj_id} 0 R ", img.id);
        // Adobe's CMYK JPEGs store inverted values; the Decode array puts them back. Grey
        // and RGB need nothing. Anything not JPEG never reaches here (see draw_image_series).
        let (space, decode) = match img.components {
            1 => ("/DeviceGray", ""),
            4 => ("/DeviceCMYK", " /Decode [1 0 1 0 1 0 1 0]"),
            _ => ("/DeviceRGB", ""),
        };
        let head = format!(
            "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace {space} \
             /BitsPerComponent 8 /Filter /DCTDecode{decode} /Length {} >>\nstream\n",
            img.px_w,
            img.px_h,
            img.data.len(),
        );
        let mut body = head.into_bytes();
        body.extend_from_slice(&img.data);
        body.extend_from_slice(b"\nendstream");
        objects.push(body);
    }
    // The hatch tiles the pages paint with, found by the name a page writes. They are objects
    // AFTER the last page, so a file with no hatch has the objects, the numbers and the bytes
    // it always had.
    let used_patterns: Vec<&crate::layout::FillPattern> = crate::layout::FILL_PATTERNS
        .iter()
        .filter(|pattern| streams.iter().any(|stream| stream.contains(&format!("/{PDF_PATTERN_PREFIX}{} scn", pattern.name))))
        .collect();
    let first_pattern_obj = first_page_obj + 2 * n;
    let mut pattern_names = String::new();
    for (pos, pattern) in used_patterns.iter().enumerate() {
        let _ = write!(pattern_names, "/{PDF_PATTERN_PREFIX}{} {} 0 R ", pattern.name, first_pattern_obj + pos);
    }
    let mut resource_parts = String::from("/Font << /F1 3 0 R /F2 4 0 R >>");
    if !xobjects.is_empty() {
        let _ = write!(resource_parts, " /XObject << {} >>", xobjects.trim_end());
    }
    if !pattern_names.is_empty() {
        let _ = write!(resource_parts, " /Pattern << {} >>", pattern_names.trim_end());
    }
    let resources = format!("/Resources << {resource_parts} >>");

    // Per page: content stream object then page object.
    for (i, stream) in streams.iter().enumerate() {
        let content_id = first_page_obj + 2 * i;
        objects.push(format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()).into_bytes());
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {wp:.2} {hp:.2}] \
                 {resources} /Contents {content_id} 0 R >>",
            )
            .into_bytes(),
        );
    }

    for pattern in &used_patterns {
        objects.push(pdf_pattern_object(pattern, hp).into_bytes());
    }

    // Serialize with a cross-reference table.
    let mut out: Vec<u8> = Vec::with_capacity(64 * 1024);
    out.extend_from_slice("%PDF-1.7\n%\u{00e2}\u{00e3}\u{00cf}\u{00d3}\n".as_bytes());
    let mut offsets = vec![0usize; objects.len() + 1];
    for (i, body) in objects.iter().enumerate() {
        offsets[i + 1] = out.len();
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_pos = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for i in 1..=objects.len() {
        out.extend_from_slice(format!("{:010} 00000 n \n", offsets[i]).as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            objects.len() + 1,
        )
        .as_bytes(),
    );
    out
}

/// Wraps a single frontend-built content stream as a one-page PDF sized `w_pt`×`h_pt`.
///
/// The stream must already be in PDF user space — points, bottom-left origin, `/F1` (Helvetica)
/// / `/F2` (Helvetica-Bold) for text — exactly what the browser-side `PdfRecorder` in
/// `pdfExport.ts` emits for a single Canvas-2D chart. Reusing [`assemble_pdf`] keeps all the
/// document scaffolding (catalog, xref offsets, font objects) in one tested place; the page
/// size round-trips through mm because `assemble_pdf` multiplies it straight back by `PT_PER_MM`.
pub(crate) fn assemble_single_page_pdf(content: &str, w_pt: f64, h_pt: f64) -> Vec<u8> {
    assemble_pdf(&[content.to_string()], w_pt / PT_PER_MM, h_pt / PT_PER_MM)
}

#[cfg(test)]
mod tests {

    /// The screen and the print must not disagree about which colour is which facies.
    ///
    /// `FACIES_PALETTE` and the reject grey are declared TWICE - here for the print path and in
    /// `src/ui/plotCanvas.ts` for the screen - and until now a comment on each was the only thing
    /// holding them together. A hand-desync is invisible in review and produces a WRONG
    /// DELIVERABLE: the log view shows facies 3 in red, the PDF prints facies 3 in blue, and the
    /// report's own legend is then a lie about the rock. Nothing else in the pipeline can catch it,
    /// because both halves are internally consistent.
    ///
    /// Pinned rather than merged into one source: a Rust `const` array cannot read a `.ts` file at
    /// compile time without a build script, and cross-file `include_str!` pinning is already this
    /// repo's idiom for exactly this problem (`the_gr_ladder_ships_verbatim_in_both_homes`).
    ///
    /// Pinned from BOTH sides. Equality alone would be satisfied by a lazy "make them agree" that
    /// collapsed the palette onto the reject grey, so the second half requires the reject colour to
    /// stay OUTSIDE the palette - which is the whole reason it exists (SB-MLA-021: a rejected
    /// sample must not be paintable as a legitimate cluster).
    #[test]
    fn the_screen_and_the_print_paint_the_same_facies_the_same_colour() {
        let ts = include_str!("../../src/ui/plotCanvas.ts").replace("\r\n", "\n");

        let after = |src: &str, marker: &str| -> String {
            let at = src.find(marker).unwrap_or_else(|| panic!("plotCanvas.ts lost {marker}"));
            src[at + marker.len()..].split(';').next().unwrap().to_string()
        };

        // Every #rrggbb the TS palette literal carries, in source order.
        let palette_src = after(&ts, "export const FACIES_PALETTE: string[] =");
        let screen: Vec<String> = palette_src
            .split('"')
            .filter(|s| s.starts_with('#') && s.len() == 7)
            .map(|s| s.to_ascii_lowercase())
            .collect();

        assert_eq!(
            screen.len(),
            FACIES_PALETTE.len(),
            "the two palettes are different LENGTHS: screen {} vs print {} - a class the screen \
             colours would wrap onto a different colour in the PDF",
            screen.len(),
            FACIES_PALETTE.len(),
        );
        for (i, (s, p)) in screen.iter().zip(FACIES_PALETTE.iter()).enumerate() {
            assert_eq!(
                s.as_str(),
                p.to_ascii_lowercase(),
                "facies {i} is {s} on screen and {p} in print",
            );
        }

        let reject_src = after(&ts, "export const REJECT_COLOR =");
        let screen_reject = reject_src
            .split('"')
            .find(|s| s.starts_with('#'))
            .expect("plotCanvas.ts declares a reject colour")
            .to_ascii_lowercase();
        assert_eq!(
            screen_reject,
            FACIES_REJECT_COLOR.to_ascii_lowercase(),
            "a REJECTED sample is a different grey on screen than in print",
        );

        // The other side: the reject grey must stay outside the palette, or "make them agree"
        // could be satisfied by erasing the distinction the colour exists to draw.
        assert!(
            !FACIES_PALETTE.iter().any(|c| c.eq_ignore_ascii_case(FACIES_REJECT_COLOR)),
            "the reject grey has become one of the cluster colours",
        );
        assert!(
            !screen.iter().any(|c| c.eq_ignore_ascii_case(FACIES_REJECT_COLOR)),
            "the reject grey has become one of the screen cluster colours",
        );
    }

    /// AUDIT-2026-08-20 finding 21. Where a LOG track has NO position is decided twice - here in
    /// `value_frac` for the print, and in `plotCanvas.ts::valueFrac` for the screen - and the
    /// finding was that the two disagreed: the screen clamped where the print broke, and a track
    /// whose minimum was 0 printed nothing while the screen still drew.
    ///
    /// They agree today, condition for condition, and the 2026-09-01 backlog pass could not tell
    /// whether that was a fix or a coincidence, because nothing held them together. This is what
    /// holds them - the `the_screen_and_the_print_paint_the_same_facies_the_same_colour` idiom
    /// applied to the other rule those two files both own.
    ///
    /// A disagreement is a wrong deliverable of the quietest kind. The log view shows a
    /// resistivity curve, the PDF prints an empty track, both halves are internally consistent,
    /// and nothing downstream can catch it - the reader's only clue is a gap where rock was.
    ///
    /// Pinned from BOTH sides: "make them agree" is satisfied perfectly by a pair that never
    /// returns a position at all, so the second half requires a legitimate reading to still land,
    /// and to land in the right place.
    #[test]
    fn the_screen_and_the_print_agree_on_where_a_log_track_has_no_position() {
        // A non-positive VALUE has no logarithm, so it is a gap - not a sample clamped to an edge.
        assert!(value_frac(0.0, 0.2, 2000.0, ScaleType::Log).is_none());
        assert!(value_frac(-1.0, 0.2, 2000.0, ScaleType::Log).is_none());
        // A non-positive SCALE END has none either, so the whole track has no position - which is
        // the "min = 0 prints nothing" half of the finding, and it must be true of both or neither.
        assert!(value_frac(10.0, 0.0, 2000.0, ScaleType::Log).is_none());
        assert!(value_frac(10.0, 0.2, 0.0, ScaleType::Log).is_none());
        // A scale with no span cannot place anything.
        assert!(value_frac(10.0, 2.0, 2.0, ScaleType::Log).is_none());

        // The other side: a legitimate reading still lands, and lands where it belongs. A pair
        // that agreed by refusing everything would satisfy every assertion above.
        let f = value_frac(20.0, 0.2, 2000.0, ScaleType::Log)
            .expect("a positive reading inside a positive scale has a position");
        assert!((f - 0.5).abs() < 1e-9, "20 is the geometric middle of 0.2 to 2000, got {f}");

        // And the screen decides it the same way. Read rather than merged: a Rust `fn` cannot call
        // a `.ts` one, and cross-file pinning is already this repo's answer to that.
        let ts = include_str!("../../src/ui/plotCanvas.ts").replace("\r\n", "\n");
        let at = ts.find("export function valueFrac").expect("plotCanvas.ts declares valueFrac");
        // Taken by CHARS, never by byte offset - this file carries non-ASCII and a fixed byte
        // window can land mid-character.
        let body: String = ts[at..].chars().take(900).collect();
        assert!(
            body.contains("if (v <= 0 || min <= 0 || max <= 0) return null;"),
            "the screen no longer refuses a non-positive value or scale end on a log axis, so it \
             will draw a curve where the print prints an empty track. Screen body: {body}"
        );
        assert!(
            body.contains("Math.log(max) - Math.log(min)"),
            "the screen must still PLACE a valid log reading, not merely refuse the bad ones",
        );

        // Neither side places a value or a scale end that is not finite: infinity is not a
        // reading, and until 2026-09-02 the print clamped one to the track edge while the screen
        // left a gap.
        assert!(value_frac(f32::INFINITY, 0.0, 1.0, ScaleType::Linear).is_none());
        assert!(value_frac(f32::NEG_INFINITY, 0.2, 2000.0, ScaleType::Log).is_none());
        assert!(value_frac(0.5, f32::NAN, 1.0, ScaleType::Linear).is_none());
        assert!(value_frac(10.0, 0.2, f32::INFINITY, ScaleType::Log).is_none());
        assert!(
            body.contains("!Number.isFinite(min) || !Number.isFinite(max)"),
            "the screen must refuse a scale end that is not a number, as the print does",
        );

        // And every screen BUILDER of a log track asks that one function, rather than keeping
        // log arithmetic of its own. The 2026-09-02 closure critique found three that still
        // substituted 1e-6 before the logarithm - the crossover fill, the point tracks and the
        // core overlay - so a track whose minimum was 0 shaded on screen while the PDF left it
        // empty, and a point series left at its seeded minimum of 0 drew plugs on screen and
        // printed none; the review of that fix found a fourth, the array tracks, right by
        // coincidence rather than by construction. The shipped substitution had one spelling
        // and is refused file-wide; each builder is then read on its own, from its declaration
        // to its closing brace, and must take no logarithm of its own while asking valueFrac.
        let renderer = include_str!("../../src/LogCanvasRenderer.ts").replace("\r\n", "\n");
        let panel = include_str!("../../src/ui/logViewPanel.ts").replace("\r\n", "\n");
        // The renderer's two builders share one helper, `ndcX`, which is the one that asks; a
        // builder may call either, and the helper itself must still ask.
        let helper = renderer.find("function ndcX(").expect("LogCanvasRenderer.ts declares ndcX");
        let helper_body: String = renderer[helper..].chars().take(600).collect();
        assert!(
            helper_body.contains("valueFrac("),
            "ndcX no longer asks valueFrac where a value sits, so neither renderer builder does",
        );
        for (file, src) in [("LogCanvasRenderer.ts", &renderer), ("logViewPanel.ts", &panel)] {
            assert!(
                !src.contains("Math.log10(Math.max("),
                "{file} substitutes a floor before a logarithm again, so it will place a value the print says has no position",
            );
        }
        for (file, src, builder) in [
            ("LogCanvasRenderer.ts", &renderer, "private buildCurveGeometry("),
            ("LogCanvasRenderer.ts", &renderer, "private buildCrossoverGeometries("),
            ("logViewPanel.ts", &panel, "private drawCoreOverlay("),
            ("logViewPanel.ts", &panel, "private drawPointTracks("),
            ("logViewPanel.ts", &panel, "private drawArrayTracks("),
        ] {
            let at = src.find(builder).unwrap_or_else(|| panic!("{file} declares {builder}"));
            let rest = &src[at..];
            // A class method closes at two-space indent; the first such brace after the
            // declaration is the builder's own, so the window is the builder and nothing past it.
            // The needle is a line holding only a closing brace. It is built from a character so this
            // test module keeps its braces balanced for `core_ancestry_tests::production_rust`.
            let end = rest.find(&format!("\n  {}\n", '}')).map(|e| e + 5).unwrap_or(rest.len());
            let body = &rest[..end];
            assert!(
                body.contains("valueFrac(") || body.contains("ndcX("),
                "{file}: {builder} no longer asks valueFrac (or ndcX) where a value sits",
            );
            assert!(
                !body.contains("Math.log10(") && !body.contains("Math.log("),
                "{file}: {builder} takes a logarithm of its own instead of asking valueFrac",
            );
        }
    }

    /// A colour theme recolours the APPLICATION, never the DATA.
    ///
    /// `--accent`/`--accent2` are chrome and every colour theme re-rolls them, so painting a
    /// plotted mark with one made the SAME crossplot overlay measure 1.66:1 on `color-1` and
    /// 8.22:1 on `color-2` - one curve, legible on one theme and nearly invisible on the next.
    /// The data-series tokens exist to be theme-independent, which is only true if no theme block
    /// redefines them. This is the `--brand` discipline (declared once at `:root`, never inside a
    /// `[data-theme]` block) applied to the plot's data colours.
    ///
    /// `dark` and the system-dark block MAY override, and that is not an exception: the plot
    /// GROUND genuinely flips there, so a fixed foreground could not clear contrast on both. The
    /// five colour themes all draw on a light ground and have no such claim - exactly the latitude
    /// `--plot-grid` already takes.
    #[test]
    fn no_colour_theme_re_rolls_the_plot_data_colours() {
        let css = include_str!("../../src/styles.css").replace("\r\n", "\n");
        // Built from its code point rather than written as a literal: `core_ancestry_tests::
        // production_rust` separates production from test code by counting braces TEXTUALLY, and a
        // lone closing brace in a string here would end its skip early (CLAUDE.md rule 5).
        let close = char::from_u32(125).expect("U+007D");

        assert!(
            css.contains("--plot-series-1:") && css.contains("--plot-series-2:"),
            "the data-series tokens must be declared",
        );

        let mut checked = 0;
        for chunk in css.split(close) {
            // Each chunk ends with one rule body; its selector is whatever preceded the body.
            let Some(open) = chunk.rfind('{') else { continue };
            let (selector, body) = chunk.split_at(open);
            let selector = selector.rsplit('\n').next().unwrap_or(selector);
            for theme in ["color-1", "color-2", "color-3", "color-4", "white"] {
                if selector.contains(&format!("[data-theme=\"{theme}\"]")) {
                    checked += 1;
                    assert!(
                        !body.contains("--plot-series-"),
                        "theme {theme} re-rolls a plot data colour; a theme recolours the \
                         application, never the data",
                    );
                }
            }
        }
        assert_eq!(checked, 5, "all five colour themes must be inspected, not fewer");
    }
    use super::*;
    use crate::db;
    use crate::layout::standard_layout;
    use uuid::Uuid;

    fn seed_well(conn: &Connection) -> String {
        db::create_schema(conn).unwrap();
        let wid = Uuid::new_v4();
        db::insert_well(conn, wid, "SANDI-COMPOSITE", Some("Sandi Field"), Some(1800.0), Some(25.0)).unwrap();
        let w = wid.to_string();
        let n = 400;
        let depths: Vec<f32> = (0..n).map(|i| 1000.0 + i as f32 * 0.5).collect();
        let gr: Vec<f32> = (0..n).map(|i| 40.0 + 60.0 * ((i as f32 / 20.0).sin() * 0.5 + 0.5)).collect();
        let res: Vec<f32> = (0..n).map(|i| 1.0 + (i % 50) as f32).collect();
        let nphi: Vec<f32> = vec![0.25; n];
        let rhob: Vec<f32> = vec![2.4; n];
        db::insert_standard_curves(conn, wid, depths, gr, res, nphi, rhob, vec![f32::NAN; n], vec![f32::NAN; n]).unwrap();
        db::upsert_top(conn, &w, "Top Reservoir", 1050.0, Some("#b0413e")).unwrap();
        db::upsert_md_zone(conn, &w, "ZoneA", 1040.0, 1120.0).unwrap();
        w
    }

    fn full_spec(w: String, scale: u32, page: PageSize) -> CompositeSpec {
        CompositeSpec { well_id: w, layout: standard_layout(), depth_top: None, depth_bottom: None, scale, page_size: page, temp_display: None }
    }

    /// A minimal saved curve style — deliberately built from the JSON a PRE-crossover layout
    /// would have stored, so these tests also prove the new display fields are optional.
    fn saved_style(name: &str) -> crate::layout::CurveStyle {
        serde_json::from_value(serde_json::json!({
            "curve_name": name, "color": "#000000", "min": 0.0, "max": 1.0
        }))
        .unwrap()
    }

    /// Page coordinates come from f32 samples widened to f64, so they land a few ULPs off a
    /// round number. Round to micro-millimetres — far finer than any printer — so these
    /// geometry tests can compare exact expected corners.
    fn round_pts(pts: &[(f64, f64)]) -> Vec<(f64, f64)> {
        pts.iter().map(|(x, y)| ((x * 1e6).round() / 1e6, (y * 1e6).round() / 1e6)).collect()
    }

    fn fills(ops: &[DrawOp]) -> Vec<(String, Vec<(f64, f64)>)> {
        ops.iter()
            .filter_map(|o| match o {
                DrawOp::Fill { pts, fill, .. } => Some((fill.clone(), round_pts(pts))),
                _ => None,
            })
            .collect()
    }

    fn line_pts(ops: &[DrawOp]) -> Vec<(f64, f64)> {
        ops.iter()
            .find_map(|o| match o {
                DrawOp::Poly { pts, .. } => Some(round_pts(pts)),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn layouts_saved_before_crossover_still_load() {
        let cs = saved_style("GR");
        assert!(cs.draw_style.is_none() && cs.fill_to.is_none() && cs.fill_color2.is_none());
    }

    /// A set-qualified layout is a source-identity contract in every renderer, not only the
    /// interactive WebGPU view. Give the imported GR a disjoint depth interval so falling back
    /// to the standard GR cannot accidentally satisfy the requested print window.
    #[test]
    fn composite_renders_explicit_set_on_its_native_depth_grid() {
        let conn = Connection::open_in_memory().unwrap();
        let well = seed_well(&conn);
        let curve_id = db::upsert_curve_meta(
            &conn,
            &well,
            "WIRE_1",
            "GR",
            Some("GAPI"),
            Some("GR"),
            Some("LAS import"),
            None,
        )
        .unwrap();
        db::insert_curve_samples(
            &conn,
            &curve_id,
            &[2000.0, 2000.5, 2001.0, 2001.5],
            &[80.0, 85.0, 90.0, 95.0],
        )
        .unwrap();
        let layout: crate::layout::Layout = serde_json::from_value(serde_json::json!({
            "name": "Native set print",
            "tracks": [{
                "title": "GR",
                "width_weight": 1.0,
                "scale_type": "linear",
                "curves": [{
                    "curve_name": "GR",
                    "set_name": "WIRE_1",
                    "color": "#2e7d32",
                    "min": 0.0,
                    "max": 150.0
                }]
            }]
        }))
        .unwrap();
        let spec = CompositeSpec {
            well_id: well,
            layout,
            depth_top: Some(2000.0),
            depth_bottom: Some(2001.5),
            scale: 500,
            page_size: PageSize::A4, temp_display: None,
        };

        let (pages, _, _, _) = render_pages(&conn, &spec)
            .expect("set-qualified composite must use the imported set's native interval");
        assert!(
            pages
                .iter()
                .flat_map(|page| page.ops.iter())
                .any(|op| matches!(op, DrawOp::Poly { .. })),
            "the explicit imported curve is rendered"
        );
    }

    /// T-AUX-07, the compatibility half. `layouts_saved_before_crossover_still_load` above covers
    /// the CurveStyle fields; this covers the field the diagram feature added to the TRACK, which
    /// is the one that would break every layout the user has ever saved.
    ///
    /// A layout is stored as JSON in the project. Every layout written before well-diagram tracks
    /// existed has no `kind` key at all, so without `#[serde(default)]` on `Track::kind` the whole
    /// layout fails to deserialize — and a layout that will not load takes the user's track
    /// widths, scales, colours and curve choices with it. Defaulting to `Curves` is what makes an
    /// old layout open as exactly what it was.
    #[test]
    fn a_layout_saved_before_well_diagram_tracks_opens_as_curves() {
        // Deliberately written as a PRE-feature layout would have been stored: no `kind`, no
        // `points`, no `arrays`, no `images` — only the keys that existed at the time.
        let old: crate::layout::Layout = serde_json::from_value(serde_json::json!({
            "name": "My Field Layout",
            "tracks": [{
                "title": "GR",
                "width_weight": 1.0,
                "scale_type": "linear",
                "curves": [{ "curve_name": "GR", "color": "#2e7d32", "min": 0.0, "max": 150.0 }]
            }]
        }))
        .expect("a layout saved before well-diagram tracks must still deserialize");

        assert_eq!(old.name, "My Field Layout");
        let t = &old.tracks[0];
        assert_eq!(t.kind, crate::layout::TrackKind::Curves, "an absent kind means a curve track");
        assert_eq!(t.curves[0].curve_name, "GR");
        // The three later collections default to empty rather than to a missing-field error.
        assert!(t.points.is_empty() && t.arrays.is_empty() && t.images.is_empty());
    }

    /// T-AUX-07, the artwork half. The well diagram is the one track whose content is not a
    /// curve, so nothing else in the render path exercises it — and it is read for DEPTH: an
    /// engineer checks that a perforation sits in the sand and above the contact, and that the
    /// shoe is where the completion report says it is. A casing shoe drawn at the wrong depth is
    /// a picture that argues for perforating the wrong interval.
    #[test]
    fn a_well_diagram_draws_its_strings_shoes_and_perforations_at_the_declared_depths() {
        // A surface string that ends on this page, and a liner that runs past its base. The
        // depths are the completion report's; the y map is 1:1 so a depth reads as a y.
        let casing = vec![
            crate::db::AuxRow {
                dataset: "COMPLETION".into(), depth_top: 1000.0, depth_base: Some(1100.0),
                item: "SURFACE".into(), value_num: Some(9.625), value_text: None,
            },
            crate::db::AuxRow {
                dataset: "COMPLETION".into(), depth_top: 1080.0, depth_base: Some(1190.0),
                item: "LINER".into(), value_num: Some(7.0), value_text: None,
            },
        ];
        let perfs = vec![crate::db::AuxRow {
            dataset: "PERFORATION".into(), depth_top: 1120.0, depth_base: Some(1125.0),
            item: "PERF".into(), value_num: None, value_text: None,
        }];

        let mut ops = Vec::new();
        let y = |d: f32| d as f64;
        draw_well_diagram(&mut ops, &casing, &perfs, 0.0, 20.0, 1000.0, 1200.0, &y);
        let cx = 10.0;

        // Casing walls: a symmetric PAIR per string, spanning exactly top to base.
        let walls: Vec<(f64, f64, f64)> = ops
            .iter()
            .filter_map(|o| match o {
                DrawOp::Line { x1, y1, x2, y2, stroke, .. }
                    if stroke == "#5a5a5a" && (x1 - x2).abs() < 1e-9 =>
                {
                    Some((*x1, *y1, *y2))
                }
                _ => None,
            })
            .collect();
        assert_eq!(walls.len(), 4, "two strings, two walls each");
        let surface: Vec<_> = walls.iter().filter(|w| (w.1 - 1000.0).abs() < 1e-9).collect();
        assert_eq!(surface.len(), 2, "the surface string draws a symmetric pair");
        assert!((surface[0].2 - 1100.0).abs() < 1e-9, "and stops at its declared shoe depth");
        assert!(
            ((surface[0].0 - cx) + (surface[1].0 - cx)).abs() < 1e-9,
            "the pair must straddle the track centre"
        );

        // The wider string draws wider. This is the only thing on the page that says which
        // casing is which, so an OD that did not affect the width would make the picture mute.
        let half = |top: f64| -> f64 {
            walls.iter().find(|w| (w.1 - top).abs() < 1e-9).map(|w| (w.0 - cx).abs()).unwrap()
        };
        assert!(half(1000.0) > half(1080.0), "9.625 in must draw wider than 7 in");

        // Shoe markers: a filled square at each wall, at each string's base.
        let shoes: Vec<f64> = ops
            .iter()
            .filter_map(|o| match o {
                DrawOp::Rect { y, fill: Some(f), .. } if f == "#333333" => Some(*y),
                _ => None,
            })
            .collect();
        assert_eq!(shoes.len(), 4, "two shoes, two markers each");
        assert!(shoes.iter().filter(|y| (**y - (1100.0 - 1.2)).abs() < 1e-9).count() == 2);
        assert!(shoes.iter().filter(|y| (**y - (1190.0 - 1.2)).abs() < 1e-9).count() == 2);

        // OD labels at each string's top, in inches.
        let labels: Vec<(f64, String)> = ops
            .iter()
            .filter_map(|o| match o {
                DrawOp::Text { y, s, .. } => Some((*y, s.clone())),
                _ => None,
            })
            .collect();
        assert!(labels.iter().any(|(_, s)| s == "9.625\""), "got {labels:?}");
        assert!(labels.iter().any(|(_, s)| s == "7\""));
        let surf_label = labels.iter().find(|(_, s)| s == "9.625\"").unwrap();
        assert!((surf_label.0 - (1000.0 - 0.8)).abs() < 1e-9, "the label sits at the string top");

        // Perforation ticks stay inside the perforated interval — the assertion an engineer is
        // really making when they look at this track.
        let ticks: Vec<f64> = ops
            .iter()
            .filter_map(|o| match o {
                DrawOp::Line { y1, stroke, .. } if stroke == "#c0392b" => Some(*y1),
                _ => None,
            })
            .collect();
        assert!(!ticks.is_empty(), "a perforated interval must draw ticks");
        for t in &ticks {
            assert!(
                (1120.0..=1125.0).contains(t),
                "a perf tick at {t} m is outside the perforated interval 1120-1125"
            );
        }
    }

    /// The joint: a well-diagram track in a saved layout actually reaches the rendered pages, on
    /// EVERY page rather than only the first. A string that runs the length of the well has to be
    /// redrawn per page — the diagram is not a header block — and a track that quietly rendered
    /// empty after page 1 would look like the casing stopped at the page break.
    #[test]
    fn a_well_diagram_track_is_redrawn_on_every_composite_page() {
        let conn = Connection::open_in_memory().unwrap();
        let w = seed_well(&conn); // logged 1000.0 .. 1199.5
        crate::db::insert_aux_data(
            &conn,
            &w,
            "COMPLETION",
            "RAW",
            None,
            &[crate::db::AuxRow {
                dataset: "COMPLETION".into(), depth_top: 1000.0, depth_base: Some(1199.0),
                item: "SURFACE".into(), value_num: Some(9.625), value_text: None,
            }],
        )
        .unwrap();

        let mut spec = full_spec(w, 500, PageSize::A4);
        spec.layout.tracks.push(serde_json::from_value(serde_json::json!({
            "title": "Well", "width_weight": 0.6, "scale_type": "linear",
            "kind": "well_diagram", "curves": []
        }))
        .unwrap());

        let (pages, _pw, _ph, _n) = render_pages(&conn, &spec).unwrap();
        assert!(pages.len() >= 2, "need a multi-page render to prove the diagram repeats");
        for p in &pages {
            let walls = p
                .ops
                .iter()
                .filter(|o| matches!(o, DrawOp::Line { stroke, x1, x2, .. } if stroke == "#5a5a5a" && (x1 - x2).abs() < 1e-9))
                .count();
            assert_eq!(walls, 2, "page {} lost the casing string", p.idx);
        }
    }

    /// `show_samples` reaches the deliverable, not just the screen.
    ///
    /// A box glyph summarises a cored interval; the option draws the individual plugs behind it,
    /// and the field's own doc says why - "on a sparse interval seeing the plugs behind the
    /// summary is often the point". The screen honoured it and the print did not, so a choice
    /// the reader deliberately made was dropped from the PDF with nothing to say so. Pinned from
    /// both sides: OFF must stay clean, or "always draw them" would pass the ON half.
    #[test]
    fn the_plugs_behind_a_box_glyph_reach_the_print_when_the_reader_asked_for_them() {
        let style = |show: bool| -> crate::layout::PointStyle {
            serde_json::from_value(serde_json::json!({
                "source": "core", "item": "CPOR", "color": "#c67139",
                "min": 0.0, "max": 0.4, "display": "box", "show_samples": show
            }))
            .unwrap()
        };
        // Five plugs over one metre, so they land in a single depth bin and get one box.
        let core: Vec<(String, f32, f32)> = [0.10f32, 0.14, 0.18, 0.22, 0.26]
            .iter()
            .enumerate()
            .map(|(i, v)| ("CPOR".to_string(), 100.0 + i as f32 * 0.1, *v))
            .collect();
        let render = |show: bool| -> Vec<DrawOp> {
            let mut ops = Vec::new();
            draw_point_series(
                &mut ops, &style(show), ScaleType::Linear, &core, &[], 0.0, 30.0, 90.0, 110.0,
                &|d: f32| d as f64,
            );
            ops
        };
        // The tick is the only translucent fill the box path emits; the box body is 0.5.
        let ticks = |ops: &[DrawOp]| -> usize {
            ops.iter()
                .filter(|o| matches!(o, DrawOp::Fill { opacity, .. } if (*opacity - 0.55).abs() < 1e-9))
                .count()
        };

        let on = render(true);
        assert!(ticks(&on) >= 5, "every plug must print, got {} tick(s)", ticks(&on));

        let off = render(false);
        assert_eq!(ticks(&off), 0, "and OFF must print none - the option is the reader's");
        assert!(
            off.len() > 3,
            "the box itself still prints either way, or this test proves nothing: {}",
            off.len()
        );
    }

    /// A class-blocks track prints no value axis, and never borrows one curve's scale for another.
    ///
    /// CLAUDE.md already states it - "min/max on a blocks curve is ignored (header shows
    /// `class blocks` instead of editable scale)" - and the screen obeys it per curve row. The
    /// print header used to carry ONE scale line and took `curves.first()` whatever that
    /// was: a FACIES track printed `0 ... 8` as though the colours sat on a value axis, and a
    /// track that merely LISTED the blocks curve first printed those meaningless limits instead
    /// of the real curve's. Pinned from both sides so neither half can regress alone.
    #[test]
    fn a_class_blocks_track_prints_no_value_scale_and_never_borrows_a_real_curves_one() {
        let track = |curves: serde_json::Value| -> crate::layout::Track {
            serde_json::from_value(serde_json::json!({
                "title": "Facies", "width_weight": 1.0, "scale_type": "linear", "curves": curves
            }))
            .unwrap()
        };
        let header = |t: &crate::layout::Track| -> Vec<String> {
            let mut ops = Vec::new();
            draw_track_header(&mut ops, t, 0.0, 30.0, 0.0, 10.0, &|_| None, None, false, &[], 0, false);
            ops.iter()
                .filter_map(|o| match o {
                    DrawOp::Text { s, .. } => Some(s.clone()),
                    _ => None,
                })
                .collect()
        };
        let blocks = serde_json::json!({
            "curve_name": "FACIES", "color": "#000000", "min": 0.0, "max": 8.0, "fill": "blocks"
        });
        let gr = serde_json::json!({
            "curve_name": "GR", "color": "#111111", "min": 0.0, "max": 150.0
        });

        // Blocks alone: the display is named, and 8 never appears as a limit.
        let only = header(&track(serde_json::json!([blocks])));
        assert!(only.iter().any(|s| s == "class blocks"), "must name the display: {only:?}");
        assert!(
            !only.iter().any(|s| s.contains('8')),
            "a class index is not a value axis, so its max must not print: {only:?}"
        );

        // Listed FIRST beside a real curve: the real curve's scale is the one that prints.
        let pair = header(&track(serde_json::json!([blocks, gr])));
        assert!(
            pair.iter().any(|s| s.contains("150")),
            "the real curve owns the scale line: {pair:?}"
        );
        assert!(
            !pair.iter().any(|s| s == "class blocks"),
            "and with a real scale present there is nothing to name: {pair:?}"
        );
    }

    /// A shading may carry a hatch: the lithology patterns of a mineral column. Pinned from both
    /// sides. One: the hatch is the shading's own shape painted a second time with a repeating
    /// tile, in the SVG and in the PDF, at the size the screen draws it. The other: a shading
    /// with no hatch adds nothing - not a shape, not a definition, not an object of the file -
    /// so every layout saved before prints as it did. And which shadings take a hatch is one
    /// rule, asked through `CurveStyle::pattern`.
    #[test]
    fn a_hatch_is_drawn_over_its_shading_and_a_shading_with_none_prints_as_it_did() {
        let vals = [0.2f32, 0.8, 0.8];
        let depth = [100.0f32, 101.0, 102.0];
        let y = |d: f32| d as f64;
        let mut plain = saved_style("VOL_QUARTZ");
        plain.fill = Some("right".into());
        let mut hatched = plain.clone();
        hatched.fill_pattern = Some("dots".into());
        let draw = |cs: &crate::layout::CurveStyle| {
            let mut ops = Vec::new();
            draw_curve(&mut ops, cs, ScaleType::Linear, &vals, &depth, None, 0.0, 10.0, 0.0, 1000.0, &y);
            ops
        };
        let (plain_ops, hatched_ops) = (draw(&plain), draw(&hatched));

        // The hatch follows its shading and is the same shape.
        let at = hatched_ops.iter().position(|op| matches!(op, DrawOp::Fill { .. })).expect("the shading is drawn");
        match (&hatched_ops[at], &hatched_ops[at + 1]) {
            (DrawOp::Fill { pts: shaded, .. }, DrawOp::Hatch { pts, pattern }) => {
                assert_eq!(pts, shaded, "the hatch covers exactly what the shading covers");
                assert_eq!(*pattern, "dots");
            }
            _ => panic!("the shape after a hatched shading is its hatch"),
        }

        // In the SVG: one definition of the tile, 8 screen pixels = 2.1167 mm, and the shape
        // painted with it.
        let svg = svg_page(&hatched_ops, 100.0, 300.0);
        assert!(svg.contains(r##"<pattern id="sbpat-dots" patternUnits="userSpaceOnUse" width="2.1167" height="2.1167">"##), "{svg}");
        assert_eq!(svg.matches("<circle ").count(), 2, "the two dots of the tile");
        assert!(svg.contains(r##"fill="url(#sbpat-dots)""##));

        // In the PDF: the page paints with a named pattern, and the file holds that pattern as
        // an object after the page, placed from the top of the page at 0.75 point a pixel.
        let stream = pdf_content(&hatched_ops, 100.0, 300.0);
        assert!(stream.contains("/Pattern cs /SBP_dots scn\n"), "{stream}");
        let pdf = String::from_utf8_lossy(&assemble_pdf(&[stream], 100.0, 300.0)).into_owned();
        assert!(pdf.contains("/Pattern << /SBP_dots 7 0 R >>"), "objects 1 to 4 are fixed, 5 and 6 are the page, 7 is the tile");
        assert!(pdf.contains("7 0 obj\n<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 8.00 8.00] /XStep 8.00 /YStep 8.00"));
        assert!(pdf.contains("/Matrix [0.7500 0 0 -0.7500 0 850.39]"), "300 mm is 850.39 points");

        // The other side: no hatch, nothing added anywhere.
        assert_eq!(plain_ops.len() + 1, hatched_ops.len(), "the hatch is the only shape more");
        assert!(!plain_ops.iter().any(|op| matches!(op, DrawOp::Hatch { .. })));
        let plain_svg = svg_page(&plain_ops, 100.0, 300.0);
        assert!(!plain_svg.contains("<defs>") && !plain_svg.contains("pattern"));
        let plain_pdf = String::from_utf8_lossy(&assemble_pdf(&[pdf_content(&plain_ops, 100.0, 300.0)], 100.0, 300.0)).into_owned();
        assert!(!plain_pdf.contains("Pattern"));
        assert!(plain_pdf.contains("/Resources << /Font << /F1 3 0 R /F2 4 0 R >> >>"), "a page's resources are the text they always were");

        // Which shadings take a hatch.
        for fill in ["left", "right", "curve", "stack"] {
            let mut cs = hatched.clone();
            cs.fill = Some(fill.into());
            assert_eq!(cs.pattern().map(|p| p.name), Some("dots"), "{fill}");
        }
        let with = |change: &dyn Fn(&mut crate::layout::CurveStyle)| {
            let mut cs = hatched.clone();
            change(&mut cs);
            cs.pattern().is_some()
        };
        assert!(!with(&|cs| cs.fill_by = Some("VOL_QUARTZ".into())), "a shading coloured by a curve's value takes none");
        assert!(!with(&|cs| cs.fill = Some("blocks".into())) && !with(&|cs| cs.fill = Some("flag".into())), "facies blocks and a flag take none");
        assert!(!with(&|cs| cs.fill = None), "no shading, no hatch");
        assert!(!with(&|cs| cs.fill_pattern = Some("zigzag".into())), "a name that is not a pattern draws no hatch");

        // A stack layer: ONE hatch shape for each unbroken stretch, not one per sample interval,
        // and a gap in the layer ends the stretch.
        let depth = [100.0f32, 101.0, 102.0, 103.0, 104.0, 105.0];
        let quartz = [0.2f32; 6];
        let clay = [0.3f32, 0.3, f32::NAN, 0.3, 0.3, 0.3];
        let mut layer = saved_style("VOL_CLAY");
        layer.fill = Some("stack".into());
        layer.fill_pattern = Some("dashes".into());
        let mut ops = Vec::new();
        draw_stack_layer(&mut ops, &layer, (0.0, 1.0), ScaleType::Linear, &[(&depth, &quartz)], &depth, &clay, 0.0, 10.0, 0.0, 1000.0, &y);
        let hatches: Vec<&Vec<(f64, f64)>> = ops.iter().filter_map(|op| match op { DrawOp::Hatch { pts, pattern } if *pattern == "dashes" => Some(pts), _ => None }).collect();
        assert_eq!(fills(&ops).len(), 3, "three shaded intervals");
        assert_eq!(hatches.len(), 2, "two stretches, one above the gap and one below it");
        assert_eq!(round_pts(hatches[0]), vec![(5.0, 100.0), (5.0, 101.0), (2.0, 101.0), (2.0, 100.0)], "down the layer's own edge and back up the layer below");
        assert_eq!(round_pts(hatches[1]).len(), 8, "the two intervals below the gap are one shape");
    }

    /// The screen and the print draw a hatch from two statements of the same tiles: this file's
    /// `layout::FILL_PATTERNS` and `src/fillPatterns.ts`. A tile changed in one place only would
    /// print a different rock from the one on screen, so the build reads the other file.
    #[test]
    fn the_screen_and_the_print_draw_the_same_hatch_tiles() {
        let ts = include_str!("../../src/fillPatterns.ts").replace("\r\n", "\n");
        let table = &ts[ts.find("export const FILL_PATTERNS").expect("fillPatterns.ts lost its table")..];
        let table = &table[..table.find("\n];").expect("the table ends")];
        assert_eq!(table.matches("name: \"").count(), crate::layout::FILL_PATTERNS.len(), "the two tables hold a different number of patterns");
        let numbers = |text: &str| -> Vec<f64> {
            text.split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).filter(|t| !t.is_empty()).map(|t| t.parse().unwrap_or_else(|_| panic!("not a number: {t}"))).collect()
        };
        for pattern in crate::layout::FILL_PATTERNS {
            let marker = format!("name: \"{}\"", pattern.name);
            let line = table.lines().find(|line| line.contains(&marker)).unwrap_or_else(|| panic!("the screen has no pattern named {}", pattern.name));
            let screen = numbers(&line[line.find(" w: ").expect("w: comes before the numbers")..]);
            let mut print = vec![pattern.w, pattern.h];
            print.extend(pattern.segs.iter().flatten());
            print.extend(pattern.dots.iter().flatten());
            assert_eq!(screen, print, "the tile of {} differs between the screen and the print", pattern.name);
            assert!(pattern.segs.len() <= 8 && pattern.dots.len() <= 4, "{} holds more than the screen's shader reads", pattern.name);
        }
        let constant = |name: &str| ts.lines().find(|line| line.starts_with(&format!("export const {name} = "))).unwrap_or_else(|| panic!("fillPatterns.ts lost {name}")).to_string();
        assert!(constant("PATTERN_INK").contains(&format!("\"{}\"", crate::layout::PATTERN_INK)));
        assert_eq!(numbers(&constant("PATTERN_INK_OPACITY")), vec![crate::layout::PATTERN_INK_OPACITY]);
        assert_eq!(numbers(&constant("PATTERN_STROKE_PX")), vec![crate::layout::PATTERN_STROKE_PX]);
        assert_eq!(numbers(&constant("PATTERN_MAX_SEGS")), vec![8.0]);
        assert_eq!(numbers(&constant("PATTERN_MAX_DOTS")), vec![4.0]);
    }

    #[test]
    fn blocky_style_holds_each_value_down_to_the_next_sample() {
        let vals = [0.2f32, 0.8, 0.8];
        let depth = [100.0f32, 101.0, 102.0];
        let y = |d: f32| d as f64;

        let mut ops = Vec::new();
        let cs = saved_style("VSH");
        draw_curve(&mut ops, &cs, ScaleType::Linear, &vals, &depth, None, 0.0, 10.0, 0.0, 1000.0, &y);
        // Continuous: one diagonal per interval, so the value slides between sample centres.
        assert_eq!(line_pts(&ops), vec![(2.0, 100.0), (8.0, 101.0), (8.0, 102.0)]);

        let mut blocky = cs.clone();
        blocky.draw_style = Some("step".into());
        let mut ops = Vec::new();
        draw_curve(&mut ops, &blocky, ScaleType::Linear, &vals, &depth, None, 0.0, 10.0, 0.0, 1000.0, &y);
        // Blocky: 0.2 holds at x = 2 all the way to 101 before jumping to 0.8 — no gradient
        // the data never measured.
        let pts = line_pts(&ops);
        assert_eq!(pts[0], (2.0, 100.0));
        assert_eq!(pts[1], (2.0, 101.0));
        assert_eq!(pts[2], (8.0, 101.0));
    }

    #[test]
    fn crossover_shades_each_side_of_the_reference_in_its_own_colour() {
        let mut cs = saved_style("NPHI");
        cs.fill = Some("curve".into());
        cs.fill_to = Some("RHOB".into());
        cs.fill_color = Some("#111111".into()); // left of the reference
        cs.fill_color2 = Some("#222222".into()); // right of it
        // The styled curve starts left of the reference and ends right of it, crossing
        // exactly midway through the interval.
        let vals = [0.2f32, 0.8];
        let refv = [0.8f32, 0.2];
        let depth = [100.0f32, 102.0];
        let mut ops = Vec::new();
        let y = |d: f32| d as f64;
        draw_curve(
            &mut ops, &cs, ScaleType::Linear, &vals, &depth, Some((&refv, &depth, 0.0, 1.0, ScaleType::Linear)),
            0.0, 10.0, 0.0, 1000.0, &y,
        );
        let f = fills(&ops);
        assert_eq!(f.len(), 2, "a crossing interval splits into two shaded pieces");
        assert_eq!(f[0].0, "#111111");
        assert_eq!(f[1].0, "#222222");
        // The pieces meet exactly on the crossover — mid-depth, mid-track — instead of one
        // colour bleeding a whole sample past it.
        assert_eq!(f[0].1.last().copied(), Some((5.0, 101.0)));
        assert_eq!(f[1].1[0], (5.0, 101.0));
    }

    /// A flag is shaded wherever it is not zero, in one colour. Pinned from both sides: zero is
    /// left unpainted until an off colour is given, and a missing sample is never painted even
    /// then - painting every gap as "off" would pass the off-colour half alone, and painting
    /// nothing but the on runs would pass the missing half. Same fixtures as the screen's
    /// `a_flag_is_shaded_where_it_is_not_zero_and_missing_is_never_painted_as_off`.
    #[test]
    fn a_flag_is_shaded_where_it_is_not_zero_and_missing_is_never_painted_as_off() {
        let depth = [100.0f32, 101.0, 102.0, 103.0, 104.0];
        let flag = [1.0f32, 1.0, 0.0, f32::NAN, 2.0];
        let y = |d: f32| d as f64;
        let mut cs = saved_style("PAY_FLAG");
        cs.fill = Some("flag".into());
        cs.color = "#aa0000".into();
        assert!(cs.is_class_display(), "a flag is read by class, never decimated");

        // No fill colour: the curve's own colour; and no line is drawn at all.
        let mut ops = Vec::new();
        draw_curve(&mut ops, &cs, ScaleType::Linear, &flag, &depth, None, 0.0, 10.0, 0.0, 1000.0, &y);
        let on = fills(&ops);
        assert_eq!(on.len(), 2, "two runs are on; zero and missing are left alone: {on:?}");
        assert_eq!(on[0], ("#aa0000".to_string(), vec![(0.0, 100.0), (10.0, 100.0), (10.0, 102.0), (0.0, 102.0)]));
        assert_eq!(on[1].1[0].1, 104.0, "any value that is not zero is on");
        assert!(!ops.iter().any(|op| matches!(op, DrawOp::Poly { .. })), "a flag has no line");

        // With an off colour: zero is painted in it, the missing interval still is not.
        cs.fill_color = Some("#ff8800".into());
        cs.fill_color2 = Some("#eeeeee".into());
        let mut ops = Vec::new();
        draw_curve(&mut ops, &cs, ScaleType::Linear, &flag, &depth, None, 0.0, 10.0, 0.0, 1000.0, &y);
        let all = fills(&ops);
        assert_eq!(all.iter().map(|(colour, _)| colour.as_str()).collect::<Vec<_>>(), vec!["#ff8800", "#eeeeee", "#ff8800"]);
        assert_eq!(all[1].1, vec![(0.0, 102.0), (10.0, 102.0), (10.0, 103.0), (0.0, 103.0)], "off runs to the missing sample and stops");
        assert!(!all.iter().any(|(_, pts)| pts.iter().any(|p| p.1 > 103.0 && p.1 < 104.0)), "nothing is painted across the missing interval");
    }

    /// A stack layer sits on the layers before it, in its own colour, on the FIRST layer's
    /// scale. Pinned from both sides: a layer that is missing at a depth adds nothing and draws
    /// nothing there while the layer above carries on from the last total, and a depth where
    /// every layer is missing draws nothing at all. Treating a missing layer as a gap for the
    /// whole column would pass the second half alone; treating every missing value as zero would
    /// pass the first. Same numbers as the screen's
    /// `a_stack_layer_sits_on_the_layers_before_it_and_a_missing_layer_adds_nothing`.
    #[test]
    fn a_stack_layer_sits_on_the_layers_before_it_and_a_missing_layer_adds_nothing() {
        let depth = [100.0f32, 101.0, 102.0, 103.0];
        let quartz = [0.2f32, 0.2, f32::NAN, f32::NAN];
        let clay = [0.3f32, 0.3, 0.3, f32::NAN];

        let (lower, upper) = stack_layer_bounds(&[], &depth, &quartz);
        assert_eq!(lower, vec![0.0; 4]);
        assert_eq!(&upper[..2], &[0.2, 0.2]);
        assert!(upper[2].is_nan() && upper[3].is_nan(), "the layer's own missing sample stays missing");

        let (lower, upper) = stack_layer_bounds(&[(&depth, &quartz)], &depth, &clay);
        assert_eq!(lower, vec![0.2, 0.2, 0.0, 0.0], "a missing layer below adds nothing");
        assert_eq!(&upper[..3], &[0.5, 0.5, 0.3]);
        assert!(upper[3].is_nan(), "where every layer is missing there is no total");

        // Drawn: the clay layer's own scale (0..2) is NOT what places it - the stack's scale is.
        let mut cs = saved_style("VOL_CLAY");
        cs.fill = Some("stack".into());
        cs.fill_color = Some("#777777".into());
        cs.min = 0.0;
        cs.max = 2.0;
        let y = |d: f32| d as f64;
        let mut ops = Vec::new();
        draw_stack_layer(&mut ops, &cs, (0.0, 1.0), ScaleType::Linear, &[(&depth, &quartz)], &depth, &clay, 0.0, 10.0, 0.0, 1000.0, &y);
        let f = fills(&ops);
        assert!(f.iter().all(|(colour, _)| colour == "#777777"), "one colour on both sides of the layer below");
        assert_eq!(f[0].1, vec![(5.0, 100.0), (2.0, 100.0), (2.0, 101.0), (5.0, 101.0)], "between the quartz total and the clay total");
        let deepest = f.iter().flat_map(|(_, pts)| pts.iter().map(|p| p.1)).fold(f64::MIN, f64::max);
        assert_eq!(deepest, 102.0, "nothing is shaded into the depth where every layer is missing");
        assert_eq!(line_pts(&ops), vec![(5.0, 100.0), (5.0, 101.0), (3.0, 102.0)], "the line is the running total");
    }

    #[test]
    fn composite_crossover_interpolates_reference_without_reframing_storage() {
        let reference_depth = [100.0f32, 102.0];
        let reference_value = [0.0f32, 1.0];
        let target_depth = [99.0f32, 100.0, 101.0, 102.0, 103.0];

        let sampled = interpolate_display_series(&reference_depth, &reference_value, &target_depth);

        assert!(sampled[0].is_nan() && sampled[4].is_nan(), "display sampling never extrapolates");
        assert_eq!(&sampled[1..4], &[0.0, 0.5, 1.0]);
    }

    #[test]
    fn crossover_without_its_reference_curve_shades_nothing_but_still_draws_the_line() {
        let mut cs = saved_style("NPHI");
        cs.fill = Some("curve".into());
        cs.fill_to = Some("MISSING".into());
        let mut ops = Vec::new();
        let y = |d: f32| d as f64;
        draw_curve(
            &mut ops, &cs, ScaleType::Linear, &[0.2f32, 0.8], &[100.0f32, 101.0], None,
            0.0, 10.0, 0.0, 1000.0, &y,
        );
        assert!(fills(&ops).is_empty());
        assert_eq!(line_pts(&ops).len(), 2);
    }

    #[test]
    fn a_style_saved_with_fill_none_prints_unshaded() {
        // The properties dialog writes fill = "none" when you pick None. The exporter used to
        // treat any non-"right" value as a left-edge fill, so the print disagreed with screen.
        let mut cs = saved_style("GR");
        cs.fill = Some("none".into());
        let mut ops = Vec::new();
        let y = |d: f32| d as f64;
        draw_curve(
            &mut ops, &cs, ScaleType::Linear, &[0.2f32, 0.8], &[100.0f32, 101.0], None,
            0.0, 10.0, 0.0, 1000.0, &y,
        );
        assert!(fills(&ops).is_empty(), "None must print unshaded, as the viewer draws it");
    }

    /// AUDIT-2026-08-20 finding 43, with its TypeScript twin
    /// `a_class_block_track_cuts_the_same_runs_on_screen_as_it_does_on_paper`. Three ways the
    /// print and the screen disagreed about a blocks track, each on data degenerate enough that
    /// nothing would explain the mismatch to whoever hit it.
    #[test]
    fn a_class_block_track_cuts_the_same_runs_the_viewer_does() {
        let cs: crate::layout::CurveStyle = serde_json::from_value(serde_json::json!({
            "curve_name": "FACIES", "color": "#000000", "min": 0.0, "max": 1.0, "fill": "blocks"
        }))
        .unwrap();
        let y = |d: f32| d as f64;

        // Exactly -0.5: half-UP is facies 0, half-away-from-zero is -1, which paints reject grey.
        let mut ops = Vec::new();
        draw_class_blocks(&mut ops, &cs, &|class| Some(facies_color(class).to_string()), &[-0.5, -0.5], &[100.0, 101.0], 0.0, 10.0, 0.0, 200.0, &y);
        assert_eq!(
            fills(&ops).first().map(|(c, _)| c.clone()),
            Some(facies_color_for_test(0).to_string()),
            "a boundary value rounds the way the viewer rounds it, not into the reject colour",
        );

        // One sample has no measured sampling interval, so there is no interval to block out.
        let mut ops = Vec::new();
        draw_class_blocks(&mut ops, &cs, &|class| Some(facies_color(class).to_string()), &[1.0], &[100.0], 0.0, 10.0, 0.0, 200.0, &y);
        assert!(fills(&ops).is_empty(), "a lone sample states a class at a depth, not over one");

        // Finding 41's class in the blocks path: a run entering the page from above starts at
        // the page, not at its first on-page sample.
        let mut ops = Vec::new();
        draw_class_blocks(&mut ops, &cs, &|class| Some(facies_color(class).to_string()), &[2.0, 2.0, 2.0], &[80.0, 120.0, 160.0], 0.0, 10.0, 100.0, 200.0, &y);
        assert_eq!(
            fills(&ops).first().map(|(_, pts)| pts[0].1),
            Some(100.0),
            "the block reaches the top of the page it straddles",
        );
    }

    /// AUDIT-2026-08-20 finding 41. A composite page is a window on the well, not a filter on
    /// its samples: the interval from the last sample above the break to the first sample below
    /// it is real rock, and it used to satisfy neither page's test and be drawn by neither. At
    /// ordinary sampling that is a hairline; on a metre-blocked curve at 1:200 it is a 5 mm
    /// white stripe across the page join, which reads as missing data rather than as a page edge.
    ///
    /// Pinned from BOTH sides, because clipping and not clipping at all both close the gap: the
    /// run must REACH each boundary, and it must stop there.
    #[test]
    fn an_interval_straddling_a_page_break_is_drawn_to_the_boundary_and_never_past_it() {
        let (page_top, page_bot) = (100.0f32, 200.0f32);
        let y = |d: f32| d as f64;
        // One sample above the page, two inside it, one below — so both breaks are straddled.
        let vals = [0.0f32, 0.25, 0.75, 1.0];
        let depth = [80.0f32, 120.0, 180.0, 220.0];

        let mut ops = Vec::new();
        draw_curve(
            &mut ops, &saved_style("VSH"), ScaleType::Linear, &vals, &depth, None,
            0.0, 10.0, page_top, page_bot, &y,
        );
        let pts = line_pts(&ops);
        // Halfway between 80 and 120 in depth is halfway between their two x positions, so the
        // line enters the page carrying the value the log actually has at the page's first metre.
        assert_eq!(pts.first().copied(), Some((1.25, 100.0)), "the run reaches the page top");
        assert_eq!(pts.last().copied(), Some((8.75, 200.0)), "and the page bottom");
        assert!(
            pts.iter().all(|(_, y)| (100.0..=200.0).contains(y)),
            "and stops at both, rather than printing a neighbouring page's rock: {pts:?}"
        );

        // Crossover shading is a second implementation of the same window and used to drop a
        // straddling interval outright. Here ONE interval spans the whole page, so dropping it
        // leaves the entire separation unshaded.
        let mut cs = saved_style("NPHI");
        cs.fill = Some("curve".into());
        cs.fill_to = Some("RHOB".into());
        cs.fill_color = Some("#111111".into());
        let span = [80.0f32, 220.0];
        let mut ops = Vec::new();
        draw_curve(
            &mut ops, &cs, ScaleType::Linear, &[0.2f32, 0.2], &span,
            Some((&[0.8f32, 0.8], &span, 0.0, 1.0, ScaleType::Linear)), 0.0, 10.0, page_top, page_bot, &y,
        );
        assert_eq!(
            fills(&ops),
            vec![("#111111".to_string(), vec![(2.0, 100.0), (8.0, 100.0), (8.0, 200.0), (2.0, 200.0)])],
            "the separation is shaded across the whole page and no further"
        );
    }

    fn point_style(json: serde_json::Value) -> crate::layout::PointStyle {
        serde_json::from_value(json).unwrap()
    }

    // --- depth-registered images -------------------------------------------------------

    fn image_style(json: serde_json::Value) -> crate::layout::ImageStyle {
        serde_json::from_value(json).unwrap()
    }

    /// A picture 200 px wide by 100 px tall (aspect 0.5) at the given registration. The MIME is
    /// the caller's, not a constant: whether a back-end can carry a plate is a question about
    /// its FORMAT, and a fixture that is always a JPEG can never ask it (finding 42 — the SVG
    /// test only ever used a JPEG, so nothing noticed the SVG refusing a PNG it could show).
    fn plate(id: usize, name: &str, top: f32, base: Option<f32>, mime: &str) -> PrintEntry {
        PrintEntry {
            info: crate::db::ImageInfo {
                image_id: format!("id-{id}"),
                dataset: "THIN SECTION".into(),
                set_name: "RAW".into(),
                depth_top: top,
                depth_base: base,
                name: name.into(),
                caption: None,
                mime: mime.into(),
                width: 200,
                height: 100,
                src_width: Some(4000),
                src_height: Some(2000),
                source_path: None,
                printable: mime == "image/jpeg",
                bytes: 6,
                ..Default::default()
            },
            img: std::sync::Arc::new(PrintImage {
                id,
                mime: mime.into(),
                data: vec![0xFF, 0xD8, 1, 2, 3, 0xD9],
                px_w: 200,
                px_h: 100,
                components: 3,
                name: name.into(),
            }),
        }
    }

    const JPEG: &str = "image/jpeg";

    fn images(ops: &[DrawOp]) -> Vec<(f64, f64, f64, f64, bool)> {
        ops.iter()
            .filter_map(|o| match o {
                DrawOp::Image { x, y, w, h, cover, .. } => Some((*x, *y, *w, *h, *cover)),
                _ => None,
            })
            .collect()
    }

    /// DEC-090: a plate near a page break is printed as a CALLOUT, never dropped.
    ///
    /// An anchored plate is centred on its depth, so one sitting within half its own height of
    /// the page bottom did not fit the grid - and the print degraded it to a bare tick that no
    /// later page ever reconsidered. Roughly a twentieth of a petrography delivery was absent
    /// from the PDF while the screen showed it in full. Jauhar ruled: "Nudge it, but give
    /// caller things, like excel".
    ///
    /// Pinned from both sides. A plate that FITS must be neither moved nor annotated, or
    /// "always nudge, always draw a leader" would pass the first half and put a callout on
    /// every plate in the deliverable.
    #[test]
    fn a_plate_that_will_not_fit_the_page_is_called_out_rather_than_dropped() {
        let st = image_style(serde_json::json!({ "dataset": "THIN SECTION", "size": 0.5 }));
        let y = |d: f32| d as f64;
        // Track 0..40 and size 0.5 gives a 20 x 10 box; the page runs 1000..1020.
        let render = |depth: f32| -> Vec<DrawOp> {
            let mut ops = Vec::new();
            draw_image_series(
                &mut ops, &st, &[plate(0, "TS-1", depth, None, JPEG)], 0.0, 40.0, 1000.0, 1020.0, &y,
            );
            ops
        };
        // The leader lives in the margin at 15% of the track, and is the only VERTICAL line
        // this path draws - the depth tick is horizontal.
        let leaders = |ops: &[DrawOp]| -> Vec<(f64, f64)> {
            ops.iter()
                .filter_map(|o| match o {
                    DrawOp::Line { x1, y1, x2, y2, .. } if (x1 - x2).abs() < 1e-9 => Some((*y1, *y2)),
                    _ => None,
                })
                .collect()
        };

        // 1017 wants a box of 1012..1022 - two millimetres past the page bottom.
        let over = render(1017.0);
        let im = images(&over);
        assert_eq!(im.len(), 1, "the plate must PRINT, not degrade to a tick");
        let (_x, y0, _w, h, _c) = im[0];
        assert!(
            y0 >= 1000.0 - 1e-6 && y0 + h <= 1020.0 + 1e-6,
            "and it must sit wholly inside the page: {y0}..{}",
            y0 + h
        );
        let ld = leaders(&over);
        assert_eq!(ld.len(), 1, "a moved plate carries exactly one leader: {ld:?}");
        assert!(
            (ld[0].0 - 1017.0).abs() < 1e-6,
            "the leader starts at the TRUE depth, whatever the picture had to do: {:?}",
            ld[0]
        );
        assert!(
            (ld[0].1 - (y0 + h / 2.0)).abs() < 1e-6,
            "and ends on the plate's centre, which is what moved: {:?}",
            ld[0]
        );

        // The other side: a plate with room is left exactly where it was, and says nothing.
        let ok = render(1010.0);
        let im = images(&ok);
        assert_eq!(im.len(), 1);
        assert!(
            (im[0].1 + im[0].3 / 2.0 - 1010.0).abs() < 1e-6,
            "a plate that fits stays centred on its depth: {}",
            im[0].1
        );
        assert!(
            leaders(&ok).is_empty(),
            "and carries no callout - a leader on every plate would say nothing"
        );
    }

    #[test]
    fn an_anchored_plate_keeps_its_aspect_ratio_and_centres_on_its_depth() {
        // A thin section has no thickness, so its height comes from the picture, never from
        // a guessed interval — and it sits ON its sample depth.
        let st = image_style(serde_json::json!({ "dataset": "THIN SECTION", "size": 0.5 }));
        let mut ops = Vec::new();
        let y = |d: f32| d as f64;
        draw_image_series(&mut ops, &st, &[plate(0, "TS-1", 1010.0, None, JPEG)], 0.0, 40.0, 1000.0, 1020.0, &y);
        let im = images(&ops);
        assert_eq!(im.len(), 1);
        let (x, y0, w, h, cover) = im[0];
        assert!((w - 20.0).abs() < 1e-6, "half of a 40-wide track");
        assert!((h - 10.0).abs() < 1e-6, "200x100 px is aspect 0.5, so 20 wide is 10 tall");
        assert!((x - 10.0).abs() < 1e-6, "centred by default");
        assert!((y0 + h / 2.0 - 1010.0).abs() < 1e-6, "centred on the sample depth");
        assert!(!cover);
    }

    #[test]
    fn a_depth_scaled_plate_fits_inside_its_own_interval() {
        // A core photograph of a measured run DOES occupy its interval — but `contain` must
        // never distort it to fill a box the interval makes the wrong shape.
        let st = image_style(serde_json::json!({ "dataset": "THIN SECTION", "mode": "depth", "size": 1.0 }));
        let mut ops = Vec::new();
        let y = |d: f32| d as f64;
        // 40 mm wide would want 20 mm of height, but the interval is only 4 m deep.
        draw_image_series(
            &mut ops, &st, &[plate(0, "CP-1", 1000.0, Some(1004.0), JPEG)], 0.0, 40.0, 990.0, 1020.0, &y,
        );
        let (x, y0, w, h, cover) = images(&ops)[0];
        assert!((h - 4.0).abs() < 1e-6, "height is capped by the interval");
        assert!((w - 8.0).abs() < 1e-6, "width shrinks with it: aspect 0.5 is preserved");
        assert!((x - 16.0).abs() < 1e-6, "the narrowed picture stays centred");
        assert!((y0 - 1000.0).abs() < 1e-6);
        assert!(!cover);
    }

    #[test]
    fn fit_cover_hands_the_whole_interval_box_to_the_backend_to_crop() {
        let st = image_style(
            serde_json::json!({ "dataset": "THIN SECTION", "mode": "depth", "size": 1.0, "fit": "cover" }),
        );
        let mut ops = Vec::new();
        let y = |d: f32| d as f64;
        draw_image_series(
            &mut ops, &st, &[plate(0, "CP-1", 1000.0, Some(1004.0), JPEG)], 0.0, 40.0, 990.0, 1020.0, &y,
        );
        let (_, _, w, h, cover) = images(&ops)[0];
        assert!(cover, "cover clips rather than shrinking");
        assert!((w - 40.0).abs() < 1e-6 && (h - 4.0).abs() < 1e-6, "the box is the interval, full width");
    }

    #[test]
    fn an_overlapping_plate_is_skipped_never_moved() {
        // Two thin sections 0.5 m apart at a scale where each is 10 mm tall cannot both be
        // drawn. Moving the second would attribute it to a depth it was not cut from, so it
        // is dropped and only its depth tick remains.
        let st = image_style(serde_json::json!({ "dataset": "THIN SECTION", "size": 0.5 }));
        let mut ops = Vec::new();
        let y = |d: f32| d as f64;
        draw_image_series(
            &mut ops,
            &st,
            &[plate(0, "TS-1", 1005.0, None, JPEG), plate(1, "TS-2", 1005.5, None, JPEG)],
            0.0,
            40.0,
            1000.0,
            1020.0,
            &y,
        );
        let im = images(&ops);
        assert_eq!(im.len(), 1, "the second plate is skipped, not nudged");
        assert!((im[0].1 + im[0].3 / 2.0 - 1005.0).abs() < 1e-6, "the survivor keeps its true depth");
    }

    /// Touching is not overlap. `coreimage::build_core_strips` delivers adjacent barrels -
    /// 1528-1533 / 1533-1538 / 1538-1543 - whose depth-mode boxes share an edge EXACTLY, at
    /// every scale, so a guard that fires at equality condemns the middle barrel of every
    /// core delivery: the screen skipped it outright, and this path slid it 0.4 mm and drew
    /// a callout leader it never earned. Only a box that genuinely starts above the previous
    /// one's base collides.
    ///
    /// Pinned from both sides: a depth strip that genuinely OVERLAPS its neighbour must
    /// still go through DEC-090's callout, or "depth mode never collides" would pass the
    /// first half and print two pictures over each other.
    #[test]
    fn touching_is_not_overlap_so_adjacent_core_strips_all_print_in_place() {
        let st = image_style(
            serde_json::json!({ "dataset": "CORE PHOTO", "mode": "depth", "fit": "cover", "size": 0.9 }),
        );
        let y = |d: f32| (d - 1500.0) as f64;
        // The callout leader is the only VERTICAL line this path draws; depth leaders are
        // horizontal (size 0.9 keeps b.x off the track edge, so none degenerates to a point).
        let vertical_leaders = |ops: &[DrawOp]| {
            ops.iter()
                .filter(|o| matches!(o, DrawOp::Line { x1, x2, .. } if (x1 - x2).abs() < 1e-9))
                .count()
        };

        let mut ops = Vec::new();
        draw_image_series(
            &mut ops,
            &st,
            &[
                plate(0, "BOX-1", 1528.0, Some(1533.0), JPEG),
                plate(1, "BOX-2", 1533.0, Some(1538.0), JPEG),
                plate(2, "BOX-3", 1538.0, Some(1543.0), JPEG),
            ],
            0.0,
            40.0,
            1520.0,
            1560.0,
            &y,
        );
        let im = images(&ops);
        assert_eq!(im.len(), 3, "adjacent barrels all print");
        for (i, (_x, y0, _w, h, _c)) in im.iter().enumerate() {
            let top = 1528.0 + 5.0 * i as f64;
            assert!((y0 - (top - 1500.0)).abs() < 1e-6, "barrel {i} sits at its own interval: {y0}");
            assert!((h - 5.0).abs() < 1e-6, "and spans exactly its own 5 m: {h}");
        }
        assert_eq!(vertical_leaders(&ops), 0, "nothing moved, so nothing is called out");

        // The other side: a strip that genuinely overlaps still earns the DEC-090 callout.
        let mut ops = Vec::new();
        draw_image_series(
            &mut ops,
            &st,
            &[plate(0, "BOX-1", 1528.0, Some(1533.0), JPEG), plate(1, "BOX-2", 1531.0, Some(1536.0), JPEG)],
            0.0,
            40.0,
            1520.0,
            1560.0,
            &y,
        );
        let im = images(&ops);
        assert_eq!(im.len(), 2, "an overlapping strip is slid, not dropped, while the page has room");
        assert!(
            im[1].1 >= im[0].1 + im[0].3 - 1e-6,
            "and lands clear of its neighbour, never over it: {} vs {}",
            im[1].1,
            im[0].1 + im[0].3
        );
        assert_eq!(vertical_leaders(&ops), 1, "a moved strip admits it moved");
    }

    /// The fit guard passes `lo <= hi + 0.01`, so `lo` can exceed `hi` by up to a hundredth
    /// of a millimetre when it reaches the clamp - and `f64::clamp` PANICS on min > max,
    /// which a shipped build turns into a closed window (panic = "abort"). A plate in that
    /// hairline band is drawn at the page-bottom limit instead; the overlap it accepts is at
    /// most the same hundredth of a millimetre the guard already tolerates.
    #[test]
    fn a_plate_that_misfits_by_a_hairline_is_drawn_clamped_never_a_panic() {
        let st = image_style(serde_json::json!({ "dataset": "THIN SECTION", "size": 0.5 }));
        let y = |d: f32| d as f64;
        // 20 x 10 boxes on a 1000..1040 page: hi = 1030. The first plate's base puts the
        // floor for the second at 1029.605 + 0.4 = 1030.005 - inside (hi, hi + 0.01].
        let mut ops = Vec::new();
        draw_image_series(
            &mut ops,
            &st,
            &[plate(0, "TS-1", 1024.605, None, JPEG), plate(1, "TS-2", 1028.0, None, JPEG)],
            0.0,
            40.0,
            1000.0,
            1040.0,
            &y,
        );
        let im = images(&ops);
        assert_eq!(im.len(), 2, "the hairline misfit prints");
        let (_x, y0, _w, h, _c) = im[1];
        assert!(y0 + h <= 1040.0 + 1e-6, "held inside the page: {}..{}", y0, y0 + h);
    }

    /// AUDIT-2026-08-20 finding 42. "Not embeddable" is a statement about ONE back-end. The PDF
    /// writer encodes JPEG and nothing else, so a PNG plate becomes a named frame there — never
    /// a silent gap, or a deliverable cannot be checked against the delivery list. The SVG
    /// writer inlines any MIME as a data URI and has no such limit, and it used to inherit one
    /// anyway: the same red frame was painted over a plate it could have shown perfectly.
    ///
    /// Both halves are pinned here, because either alone passes a lazier implementation —
    /// refusing everywhere satisfies the frame, and embedding everywhere satisfies the SVG.
    #[test]
    fn a_plate_the_pdf_cannot_embed_still_reaches_the_svg_and_is_named_in_the_pdf() {
        let st = image_style(serde_json::json!({ "dataset": "THIN SECTION", "size": 0.5 }));
        let mut ops = Vec::new();
        let y = |d: f32| d as f64;
        draw_image_series(
            &mut ops, &st, &[plate(0, "TS-PNG", 1010.0, None, "image/png")],
            0.0, 40.0, 1000.0, 1020.0, &y,
        );

        // The SVG carries the picture, under its own MIME, and says nothing about embedding.
        let svg = svg_page(&ops, 210.0, 297.0);
        assert!(svg.contains("data:image/png;base64,"), "the SVG can show a PNG, so it shows it");
        assert!(!svg.contains("not embeddable"), "and must not repeat the PDF's refusal: {svg}");

        // The PDF names it instead, and writes no XObject it never referenced.
        let stream = pdf_content(&ops, 210.0, 297.0);
        assert!(!stream.contains("/Im0 Do"), "a PNG is not a DCTDecode stream: {stream}");
        assert!(collect_images(&[ops.as_slice()]).is_empty(), "so no XObject is written for it");
        let pdf = String::from_utf8_lossy(&assemble_pdf_with_images(&[stream], 210.0, 297.0, &[])).into_owned();
        assert!(pdf.contains("TS-PNG"), "the frame names the plate standing behind it");
    }

    #[test]
    fn the_pdf_embeds_the_jpeg_bytes_untouched_and_references_them() {
        let st = image_style(serde_json::json!({ "dataset": "THIN SECTION", "size": 0.5 }));
        let mut ops = Vec::new();
        let y = |d: f32| d as f64;
        draw_image_series(&mut ops, &st, &[plate(0, "TS-1", 1010.0, None, JPEG)], 0.0, 40.0, 1000.0, 1020.0, &y);
        let stream = pdf_content(&ops, 210.0, 297.0);
        assert!(stream.contains("/Im0 Do"), "the content stream must reference the XObject");
        let imgs = collect_images(&[ops.as_slice()]);
        assert_eq!(imgs.len(), 1);
        let pdf = assemble_pdf_with_images(&[stream], 210.0, 297.0, &imgs);
        assert!(pdf.starts_with(b"%PDF-1.7"));
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/Subtype /Image"), "an image XObject is written");
        assert!(text.contains("/Filter /DCTDecode"), "JPEG rides in as JPEG — never re-encoded");
        assert!(text.contains("/XObject << /Im0 "), "and the page's resources name it");
        // The exact delivered bytes must survive: a re-encode would quietly degrade a plate.
        let needle = [0xFFu8, 0xD8, 1, 2, 3, 0xD9];
        assert!(pdf.windows(needle.len()).any(|w| w == needle), "the JPEG bytes are stored verbatim");
    }

    #[test]
    fn a_page_with_no_images_writes_the_same_pdf_it_always_did() {
        // report.rs and the frontend's single-page path both go through the no-image route;
        // adding XObjects must not change a plain composite by a byte.
        let stream = "0.1 0.1 0.1 rg\n".to_string();
        let old = assemble_pdf(&[stream.clone()], 210.0, 297.0);
        let new = assemble_pdf_with_images(&[stream], 210.0, 297.0, &[]);
        assert_eq!(old, new);
        assert!(!String::from_utf8_lossy(&old).contains("/XObject"));
    }

    #[test]
    fn an_svg_page_carries_its_plates_inline_so_a_delivered_file_is_self_contained() {
        let st = image_style(serde_json::json!({ "dataset": "THIN SECTION", "size": 0.5 }));
        let mut ops = Vec::new();
        let y = |d: f32| d as f64;
        draw_image_series(&mut ops, &st, &[plate(0, "TS-1", 1010.0, None, JPEG)], 0.0, 40.0, 1000.0, 1020.0, &y);
        let svg = svg_page(&ops, 210.0, 297.0);
        assert!(svg.contains("data:image/jpeg;base64,"), "no external file references");
        assert!(svg.contains(r#"preserveAspectRatio="none""#), "the box is already the right shape");
    }

    /// 20 core plugs over 10 m: φ climbing 0.10 → 0.29, plus one absurd plug.
    fn plugs() -> (Vec<f32>, Vec<f32>) {
        let d: Vec<f32> = (0..20).map(|i| 1000.0 + i as f32 * 0.5).collect();
        let mut v: Vec<f32> = (0..20).map(|i| 0.10 + i as f32 * 0.01).collect();
        v[3] = 0.95; // a plug no sandstone ever had — must survive as an outlier, not vanish
        (d, v)
    }

    #[test]
    fn a_point_series_prints_one_box_per_depth_bin() {
        let (d, v) = plugs();
        let core: Vec<(String, f32, f32)> =
            d.iter().zip(&v).map(|(d, v)| ("CPOR".to_string(), *d, *v)).collect();
        let ps = point_style(serde_json::json!({
            "source": "core", "item": "CPOR", "color": "#5f7350",
            "min": 0.0, "max": 1.0, "display": "box", "bin": 5.0
        }));
        let mut ops = Vec::new();
        let y = |x: f32| x as f64;
        draw_point_series(
            &mut ops, &ps, ScaleType::Linear, &core, &[], 0.0, 10.0, 990.0, 1020.0, &y,
        );
        // Plugs span 1000.0–1009.5, so a 5 m bin gives exactly two bins, each with a filled
        // box, a median rule and a whisker spine.
        let boxes = fills(&ops).len();
        assert_eq!(boxes, 2, "one box body per populated depth bin");
        assert!(ops.iter().filter(|o| matches!(o, DrawOp::Line { .. })).count() >= 6);
        // The 0.95 plug is beyond the Tukey fence, so it prints as its own mark rather than
        // stretching the box that summarises the real plugs.
        assert!(ops.iter().any(|o| matches!(o, DrawOp::Rect { w, .. } if (*w - 0.5).abs() < 1e-9)));
    }

    /// A curve track draws its point series as points over the curves, each on its own scale:
    /// core plugs on the log they calibrate. Pinned from both sides. The same series, asked for
    /// as a histogram, is bars in a point-data track and one mark per plug in a curve track; a
    /// track of any other kind draws none; and the screen is held to the same two rules, so a
    /// print cannot show plugs the log view left out.
    #[test]
    fn a_curve_track_draws_its_point_series_as_points_over_the_curves() {
        let (d, v) = plugs();
        let core: Vec<(String, f32, f32)> = d.iter().zip(&v).map(|(d, v)| ("CPOR".to_string(), *d, *v)).collect();
        let track = |kind: &str| -> crate::layout::Track {
            serde_json::from_value(serde_json::json!({
                "title": "Porosity", "width_weight": 1.0, "scale_type": "linear", "kind": kind, "curves": [],
                "points": [{ "source": "core", "item": "CPOR", "color": "#5f7350", "min": 0.0, "max": 1.0, "display": "histogram", "bin": 5.0 }]
            }))
            .unwrap()
        };
        let drawn = |kind: &str| -> Vec<DrawOp> {
            let mut ops = Vec::new();
            let y = |x: f32| x as f64;
            draw_track_points(&mut ops, &track(kind), &core, &[], 0.0, 10.0, 990.0, 1020.0, &y);
            ops
        };
        let over = drawn("curves");
        assert_eq!(fills(&over).len(), d.len(), "one mark per plug over the curves");
        assert!(!over.iter().any(|o| matches!(o, DrawOp::Rect { .. })), "and no histogram bars, whatever the series asks for");
        let own = drawn("point_data");
        assert!(own.iter().any(|o| matches!(o, DrawOp::Rect { .. })), "in its own track the same series is the histogram it asks for");
        assert_ne!(fills(&own).len(), d.len(), "not one mark per plug");
        for kind in ["well_diagram", "array_log", "image"] {
            assert!(drawn(kind).is_empty(), "a {kind} track draws no point series");
        }
        assert_eq!((point_display_in(crate::layout::TrackKind::Curves, Some("text")), point_display_in(crate::layout::TrackKind::PointData, None)), ("points", "points"));

        // The screen asks the same two questions, in `plotCanvas.ts`, and nowhere else.
        let panel = include_str!("../../src/ui/logViewPanel.ts");
        assert!(panel.contains("trackDrawsPoints(t.kind)") && panel.contains("pointDisplayIn(track.kind, style.display)"), "the log view no longer asks which tracks draw points, or how");
        assert!(!panel.contains(r#"=== "point_data""#), "the log view decides by track kind on its own again");
    }

    /// A shading can take its colour from a curve's value. Pinned from both sides: a renderer
    /// that shaded everything in one colour passes every "it is shaded" check, and one that
    /// coloured a missing value with the ramp's first colour passes every check on a complete
    /// curve.
    #[test]
    fn a_shading_coloured_by_a_curve_takes_the_ramps_colour_for_that_value_and_missing_is_never_painted() {
        use crate::layout::ScaleType::{Linear, Log};
        // The ramp: 32 steps, a position past either end takes the end colour, and exactly
        // these colours - the same literals as the screen's test.
        assert_eq!((palette_bin(-1.0), palette_bin(0.0), palette_bin(0.5), palette_bin(0.999), palette_bin(1.0), palette_bin(7.0)), (0, 0, 16, 31, 31, 31));
        assert_eq!([palette_hex(None, 0), palette_hex(None, 16), palette_hex(None, 31)], ["#450659", "#22948b", "#f3e626"]);
        assert_eq!([palette_hex(Some("earth"), 0), palette_hex(Some("earth"), 16), palette_hex(Some("earth"), 31)], ["#faeec0", "#b67d3c", "#412c21"]);
        assert_eq!((palette_hex(Some("no such ramp"), 16), palette_hex(None, 99)), (palette_hex(Some("viridis"), 16), palette_hex(None, 31)));

        let style = |extra: serde_json::Value| -> crate::layout::CurveStyle {
            let mut base = serde_json::json!({ "curve_name": "GR", "color": "#000000", "min": 0.0, "max": 1.0, "fill": "right", "fill_by": "gr" });
            base.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            serde_json::from_value(base).unwrap()
        };
        // Which curve colours a shading is asked of one function, and only an edge shading has one.
        assert_eq!(style(serde_json::json!({})).colour_by(), Some("gr"));
        assert_eq!(style(serde_json::json!({ "fill_by": "  " })).colour_by(), None);
        for other in ["curve", "stack", "flag", "blocks", "none"] {
            assert_eq!(style(serde_json::json!({ "fill": other })).colour_by(), None, "a {other} display has colours of its own");
        }
        let saved = serde_json::to_value(style(serde_json::json!({ "fill_by": null }))).unwrap();
        assert!(saved.get("fill_by").is_none() && saved.get("fill_palette").is_none(), "an unset colouring is left out of the saved layout");

        let depth = [100.0f32, 101.0, 102.0, 103.0, 104.0];
        let half = [0.5f32; 5];
        let y = |d: f32| d as f64;
        let drawn = |cs: &crate::layout::CurveStyle, by: &[f32], by_scale, top: f32| -> Vec<(String, Vec<(f64, f64)>)> {
            let mut ops = Vec::new();
            draw_colour_fill(&mut ops, cs, Linear, &half, &depth, (by, &depth, 0.0, 1.0, by_scale), 0.0, 10.0, top, 104.0, &y);
            fills(&ops)
        };
        let right = style(serde_json::json!({}));
        // Each interval takes the colour of the MEAN of the colouring curve's two ends, and an
        // interval with a missing end is not shaded at all.
        let shaded = drawn(&right, &[0.0, 0.0, 1.0, f32::NAN, 1.0], Linear, 100.0);
        assert_eq!(shaded.iter().map(|(fill, _)| fill.as_str()).collect::<Vec<_>>(), vec!["#450659", "#22948b"]);
        assert_eq!(shaded[0].1, vec![(10.0, 100.0), (5.0, 100.0), (5.0, 101.0), (10.0, 101.0)], "from the curve to the RIGHT edge");
        assert!(shaded.iter().all(|(_, pts)| pts.iter().all(|(_, y)| *y <= 102.0)), "nothing is painted from 102 down, where the colouring curve is missing: {shaded:?}");
        // The first interval after a gap is shaded: a sample just below a missing one is a
        // reading of its own. (The shared reader answers a sample's depth from the pair above
        // it, which made this interval read as missing.)
        let after = drawn(&right, &[f32::NAN, 0.0, 0.0, 0.0, 0.0], Linear, 100.0);
        assert_eq!(after.len(), 1);
        assert_eq!((after[0].1[1], after[0].1[after[0].1.len() - 2]), ((5.0, 101.0), (5.0, 104.0)), "shaded from 101, the first reading, to the base");
        assert_eq!(sample_at_depths(&[100.0, 102.0, 104.0], &[f32::NAN, 2.0, 4.0], &[99.0, 100.0, 101.0, 102.0, 103.0, 104.0, 105.0]).iter().map(|v| if v.is_nan() { -1.0 } else { *v }).collect::<Vec<_>>(), vec![-1.0, -1.0, -1.0, 2.0, 3.0, 4.0, -1.0], "a sample's own depth gives the sample; between two it is the line; never across a missing one or past an end");
        // Neighbouring intervals of one colour are one shape.
        let one = drawn(&right, &[0.0; 5], Linear, 100.0);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].1, vec![(10.0, 100.0), (5.0, 100.0), (5.0, 101.0), (5.0, 102.0), (5.0, 103.0), (5.0, 104.0), (10.0, 104.0)]);
        // A value past the scale's end takes the end colour; it is not left out.
        assert_eq!(drawn(&right, &[5.0; 5], Linear, 100.0).iter().map(|(fill, _)| fill.as_str()).collect::<Vec<_>>(), vec!["#f3e626"]);
        // A value with no place on the colouring curve's own axis is not painted.
        assert!(drawn(&right, &[0.0; 5], Log, 100.0).is_empty(), "zero has no colour on a log axis");
        // A stepped curve holds its upper value, so its colour is that value's and not a mean.
        let stepped = drawn(&style(serde_json::json!({ "draw_style": "step" })), &[0.0, 1.0, 1.0, 1.0, 1.0], Linear, 100.0);
        assert_eq!(stepped.iter().map(|(fill, _)| fill.as_str()).collect::<Vec<_>>(), vec!["#450659", "#f3e626"]);
        // The page's top cuts the first shape, the left edge and the other ramp are honoured.
        let left = drawn(&style(serde_json::json!({ "fill": "left", "fill_palette": "earth" })), &[0.0; 5], Linear, 100.5);
        assert_eq!((left[0].0.as_str(), left[0].1[0], left[0].1[1]), ("#faeec0", (0.0, 100.5), (5.0, 100.5)));
        // Solid enough to read unless the style says otherwise.
        let opacity = |cs: &crate::layout::CurveStyle| -> f64 {
            let mut ops = Vec::new();
            draw_colour_fill(&mut ops, cs, Linear, &half, &depth, (&[0.0; 5], &depth, 0.0, 1.0, Linear), 0.0, 10.0, 100.0, 104.0, &y);
            match &ops[0] { DrawOp::Fill { opacity, .. } => *opacity, _ => f64::NAN }
        };
        assert_eq!((opacity(&right), opacity(&style(serde_json::json!({ "fill_opacity": 0.5 })))), (COLOUR_FILL_OPACITY as f64, 0.5));

        // The colouring curve is a curve of the SAME track: its own name finds itself, a
        // sibling is found with its own scale, and a name that is not in the track finds
        // nothing - which shades nothing, never one plain colour.
        let track: crate::layout::Track = serde_json::from_value(serde_json::json!({ "title": "GR", "width_weight": 1.0, "scale_type": "linear", "curves": [
            { "curve_name": "GR", "color": "#000000", "min": 0.0, "max": 150.0, "fill": "right", "fill_by": "GR" },
            { "curve_name": "VCL", "color": "#000000", "min": 0.0, "max": 1.0, "fill": "left", "fill_by": "gr" },
            { "curve_name": "SP", "color": "#000000", "min": 0.0, "max": 1.0, "fill": "left", "fill_by": "RT" },
            { "curve_name": "CALI", "color": "#000000", "min": 0.0, "max": 1.0, "fill": "left" }
        ] })).unwrap();
        let production = crate::core_ancestry_tests::production_rust(include_str!("composite.rs"));
        let frame = equations::TrackCurveFrame { curve_name: "GR".into(), depth: vec![1.0], value: vec![2.0] };
        let frame_of = |s: &crate::layout::CurveStyle| (s.curve_name == "GR").then_some(&frame);
        let found = |i: usize| colouring_curve(&track, &track.curves[i], &frame_of).map(|(s, _)| (s.curve_name.as_str(), s.max));
        assert_eq!((found(0), found(1), found(2), found(3)), (Some(("GR", 150.0)), Some(("GR", 150.0)), None, None));
        // The same curve twice, the second on a backup scale: coloured by its own name it is
        // read on ITS scale, not on the first one's.
        let backup: crate::layout::Track = serde_json::from_value(serde_json::json!({ "title": "GR", "width_weight": 1.0, "scale_type": "linear", "curves": [
            { "curve_name": "GR", "color": "#000000", "min": 0.0, "max": 150.0 },
            { "curve_name": "GR", "color": "#000000", "min": 150.0, "max": 300.0, "fill": "left", "fill_by": "GR" }
        ] })).unwrap();
        assert_eq!(colouring_curve(&backup, &backup.curves[1], &frame_of).map(|(s, _)| (s.min, s.max)), Some((150.0, 300.0)));
        // In print every coloured shading of a track is drawn before any of its lines, as on
        // screen: the pass that draws them comes before the loop that draws the curves.
        let pass = production.find("for cs in track.curves.iter().filter(|cs| cs.colour_by().is_some())").expect("the shading pass");
        let lines = production.find("for cs in &track.curves {").expect("the curve loop");
        assert!(pass < lines, "a coloured shading is drawn curve by curve again, over the lines listed before it");
        // The line of a coloured shading is drawn without a shading of its own, found or not.
        assert!(production.contains("line_only = crate::layout::CurveStyle { fill: None, ..cs.clone() };"), "a coloured shading is drawn over a plain one again");
        // The screen asks which curve colours a shading through its one function too.
        let renderer = include_str!("../../src/LogCanvasRenderer.ts");
        assert!(renderer.contains("const colourBy = fillColourBy(curveStyle);") && renderer.contains(r#"colourBy ? { ...curveStyle, fill: "none" } : curveStyle"#));
    }

    /// A class track printed its blocks and the words "class blocks": on paper nothing said which
    /// formation a colour was. A track whose curve Formation Code wrote now lists the formations
    /// the printed interval holds, each beside the colour of its blocks, in the lines every
    /// other header entry is drawn in.
    ///
    /// Pinned from both sides. The key goes only where the names are known to fit: a facies
    /// track, a class curve beside a value curve, and a curve the order was rebuilt under all
    /// print exactly what they printed. And a track with no key keeps the standard band, so a
    /// layout with no formation track is the page it always was.
    #[test]
    fn a_printed_class_track_lists_the_named_classes_its_interval_holds_and_any_other_prints_as_it_did() {
        const WELL: &str = "00000000-0000-0000-0000-000000000001";
        let conn = Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        for (name, top, base) in [("Upper Sand", 100.0_f32, 200.0_f32), ("Middle Shale", 200.0, 300.0), ("Basement", 300.0, 400.0)] {
            conn.execute(
                "INSERT INTO zones (well_id, zone_name, top_depth, bottom_depth, depth_datum) VALUES (?1, ?2, ?3, ?4, 'MD')",
                params![WELL, name, top, base],
            )
            .unwrap();
        }
        crate::formation::ensure_order(&conn, false).unwrap();
        crate::db::declare_class_curves(&conn, WELL, &["FORMATION".to_string()], crate::formation::MODULE).unwrap();
        crate::db::declare_class_curves(&conn, WELL, &["FACIES".to_string()], "electrofacies").unwrap();

        let track = |value: serde_json::Value| serde_json::from_value::<crate::layout::Track>(value).unwrap();
        let blocks = |name: &str| {
            track(serde_json::json!({ "title": name, "width_weight": 1.0, "scale_type": "linear",
                "curves": [{ "curve_name": name, "color": "#c67139", "min": 0.0, "max": 3.0, "fill": "blocks" }] }))
        };
        let beside_a_curve = track(serde_json::json!({ "title": "GR", "width_weight": 1.0, "scale_type": "linear", "curves": [
            { "curve_name": "GR", "color": "#111111", "min": 0.0, "max": 150.0 },
            { "curve_name": "FORMATION", "color": "#c67139", "min": 0.0, "max": 3.0, "fill": "blocks" }] }));
        let layout = Layout { name: "t".into(), tracks: vec![blocks("FORMATION"), blocks("FACIES"), beside_a_curve] };
        let frame = |name: &str| {
            (name.to_string(), equations::TrackCurveFrame { curve_name: name.into(), depth: vec![150.0, 250.0, 260.0, 350.0, 360.0], value: vec![0.0, 1.0, f32::NAN, 2.0, 2.0] })
        };
        let frames: HashMap<String, equations::TrackCurveFrame> = [frame("FORMATION"), frame("FACIES"), frame("GR")].into_iter().collect();
        let names = |keys: &ClassKeys, index: usize| keys.get(&index).map(|rows| rows.iter().map(|row| row.name.clone()).collect::<Vec<_>>());

        let keys = class_keys(&conn, WELL, &layout, &frames, 100.0, 400.0);
        assert_eq!(names(&keys, 0), Some(vec!["Upper Sand".to_string(), "Middle Shale".to_string(), "Basement".to_string()]));
        assert_eq!(names(&keys, 1), None, "a facies track has no names: its numbers are not formations");
        assert_eq!(names(&keys, 2), None, "a class curve beside a value curve keeps that curve's header");
        assert_eq!(
            names(&class_keys(&conn, WELL, &layout, &frames, 200.0, 300.0), 0),
            Some(vec!["Middle Shale".to_string()]),
            "only what the printed interval holds, and a missing sample is not a class"
        );
        let (r, g, b) = blend_white(hex_rgb(facies_color(1)), 0.85);
        assert_eq!(keys[&0][1].color, format!("#{:02x}{:02x}{:02x}", (r * 255.0).round() as u8, (g * 255.0).round() as u8, (b * 255.0).round() as u8), "the colour of that class's blocks, at their strength");

        let header = |index: usize, keys: &ClassKeys| {
            let band = track_header_h(&layout, 90.0, &|_, _| None, keys);
            let mut ops = Vec::new();
            draw_track_header(&mut ops, &layout.tracks[index], 0.0, 30.0, 0.0, band, &|_| None, None, false, keys.get(&index).map_or(&[][..], Vec::as_slice), 0, false);
            (ops, band)
        };
        let texts = |ops: &[DrawOp]| ops.iter().filter_map(|op| match op { DrawOp::Text { s, .. } => Some(s.clone()), _ => None }).collect::<Vec<_>>();
        let fills = |ops: &[DrawOp]| ops.iter().filter_map(|op| match op { DrawOp::Rect { fill: Some(fill), .. } => Some(fill.clone()), _ => None }).collect::<Vec<_>>();

        let (keyed, band) = header(0, &keys);
        assert_eq!(texts(&keyed), vec!["FORMATION", "Upper Sand", "Middle Shale", "Basement"], "the title, then a line for each formation, shallow first");
        assert_eq!(band, HEADER_TITLE_H + HEADER_LINE_H * 3.0, "the band has room for the title and the three lines");
        for row in &keys[&0] {
            assert!(fills(&keyed).contains(&row.color), "each name has a mark in its blocks' colour");
        }
        assert_eq!(texts(&header(1, &keys).0), vec!["FACIES", "class blocks"], "a class track with no names prints what it printed");

        let none = ClassKeys::new();
        let (plain, plain_band) = header(0, &none);
        assert_eq!(texts(&plain), vec!["FORMATION", "class blocks"]);
        assert_eq!(plain_band, TRACK_HEADER_H, "and a layout with no key keeps the standard band");

        // Past the limit the last line counts what is left out, as any other header does.
        let long: Vec<HeaderRow> = (0..20)
            .map(|i| HeaderRow { name: format!("F{i}"), mark: Mark::Area, color: "#000000".into(), scale: (0.0, 0.0), log: false, ramp: None, hatch: None, layer: false })
            .collect();
        let narrow = class_key_columns(&long, 0.0, 6.0, false);
        assert_eq!(narrow.len(), 1, "a track with room for one name across is one column");
        assert_eq!(narrow[0].2.len(), HEADER_MAX_LINES);
        assert!(matches!(narrow[0].2.last(), Some(HeaderLine::More(7))));

        // A long key in a wide track is laid in columns, filled downwards, and the band is as
        // tall as ONE column: twelve names in a track that holds three across take four lines.
        let twelve = &long[..12];
        let need = 0.8 + SWATCH_W + SWATCH_GAP + text_w("F11", 2.4, false) + 1.2;
        let wide = class_key_columns(twelve, 0.0, need * 3.2, false);
        let listed = |column: &(f64, f64, Vec<HeaderLine<'_>>)| column.2.iter().filter_map(|line| if let HeaderLine::Name(row) = line { Some(row.name.clone()) } else { None }).collect::<Vec<_>>();
        assert_eq!(wide.iter().map(listed).collect::<Vec<_>>(), vec![vec!["F0", "F1", "F2", "F3"], vec!["F4", "F5", "F6", "F7"], vec!["F8", "F9", "F10", "F11"]]);
        assert_eq!(class_key_shape(twelve, need * 3.2, false), (4, 3));
        assert_eq!(class_key_shape(twelve, need * 2.5, false), (6, 2), "as many columns as the track holds with every name whole");
        assert_eq!(class_key_shape(&long[..3], need * 9.0, false), (3, 1), "a short key is one list read downwards, however wide the track");

        // The order rebuilt under the curve: its numbers may be the old ones, so no name is printed.
        conn.execute("UPDATE zones SET top_depth = 500.0, bottom_depth = 600.0 WHERE zone_name = 'Upper Sand'", []).unwrap();
        crate::formation::ensure_order(&conn, true).unwrap();
        assert!(class_keys(&conn, WELL, &layout, &frames, 100.0, 400.0).is_empty(), "names that may not fit are not printed");
    }

    /// The box a header mark stands in, and its colour, whatever the mark is drawn as: a filled
    /// box, a line's stroke across the box, or a sample's diamond in its middle. Where a mark is
    /// and how large its box is are one question for all three. For a header drawn from x = 0.
    fn mark_box(op: &DrawOp) -> Option<(String, f64, f64, f64, f64)> {
        let sized = |w: f64| [(SWATCH_W, 1.5), (HATCH_W, 2.4)].into_iter().find(|(width, _)| (w - width).abs() < 1e-9);
        match op {
            DrawOp::Rect { x, y, w, h, fill: Some(fill), .. } => sized(*w).filter(|(_, height)| height == h).map(|(w, h)| (fill.clone(), *x, *y, w, h)),
            DrawOp::Poly { pts, stroke, .. } if pts.len() == 2 && pts[0].1 == pts[1].1 => sized(pts[1].0 - pts[0].0).map(|(w, h)| (stroke.clone(), pts[0].0, pts[0].1 - h / 2.0, w, h)),
            DrawOp::Fill { pts, fill, .. } if pts.len() == 4 && pts[0].0 == pts[2].0 => sized(2.0 * (pts[0].0 - 0.8)).map(|(w, h)| (fill.clone(), 0.8, pts[1].1 - h / 2.0, w, h)),
            _ => None,
        }
    }

    /// A shading that carries a hatch is told from its neighbours by the hatch as much as by the
    /// colour: two minerals in one yellow, one dotted and one bricked. The printed header listed
    /// only the colour, so the column could not be read from its own key. A hatched shading now
    /// shows itself in the header - its colour at the strength it is printed, the hatch over it,
    /// drawn by the routine that draws the shading - in a box as tall as a header line allows:
    /// a whole tile of the small patterns, most of a large one.
    ///
    /// Pinned from both sides: a header that hatched everything would pass a test that only
    /// asked for a hatch, and a shading with none keeps the swatch it always had.
    #[test]
    fn a_printed_track_header_shows_the_hatch_of_a_hatched_shading_and_a_plain_one_prints_as_it_did() {
        let track = |value: serde_json::Value| serde_json::from_value::<crate::layout::Track>(value).unwrap();
        let header = |t: &crate::layout::Track, width: f64| {
            let layout = crate::layout::Layout { name: "t".into(), tracks: vec![t.clone()] };
            let band = track_header_h(&layout, width, &|_, _| None, &ClassKeys::new());
            let mut ops = Vec::new();
            draw_track_header(&mut ops, t, 0.0, width, 0.0, band, &|_| None, None, layout_keys_a_hatch(&layout), &[], 0, false);
            (ops, band)
        };
        let line_of = |ops: &[DrawOp], name: &str| ops.iter().find_map(|op| match op { DrawOp::Text { s, y, .. } if s == name => Some(*y), _ => None }).unwrap();
        let name_x = |ops: &[DrawOp], name: &str| ops.iter().find_map(|op| match op { DrawOp::Text { s, x, .. } if s == name => Some(*x), _ => None }).unwrap();
        let hatches = |ops: &[DrawOp]| -> Vec<(&'static str, Vec<(f64, f64)>)> {
            ops.iter().filter_map(|op| match op { DrawOp::Hatch { pts, pattern } => Some((*pattern, pts.clone())), _ => None }).collect()
        };
        let plain = |ops: &[DrawOp]| -> Vec<String> {
            ops.iter().skip(1).filter_map(mark_box).filter(|mark| mark.4 == 1.5).map(|mark| mark.0).collect()
        };
        let column = |patterns: [Option<&str>; 2], edge: Option<&str>| {
            track(serde_json::json!({
                "title": "Volumes", "width_weight": 1.0, "scale_type": "linear",
                "curves": [
                    { "curve_name": "VOL_QUARTZ", "color": "#000000", "min": 0.0, "max": 1.0, "fill": "stack", "fill_color": "#ffff00", "fill_pattern": patterns[0] },
                    { "curve_name": "VOL_CALCITE", "color": "#000000", "min": 0.0, "max": 1.0, "fill": "stack", "fill_color": "#00ffff", "fill_pattern": patterns[1] },
                    { "curve_name": "GR", "color": "#008000", "min": 0.0, "max": 150.0, "fill": "left", "fill_color": "#ff0000", "fill_pattern": edge }
                ]
            }))
        };

        // A - a hatched layer shows its shading: the fill at the layer's strength, the hatch over
        // the same shape, on the line of its own name and inside the header. The layer with no
        // hatch keeps its plain swatch.
        let (ops, band) = header(&column([Some("dots"), None], None), 40.0);
        let found = hatches(&ops);
        assert_eq!(found.len(), 1, "one hatched layer, one hatch");
        let (pattern, pts) = &found[0];
        assert_eq!(*pattern, "dots");
        let (x0, x1) = (pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min), pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max));
        let (y0, y1) = (pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min), pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max));
        let tile = crate::layout::fill_pattern("dots").unwrap();
        assert!(x1 - x0 >= tile.w * crate::layout::MM_PER_CSS_PX && y1 - y0 >= tile.h * crate::layout::MM_PER_CSS_PX, "the box holds a whole tile: {:.2} x {:.2} mm", x1 - x0, y1 - y0);
        let line = line_of(&ops, "VOL_QUARTZ");
        assert!(y1 <= line && y0 > line - HEADER_LINE_H, "the box sits on its own line: {y0:.2}..{y1:.2} against {line:.2}");
        assert!(x0 >= 0.0 && x1 <= name_x(&ops, "VOL_QUARTZ") && y0 > 4.0 && y1 <= band, "inside the header, left of its name and under the title");
        let under = ops.iter().position(|op| matches!(op, DrawOp::Hatch { .. })).unwrap();
        match &ops[under - 1] {
            DrawOp::Fill { pts: shaded, fill, opacity } => {
                assert_eq!(shaded, pts, "the hatch lies over its own shading");
                assert_eq!((fill.as_str(), *opacity), ("#ffff00", STACK_OPACITY as f64), "at the strength the layer is printed");
            }
            _ => panic!("a hatch with no shading under it"),
        }
        // In a layout that keys a hatch every colour mark is the box's size: the layer with no
        // hatch and the curve read by its line take a plain mark of that size, each on its own
        // line, and no small swatch is left.
        assert!(plain(&ops).is_empty(), "no small swatch beside the boxes: {:?}", plain(&ops));
        let box_of = |ops: &[DrawOp], colour: &str| -> Vec<(f64, f64, f64, f64)> {
            ops.iter().skip(1).filter_map(mark_box).filter(|mark| mark.0 == colour).map(|mark| (mark.1, mark.2, mark.3, mark.4)).collect()
        };
        assert!(ops.iter().any(|op| matches!(op, DrawOp::Poly { stroke, .. } if stroke == "#008000")), "the curve read by its line is marked with a stroke");
        for (name, colour) in [("VOL_CALCITE", "#26ffff"), ("GR", "#008000")] {
            let boxes = box_of(&ops, colour);
            let pitch = line_of(&ops, name) - line;
            assert_eq!(boxes.len(), 1, "one mark for {name}");
            let (bx, by, bw, bh) = boxes[0];
            assert!((bx - x0).abs() < 1e-9 && (by - (y0 + pitch)).abs() < 1e-9 && (bw - (x1 - x0)).abs() < 1e-9 && (bh - (y1 - y0)).abs() < 1e-9, "the mark of {name} is the hatch box's size and place, on its own line: {boxes:?}");
            assert!((name_x(&ops, name) - name_x(&ops, "VOL_QUARTZ")).abs() < 1e-9);
        }

        // B - the other side: with no hatch anywhere the header holds no hatch and no shading,
        // only the swatches it always printed.
        let (ops, _) = header(&column([None, None], None), 40.0);
        assert!(!ops.iter().any(|op| matches!(op, DrawOp::Hatch { .. } | DrawOp::Fill { .. })));
        assert_eq!(plain(&ops), vec!["#ffff26", "#26ffff", "#008000"]);

        // C - a curve shaded to the track edge keeps the swatch of its LINE and shows the
        // shading beside it: the line's colour and the shading's are two statements.
        let (ops, _) = header(&column([None, None], Some("bricks")), 40.0);
        assert_eq!(hatches(&ops).iter().map(|(pattern, _)| *pattern).collect::<Vec<_>>(), vec!["bricks"]);
        assert!(plain(&ops).is_empty(), "the line's mark and the layers' are boxes beside the hatch box");
        let (line_box, hatch_box) = (box_of(&ops, "#008000"), &hatches(&ops)[0].1);
        assert_eq!(line_box.len(), 1, "the line's own mark stays");
        assert!(line_box[0].0 + line_box[0].2 < hatch_box.iter().map(|p| p.0).fold(f64::INFINITY, f64::min), "and the shading's box is beside it, not over it");
        let under = ops.iter().position(|op| matches!(op, DrawOp::Hatch { .. })).unwrap();
        assert!(matches!(&ops[under - 1], DrawOp::Fill { fill, opacity, .. } if fill == "#ff0000" && *opacity == EDGE_FILL_OPACITY as f64), "the edge shading at its own strength");

        // D - a track takes the boxes whole or not at all. Under 11 mm a box would leave a name
        // less than the box's own width: the track keeps the small marks, and a hatch box only
        // where the whole name fits beside it. From 11 mm on every mark is a box.
        let (ops, _) = header(&column([Some("dots"), Some("bricks")], None), 9.0);
        assert!(text_w("VOL_CALCITE", 1.5, false) > 9.0 - 1.6 - 4.4 - 0.6, "the fixture is a track the name does not fit in beside a box");
        assert!(hatches(&ops).is_empty(), "no room for the whole name at 9 mm, no box");
        assert_eq!(plain(&ops), vec!["#ffff26", "#26ffff", "#008000"]);
        let (ops, _) = header(&column([Some("dots"), Some("bricks")], None), 14.0);
        assert_eq!(hatches(&ops).len(), 2, "at 14 mm both layers show their hatch");
        assert!(plain(&ops).is_empty() && box_of(&ops, "#008000").len() == 1, "and the line's mark is a box too");

        // E - the marks of a LAYOUT are one size: a track with no hatch of its own, and a point
        // series, take the box where another track of the layout keys a hatch - and keep the
        // small mark in a layout that keys none.
        let points = track(serde_json::json!({
            "title": "Core", "kind": "point_data", "width_weight": 1.0, "scale_type": "linear", "curves": [],
            "points": [
                { "source": "core", "item": "CPERM", "color": "#0000ff", "min": 0.0, "max": 1.0 },
                { "source": "core", "item": "MOBILITY", "color": "#111111", "min": 0.0, "max": 1.0 }
            ]
        }));
        let beside = |other: crate::layout::Track| {
            let layout = crate::layout::Layout { name: "t".into(), tracks: vec![other, points.clone()] };
            let mut ops = Vec::new();
            draw_track_header(&mut ops, &points, 0.0, 14.0, 0.0, 20.0, &|_| None, None, layout_keys_a_hatch(&layout), &[], 0, false);
            ops
        };
        let ops = beside(column([Some("dots"), None], None));
        assert!(plain(&ops).is_empty(), "beside a hatched track the point series take the box");
        assert!(box_of(&ops, "#0000ff").iter().chain(box_of(&ops, "#111111").iter()).all(|b| (b.2 - 4.4).abs() < 1e-9 && (b.3 - 2.4).abs() < 1e-9) && box_of(&ops, "#0000ff").len() == 1);
        let texts_of = |ops: &[DrawOp]| -> Vec<String> { ops.iter().filter_map(|op| match op { DrawOp::Text { s, .. } => Some(s.clone()), _ => None }).collect() };
        assert!(texts_of(&ops).iter().any(|s| s == "MOBILITY"), "and in a 14 mm track a name of eight letters is still whole: {:?}", texts_of(&ops));
        assert_eq!(plain(&beside(column([None, None], None))), vec!["#0000ff", "#111111"], "a layout with no hatch keeps the small marks");
        let texts = |ops: &[DrawOp]| -> Vec<String> { ops.iter().filter_map(|op| match op { DrawOp::Text { s, .. } => Some(s.clone()), _ => None }).collect() };
        let (ops, _) = header(&column([Some("dots"), Some("bricks")], None), 40.0);
        assert!(texts(&ops).iter().any(|s| s == "VOL_QUARTZ") && texts(&ops).iter().any(|s| s == "VOL_CALCITE"), "beside a box a name is whole: {:?}", texts(&ops));

        // F - a shading between two curves is keyed at ITS strength, and only while its
        // reference is in the track: with the reference gone nothing is shaded.
        let crossover = |to: &str| {
            track(serde_json::json!({
                "title": "Porosity", "width_weight": 1.0, "scale_type": "linear",
                "curves": [
                    { "curve_name": "NPHI", "color": "#0000ff", "min": 0.45, "max": -0.15, "fill": "curve", "fill_to": to, "fill_color": "#ffcc00", "fill_pattern": "dots" },
                    { "curve_name": "RHOB", "color": "#ff0000", "min": 1.95, "max": 2.95 }
                ]
            }))
        };
        let (ops, _) = header(&crossover("rhob"), 40.0);
        let under = ops.iter().position(|op| matches!(op, DrawOp::Hatch { .. })).expect("a crossover with its reference in the track shows its hatch");
        assert!(matches!(&ops[under - 1], DrawOp::Fill { fill, opacity, .. } if fill == "#ffcc00" && *opacity == CROSSOVER_FILL_OPACITY as f64));
        assert!(hatches(&header(&crossover("DT"), 40.0).0).is_empty(), "no reference, no shading, no hatch in the header");

        // The screen states the same two default strengths, once (`plotCanvas.ts`).
        let screen = include_str!("../../src/ui/plotCanvas.ts");
        assert!(screen.contains(&format!("export const EDGE_FILL_OPACITY = {EDGE_FILL_OPACITY};")), "the screen's edge strength is the print's");
        assert!(screen.contains(&format!("export const CROSSOVER_FILL_OPACITY = {CROSSOVER_FILL_OPACITY};")), "the screen's crossover strength is the print's");

        // E - a shading coloured by a curve's value carries no hatch, so its header shows none.
        let coloured = track(serde_json::json!({
            "title": "GR", "width_weight": 1.0, "scale_type": "linear",
            "curves": [
                { "curve_name": "GR", "color": "#008000", "min": 0.0, "max": 150.0, "fill": "left", "fill_by": "GR", "fill_pattern": "dots" },
                { "curve_name": "CALI", "color": "#000000", "min": 6.0, "max": 16.0 }
            ]
        }));
        assert!(hatches(&header(&coloured, 40.0).0).is_empty());
    }

    /// A shading between a curve and a FIXED VALUE is drawn against that value on the curve's
    /// own scale: one colour where the curve reads left of it, the other where it reads right,
    /// and the two meet where the curve crosses the value. Asked for on a quality curve, which
    /// the reference suite shades from 1; until then a shading went to a track edge or to another
    /// curve and a quality track was shaded from the left edge. Pinned from both sides: a fixed
    /// value on any other shading is not read, a shading that names only a curve has no fixed
    /// value, and such a shading is keyed in the header with no reference curve in the track
    /// while one that names neither is not.
    #[test]
    fn a_shading_to_a_fixed_value_is_drawn_between_the_curve_and_that_value_on_the_curves_own_scale() {
        let style = |value: serde_json::Value| serde_json::from_value::<crate::layout::CurveStyle>(value).unwrap();
        let quality = style(serde_json::json!({
            "curve_name": "SM_QUALITY", "color": "#ff0000", "min": 0.0, "max": 5.0,
            "fill": "curve", "fill_base": 1.0, "fill_color": "#00aa00", "fill_color2": "#ffc1c1"
        }));
        assert_eq!(quality.baseline(), Some(1.0));
        assert_eq!(
            style(serde_json::json!({ "curve_name": "Q", "color": "#000000", "min": 0.0, "max": 5.0, "fill": "left", "fill_base": 1.0 })).baseline(),
            None,
            "a fixed value is read only on a shading between a curve and a reference"
        );
        assert_eq!(
            style(serde_json::json!({ "curve_name": "NPHI", "color": "#000000", "min": 0.45, "max": -0.15, "fill": "curve", "fill_to": "RHOB" })).baseline(),
            None,
            "a shading that names a curve and no value still takes the curve"
        );
        assert_eq!(quality.fill_to, None);
        let back: serde_json::Value = serde_json::to_value(&quality).unwrap();
        assert_eq!(back["fill_base"], serde_json::json!(1.0), "the value is saved with the layout");

        // Drawn by the crossover's own code, against the value at every depth: the track is
        // 100 wide on a 0 to 5 scale, so the value 1 sits at 20.
        let depth = [100.0f32, 101.0, 102.0, 103.0];
        let vals = [0.0f32, 0.0, 2.0, 2.0];
        let base = vec![1.0f32; depth.len()];
        let mut ops = Vec::new();
        draw_curve(
            &mut ops, &quality, ScaleType::Linear, &vals, &depth,
            Some((base.as_slice(), &depth[..], quality.min, quality.max, ScaleType::Linear)),
            0.0, 100.0, 100.0, 103.0, &|d| (d - 100.0) as f64,
        );
        let fills: Vec<(String, Vec<(f64, f64)>)> = ops
            .iter()
            .filter_map(|op| match op { DrawOp::Fill { pts, fill, .. } => Some((fill.clone(), pts.clone())), _ => None })
            .collect();
        let touches = |pts: &[(f64, f64)], x: f64| pts.iter().any(|p| (p.0 - x).abs() < 1e-9);
        assert_eq!(fills.len(), 4, "one interval below the value, the crossing interval in two halves, one above");
        assert_eq!(fills[0].0, "#00aa00", "left of the value takes the first colour");
        assert!(touches(&fills[0].1, 0.0) && touches(&fills[0].1, 20.0), "between the curve and the value");
        assert_eq!((fills[1].0.as_str(), fills[2].0.as_str()), ("#00aa00", "#ffc1c1"));
        assert!(
            fills[1].1.iter().any(|p| (p.0 - 20.0).abs() < 1e-9 && (p.1 - 1.5).abs() < 1e-9),
            "the two colours meet where the curve crosses the value: {:?}", fills[1].1
        );
        assert_eq!(fills[3].0, "#ffc1c1", "right of the value takes the second colour");
        assert!(touches(&fills[3].1, 20.0) && touches(&fills[3].1, 40.0));

        // The header keys a hatched shading to a fixed value with no reference curve in the
        // track; a shading that names neither a value nor a curve shades nothing and is not keyed.
        let track = |value: serde_json::Value| serde_json::from_value::<crate::layout::Track>(value).unwrap();
        let one = |extra: serde_json::Value| {
            let mut curve = serde_json::json!({ "curve_name": "SM_QUALITY", "color": "#ff0000", "min": 0.0, "max": 5.0, "fill": "curve", "fill_pattern": "dots" });
            curve.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            track(serde_json::json!({
                "title": "Quality", "width_weight": 1.0, "scale_type": "linear",
                "curves": [curve, { "curve_name": "CONDNUM", "color": "#0000ff", "min": 0.0, "max": 5.0 }]
            }))
        };
        assert!(header_rows(&one(serde_json::json!({ "fill_base": 1.0 })), &|_| None)[0].hatch.is_some());
        assert!(header_rows(&one(serde_json::json!({})), &|_| None)[0].hatch.is_none());

        // And the page asks through the one function.
        let production = crate::core_ancestry_tests::production_rust(include_str!("composite.rs"));
        assert!(production.contains("if let Some(base) = cs.baseline()"), "the page reads the fixed value through `baseline`");
    }

    /// A printed track title wraps onto further lines at word spaces, and the header band grows
    /// by those lines for the whole layout; the curve names of a track start at the left, in one
    /// column after the widest marks. Pinned from both sides: a title that fits still prints as
    /// the one line it always was and adds nothing to the band, a single word too wide for its
    /// track is made smaller and never broken, a title past the limit of lines is cut on the
    /// last one, and a name too long for the shared column starts after its own marks instead
    /// of being cut to line up.
    #[test]
    fn a_printed_track_title_wraps_at_word_spaces_and_curve_names_start_in_one_column_at_the_left() {
        let track = |value: serde_json::Value| serde_json::from_value::<crate::layout::Track>(value).unwrap();
        let layout = |tracks: Vec<crate::layout::Track>| crate::layout::Layout { name: "t".into(), tracks };
        let header = |t: &crate::layout::Track, width: f64| {
            let band = track_header_h(&layout(vec![t.clone()]), width, &|_, _| None, &ClassKeys::new());
            let mut ops = Vec::new();
            draw_track_header(&mut ops, t, 0.0, width, 0.0, band, &|_| None, None, layout_keys_a_hatch(&layout(vec![t.clone()])), &[], 0, false);
            (ops, band)
        };
        let bold = |ops: &[DrawOp]| -> Vec<(String, f64, f64)> {
            ops.iter().filter_map(|op| match op { DrawOp::Text { s, size, y, bold: true, .. } => Some((s.clone(), *size, *y)), _ => None }).collect()
        };
        let name_x = |ops: &[DrawOp], name: &str| ops.iter().find_map(|op| match op { DrawOp::Text { s, x, anchor: Anchor::Start, bold: false, .. } if s == name => Some(*x), _ => None }).unwrap();
        let titled = |title: &str| {
            track(serde_json::json!({
                "title": title, "width_weight": 1.0, "scale_type": "linear",
                "curves": [
                    { "curve_name": "NPHI", "color": "#0000ff", "min": 0.45, "max": -0.15 },
                    { "curve_name": "RHOB", "color": "#ff0000", "min": 1.95, "max": 2.95 }
                ]
            }))
        };
        let two_lines = HEADER_TITLE_H + HEADER_LINE_H * 4.0;

        // A title that fits: the one line it always was, and nothing added to the band.
        let (ops, band) = header(&titled("Porosity"), 30.0);
        assert_eq!(bold(&ops), vec![("Porosity".to_string(), 2.9, 4.0)]);
        assert_eq!(band, two_lines);

        // A title too long for its track: whole words on further lines at the standard size,
        // none cut, and the band taller by each line past the first. The names stay under it.
        let (ops, band) = header(&titled("Density / Neutron / Sonic"), 20.0);
        let lines = bold(&ops);
        assert_eq!(lines.iter().map(|(s, _, _)| s.as_str()).collect::<Vec<_>>(), vec!["Density /", "Neutron /", "Sonic"]);
        assert!(lines.iter().all(|(_, size, _)| *size == 2.9));
        assert_eq!(lines.iter().map(|(_, _, y)| *y).collect::<Vec<_>>(), vec![4.0, 4.0 + TITLE_LINE_H, 4.0 + 2.0 * TITLE_LINE_H]);
        assert_eq!(band, two_lines + 2.0 * TITLE_LINE_H);
        let last_title = 4.0 + 2.0 * TITLE_LINE_H;
        assert!(ops.iter().all(|op| !matches!(op, DrawOp::Text { bold: false, size, y, .. } if *y - *size < last_title)), "every line under the title is clear of its last line");
        for (s, size, _) in &lines {
            assert!(text_w(s, *size, true) <= 20.0 - 0.6 + 1e-9, "'{s}' stays inside its track");
        }

        // The band is one height for the whole layout: a title that wraps in one track makes
        // the band taller for the track beside it too.
        let both = layout(vec![titled("Density / Neutron / Sonic"), titled("Porosity")]);
        assert_eq!(track_header_h(&both, 40.0, &|_, _| None, &ClassKeys::new()), two_lines + 2.0 * TITLE_LINE_H);
        assert_eq!(track_header_h(&both, 200.0, &|_, _| None, &ClassKeys::new()), two_lines, "and in tracks wide enough it does not wrap");

        // One word wider than the track is made smaller, as a whole title used to be, and is
        // not broken in the middle.
        let (ops, band) = header(&titled("Resistivity"), 12.0);
        let lines = bold(&ops);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].0 == "Resistivity" && lines[0].1 < 2.9 && lines[0].1 >= 2.0, "{:?}", lines[0]);
        assert_eq!(band, two_lines);

        // Past the limit of lines the rest stays on the last line and is cut there.
        let (ops, band) = header(&titled("Deep and shallow and micro resistivity logs"), 14.0);
        let lines = bold(&ops);
        assert_eq!(lines.len(), TITLE_MAX_LINES);
        assert!(lines[TITLE_MAX_LINES - 1].0.ends_with(".."), "{:?}", lines);
        assert!(lines[..TITLE_MAX_LINES - 1].iter().all(|(s, _, _)| !s.ends_with("..")));
        assert_eq!(band, two_lines + TITLE_LINE_H * (TITLE_MAX_LINES - 1) as f64);

        // Names: the marks start at the left edge and the names in one column after the widest
        // marks of the track - a line's mark and its hatched shading's box here, one mark below.
        // The layout keys a hatch, so every mark is the hatch box's size.
        let mixed = |plain_name: &str| {
            track(serde_json::json!({
                "title": "T", "width_weight": 1.0, "scale_type": "linear",
                "curves": [
                    { "curve_name": "GR", "color": "#008000", "min": 0.0, "max": 150.0, "fill": "left", "fill_color": "#ff0000", "fill_pattern": "dots" },
                    { "curve_name": plain_name, "color": "#000000", "min": 6.0, "max": 16.0 }
                ]
            }))
        };
        let (ops, _) = header(&mixed("CALI"), 40.0);
        let column = 0.8 + 4.4 + 0.6 + 4.4 + 0.6;
        assert!((name_x(&ops, "GR") - column).abs() < 1e-9 && (name_x(&ops, "CALI") - column).abs() < 1e-9, "GR at {}, CALI at {}", name_x(&ops, "GR"), name_x(&ops, "CALI"));
        let swatch_x: Vec<f64> = ops.iter().skip(1).filter_map(mark_box).filter(|mark| mark.4 == 2.4).map(|mark| mark.1).collect();
        assert_eq!(swatch_x, vec![0.8, 0.8], "both marks start at the left edge");
        // Two plain curves: the column is one swatch wide.
        let (ops, _) = header(&titled("Porosity"), 30.0);
        assert!((name_x(&ops, "NPHI") - 3.4).abs() < 1e-9 && (name_x(&ops, "RHOB") - 3.4).abs() < 1e-9);

        // A name that fits after its own mark but not after the shared column starts after its
        // own mark, whole: lining the names up never cuts one that fitted.
        let long_name = "RESISTIVITY_DEEP_EDITED";
        let width = 1.6 + 9.4 + 0.6 + text_w(long_name, 1.5, false) - 1.0;
        let (ops, _) = header(&mixed(long_name), width);
        assert!((name_x(&ops, long_name) - 5.8).abs() < 1e-9, "the long name starts at {}", name_x(&ops, long_name));
        assert!(ops.iter().any(|op| matches!(op, DrawOp::Text { s, .. } if s == long_name)), "and is whole");
        assert!((name_x(&ops, "GR") - column).abs() < 1e-9);
    }

    /// The printed track header lists every curve the track draws by value: its name beside a
    /// swatch of its colour, then its scale - once for neighbours drawn on the same scale - and
    /// a track with one such curve prints the header it always did. Pinned from both sides: a
    /// header that listed everything (class displays, text labels, curves a track of another
    /// kind never draws, a scale after every stack layer) would pass a test that only asked for
    /// more lines, and one that kept the old single line would pass a test that only asked for
    /// the old output.
    #[test]
    fn a_printed_track_header_lists_every_curve_with_its_own_scale_and_one_curve_prints_as_it_did() {
        let track = |value: serde_json::Value| serde_json::from_value::<crate::layout::Track>(value).unwrap();
        let texts = |ops: &[DrawOp]| -> Vec<String> {
            ops.iter().filter_map(|op| match op { DrawOp::Text { s, .. } => Some(s.clone()), _ => None }).collect()
        };
        // The colour marks in the order they are drawn: a filled box, a step of a ramp, or the
        // stroke of a curve read by its line.
        let swatches = |ops: &[DrawOp]| -> Vec<String> {
            ops.iter().skip(1).filter_map(|op| match op { DrawOp::Rect { fill: Some(fill), .. } => Some(fill.clone()), DrawOp::Poly { stroke, .. } => Some(stroke.clone()), _ => None }).collect()
        };
        let header_with = |t: &crate::layout::Track, width: f64, height: f64, shown: &dyn Fn(usize) -> Option<(f32, f32)>| {
            let mut ops = Vec::new();
            draw_track_header(&mut ops, t, 0.0, width, 0.0, height, shown, None, false, &[], 0, false);
            ops
        };
        let header = |t: &crate::layout::Track, width: f64, height: f64| header_with(t, width, height, &|_| None);
        let layout = |tracks: Vec<crate::layout::Track>| crate::layout::Layout { name: "t".into(), tracks };
        let band_of = |t: &crate::layout::Track| track_header_h(&layout(vec![t.clone()]), 200.0, &|_, _| None, &ClassKeys::new());
        let band_at = |t: &crate::layout::Track, width: f64| track_header_h(&layout(vec![t.clone()]), width, &|_, _| None, &ClassKeys::new());
        // Every text stays inside its track and no two on one line run into each other.
        let assert_fits = |ops: &[DrawOp], width: f64| {
            let mut spans: Vec<(f64, f64, f64, String)> = Vec::new();
            for op in ops {
                if let DrawOp::Text { s, size, bold, x, y, anchor, .. } = op {
                    let w = text_w(s, *size, *bold);
                    let (left, right) = match anchor { Anchor::Start => (*x, *x + w), Anchor::End => (*x - w, *x), Anchor::Middle => (*x - w / 2.0, *x + w / 2.0) };
                    assert!(left >= -1e-9 && right <= width + 1e-9, "'{s}' at size {size:.2} runs from {left:.2} to {right:.2} in a {width} mm track");
                    for (y2, l2, r2, s2) in &spans {
                        assert!((y - y2).abs() > 1e-9 || right <= *l2 + 1e-9 || left >= *r2 - 1e-9, "'{s}' and '{s2}' overlap on one line in a {width} mm track");
                    }
                    spans.push((*y, left, right, s.clone()));
                }
            }
        };

        // One curve: the frame, the title and the two scale ends, as it has always been.
        let single = track(serde_json::json!({
            "title": "GR", "width_weight": 1.0, "scale_type": "linear",
            "curves": [{ "curve_name": "GR", "color": "#008000", "min": 0.0, "max": 150.0 }]
        }));
        let ops = header(&single, 30.0, 12.0);
        assert_eq!(ops.len(), 4, "frame, title and two scale ends - no swatch, no name");
        assert_eq!(texts(&ops), vec!["GR", "0", "150"]);
        assert!(matches!(&ops[1], DrawOp::Text { size, y, bold: true, anchor: Anchor::Middle, .. } if *size == 2.9 && *y == 4.0));
        assert!(matches!(&ops[2], DrawOp::Text { x, y, size, anchor: Anchor::Start, .. } if *x == 0.8 && *size == 2.4 && (*y - 10.8).abs() < 1e-9));
        assert!(matches!(&ops[3], DrawOp::Text { x, y, size, anchor: Anchor::End, .. } if *x == 29.2 && *size == 2.4 && (*y - 10.8).abs() < 1e-9));
        assert_eq!(band_of(&single), TRACK_HEADER_H);

        // Two curves on different scales and a class display: each curve's name and under it
        // its own scale, in the track's order; the facies blocks are not listed.
        let pair = track(serde_json::json!({
            "title": "Porosity", "width_weight": 1.0, "scale_type": "linear",
            "curves": [
                { "curve_name": "NPHI", "color": "#0000ff", "min": 0.45, "max": -0.15 },
                { "curve_name": "FACIES", "color": "#000000", "min": 0.0, "max": 1.0, "fill": "blocks" },
                { "curve_name": "RT", "color": "#ff0000", "min": 0.2, "max": 2000.0, "scale": "log" }
            ]
        }));
        let band = track_header_h(&layout(vec![single.clone(), pair.clone()]), 200.0, &|_, _| None, &ClassKeys::new());
        assert_eq!(band, HEADER_TITLE_H + HEADER_LINE_H * 4.0, "room for the title and four lines, for the whole layout");
        let ops = header(&pair, 24.0, band);
        assert_eq!(texts(&ops), vec!["Porosity", "NPHI", "0.45", "-0.15", "RT", "0.20", "2000 (log)"]);
        assert_eq!(swatches(&ops), vec!["#0000ff", "#ff0000"]);
        let line_of = |text: &str| ops.iter().find_map(|op| match op { DrawOp::Text { s, y, .. } if s == text => Some(*y), _ => None }).unwrap();
        assert!((line_of("0.20") - (band - 1.2)).abs() < 1e-9, "the last line sits on the bottom edge");
        assert!((line_of("NPHI") - (band - 1.2 - 3.0 * HEADER_LINE_H)).abs() < 1e-9 && line_of("NPHI") > 4.0 + 2.9, "the first is the upper line, clear of the title");
        assert!((line_of("0.45") - line_of("NPHI") - HEADER_LINE_H).abs() < 1e-9 && (line_of("RT") - line_of("0.45") - HEADER_LINE_H).abs() < 1e-9, "a scale is the line under its name");
        assert!(ops.iter().all(|op| !matches!(op, DrawOp::Text { s, color, .. } if s == "NPHI" && color != "#111111")), "a name is printed in ink, not in the curve's colour");
        assert_fits(&ops, 24.0);
        // Each swatch sits on the line of its own name.
        let swatch_line = |colour: &str| ops.iter().filter_map(mark_box).find(|mark| mark.0 == colour).map(|mark| mark.2 + 1.6).unwrap();
        assert!((swatch_line("#0000ff") - line_of("NPHI")).abs() < 1e-9 && (swatch_line("#ff0000") - line_of("RT")).abs() < 1e-9);
        // Each scale line prints its own curve's converted scale, by its place in the track.
        let converted = header_with(&pair, 24.0, band, &|index| (index == 2).then_some((32.0, 212.0)));
        assert_eq!(texts(&converted), vec!["Porosity", "NPHI", "0.45", "-0.15", "RT", "32", "212 (log)"]);

        // Neighbours on one scale share one scale line, under their names. A stack is one
        // quantity on its first layer's scale, whatever a later layer's own min and max say,
        // and each layer shows its fill colour.
        let stack = track(serde_json::json!({
            "title": "Volumes", "width_weight": 1.0, "scale_type": "linear",
            "curves": [
                { "curve_name": "VOL_QUARTZ", "color": "#000000", "min": 0.0, "max": 1.0, "fill": "stack", "fill_color": "#ffff00" },
                { "curve_name": "VOL_CALCITE", "color": "#000000", "min": 0.0, "max": 5.0, "fill": "stack", "fill_color": "#00ffff" },
                { "curve_name": "PHIE", "color": "#0000ff", "min": 0.0, "max": 1.0 },
                { "curve_name": "SW", "color": "#00aa00", "min": 0.0, "max": 1.0, "scale": "log" }
            ]
        }));
        let ops = header(&stack, 40.0, band_of(&stack));
        assert_eq!(texts(&ops), vec!["Volumes", "VOL_QUARTZ", "VOL_CALCITE", "PHIE", "0", "1", "SW", "0", "1 (log)"], "the same ends on another axis are another scale");
        assert_eq!(swatches(&ops), vec!["#ffff26", "#26ffff", "#0000ff", "#00aa00"], "a layer's swatch is its fill at the strength the layer is printed");
        assert_eq!(band_of(&stack), HEADER_TITLE_H + HEADER_LINE_H * 6.0);
        // A converted scale reaches every layer through the first one, and a later layer's own
        // is not a scale of anything.
        let through_first = texts(&header_with(&stack, 40.0, band_of(&stack), &|index| (index == 0).then_some((0.0, 100.0))));
        assert_eq!(through_first, vec!["Volumes", "VOL_QUARTZ", "VOL_CALCITE", "0", "100", "PHIE", "0", "1", "SW", "0", "1 (log)"]);
        assert_eq!(texts(&header_with(&stack, 40.0, band_of(&stack), &|index| (index == 1).then_some((0.0, 100.0)))), texts(&ops));

        // The band is measured with the scales the headers are drawn with. Two curves on one
        // stored scale share a scale line; shown in another unit, one of them no longer does,
        // and the band has to be a line taller or the names print over the title.
        let warm = track(serde_json::json!({
            "title": "T", "width_weight": 1.0, "scale_type": "linear",
            "curves": [
                { "curve_name": "TEMP", "color": "#ff0000", "min": 0.0, "max": 150.0 },
                { "curve_name": "GR", "color": "#008000", "min": 0.0, "max": 150.0 }
            ]
        }));
        let in_fahrenheit = |track_index: usize, curve_index: usize| (track_index == 0 && curve_index == 0).then_some((32.0f32, 302.0f32));
        assert_eq!(band_of(&warm), HEADER_TITLE_H + HEADER_LINE_H * 3.0);
        let band = track_header_h(&layout(vec![warm.clone()]), 200.0, &in_fahrenheit, &ClassKeys::new());
        assert_eq!(band, HEADER_TITLE_H + HEADER_LINE_H * 4.0);
        let ops = header_with(&warm, 40.0, band, &|curve_index| in_fahrenheit(0, curve_index));
        assert_eq!(texts(&ops), vec!["T", "TEMP", "32", "302", "GR", "0", "150"]);
        assert!(ops.iter().all(|op| !matches!(op, DrawOp::Text { s, y, .. } if s != "T" && *y < 4.0 + 2.9)), "every line is clear of the title");

        // A shading coloured by a curve's value shows its ramp where the swatch would be, low
        // to high, in the seven steps the screen's header shows - and only where the shading
        // really is coloured that way, and only where the track has room for it.
        let coloured = track(serde_json::json!({
            "title": "GR", "width_weight": 1.0, "scale_type": "linear",
            "curves": [
                { "curve_name": "GRN", "color": "#000000", "min": 0.0, "max": 150.0, "fill": "left", "fill_by": "GRN", "fill_palette": "earth" },
                { "curve_name": "VSH", "color": "#ff0000", "min": 0.0, "max": 1.0, "fill": "right", "fill_by": "VSH" },
                { "curve_name": "SP", "color": "#0000ff", "min": -160.0, "max": 40.0, "fill_by": "GRN" }
            ]
        }));
        let ramp_of = |palette: Option<&str>| HEADER_RAMP_BINS.iter().map(|bin| palette_hex(palette, *bin)).collect::<Vec<_>>();
        let mut expected = ramp_of(Some("earth"));
        expected.extend(ramp_of(None));
        expected.push("#0000ff".into());
        assert_eq!(swatches(&header(&coloured, 40.0, band_of(&coloured))), expected, "a ramp for each coloured shading, a plain swatch for the curve with none");
        let tight = header(&coloured, 12.0, band_of(&coloured));
        assert_eq!(swatches(&tight), vec!["#000000", "#ff0000", "#0000ff"], "in a narrow track the plain swatch and the name are what stay");
        assert_fits(&tight, 12.0);
        let wide = header(&coloured, 40.0, band_of(&coloured));
        assert_fits(&wide, 40.0);
        // A name starts to the right of what stands before it, ramp or plain swatch.
        for ops in [&wide, &tight] {
            for pair in ops.windows(2) {
                if let (DrawOp::Rect { x, w, h, .. }, DrawOp::Text { x: name_x, s, .. }) = (&pair[0], &pair[1]) {
                    assert!(*h != 1.5 || *name_x >= x + w - 1e-9, "'{s}' starts at {name_x:.2}, inside the swatch that ends at {:.2}", x + w);
                }
                if let (DrawOp::Poly { pts, .. }, DrawOp::Text { x: name_x, s, .. }) = (&pair[0], &pair[1]) {
                    assert!(*name_x >= pts[1].0 - 1e-9, "'{s}' starts at {name_x:.2}, inside the stroke that ends at {:.2}", pts[1].0);
                }
            }
        }

        // Point series drawn by value are listed; one shown as text is not, and neither are
        // curves left in a track that is no longer a curve track - it does not draw them. A log
        // track says so for its points too.
        let points = track(serde_json::json!({
            "title": "Core", "width_weight": 1.0, "scale_type": "log", "kind": "point_data",
            "curves": [{ "curve_name": "LEFTOVER", "color": "#000000", "min": 0.0, "max": 1.0 }],
            "points": [
                { "source": "core", "item": "CPERM", "color": "#aa0000", "min": 0.001, "max": 10000.0 },
                { "source": "aux", "dataset": "DESC", "item": "LITH", "color": "#000000", "min": 0.0, "max": 1.0, "display": "text" },
                { "source": "core", "item": "CGD", "color": "#0000aa", "min": 2.5, "max": 3.0 }
            ]
        }));
        assert_eq!(
            texts(&header(&points, 40.0, band_of(&points))),
            vec!["Core", "CPERM", "0.001", "10000 (log)", "CGD", "2.50", "3 (log)"],
            "and a scale end below one hundredth is not printed as zero"
        );

        // Past the limit the last line counts what is left out, and a name is never listed
        // without its scale. Twenty on twenty scales: six names each with its scale, and the
        // count. Twenty on ONE scale: twelve names, their scale, the count.
        let twenty = |max_of: &dyn Fn(usize) -> f64| track(serde_json::json!({
            "title": "Many", "width_weight": 1.0, "scale_type": "linear",
            "curves": (0..20).map(|i| serde_json::json!({ "curve_name": format!("C{i}"), "color": "#000000", "min": 0.0, "max": max_of(i) })).collect::<Vec<_>>()
        }));
        let alike = twenty(&|_| 1.0);
        assert_eq!(band_of(&alike), HEADER_TITLE_H + HEADER_LINE_H * HEADER_MAX_LINES as f64);
        let listed = texts(&header(&alike, 40.0, band_of(&alike)));
        assert_eq!(listed.iter().filter(|s| s.starts_with('C')).count(), 12);
        assert_eq!(listed[listed.len() - 3..], ["0".to_string(), "1".to_string(), "+8 more".to_string()]);
        let apart = twenty(&|i| 10.0 + i as f64);
        assert_eq!(band_of(&apart), HEADER_TITLE_H + HEADER_LINE_H * (HEADER_MAX_LINES - 1) as f64);
        let listed = texts(&header(&apart, 40.0, band_of(&apart)));
        assert_eq!(listed.iter().filter(|s| s.starts_with('C')).count(), 6);
        assert_eq!(listed[listed.len() - 4..], ["C5".to_string(), "0".to_string(), "15".to_string(), "+14 more".to_string()]);

        // Every text is fitted to its track - smaller first, then cut - and the two scale ends
        // are made smaller together. Every curve keeps its swatch, its name and its scale in a
        // narrow track; the log note is what goes, before the ends become too small to read.
        let long = track(serde_json::json!({
            "title": "Deep and shallow resistivity", "width_weight": 1.0, "scale_type": "log",
            "curves": [
                { "curve_name": "RESISTIVITY_DEEP_EDITED", "color": "#000000", "min": 0.2, "max": 20000.0 },
                { "curve_name": "RXO", "color": "#888888", "min": 0.2, "max": 20000.0 }
            ]
        }));
        for width in [11.0, 14.0, 21.75, 43.5] {
            let ops = header(&long, width, band_at(&long, width));
            assert_fits(&ops, width);
            assert_eq!(swatches(&ops).len(), 2, "both curves keep their swatch at {width} mm");
            let shown = texts(&ops);
            assert!(shown.iter().any(|s| s.starts_with("RES")) && shown.iter().any(|s| s == "RXO"), "both curves keep a name that tells them apart at {width} mm: {shown:?}");
            assert_eq!(shown[shown.len() - 2], "0.20");
            assert_eq!(shown[shown.len() - 1], if width > 20.0 { "20000 (log)" } else { "20000" }, "at {width} mm");
            assert!(ops.iter().all(|op| !matches!(op, DrawOp::Text { size, .. } if *size < 1.2)), "nothing is printed too small to read at {width} mm");
        }
        // In a track with no room for two readable numbers the scale ends are left out, not
        // printed over each other or too small to read; the swatches still tell the curves apart.
        let sliver = header(&long, 6.0, band_at(&long, 6.0));
        assert_fits(&sliver, 6.0);
        assert!(!texts(&sliver).iter().any(|s| s == "0.20" || s.starts_with("20000")) && swatches(&sliver).len() == 2, "{:?}", texts(&sliver));
        assert!(sliver.iter().all(|op| !matches!(op, DrawOp::Text { size, .. } if *size < 1.2)));
        let narrow = texts(&header(&long, 14.0, band_at(&long, 14.0)));
        assert_eq!(narrow[..3], ["Deep and".to_string(), "shallow".to_string(), "resistivity".to_string()], "a title wraps onto lines of whole words");
        assert!(narrow[3].starts_with("RESIS") && narrow[3].ends_with(".."), "a name that cannot be made small enough is cut: {:?}", narrow[3]);
        let flags = track(serde_json::json!({
            "title": "F", "width_weight": 1.0, "scale_type": "linear",
            "curves": [{ "curve_name": "FACIES", "color": "#000000", "min": 0.0, "max": 1.0, "fill": "blocks" }]
        }));
        assert_fits(&header(&flags, 6.0, 12.0), 6.0);
        assert_eq!(fit_text("GR", 2.4, 20.0, 1.7, false), Some(("GR".to_string(), 2.4)), "a text that fits is left exactly as it is");
        assert_eq!(fit_text("GR", 2.4, 0.5, 1.7, false), None, "and one that cannot fit at all is not printed");

        // The width rule is the face's own, and the PDF places a centred text by it: a title of
        // capitals is wider than half its size a character, which is what the PDF used to assume.
        assert!((text_w("GR", 10.0, false) - 15.0).abs() < 1e-9 && (text_w("0.20", 10.0, false) - 19.46).abs() < 1e-9);
        assert!((text_w("W", 10.0, true) - 9.44).abs() < 1e-9 && text_w("r", 10.0, true) > text_w("r", 10.0, false) && text_w("\u{00e9}", 10.0, false) == 10.0);
        let pdf = pdf_content(&[DrawOp::Text { x: 100.0, y: 10.0, size: 10.0, anchor: Anchor::Middle, color: "#000000".into(), bold: true, s: "WWWW".into() }], 200.0, 200.0);
        let start = 100.0 * PT_PER_MM - text_w("WWWW", 10.0 * PT_PER_MM, true) / 2.0;
        assert!(pdf.contains(&format!("{start:.2} ")), "the PDF starts a centred text half its real width left of centre ({start:.2}): {pdf}");
        let pdf = pdf_content(&[DrawOp::Text { x: 100.0, y: 10.0, size: 10.0, anchor: Anchor::End, color: "#000000".into(), bold: true, s: "WWWW".into() }], 200.0, 200.0);
        let start = 100.0 * PT_PER_MM - text_w("WWWW", 10.0 * PT_PER_MM, true);
        assert!(pdf.contains(&format!("{start:.2} ")), "and a right-aligned one its whole width left of its edge ({start:.2}): {pdf}");
        // The PDF writes a hyphen for a character outside ASCII, and measures what it writes.
        let pdf = pdf_content(&[DrawOp::Text { x: 100.0, y: 10.0, size: 10.0, anchor: Anchor::End, color: "#000000".into(), bold: false, s: "\u{00e9}\u{00e9}".into() }], 200.0, 200.0);
        let start = 100.0 * PT_PER_MM - text_w("--", 10.0 * PT_PER_MM, false);
        assert!(pdf.contains(&format!("{start:.2} ")) && pdf.contains("(--)"), "{pdf}");

        // A control character in a typed name does not reach the SVG, where it is not allowed.
        assert_eq!(esc("A\u{1}B<"), "AB&lt;");
        // A scale end that is not a number draws no decades and does not draw them for ever.
        let mut endless = long.clone();
        endless.curves[0].max = f32::INFINITY;
        let mut grid = Vec::new();
        draw_vgrid(&mut grid, &endless, 0.0, 10.0, 0.0, 10.0);
        assert!(grid.is_empty());

        // A top at the head of a page is named under its line, clear of the headers; any other
        // top above its line, as before.
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(near(top_label_y(50.0, 50.0, None), 52.8) && near(top_label_y(53.3, 50.0, None), 56.1) && near(top_label_y(53.5, 50.0, None), 52.7));
        // The name moved under its line must not be printed over by the next top's name: that
        // one goes under its own line too. A top further down is named as ever.
        assert!(near(top_label_y(54.6, 50.0, Some(53.8)), 57.4) && near(top_label_y(70.0, 50.0, Some(53.8)), 69.2));

        // A colour that is not plain hex prints black instead of stopping the export.
        assert_eq!(hex_rgb("\u{20ac}"), (0.0, 0.0, 0.0));
    }

    /// A depth scale placed among the tracks marks each round value of its reference at the
    /// measured depth where the well REACHES it. Pinned from both sides: a scale numbered in
    /// measured depth under a TVDSS title passes every "there are marks" check, and a scale that
    /// joins the reference across a gap or carries it past its last sample passes every check on
    /// a complete curve.
    #[test]
    fn a_depth_scale_marks_the_depth_where_the_reference_reaches_each_round_value() {
        // A well that builds angle: each 1000 of hole gains 1000, then 500, then 250 of TVD.
        let depth = [1000.0f32, 2000.0, 3000.0, 4000.0];
        let tvd = [1000.0f32, 2000.0, 2500.0, 2750.0];
        let ticks = |depth: &[f32], value: &[f32], top: f64, bottom: f64, step: f64| depth_scale_ticks(depth, value, top, bottom, step).expect("few enough marks");
        assert_eq!(
            ticks(&depth, &tvd, 1000.0, 4000.0, 500.0),
            vec![(1000.0, 1000.0), (1500.0, 1500.0), (2000.0, 2000.0), (3000.0, 2500.0)],
            "2500 of TVD is reached at 3000 of hole, and a value on a sample is marked once",
        );
        // A window cuts the scale and nothing outside it is marked.
        assert_eq!(ticks(&depth, &tvd, 1500.0, 3500.0, 500.0), vec![(1500.0, 1500.0), (2000.0, 2000.0), (3000.0, 2500.0)]);
        assert_eq!(depth_scale_span(&depth, &tvd, 1500.0, 3500.0), Some((1500.0, 2625.0, 1500.0, 3500.0)));
        assert_eq!(depth_scale_span(&depth, &tvd, 0.0, 9000.0), Some((1000.0, 2750.0, 1000.0, 4000.0)), "the reference covers 1000 to 4000 of a longer window");
        // The last sample is marked when it sits on a round value.
        assert_eq!(ticks(&depth, &[1000.0, 2000.0, 2500.0, 3000.0], 3000.0, 4000.0, 500.0), vec![(3000.0, 2500.0), (4000.0, 3000.0)]);

        // A gap is not joined, and the reference is not carried past its ends.
        let holed = [1000.0f32, f32::NAN, 3000.0, 4000.0];
        let across = ticks(&depth, &holed, 0.0, 5000.0, 500.0);
        assert_eq!(across, vec![(3000.0, 3000.0), (3500.0, 3500.0), (4000.0, 4000.0)], "no mark between 1000 and 3000, none above 1000, none below 4000");
        assert_eq!(depth_scale_span(&depth, &holed, 0.0, 2500.0), None, "a window that holds only the gap has no scale at all");
        assert_eq!(ticks(&depth, &tvd, 4500.0, 5000.0, 100.0), vec![], "below the last sample there is nothing to mark");

        // A well that turns upward reaches 100 twice; both are marked, and the turn itself once.
        let turned = ticks(&[0.0, 100.0, 200.0, 300.0], &[0.0, 100.0, 60.0, 160.0], 0.0, 300.0, 50.0);
        assert_eq!(turned, vec![(0.0, 0.0), (50.0, 50.0), (100.0, 100.0), (240.0, 100.0), (290.0, 150.0)]);

        // A value HELD over several samples is marked where the reference first gets there, not
        // where it leaves - and a window that opens part way down a flat stretch marks nothing
        // for it, because the reference did not reach that value inside the window.
        let (held_depth, held) = ([0.0f32, 100.0, 200.0, 300.0], [0.0f32, 50.0, 50.0, 100.0]);
        assert_eq!(ticks(&held_depth, &held, 0.0, 300.0, 50.0), vec![(0.0, 0.0), (100.0, 50.0), (300.0, 100.0)]);
        assert_eq!(ticks(&held_depth, &held, 150.0, 300.0, 50.0), vec![(300.0, 100.0)]);
        assert_eq!(ticks(&held_depth, &held, 100.0, 300.0, 50.0), vec![(100.0, 50.0), (300.0, 100.0)], "a sample on the window's top is the top's to mark");
        // Marks come back in depth order, whichever way the reference runs.
        let rising = ticks(&[0.0, 100.0], &[100.0, 0.0], 0.0, 100.0, 25.0);
        assert_eq!(rising, vec![(0.0, 100.0), (25.0, 75.0), (50.0, 50.0), (75.0, 25.0), (100.0, 0.0)]);
        // A curve that is not a depth crosses every round value again and again: the limit is
        // reached and stated, not drawn as the part that fitted.
        let wiggle: Vec<f32> = (0..3000).map(|i| if i % 2 == 0 { 0.0 } else { 100.0 }).collect();
        let along: Vec<f32> = (0..3000).map(|i| i as f32).collect();
        assert_eq!(depth_scale_ticks(&along, &wiggle, 0.0, 3000.0, 50.0), None);
        assert!(depth_scale_ticks(&along[..900], &wiggle[..900], 0.0, 3000.0, 50.0).is_some(), "1,799 marks are still a scale");
        // A hold is never marked where a window opens inside it or on its last sample - also
        // when the hold is the very start of the curve - and the mark the reference climbs to
        // on the window's top is kept.
        assert_eq!(ticks(&[0.0, 100.0, 200.0], &[50.0, 50.0, 100.0], 50.0, 200.0, 50.0), vec![(200.0, 100.0)]);
        assert_eq!(ticks(&held_depth, &[0.0, 50.0, 50.0, 50.0], 200.0, 300.0, 50.0), vec![]);
        assert_eq!(ticks(&held_depth, &held, 200.0, 300.0, 50.0), vec![(300.0, 100.0)]);
        // A value far too large to step through - an undeclared null of 1e30 held over a
        // stretch, or climbing - ends the work: nothing to mark, or too many.
        assert_eq!(ticks(&[0.0, 100.0, 200.0], &[1e30, 1e30, 1e30], 150.0, 200.0, 0.2), vec![]);
        assert_eq!(depth_scale_ticks(&[0.0, 100.0], &[1e30, 1.1e30], 0.0, 100.0, 0.2), None);
        // The window's edges are inside the window: a reference that ends on its top or starts
        // on its base is marked there, and a top a hair above a sample still marks that sample.
        assert_eq!(ticks(&[0.0, 100.0], &[0.0, 100.0], 100.0, 200.0, 50.0), vec![(100.0, 100.0)]);
        assert_eq!(ticks(&[200.0, 300.0], &[200.0, 300.0], 100.0, 200.0, 100.0), vec![(200.0, 200.0)]);
        let hair = 99.99999999;
        assert_eq!(ticks(&[0.0, 50.0, 100.0, 200.0], &[0.0, 50.0, 100.0, 200.0], hair, 200.0, 100.0), vec![(hair, 100.0), (200.0, 200.0)]);
        // Two samples at one depth hand over the same mark; it is returned once.
        assert_eq!(ticks(&[0.0, 100.0, 100.0, 200.0], &[0.0, 100.0, 100.0, 200.0], 0.0, 200.0, 100.0), vec![(0.0, 0.0), (100.0, 100.0), (200.0, 200.0)]);

        // The step leaves labelled marks a readable distance apart, and is round.
        assert_eq!(depth_scale_step(1125.0, 180.0, 22.0), 100.0);
        assert_eq!(depth_scale_step(0.0, 180.0, 22.0), 1.0, "a flat reference still has a step");
        assert_eq!((depth_scale_label(2500.0, 100.0), depth_scale_label(-0.0, 100.0), depth_scale_label(12.5, 0.5)), ("2500".to_string(), "0".to_string(), "12.5".to_string()));

        // On the page: the labels are the reference's values, at the depths where it reaches them.
        let scale = |curves: serde_json::Value| -> crate::layout::Track {
            serde_json::from_value(serde_json::json!({ "title": "TVDSS", "width_weight": 0.4, "scale_type": "linear", "kind": "depth", "curves": curves })).unwrap()
        };
        let labels = |track: &crate::layout::Track, reference: Option<(&[f32], &[f32])>| -> Vec<(String, f64)> {
            let mut ops = Vec::new();
            let y = |d: f32| d as f64 / 10.0;
            draw_depth_scale(&mut ops, track, reference, 0.0, 10.0, 100.0, 400.0, 1000.0, 4000.0, &y);
            ops.iter().filter_map(|op| match op { DrawOp::Text { s, y, .. } => Some((s.clone(), *y)), _ => None }).collect()
        };
        let tvdss = scale(serde_json::json!([{ "curve_name": "tvdss", "color": "#333333", "min": 0.0, "max": 1.0 }]));
        assert_eq!(tvdss.depth_reference().map(|c| c.curve_name.as_str()), Some("tvdss"));
        let drawn = labels(&tvdss, Some((&depth, &tvd)));
        assert!(drawn.contains(&("2500".to_string(), 300.0 + 0.9)), "2500 is printed at 3000 of hole: {drawn:?}");
        assert!(!drawn.iter().any(|(s, _)| s == "3000" || s == "4000"), "and the hole's own depths are not printed under this title: {drawn:?}");
        // A reference this well does not carry is named, and no depth is printed in its place.
        assert_eq!(labels(&tvdss, None).iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), vec!["no TVDSS"]);
        assert_eq!(labels(&tvdss, Some((&depth, &[f32::NAN; 4]))).iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), vec!["no TVDSS"]);
        // With no curve it counts in measured depth.
        let md = scale(serde_json::json!([]));
        assert!(md.depth_reference().is_none());
        let drawn = labels(&md, None);
        assert!(drawn.contains(&("3000".to_string(), 300.0 + 0.9)) && drawn.len() >= 3, "{drawn:?}");
        // A page the well only part fills is marked as finely as a full one: 300 of hole on a
        // page with room for 3000 keeps the step its 30 mm of paper call for, not a tenth of it.
        let short = |bottom: f32| -> Vec<String> {
            let mut ops = Vec::new();
            let y = |d: f32| d as f64 / 10.0;
            draw_depth_scale(&mut ops, &md, None, 0.0, 10.0, 100.0, 400.0, 1000.0, bottom, &y);
            ops.iter().filter_map(|op| match op { DrawOp::Text { s, .. } => Some(s.clone()), _ => None }).collect()
        };
        assert_eq!(short(1300.0), vec!["1000", "1200"], "one label each 20 mm, as on a full page");
        // A reference that is no depth is told so, and nothing is drawn from the part that fitted.
        assert_eq!(labels(&tvdss, Some((&along, &wiggle))).iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), vec!["too many marks"]);
        // Only a depth-scale track has a reference: a curve track's first curve is a curve.
        let curves: crate::layout::Track = serde_json::from_value(serde_json::json!({ "title": "GR", "width_weight": 1.0, "scale_type": "linear", "curves": [{ "curve_name": "TVDSS", "color": "#333333", "min": 0.0, "max": 1.0 }] })).unwrap();
        assert!(curves.depth_reference().is_none());
        // Its header names what it counts in and prints no value scale.
        let header = |track: &crate::layout::Track, unit: Option<&str>| -> Vec<String> {
            let mut ops = Vec::new();
            draw_track_header(&mut ops, track, 0.0, 10.0, 0.0, 12.0, &|_| None, unit, false, &[], 0, false);
            ops.iter().filter_map(|op| match op { DrawOp::Text { s, .. } => Some(s.clone()), _ => None }).collect()
        };
        assert_eq!(header(&tvdss, None), vec!["TVDSS".to_string(), "TVDSS".to_string()]);
        assert_eq!(header(&tvdss, Some("m")), vec!["TVDSS".to_string(), "TVDSS".to_string(), "(m)".to_string()], "the numbers are the curve's own, so its unit is stated");
        assert_eq!(header(&md, Some("ft")), vec!["TVDSS".to_string(), "MD".to_string(), "(ft)".to_string()]);

        // The screen keeps the column and draws no line for the reference, and both sides ask
        // what the scale counts in through one function.
        let renderer = include_str!("../../src/LogCanvasRenderer.ts");
        assert!(renderer.contains(r#"kind === "image" || kind === "depth") continue;"#), "the screen draws the reference of a depth scale as a curve");
        let panel = include_str!("../../src/ui/logViewPanel.ts");
        assert!(panel.contains("depthReference(track)") && panel.contains("depthScaleTicks(series, top, bottom, minor)"), "the log view no longer draws its depth scales from the shared arithmetic");
        let production = crate::core_ancestry_tests::production_rust(include_str!("composite.rs"));
        assert_eq!(production.matches("track.depth_reference()").count(), 4, "the print reads a depth scale's reference somewhere other than the fetch, the unit, the scale and the header");
    }

    /// A curve that names its own axis is placed on it whatever the track's axis is, and a curve
    /// that names none follows the track - so a resistivity can share a track with linear curves.
    /// Pinned from both sides: a renderer that always took the track's axis passes the second
    /// half alone, and one that always took the curve's would have nothing to follow when the
    /// curve names none. The crossover reference and the header are held to the same question.
    #[test]
    fn a_curve_is_placed_on_its_own_axis_when_it_names_one_and_on_the_tracks_when_it_does_not() {
        use crate::layout::ScaleType::{Linear, Log};
        let style = |scale: Option<&str>| -> crate::layout::CurveStyle {
            let mut v = serde_json::json!({ "curve_name": "RT", "color": "#000000", "min": 0.1, "max": 1000.0 });
            if let Some(s) = scale {
                v["scale"] = s.into();
            }
            serde_json::from_value(v).unwrap()
        };
        assert_eq!(style(None).scale_in(Linear), Linear, "a curve with no axis of its own takes the track's");
        assert_eq!(style(None).scale_in(Log), Log);
        assert_eq!(style(Some("log")).scale_in(Linear), Log, "its own axis wins over the track's");
        assert_eq!(style(Some("linear")).scale_in(Log), Linear);
        assert_eq!(style(Some("semilog")).scale_in(Linear), Linear, "a word that names no axis is not one");

        // Where the line lands. 10 on a 0.1 to 1000 scale is mid-track on a log axis and hard
        // against the left edge on a linear one.
        let x_of = |cs: &crate::layout::CurveStyle, track: ScaleType| -> f64 {
            let mut ops = Vec::new();
            let y = |x: f32| x as f64;
            draw_curve(&mut ops, cs, cs.scale_in(track), &[10.0, 10.0], &[1000.0, 1001.0], None, 0.0, 10.0, 990.0, 1020.0, &y);
            ops.iter()
                .find_map(|o| match o {
                    DrawOp::Poly { pts, .. } => Some(pts[0].0),
                    _ => None,
                })
                .expect("a line")
        };
        assert!((x_of(&style(Some("log")), Linear) - 5.0).abs() < 1e-6, "a log curve in a linear track is drawn log");
        assert!(x_of(&style(None), Linear) < 0.2, "and the same curve naming no axis is drawn linear there");
        assert!((x_of(&style(None), Log) - 5.0).abs() < 1e-6);
        assert!(x_of(&style(Some("linear")), Log) < 0.2, "a linear curve in a log track is drawn linear");

        // A crossover reference is placed on ITS axis, as its own line is: shading between a
        // linear curve at the left edge and a log reference at mid-track reaches mid-track.
        let phi: crate::layout::CurveStyle = serde_json::from_value(serde_json::json!({
            "curve_name": "PHI", "color": "#000000", "min": 0.0, "max": 1.0, "fill": "curve", "fill_to": "RT"
        }))
        .unwrap();
        let mut ops = Vec::new();
        let y = |x: f32| x as f64;
        let reference = (&[10.0f32, 10.0][..], &[1000.0f32, 1001.0][..], 0.1f32, 1000.0f32, Log);
        draw_curve(&mut ops, &phi, Linear, &[0.0, 0.0], &[1000.0, 1001.0], Some(reference), 0.0, 10.0, 990.0, 1020.0, &y);
        let reach = fills(&ops).iter().flat_map(|(_, pts)| pts.iter().map(|p| p.0)).fold(0.0f64, f64::max);
        assert!((reach - 5.0).abs() < 1e-6, "the shading must reach the reference on its own log axis, reached {reach}");

        // The header says which axis the curve it quotes is on.
        let track: crate::layout::Track = serde_json::from_value(serde_json::json!({
            "title": "Mixed", "width_weight": 1.0, "scale_type": "linear",
            "curves": [{ "curve_name": "RT", "color": "#000000", "min": 0.1, "max": 1000.0, "scale": "log" }]
        }))
        .unwrap();
        let mut ops = Vec::new();
        draw_track_header(&mut ops, &track, 0.0, 30.0, 0.0, 8.0, &|_| None, None, false, &[], 0, false);
        assert!(
            ops.iter().any(|o| matches!(o, DrawOp::Text { s, .. } if s.ends_with(" (log)"))),
            "a log curve quoted in a linear track's header is marked log"
        );

        // Both renderers ask the one question and never read the track's axis for a curve.
        let print = crate::core_ancestry_tests::production_rust(include_str!("composite.rs"));
        for asked in ["cs.scale_in(track.scale_type)", "rs.scale_in(track.scale_type)", "stack[0].scale_in(track.scale_type)"] {
            assert!(print.contains(asked), "the print no longer asks {asked}");
        }
        let screen = include_str!("../../src/LogCanvasRenderer.ts");
        assert_eq!(
            screen.matches("track.scale_type").count(),
            screen.matches("curveIsLog(track.scale_type").count(),
            "the log view places a curve by the track's axis without asking the curve"
        );
    }

    /// A curve line is the standard solid line unless its style asks otherwise, and then the
    /// thickness multiplies the standard line and the dash is the screen's own, converted to
    /// millimetres. From both sides: a layout that asks for nothing prints the bytes it always
    /// did, and one that asks gets it in the SVG and in the PDF.
    #[test]
    fn a_curve_line_is_the_standard_solid_line_unless_it_asks_for_a_thickness_or_a_dash() {
        let style = |extra: serde_json::Value| -> crate::layout::CurveStyle {
            let mut v = serde_json::json!({ "curve_name": "GR", "color": "#000000", "min": 0.0, "max": 1.0 });
            for (k, x) in extra.as_object().unwrap() {
                v[k.as_str()] = x.clone();
            }
            serde_json::from_value(v).unwrap()
        };
        let line = |cs: &crate::layout::CurveStyle| -> (f64, Option<(f64, f64)>, String, String) {
            let mut ops = Vec::new();
            let y = |x: f32| x as f64;
            draw_curve(&mut ops, cs, ScaleType::Linear, &[0.2, 0.4], &[1000.0, 1001.0], None, 0.0, 10.0, 990.0, 1020.0, &y);
            let (sw, dash) = ops
                .iter()
                .find_map(|o| match o {
                    DrawOp::Poly { sw, dash, .. } => Some((*sw, *dash)),
                    _ => None,
                })
                .expect("a line");
            (sw, dash, svg_page(&ops, 100.0, 100.0), pdf_content(&ops, 100.0, 100.0))
        };
        let mm = crate::layout::MM_PER_CSS_PX;

        let (sw, dash, svg, pdf) = line(&style(serde_json::json!({})));
        assert_eq!((sw, dash), (0.35, None), "a style that asks for nothing is the standard solid line");
        assert!(!svg.contains("stroke-dasharray") && !pdf.contains("] 0 d"), "and writes no dash to either file");

        // Dashed and twice as thick: the 6-on 4-off pixel dash doubles with the line.
        let (sw, dash, svg, pdf) = line(&style(serde_json::json!({ "line_dash": "dash", "line_width": 2.0 })));
        assert!((sw - 0.70).abs() < 1e-12, "twice the standard line, got {sw}");
        let (on, off) = dash.expect("a dash");
        assert!((on - 12.0 * mm).abs() < 1e-9 && (off - 8.0 * mm).abs() < 1e-9, "12 px drawn, 8 px gap, in mm: {on} {off}");
        assert!(svg.contains("stroke-dasharray="), "the SVG carries the dash");
        assert!(pdf.contains("[9.00 6.00] 0 d") && pdf.contains("[] 0 d"), "the PDF sets the dash and clears it after the line");

        let (sw, dash, _, _) = line(&style(serde_json::json!({ "line_dash": "dot" })));
        assert_eq!(sw, 0.35);
        assert_eq!(dash.map(|(on, off)| ((on / mm).round() as i64 * 2, (off / mm).round() as i64)), Some((4, 3)), "a dot is 1.5 px drawn, 3 px gap");

        // A thin dashed line keeps the standard dash; a word or a number that says nothing is ignored.
        assert_eq!(style(serde_json::json!({ "line_dash": "dash", "line_width": 0.5 })).dash_px(), Some((6.0, 4.0)));
        assert_eq!(style(serde_json::json!({ "line_dash": "wavy" })).dash_px(), None);
        let factor = |w: f64| style(serde_json::json!({ "line_width": w })).line_width_factor();
        assert_eq!((factor(-3.0), factor(0.0), factor(100.0), factor(0.01), factor(2.0)), (1.0, 1.0, 8.0, 0.25, 2.0));
    }

    #[test]
    fn point_samples_off_the_track_scale_are_skipped_not_clamped() {
        let core = vec![
            ("CPOR".to_string(), 1000.0f32, 0.20f32),
            ("CPOR".to_string(), 1001.0, 5.0), // far off a 0–1 porosity axis
        ];
        let ps = point_style(serde_json::json!({
            "source": "core", "item": "CPOR", "color": "#000000", "min": 0.0, "max": 1.0
        }));
        let mut ops = Vec::new();
        let y = |x: f32| x as f64;
        draw_point_series(&mut ops, &ps, ScaleType::Linear, &core, &[], 0.0, 10.0, 990.0, 1020.0, &y);
        assert_eq!(fills(&ops).len(), 1, "the off-scale plug must not print at the track edge");
    }

    #[test]
    fn a_text_point_series_prints_its_labels_from_an_aux_dataset() {
        let aux = vec![
            crate::db::AuxRow {
                dataset: "CORE".into(), depth_top: 1000.0, depth_base: Some(1002.0),
                item: "LITH".into(), value_num: None, value_text: Some("Sandstone, fine".into()),
            },
            crate::db::AuxRow {
                dataset: "CORE".into(), depth_top: 1010.0, depth_base: None,
                item: "LITH".into(), value_num: None, value_text: Some("Shale".into()),
            },
        ];
        let ps = point_style(serde_json::json!({
            "source": "aux", "dataset": "CORE", "item": "LITH", "color": "#000000",
            "min": 0.0, "max": 1.0, "display": "text"
        }));
        let mut ops = Vec::new();
        let y = |x: f32| x as f64;
        draw_point_series(&mut ops, &ps, ScaleType::Linear, &[], &aux, 0.0, 20.0, 990.0, 1020.0, &y);
        let texts: Vec<(f64, String)> = ops
            .iter()
            .filter_map(|o| match o {
                DrawOp::Text { y, s, .. } => Some((*y, s.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 2);
        assert_eq!(texts[0].1, "Sandstone, fine");
        // An interval sample is anchored at its MIDDLE (1000–1002 → 1001), where the
        // description actually applies, not at its top.
        assert!((texts[0].0 - 1001.8).abs() < 0.01);
    }

    fn array_style(json: serde_json::Value) -> crate::layout::ArrayStyle {
        serde_json::from_value(json).unwrap()
    }

    /// 5 depths x 11 realizations, centred on phi = 0.15 and widening downwards. With 11
    /// evenly-spaced values the percentiles land exactly on samples: P10 = centre - 0.8*spread,
    /// P50 = centre, P90 = centre + 0.8*spread — so the band geometry is checkable by hand.
    fn realizations() -> Vec<crate::db::ArrayRow> {
        (0..5)
            .map(|i| {
                let spread = 0.02 * (i as f32 + 1.0);
                crate::db::ArrayRow {
                    depth: 1000.0 + i as f32,
                    samples: (0..=10).map(|k| 0.15 - spread + 2.0 * spread * (k as f32 / 10.0)).collect(),
                }
            })
            .collect()
    }

    #[test]
    fn an_array_band_prints_one_polygon_down_the_high_edge_and_back_up_the_low() {
        let rows = realizations();
        let a = array_style(serde_json::json!({
            "curve_name": "MC_PHIE_REAL", "color": "#4e79a7", "min": 0.0, "max": 1.0
        }));
        let mut ops = Vec::new();
        let y = |x: f32| x as f64;
        draw_array_series(&mut ops, &a, ScaleType::Linear, &rows, 0.0, 100.0, 990.0, 1010.0, &y);

        let f = fills(&ops);
        assert_eq!(f.len(), 1, "one closed polygon for one unbroken run");
        assert_eq!(f[0].1.len(), 10, "5 depths down the high edge, 5 back up the low");
        // Top depth: spread 0.02, so P90 = 0.166 -> x 16.6 and P10 = 0.134 -> x 13.4.
        assert!((f[0].1[0].0 - 16.6).abs() < 1e-3, "high edge {:?}", f[0].1[0]);
        assert_eq!(f[0].1[0].1, 1000.0);
        assert!((f[0].1[9].0 - 13.4).abs() < 1e-3, "low edge closes the polygon {:?}", f[0].1[9]);
        // P50 is the median line, at the centre regardless of how wide the band gets.
        let med = line_pts(&ops);
        assert_eq!(med.len(), 5);
        assert!(med.iter().all(|(x, _)| (x - 15.0).abs() < 1e-3), "median: {med:?}");
    }

    #[test]
    fn the_median_line_can_be_switched_off_without_losing_the_band() {
        let a = array_style(serde_json::json!({
            "curve_name": "MC_PHIE_REAL", "color": "#4e79a7", "min": 0.0, "max": 1.0,
            "show_median": false
        }));
        let mut ops = Vec::new();
        let y = |x: f32| x as f64;
        draw_array_series(&mut ops, &a, ScaleType::Linear, &realizations(), 0.0, 100.0, 990.0, 1010.0, &y);
        assert_eq!(fills(&ops).len(), 1);
        assert!(!ops.iter().any(|o| matches!(o, DrawOp::Poly { .. })));
    }

    #[test]
    fn a_depth_where_nothing_converged_breaks_the_band_instead_of_spanning_it() {
        let mut rows = realizations();
        rows[2].samples = vec![f32::NAN; 11]; // every realization failed at this depth
        let a = array_style(serde_json::json!({
            "curve_name": "MC_PHIE_REAL", "color": "#4e79a7", "min": 0.0, "max": 1.0
        }));
        let mut ops = Vec::new();
        let y = |x: f32| x as f64;
        draw_array_series(&mut ops, &a, ScaleType::Linear, &rows, 0.0, 100.0, 990.0, 1010.0, &y);
        // Two polygons with a hole between them — shading straight through would claim an
        // uncertainty range at a depth the study produced no answer for.
        let f = fills(&ops);
        assert_eq!(f.len(), 2, "the gap must split the shading");
        assert!(f.iter().all(|(_, pts)| pts.len() == 4), "two depths each: {f:?}");
    }

    #[test]
    fn spaghetti_draws_the_asked_for_number_of_traces_and_breaks_them_at_failures() {
        let rows = realizations();
        let a = array_style(serde_json::json!({
            "curve_name": "MC_PHIE_REAL", "color": "#4e79a7", "min": 0.0, "max": 1.0,
            "display": "spaghetti", "traces": 3
        }));
        let mut ops = Vec::new();
        let y = |x: f32| x as f64;
        draw_array_series(&mut ops, &a, ScaleType::Linear, &rows, 0.0, 100.0, 990.0, 1010.0, &y);
        let polys: Vec<usize> = ops
            .iter()
            .filter_map(|o| match o {
                DrawOp::Poly { pts, .. } => Some(pts.len()),
                _ => None,
            })
            .collect();
        assert_eq!(polys, vec![5, 5, 5], "three traces, each spanning all five depths");

        // Realization 5 fails at one depth: its own trace splits, the other two are untouched.
        let mut broken = realizations();
        broken[2].samples[5] = f32::NAN;
        let mut ops2 = Vec::new();
        draw_array_series(&mut ops2, &a, ScaleType::Linear, &broken, 0.0, 100.0, 990.0, 1010.0, &y);
        let mut lens: Vec<usize> = ops2
            .iter()
            .filter_map(|o| match o {
                DrawOp::Poly { pts, .. } => Some(pts.len()),
                _ => None,
            })
            .collect();
        lens.sort_unstable();
        assert_eq!(lens, vec![2, 2, 5, 5], "the failed trace becomes two runs, not one bridged line");
    }

    #[test]
    fn heatmap_cells_off_the_track_scale_are_dropped_not_clamped() {
        let rows: Vec<crate::db::ArrayRow> = (0..5)
            .map(|i| crate::db::ArrayRow {
                depth: 1000.0 + i as f32,
                // The middle depth sits far off the 0..1 track: it must contribute NO cell
                // rather than a false column of density at the track edge.
                samples: vec![if i == 2 { 5.0 } else { 0.5 }; 11],
            })
            .collect();
        let a = array_style(serde_json::json!({
            "curve_name": "MC_PHIE_REAL", "color": "#4e79a7", "min": 0.0, "max": 1.0,
            "display": "heatmap", "hist_bins": 4
        }));
        let mut ops = Vec::new();
        let y = |x: f32| x as f64;
        draw_array_series(&mut ops, &a, ScaleType::Linear, &rows, 0.0, 100.0, 990.0, 1010.0, &y);
        let f = fills(&ops);
        assert_eq!(f.len(), 4, "one occupied cell at each of the four in-range depths");
        // All 11 realizations land in the third of four bins (0.5 -> bin 2), spanning x 50..75.
        assert!(f.iter().all(|(_, pts)| (pts[0].0 - 50.0).abs() < 1e-6 && (pts[1].0 - 75.0).abs() < 1e-6));
        assert!(
            ops.iter().all(|o| matches!(o, DrawOp::Fill { opacity, .. } if (*opacity - 1.0).abs() < 1e-9)),
            "a single occupied bin is this depth's peak, so it draws at full opacity"
        );
    }

    #[test]
    fn an_array_log_round_trips_through_the_store_with_its_realization_order_intact() {
        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let wid = Uuid::new_v4();
        db::insert_well(&conn, wid, "ARRAYS", None, None, None).unwrap();
        let w = wid.to_string();

        let depths: Vec<f32> = vec![1000.0, 1000.5, 1001.0];
        let vals: Vec<Vec<f32>> = vec![
            vec![0.1, 0.2, f32::NAN],
            vec![0.15, 0.25, 0.35],
            vec![], // nothing survived here
        ];
        let n = db::write_array_log(&conn, &w, "MONTECARLO", "MC_PHIE_REAL", &depths, &vals, None).unwrap();
        assert_eq!(n, 2, "the empty depth is skipped, not stored as a zero-width distribution");

        let back = db::read_array_log(&conn, &w, Some("MONTECARLO"), "mc_phie_real").unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].depth, 1000.0);
        assert_eq!(back[0].samples[0], 0.1);
        assert_eq!(back[0].samples[1], 0.2);
        assert!(back[0].samples[2].is_nan(), "a failed realization keeps its SLOT so index r stays stable");
        assert_eq!(back[1].samples, vec![0.15, 0.25, 0.35]);

        // A re-run replaces its own output rather than unioning two runs' realizations.
        db::write_array_log(&conn, &w, "MONTECARLO", "MC_PHIE_REAL", &[1000.0], &[vec![0.9, 0.8]], None).unwrap();
        let after = db::read_array_log(&conn, &w, None, "MC_PHIE_REAL").unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].samples, vec![0.9, 0.8]);

        let cat = db::list_array_curves(&conn, &w).unwrap();
        assert_eq!(cat.len(), 1);
        assert_eq!((cat[0].set_name.as_str(), cat[0].curve_name.as_str()), ("MONTECARLO", "MC_PHIE_REAL"));
        assert_eq!((cat[0].depths, cat[0].width), (1, 2));

        assert_eq!(db::delete_array_log(&conn, &w, "MONTECARLO", "MC_PHIE_REAL").unwrap(), 1);
        assert!(db::list_array_curves(&conn, &w).unwrap().is_empty());
    }

    /// **A refused array write leaves the curve exactly as it was.**
    ///
    /// This is the REFUSAL, and it is what this test pins. Before it, a duplicated depth reached
    /// the store: the replacement's DELETE committed, the first row of the new delivery went in,
    /// the repeat hit the primary key, and the caller got an engine message naming an internal
    /// table and no depth — with the previous curve already gone and one row of the new one kept.
    /// The `back.len() == 2` assertion below is what fails on that version.
    ///
    /// **What this does NOT exercise is the transaction**, and saying so is the point: the refusal
    /// short-circuits before `with_txn` is ever entered, so nothing here proves the rollback works.
    /// The transaction is there for the failures no pre-check can foresee — an unclean kill mid-
    /// write, I/O, a constraint added later — which is exactly the case `with_txn`'s own doc
    /// describes. It earns its place by being used, not by being tested here.
    #[test]
    fn a_refused_array_write_leaves_the_stored_curve_untouched() {
        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let wid = Uuid::new_v4();
        db::insert_well(&conn, wid, "ARRAYS", None, None, None).unwrap();
        let w = wid.to_string();

        db::write_array_log(&conn, &w, "RAW", "PC_SW", &[1000.0, 1001.0], &[vec![0.9], vec![0.8]], None)
            .unwrap();

        // A second delivery repeating a depth. Refused, and the depth is named.
        let err = db::write_array_log(
            &conn,
            &w,
            "RAW",
            "PC_SW",
            &[2000.0, 2000.0, 2001.0],
            &[vec![0.5], vec![0.4], vec![0.3]],
            None,
        )
        .expect_err("one vector per depth, so this cannot be stored");
        let msg = err.to_string();
        assert!(msg.contains("2000.00"), "the duplicated depth is named: {msg}");
        assert!(!msg.contains("array_logs"), "and not by the table's internal name: {msg}");

        // The first delivery is still there, whole. This is the assertion the transaction earns:
        // the DELETE at the top of the replacement must not survive the refusal.
        let back = db::read_array_log(&conn, &w, Some("RAW"), "PC_SW").unwrap();
        assert_eq!(back.len(), 2, "the stored curve is untouched: {back:?}");
        assert_eq!(back[0].samples, vec![0.9]);
        assert_eq!(back[1].samples, vec![0.8]);

        // The control: a depth whose vector is EMPTY is skipped by the writer and never reaches
        // the table, so two of them are not a duplicate — refusing there would reject a write the
        // store would have taken.
        let n = db::write_array_log(
            &conn,
            &w,
            "RAW",
            "PC_SW",
            &[3000.0, 3000.0, 3001.0],
            &[vec![], vec![], vec![0.2]],
            None,
        )
        .expect("two skipped depths are not a collision");
        assert_eq!(n, 1);
    }

    #[test]
    fn the_core_point_reader_drops_empty_cells_instead_of_reading_them_as_zero() {
        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let wid = Uuid::new_v4();
        db::insert_well(&conn, wid, "POINTS", None, None, None).unwrap();
        let w = wid.to_string();
        conn.execute_batch(&format!(
            "INSERT INTO core_data (well_id, set_name, depth, cpor, cperm, cgd, csw) VALUES
               ('{w}', 'RAW', 1000.0, 0.21, 150.0, NULL, NULL),
               ('{w}', 'RAW', 1000.5, 0.19, NULL, 2.65, NULL);"
        ))
        .unwrap();
        let rows = db::get_core_point_series(&conn, &w).unwrap();
        let names: Vec<&str> = rows.iter().map(|(n, _, _)| n.as_str()).collect();
        assert_eq!(names, vec!["CPOR", "CPERM", "CPOR", "CGD"]);
        // A blank grain-density column must contribute no plug at all — a 0.0 g/cc plug
        // would land at the left edge of a density track and read as real data.
        assert!(!rows.iter().any(|(_, _, v)| *v == 0.0));
    }

    #[test]
    fn the_standard_layout_porosity_track_carries_the_neutron_density_crossover() {
        let t = standard_layout().tracks.into_iter().find(|t| t.title == "NPHI / RHOB").unwrap();
        let nphi = t.curves.iter().find(|c| c.curve_name == "NPHI").unwrap();
        assert_eq!(nphi.fill.as_deref(), Some("curve"));
        assert_eq!(nphi.fill_to.as_deref(), Some("RHOB"));
        // Two distinct colours, or the separation carries no reading.
        assert_ne!(nphi.fill_color, nphi.fill_color2);
        // The reference must live in the SAME track — its own min/max is what positions it.
        assert!(t.curves.iter().any(|c| c.curve_name == "RHOB"));
    }

    #[test]
    fn composite_paginates_and_renders_structure() {
        let conn = Connection::open_in_memory().unwrap();
        let w = seed_well(&conn);
        let res = render_composite(&conn, &full_spec(w, 500, PageSize::A4)).unwrap();
        assert!(res.pages.len() >= 2, "expected multi-page, got {}", res.pages.len());
        assert_eq!(res.well_name, "SANDI-COMPOSITE");

        let p0 = &res.pages[0].svg;
        assert!(p0.starts_with("<svg"));
        assert!(p0.contains("width=\"210mm\""));
        assert!(p0.contains("SANDI-COMPOSITE"));
        assert!(p0.contains("Sandi Field"));
        assert!(p0.contains("1:500"));
        assert!(p0.contains("Top Reservoir"));
        assert!(p0.contains("RES_DEEP"));
        assert!(p0.contains("<path"));

        for pair in res.pages.windows(2) {
            assert!((pair[1].top_depth - pair[0].bottom_depth).abs() < 1e-3);
        }
        assert!((res.pages.first().unwrap().top_depth - 1000.0).abs() < 1e-3);
        assert!((res.pages.last().unwrap().bottom_depth - 1199.5).abs() < 0.6);
    }

    /// Every major depth label on a page, as (depth, y-in-mm). The labels are the only ops that
    /// carry a depth AND a page position, which is what makes the print scale measurable from
    /// the emitted artwork rather than from the constants that produced it.
    fn depth_labels(ops: &[DrawOp]) -> Vec<(f64, f64)> {
        let mut out: Vec<(f64, f64)> = ops
            .iter()
            .filter_map(|o| match o {
                // The depth column sits at the far left; a track's own header text is higher up
                // and never parses as a bare integer.
                DrawOp::Text { x, y, s, .. } if *x < MARGIN_L + DEPTH_TRACK_W => {
                    s.parse::<f64>().ok().map(|d| (d, *y))
                }
                _ => None,
            })
            .collect();
        out.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        out
    }

    /// T-REP-02. `print_scale_is_physically_exact` below checks that 1000/200 is 5.0, which is
    /// arithmetic — it never looks at the page. This measures the scale in the ARTWORK: how far
    /// apart the depth labels actually land.
    ///
    /// The claim is the one the whole print path rests on. At 1:200 one metre of formation must
    /// occupy exactly 5 mm of paper, because someone will put a ruler on the printed log and read
    /// a sand thickness off it. A composite that is out by a few percent still looks entirely
    /// correct — the curves are there, the grid is even, the header says 1:200 — and the error
    /// only surfaces as a thickness that disagrees with the tops.
    #[test]
    fn a_metre_of_formation_occupies_its_declared_millimetres_on_the_page() {
        let conn = Connection::open_in_memory().unwrap();
        let w = seed_well(&conn);

        for scale in [200u32, 500, 1000] {
            let (pages, _pw, _ph, _n) =
                render_pages(&conn, &full_spec(w.clone(), scale, PageSize::A4)).unwrap();
            let labels = depth_labels(&pages[0].ops);
            assert!(labels.len() >= 3, "1:{scale} produced too few depth labels to measure");

            let expected_mm_per_m = 1000.0 / scale as f64;
            // Every adjacent pair, not just the ends: a scale that drifted across the page
            // would still pass an end-to-end check.
            for pair in labels.windows(2) {
                let (d0, y0) = pair[0];
                let (d1, y1) = pair[1];
                let mm_per_m = (y1 - y0) / (d1 - d0);
                assert!(
                    (mm_per_m - expected_mm_per_m).abs() < 1e-9,
                    "1:{scale}: {d0} m to {d1} m spans {:.6} mm/m, expected {expected_mm_per_m}",
                    mm_per_m
                );
            }
            // Deeper prints lower. A sign slip here mirrors the log vertically, which is
            // obvious on screen and easy to miss in a page of vector ops.
            assert!(labels[0].1 < labels[labels.len() - 1].1, "1:{scale}: depth must increase downwards");
        }
    }

    /// The same measurement on a FOOT-declared project, from the Codex whole-repository review
    /// of a6565bd9 (P0). The exporter computed `1000 / scale` unconditionally and then added the
    /// resulting metre count straight onto a stored depth, so a foot project drew a 100 ft
    /// interval as if it were 100 m: the sheet came out 3.28084x too long, the header's "1:500"
    /// was physically about 1:152, and the page breaks landed in the wrong rock. Nothing on the
    /// page said so — the curves are there, the grid is even, and the only symptom is a ruler
    /// disagreeing with the tops.
    ///
    /// One physical well, described twice. The claim is not "the numbers match" but "a metre of
    /// ROCK occupies the same paper either way", which is the only thing a print scale can mean.
    /// The pagination half is asserted too, and separately: a page that covers the right amount
    /// of rock at the wrong scale, or the right scale over the wrong span, are different bugs.
    #[test]
    fn a_foot_declared_project_prints_the_same_physical_scale_a_metre_one_does() {
        use crate::units::{DepthUnit, M_PER_FT};

        /// Millimetres of paper per METRE of rock, measured off the artwork's own depth labels,
        /// plus the physical length of rock the first page covers.
        let measure = |feet: bool, scale: u32| -> (f64, f64) {
            let conn = Connection::open_in_memory().unwrap();
            db::create_schema(&conn).unwrap();
            // Declared BEFORE any well exists, which is the only time this is allowed.
            if feet {
                crate::units::set_project_depth_unit(&conn, DepthUnit::Feet).unwrap();
            }
            let wid = Uuid::new_v4();
            db::insert_well(&conn, wid, "SANDI-COMPOSITE", Some("Sandi Field"), None, None).unwrap();
            let w = wid.to_string();
            let n = 400;
            // The same rock: 1000 m to 1199.5 m at a half-metre step, or exactly that in feet.
            let scale_to_stored = |m: f32| if feet { m / M_PER_FT as f32 } else { m };
            let depths: Vec<f32> = (0..n).map(|i| scale_to_stored(1000.0 + i as f32 * 0.5)).collect();
            let gr: Vec<f32> = (0..n).map(|i| 40.0 + 60.0 * ((i as f32 / 20.0).sin() * 0.5 + 0.5)).collect();
            db::insert_standard_curves(
                &conn, wid, depths, gr, vec![10.0; n], vec![0.25; n], vec![2.4; n],
                vec![f32::NAN; n], vec![f32::NAN; n],
            )
            .unwrap();

            let (pages, _pw, _ph, _name) =
                render_pages(&conn, &full_spec(w, scale, PageSize::A4)).unwrap();
            let labels = depth_labels(&pages[0].ops);
            assert!(labels.len() >= 3, "feet={feet} 1:{scale}: too few depth labels to measure");
            let (d0, y0) = labels[0];
            let (d1, y1) = labels[labels.len() - 1];
            let stored_per_metre = if feet { 1.0 / M_PER_FT } else { 1.0 };
            let mm_per_metre_of_rock = (y1 - y0) / (d1 - d0) * stored_per_metre;
            let page_metres = (pages[0].bot - pages[0].top) as f64 / stored_per_metre;
            (mm_per_metre_of_rock, page_metres)
        };

        for scale in [200u32, 500] {
            let (metric_mm, metric_span) = measure(false, scale);
            let (foot_mm, foot_span) = measure(true, scale);
            let expected = 1000.0 / scale as f64;

            assert!(
                (metric_mm - expected).abs() < 1e-9,
                "1:{scale}: the metre project must be unchanged, got {metric_mm} mm per metre"
            );
            assert!(
                (foot_mm - expected).abs() < 1e-6,
                "1:{scale}: a metre of rock must occupy {expected} mm however the project is \
                 declared — the foot project printed it at {foot_mm} mm, a factor of {:.5}",
                foot_mm / expected
            );
            assert!(
                (metric_span - foot_span).abs() < 1e-3,
                "1:{scale}: one page must cover the same rock either way — {metric_span} m \
                 metric vs {foot_span} m foot"
            );
        }
    }

    /// T-REP-02, the pagination half. Page count is not a cosmetic property: it is what says the
    /// depth-per-page came out right. If a page silently held more metres than the scale allows,
    /// the curves would be compressed to fit and the print scale in the header would be a lie.
    ///
    /// The relationships are checked rather than a hardcoded count, and the ratios are
    /// deliberately loose in one direction — the FIRST page carries a taller metadata header
    /// (32 mm against 8 mm) so it holds fewer metres than the pages after it. That is why the
    /// plan says "≈2.5×" rather than exactly 2.5, and why a short well can give the same page
    /// count at two different page sizes.
    #[test]
    fn the_page_count_follows_the_print_scale_and_the_page_size() {
        let conn = Connection::open_in_memory().unwrap();
        let w = seed_well(&conn); // logged 1000.0 .. 1199.5

        let count = |scale: u32, page: PageSize| -> usize {
            render_composite(&conn, &full_spec(w.clone(), scale, page)).unwrap().pages.len()
        };
        let a4_200 = count(200, PageSize::A4);
        let a4_500 = count(500, PageSize::A4);
        let a4_1000 = count(1000, PageSize::A4);
        let a3_200 = count(200, PageSize::A3);

        assert!(a4_200 > a4_500, "1:200 must need more pages than 1:500 ({a4_200} vs {a4_500})");
        assert!(a4_500 > a4_1000, "1:500 must need more pages than 1:1000 ({a4_500} vs {a4_1000})");
        assert!(
            a3_200 < a4_200,
            "a taller page holds more rock at the same scale ({a3_200} on A3 vs {a4_200} on A4)"
        );

        // The metres one page holds scale exactly with the denominator. Measured on page ONE,
        // because it is the only page guaranteed to be full at both scales here: the LAST page
        // is clipped at TD, and this well is short enough that 1:500 has no page in between.
        // Comparing two first pages is still like-for-like — both carry the tall header.
        let first_page_metres = |scale: u32| -> f64 {
            let res = render_composite(&conn, &full_spec(w.clone(), scale, PageSize::A4)).unwrap();
            assert!(res.pages.len() >= 2, "1:{scale} fits on one page — page 1 would be clipped at TD");
            let p = &res.pages[0];
            (p.bottom_depth - p.top_depth) as f64
        };
        let m200 = first_page_metres(200);
        let m500 = first_page_metres(500);
        assert!(
            (m500 / m200 - 2.5).abs() < 1e-4,
            "a 1:500 page must hold exactly 2.5x the rock of a 1:200 one ({m500} vs {m200})"
        );

        // Every page set tiles its interval exactly: no gap (rock printed on no page) and no
        // overlap (rock printed twice, which reads as a repeated section).
        for scale in [200u32, 500, 1000] {
            let res = render_composite(&conn, &full_spec(w.clone(), scale, PageSize::A4)).unwrap();
            for pair in res.pages.windows(2) {
                assert!(
                    (pair[1].top_depth - pair[0].bottom_depth).abs() < 1e-3,
                    "1:{scale}: page {} ends at {} and page {} starts at {}",
                    pair[0].index, pair[0].bottom_depth, pair[1].index, pair[1].top_depth
                );
            }
            assert!((res.pages.first().unwrap().top_depth - 1000.0).abs() < 1e-3, "1:{scale} top");
            assert!((res.pages.last().unwrap().bottom_depth - 1199.5).abs() < 0.6, "1:{scale} base");
        }
    }

    #[test]
    fn print_scale_is_physically_exact() {
        let conn = Connection::open_in_memory().unwrap();
        let w = seed_well(&conn);
        let mut spec = full_spec(w, 200, PageSize::A3);
        spec.depth_top = Some(1000.0);
        spec.depth_bottom = Some(1010.0);
        let res = render_composite(&conn, &spec).unwrap();
        assert_eq!(res.pages.len(), 1);
        assert!((1000.0 / spec.scale as f64 - 5.0).abs() < 1e-9);
    }

    /// T-REP-03. A depth window that selects no rock must be REFUSED, not returned as an
    /// empty page set. The pane only swaps its preview on success, so a silent empty result
    /// would leave the PREVIOUS window's pages on screen labelled as the new one — the
    /// failure mode the manual step is written to catch.
    ///
    /// Note the order of operations in `render_pages`: the window is CLAMPED against the
    /// logged interval first (`.max(data_top)` / `.min(data_bot)`) and only then checked, so
    /// every refusal below arrives at `!(bottom > top)` by a different route.
    #[test]
    fn a_depth_window_that_selects_no_rock_is_refused_rather_than_rendered() {
        let conn = Connection::open_in_memory().unwrap();
        let w = seed_well(&conn); // logged 1000.0 .. 1199.5
        let win = |top: Option<f32>, bot: Option<f32>| {
            let mut s = full_spec(w.clone(), 500, PageSize::A4);
            s.depth_top = top;
            s.depth_bottom = bot;
            render_composite(&conn, &s)
        };

        // Top below bottom. Both fields hold valid numbers in the logged interval, so nothing
        // upstream can catch this — only the render can.
        assert!(win(Some(1150.0), Some(1050.0)).is_err(), "top below bottom must not render");
        // Wholly below TD, and wholly above the logged top. The clamp collapses each to an
        // inverted pair rather than to an empty-but-valid one.
        assert!(win(Some(9000.0), Some(9100.0)).is_err(), "a window under TD must not render");
        assert!(win(Some(100.0), Some(200.0)).is_err(), "a window above the logged top must not render");
        // Zero thickness is not a window; `!(bottom > top)` is strict for this reason.
        assert!(win(Some(1100.0), Some(1100.0)).is_err(), "a zero-thickness window must not render");

        // A NaN in one field is ABSORBED, not refused — `f32::max`/`min` ignore NaN by
        // definition, so the clamp replaces it with the data bound before the guard sees it,
        // and the result is identical to leaving that field blank. Recorded because the guard
        // is written `!(bottom > top)` rather than `bottom <= top`, which reads as NaN-safety
        // that is in fact unreachable from here. (It is also unreachable over IPC: JSON has no
        // NaN literal, so a frontend `parseFloat("abc")` arrives as `null` -> `None`.)
        let nan_top = win(Some(f32::NAN), Some(1150.0)).expect("a NaN top behaves as blank");
        let blank_top = win(None, Some(1150.0)).expect("blank top renders");
        assert_eq!(nan_top.pages.len(), blank_top.pages.len());
        assert!((nan_top.pages[0].top_depth - blank_top.pages[0].top_depth).abs() < 1e-3);

        // The control, and the reason the clamp is a clamp rather than a fifth error: a window
        // that OVERLAPS the data is honoured over the overlap. You cannot render rock that was
        // never logged, so 1150 -> 9000 renders 1150 -> 1199.5 and the page labels say 1199.5.
        let over = win(Some(1150.0), Some(9000.0)).expect("a partially overlapping window renders");
        assert!((over.pages.first().unwrap().top_depth - 1150.0).abs() < 1e-3);
        assert!(
            (over.pages.last().unwrap().bottom_depth - 1199.5).abs() < 0.6,
            "the page labels must state the logged bottom, not the requested 9000"
        );
    }

    #[test]
    fn pdf_is_valid_and_multipage() {
        let conn = Connection::open_in_memory().unwrap();
        let w = seed_well(&conn);
        let spec = full_spec(w, 500, PageSize::A4);
        let n_pages = render_composite(&conn, &spec).unwrap().pages.len();
        let pdf = render_composite_pdf(&conn, &spec).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.7"), "PDF header");
        assert!(pdf.ends_with(b"%%EOF\n"), "PDF trailer");
        let text = String::from_utf8_lossy(&pdf);
        assert_eq!(text.matches("/Type /Page ").count(), n_pages, "one Page object per composite page");
        assert!(text.contains("/BaseFont /Helvetica"));
        assert!(text.contains("startxref"));
        // Content streams must carry drawing operators (text-show + stroke).
        assert!(text.contains(" Tj"), "text show operator present");
        assert!(text.contains(" re "), "rectangles present");
    }

    #[test]
    fn single_page_pdf_wraps_a_content_stream_at_point_size() {
        // A trivial content stream (one stroked line) becomes a valid one-page PDF whose
        // MediaBox is exactly the requested point size and whose stream is embedded verbatim.
        let content = "0.000 0.000 0.000 RG\n1.00 w\n10.00 10.00 m\n100.00 90.00 l\nS\n";
        let pdf = assemble_single_page_pdf(content, 300.0, 200.0);
        assert!(pdf.starts_with(b"%PDF-1.7"), "PDF header");
        assert!(pdf.ends_with(b"%%EOF\n"), "PDF trailer");
        let text = String::from_utf8_lossy(&pdf);
        assert_eq!(text.matches("/Type /Page ").count(), 1, "exactly one page");
        assert!(text.contains("/MediaBox [0 0 300.00 200.00]"), "MediaBox at point size");
        assert!(text.contains("10.00 10.00 m"), "content stream embedded verbatim");
        assert!(text.contains("startxref"));
    }

    #[test]
    fn hex_rgb_parses_3_and_6_digit() {
        assert_eq!(hex_rgb("#000000"), (0.0, 0.0, 0.0));
        assert_eq!(hex_rgb("#fff"), (1.0, 1.0, 1.0));
        let (r, _, _) = hex_rgb("#ff0000");
        assert!((r - 1.0).abs() < 1e-9);
    }

    #[test]
    fn nice_step_rounds_sensibly() {
        assert_eq!(nice_step(1.1), 1.0);
        assert_eq!(nice_step(2.0), 2.0);
        assert_eq!(nice_step(4.0), 5.0);
        assert_eq!(nice_step(23.0), 20.0);
    }

    /// Dumps a sample first-page SVG + the full PDF to the scratchpad for eyeballing.
    /// Ignored by default: `cargo test --lib composite::tests::dump_sample -- --ignored`.
    #[test]
    #[ignore]
    fn dump_sample() {
        let conn = Connection::open_in_memory().unwrap();
        let w = seed_well(&conn);
        let mut spec = full_spec(w, 200, PageSize::A4);
        spec.depth_top = Some(1040.0);
        spec.depth_bottom = Some(1120.0);
        let res = render_composite(&conn, &spec).unwrap();
        let svg_out = std::env::var("SANDIBUMI_SVG_OUT")
            .unwrap_or_else(|_| std::env::temp_dir().join("arshilla_composite_p0.svg").to_string_lossy().into());
        std::fs::write(&svg_out, &res.pages[0].svg).unwrap();
        let pdf = render_composite_pdf(&conn, &spec).unwrap();
        let pdf_out = std::env::var("SANDIBUMI_PDF_OUT")
            .unwrap_or_else(|_| std::env::temp_dir().join("arshilla_composite.pdf").to_string_lossy().into());
        std::fs::write(&pdf_out, &pdf).unwrap();
        println!("wrote {svg_out} and {pdf_out}");
    }

    /// The page header prints TD, KB and the page interval, all stored depths, so it must label
    /// them in the unit the project stores. It printed "m" on every project. Both projects are
    /// checked: a header that always said "ft" would pass the foot half alone.
    #[test]
    fn the_print_header_labels_depths_in_the_unit_the_project_stores() {
        let header_texts = |feet: bool| -> Vec<String> {
            let conn = Connection::open_in_memory().unwrap();
            db::create_schema(&conn).unwrap();
            if feet {
                crate::units::set_project_depth_unit(&conn, crate::units::DepthUnit::Feet).unwrap();
            }
            let wid = Uuid::new_v4();
            db::insert_well(&conn, wid, "SANDI-HEADER", Some("Sandi Field"), Some(5200.0), Some(62.5)).unwrap();
            let n = 40;
            let depths: Vec<f32> = (0..n).map(|i| 4000.0 + i as f32 * 0.5).collect();
            db::insert_standard_curves(
                &conn, wid, depths, vec![60.0; n], vec![10.0; n], vec![0.25; n], vec![2.4; n],
                vec![f32::NAN; n], vec![f32::NAN; n],
            )
            .unwrap();
            let (pages, _pw, _ph, _name) = render_pages(&conn, &full_spec(wid.to_string(), 500, PageSize::A4)).unwrap();
            pages[0].ops.iter().filter_map(|op| match op { DrawOp::Text { s, .. } => Some(s.clone()), _ => None }).collect()
        };
        // A label is printed with its unit and its value follows it, in bold.
        let value_of = |texts: &[String], label: &str| texts.iter().position(|s| s == label).map(|i| texts[i + 1].clone());
        let feet = header_texts(true);
        let metres = header_texts(false);
        assert_eq!(value_of(&feet, "Total depth (ft): ").as_deref(), Some("5200.0"), "foot project: {feet:?}");
        assert_eq!(value_of(&feet, "KB elevation (ft): ").as_deref(), Some("62.5"));
        assert!(value_of(&feet, "Interval (ft): ").is_some(), "the page interval is labelled in feet too");
        assert_eq!(value_of(&metres, "Total depth (m): ").as_deref(), Some("5200.0"), "metre project: {metres:?}");
        assert_eq!(value_of(&metres, "KB elevation (m): ").as_deref(), Some("62.5"));
        assert!(value_of(&metres, "Interval (m): ").is_some());
        assert!(!metres.iter().any(|s| s.contains("(ft)")) && !feet.iter().any(|s| s.contains("(m): ") && !s.starts_with("X / Y")));
    }

    /// The well block of the first page lists only what the well holds. Jauhar, 2027-01-02, on a
    /// printed page: the block printed "TD: -" for a well with no total depth and kept 14 mm
    /// empty under two lines of text. A property the well lacks is left out WITH its label, and
    /// the block is as tall as its two lines. Pinned from both sides: a well that holds
    /// everything prints every pair.
    #[test]
    fn the_well_block_lists_only_what_the_well_holds_and_is_as_tall_as_its_lines() {
        let spec = full_spec("w".into(), 500, PageSize::A4);
        let labels = |header: &WellHeader| -> Vec<String> {
            well_block_lines(header, &spec, 1000.0, 1100.0).into_iter().flatten().flatten().map(|(label, _)| label).collect()
        };
        let bare = WellHeader { name: "SANDI-A".into(), field: None, td: None, kb: Some(43.3), x: None, y: None, zone: None, company: None, project: None, author: None, depth_unit: "ft" };
        assert_eq!(labels(&bare), ["KB elevation (ft)", "Scale", "Interval (ft)", "Layout"], "no field, no total depth, no position, no company: none of their labels");
        let whole = WellHeader { name: "SANDI-A".into(), field: Some("Sandi".into()), td: Some(5650.0), kb: Some(43.3), x: Some(351234.4), y: Some(9876543.2), zone: Some("48S".into()), company: None, project: None, author: None, depth_unit: "ft" };
        assert_eq!(labels(&whole), ["Field", "KB elevation (ft)", "Total depth (ft)", "X / Y (m)", "Zone", "Scale", "Interval (ft)", "Layout"]);
        // The project's own three lines, where it holds them.
        let signed = WellHeader { company: Some("Sandi Energy".into()), project: Some("Sandi study".into()), author: Some("A. Analyst".into()), ..WellHeader { name: "SANDI-A".into(), field: Some("Sandi".into()), td: None, kb: None, x: None, y: None, zone: None, company: None, project: None, author: None, depth_unit: "ft" } };
        assert_eq!(labels(&signed), ["Field", "Company", "Project", "Author", "Scale", "Interval (ft)", "Layout"]);
        let position = well_block_lines(&whole, &spec, 1000.0, 1100.0)[2][0][0].1.clone();
        assert_eq!(position, "351234 / 9876543", "to the metre");
        // One coordinate alone is not a position.
        let bare_h = well_block_h(&bare, &spec);
        let half = WellHeader { x: Some(1.0), y: None, ..bare };
        assert!(!labels(&half).iter().any(|label| label.starts_with("X / Y")));

        // Drawn: every text inside the block. Two lines make it 18 mm where it was 32, and each
        // line past two adds one pitch.
        assert_eq!(bare_h, 18.0);
        assert_eq!(well_block_h(&whole, &spec), 18.0 + WELL_BLOCK_ROW_H, "a third line in the fullest column");
        let mut ops = Vec::new();
        draw_header(&mut ops, &whole, &spec, 210.0, true, 1000.0, 1100.0, 0, &[]);
        for op in &ops {
            if let DrawOp::Text { s, y, x, size, bold, anchor, .. } = op {
                assert!(*y <= MARGIN_T + well_block_h(&whole, &spec) - 1.0, "'{s}' at y {y} is inside the block");
                let w = text_w(s, *size, *bold);
                let right = if *anchor == Anchor::End { *x } else { *x + w };
                assert!(right <= 210.0 - MARGIN_R + 1e-9, "'{s}' ends at {right:.1}, inside the block");
            }
        }
        assert!(ops.iter().any(|op| matches!(op, DrawOp::Text { s, bold: true, size, .. } if s == "SANDI-A" && *size == 5.0)));
        assert!(ops.iter().any(|op| matches!(op, DrawOp::Text { s, .. } if s == "Made in SandiBumi")));
    }

    /// The well block carries the project's logos at its left, side by side and never stretched,
    /// and the well's name and lines start after them; the company, project and author lines
    /// come from the same project document. Asked for on a printed page, pointing at the head
    /// of the layouts of the reference suite: the part with the well name and the company logos.
    /// Pinned from both sides: a project with no such document prints the block it printed
    /// without one, and a logo whose bytes cannot be read is left out and takes no place.
    #[test]
    fn the_well_block_carries_the_projects_logos_at_its_left_and_the_text_starts_after_them() {
        let conn = Connection::open_in_memory().unwrap();
        db::create_schema(&conn).unwrap();
        let wid = Uuid::new_v4();
        db::insert_well(&conn, wid, "SANDI-A", Some("Sandi"), None, Some(43.3)).unwrap();
        // No document: no extra line and no logo.
        let plain = fetch_header(&conn, &wid.to_string()).unwrap();
        assert!(plain.company.is_none() && plain.project.is_none() && plain.author.is_none());
        let mut next = 7usize;
        assert!(header_logos(&print_header_doc(&conn), &mut next).is_empty() && next == 7);

        // The document the pane writes: three lines, and four logos of which one cannot be read.
        let jpeg = B64.encode([0xFFu8, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0]);
        let doc = serde_json::json!({
            "company": " Sandi Energy ", "project": "Sandi study", "author": "",
            "logos": [
                { "name": "wide.png", "mime": "image/jpeg", "width": 400, "height": 100, "data": jpeg },
                { "name": "broken.png", "mime": "image/jpeg", "width": 100, "height": 100, "data": "not base64 !!" },
                { "name": "square.png", "mime": "image/jpeg", "width": 100, "height": 100, "data": jpeg },
                { "name": "third.png", "mime": "image/jpeg", "width": 100, "height": 100, "data": jpeg }
            ]
        });
        db::save_document(&conn, PRINT_HEADER_DOC.0, PRINT_HEADER_DOC.1, &doc.to_string()).unwrap();
        let header = fetch_header(&conn, &wid.to_string()).unwrap();
        assert_eq!(header.company.as_deref(), Some("Sandi Energy"), "trimmed");
        assert_eq!(header.project.as_deref(), Some("Sandi study"));
        assert_eq!(header.author, None, "an empty line is no line");
        let logos = header_logos(&print_header_doc(&conn), &mut next);
        assert_eq!(
            logos.iter().map(|logo| (logo.name.as_str(), logo.id)).collect::<Vec<_>>(),
            [("wide.png", 7), ("square.png", 8)],
            "the unreadable one takes no place, two is the most, and they are numbered on from the plates"
        );
        assert_eq!(next, 9);

        // Drawn at the left, side by side, each in its own proportions, inside the block; the
        // name starts after them.
        let spec = full_spec(wid.to_string(), 500, PageSize::A4);
        let draw = |logos: &[std::sync::Arc<PrintImage>]| {
            let mut ops = Vec::new();
            draw_header(&mut ops, &header, &spec, 210.0, true, 1000.0, 1100.0, 0, logos);
            ops
        };
        let name_x = |ops: &[DrawOp]| ops.iter().find_map(|op| match op { DrawOp::Text { s, x, .. } if s == "SANDI-A" => Some(*x), _ => None }).unwrap();
        let with = draw(&logos);
        let boxes: Vec<(f64, f64, f64, f64)> =
            with.iter().filter_map(|op| match op { DrawOp::Image { x, y, w, h, cover: false, .. } => Some((*x, *y, *w, *h)), _ => None }).collect();
        assert_eq!(boxes.len(), 2);
        let block = well_block_h(&header, &spec);
        assert_eq!(block, 18.0 + WELL_BLOCK_ROW_H, "Field, Company and Project make a third line");
        assert!((boxes[0].2 / boxes[0].3 - 4.0).abs() < 1e-9 && (boxes[1].2 / boxes[1].3 - 1.0).abs() < 1e-9, "never stretched: {boxes:?}");
        assert!(boxes.iter().all(|b| b.0 >= MARGIN_L && b.1 >= MARGIN_T && b.1 + b.3 <= MARGIN_T + block + 1e-9), "inside the block: {boxes:?}");
        assert!(boxes[1].0 >= boxes[0].0 + boxes[0].2, "side by side");
        assert!(name_x(&with) >= boxes[1].0 + boxes[1].2, "the name starts after the logos");
        assert_eq!(name_x(&draw(&[])), MARGIN_L + 3.0, "and at the block's left edge where there is none");

        // The pane writes the document under the same type and name, with the same keys.
        let pane = include_str!("../../src/ui/compositeDialog.ts");
        assert!(pane.contains(&format!("[\"{}\", \"{}\"]", PRINT_HEADER_DOC.0, PRINT_HEADER_DOC.1)), "the pane's document is the one read here");
        for key in ["company", "project", "author", "logos", "mime", "width", "height", "data"] {
            assert!(pane.contains(&format!("{key}:")), "the pane writes '{key}'");
        }
    }

    /// The page's own depth column has a header cell: the frame a track header has, and up it
    /// what the column counts in, its unit and the print scale. It had neither frame nor words,
    /// so the first column of every page stood under a blank. Pinned from both sides: a tall
    /// cell states all three, a short one drops the scale and keeps the depth whole, and a
    /// project with no depth unit states none.
    #[test]
    fn the_depth_column_has_a_header_cell_that_says_what_it_counts_in() {
        let header = |unit: &'static str| WellHeader { name: "SANDI-A".into(), field: None, td: None, kb: None, x: None, y: None, zone: None, company: None, project: None, author: None, depth_unit: unit };
        let drawn = |unit: &'static str, top: f64, bot: f64| -> (Vec<(f64, f64, f64, f64)>, Vec<(String, f64, f64)>) {
            let mut ops = Vec::new();
            draw_depth_column_header(&mut ops, &header(unit), &full_spec("w".into(), 500, PageSize::A4), 15.0, top, bot);
            let frames = ops.iter().filter_map(|op| match op { DrawOp::Rect { x, y, w, h, .. } => Some((*x, *y, *w, *h)), _ => None }).collect();
            let texts = ops.iter().filter_map(|op| match op { DrawOp::TextUp { s, x, y, .. } => Some((s.clone(), *x, *y)), _ => None }).collect();
            (frames, texts)
        };
        let (frames, texts) = drawn("ft", 40.0, 85.0);
        assert_eq!(frames, [(15.0, 40.0, DEPTH_TRACK_W, 45.0)], "the cell is the column's width and the band's height");
        assert_eq!(texts.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["MD (ft)  1:500"]);
        let long = text_w("MD (ft)  1:500", 3.0, true);
        assert!(texts[0].1 > 15.0 && texts[0].1 < 15.0 + DEPTH_TRACK_W, "inside the column");
        // The text is in the middle of the part above the first depth number's strip, and never
        // reaches into that strip: the number stands on the cell's lower edge.
        let (lo, hi) = (40.0 + 1.0, 85.0 - DEPTH_NUMBER_ROOM);
        assert!((texts[0].2 - long / 2.0 - (lo + hi) / 2.0).abs() < 1e-9 && texts[0].2 - long >= lo, "written up the middle of the room above the number");
        assert!(DEPTH_NUMBER_ROOM >= 0.6 + 2.6 + 0.5, "the strip holds the number, its lift above the tick and clear space");
        // A short band: the scale goes, the depth and its unit stay whole - and still clear.
        for (top, bot) in [(40.0, 85.0), (40.0, 60.0), (40.0, 52.0)] {
            for (text, _, start) in drawn("ft", top, bot).1 {
                assert!(start <= bot - DEPTH_NUMBER_ROOM + 1e-9, "'{text}' in a cell of {} mm reaches into the first depth number's strip", bot - top);
            }
        }
        assert_eq!(drawn("ft", 40.0, 60.0).1.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["MD (ft)"]);
        // No unit held: none is stated.
        assert_eq!(drawn("", 40.0, 85.0).1.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["MD  1:500"]);
        // And the page draws it: the cell is part of every page, not of the first alone.
        let production = crate::core_ancestry_tests::production_rust(include_str!("composite.rs"));
        assert!(production.contains("draw_depth_column_header(&mut ops, header, spec, area_x0, track_top, grid_top);"));
    }

    /// The colour mark of a header entry is drawn as what the entry is: a stroke of the line for a
    /// curve read by its line, with that line's thickness and dash; the diamond of a sample for a
    /// point series drawn as points; a filled box for anything read by its area. One box for all
    /// three said what colour an entry was and not what to look for in the track. Pinned from
    /// both sides: each kind gets its own shape and no other, the stroke is the one the track
    /// draws the line with, and all three keep the one footprint, so the names still start in
    /// one column.
    #[test]
    fn a_header_mark_is_a_line_for_a_curve_a_diamond_for_points_and_a_box_for_an_area() {
        let track = |value: serde_json::Value| serde_json::from_value::<crate::layout::Track>(value).unwrap();
        let lines = track(serde_json::json!({
            "title": "Porosity", "width_weight": 1.0, "scale_type": "linear",
            "curves": [
                { "curve_name": "PHIT", "color": "#0000ff", "min": 0.0, "max": 0.5, "line_width": 2.0, "line_dash": "dash" },
                { "curve_name": "PHIE", "color": "#111111", "min": 0.0, "max": 0.6 }
            ],
            "points": [{ "source": "core", "item": "CPOR", "color": "#008000", "min": 0.0, "max": 0.7 }]
        }));
        let stack = track(serde_json::json!({
            "title": "Lithology", "width_weight": 1.0, "scale_type": "linear",
            "curves": [
                { "curve_name": "VOL_QUARTZ", "color": "#ffff00", "min": 0.0, "max": 1.0, "fill": "stack" },
                { "curve_name": "VOL_CLAY", "color": "#808080", "min": 0.0, "max": 1.0, "fill": "stack" }
            ]
        }));
        let boxes = track(serde_json::json!({
            "title": "Core", "kind": "point_data", "width_weight": 1.0, "scale_type": "linear", "curves": [],
            "points": [
                { "source": "core", "item": "CPERM", "color": "#aa0000", "min": 0.0, "max": 1.0, "display": "box" },
                { "source": "core", "item": "CGD", "color": "#00aa00", "min": 2.0, "max": 3.0 }
            ]
        }));
        let kinds = |t: &crate::layout::Track| header_rows(t, &|_| None).iter().map(|row| row.mark).collect::<Vec<_>>();
        let (thick, dash) = line_stroke(&lines.curves[0]);
        assert_eq!((thick, line_stroke(&lines.curves[1])), (CURVE_LINE_MM * 2.0, (CURVE_LINE_MM, None)));
        assert!(dash.is_some(), "a dashed line has a dashed mark");
        assert_eq!(kinds(&lines), [Mark::Line { sw: thick, dash }, Mark::Line { sw: CURVE_LINE_MM, dash: None }, Mark::Point], "a curve is a line and core plugs over it are points");
        assert_eq!(kinds(&stack), [Mark::Area, Mark::Area], "a layer is read by its area");
        assert_eq!(kinds(&boxes), [Mark::Area, Mark::Point], "a box plot is an area; samples are points");

        // Drawn: each kind as its own shape, in the one footprint of the track's marks.
        let draw = |t: &crate::layout::Track, boxed: bool| {
            let mut ops = Vec::new();
            draw_track_header(&mut ops, t, 0.0, 30.0, 0.0, 40.0, &|_| None, None, boxed, &[], 0, false);
            ops
        };
        for (boxed, width) in [(false, SWATCH_W), (true, HATCH_W)] {
            let ops = draw(&lines, boxed);
            let strokes: Vec<_> = ops.iter().filter_map(|op| match op { DrawOp::Poly { pts, stroke, sw, dash } => Some((pts.clone(), stroke.clone(), *sw, *dash)), _ => None }).collect();
            assert_eq!(strokes.len(), 2, "one stroke for each curve");
            assert_eq!((strokes[0].1.as_str(), strokes[0].2, strokes[0].3), ("#0000ff", thick, dash), "the line's own colour, thickness and dash");
            assert_eq!((strokes[1].1.as_str(), strokes[1].2, strokes[1].3), ("#111111", CURVE_LINE_MM, None));
            for (pts, ..) in &strokes {
                assert!(pts.len() == 2 && pts[0].1 == pts[1].1 && (pts[1].0 - pts[0].0 - width).abs() < 1e-9 && (pts[0].0 - 0.8).abs() < 1e-9, "a level stroke across the mark's box: {pts:?}");
            }
            let diamonds: Vec<_> = ops.iter().filter_map(|op| match op { DrawOp::Fill { pts, fill, .. } => Some((pts.clone(), fill.clone())), _ => None }).collect();
            assert_eq!(diamonds.len(), 1, "one diamond for the point series");
            let (pts, fill) = &diamonds[0];
            assert_eq!(fill, "#008000");
            assert!(pts.len() == 4 && (pts[1].0 - pts[3].0 - 2.0 * POINT_R).abs() < 1e-9 && (pts[0].0 - (0.8 + width / 2.0)).abs() < 1e-9, "the sample's own diamond, in the middle of the box: {pts:?}");
            // No curve and no point series is marked with a filled box any more.
            assert!(!ops.iter().any(|op| matches!(op, DrawOp::Rect { fill: Some(fill), .. } if fill != "#fafafa")), "no filled box in a header of lines and points");
            // The names start in one column after the marks, as they did.
            let names: Vec<f64> = ops.iter().filter_map(|op| match op { DrawOp::Text { s, x, anchor: Anchor::Start, .. } if ["PHIT", "PHIE", "CPOR"].contains(&s.as_str()) => Some(*x), _ => None }).collect();
            assert!(names.len() == 3 && names.iter().all(|x| (*x - (0.8 + width + SWATCH_GAP)).abs() < 1e-9), "names after the marks, in one column: {names:?}");
        }
        // A layer keeps the filled box, and so does a box plot; a header of areas draws no stroke.
        let ops = draw(&stack, false);
        assert_eq!(ops.iter().filter(|op| matches!(op, DrawOp::Rect { fill: Some(fill), w, .. } if fill != "#fafafa" && *w == SWATCH_W)).count(), 2);
        assert!(!ops.iter().any(|op| matches!(op, DrawOp::Poly { .. })));
        let ops = draw(&boxes, false);
        assert_eq!(ops.iter().filter(|op| matches!(op, DrawOp::Rect { fill: Some(fill), .. } if fill == "#aa0000")).count(), 1);
        assert_eq!(ops.iter().filter(|op| matches!(op, DrawOp::Fill { fill, .. } if fill == "#00aa00")).count(), 1);
        // The track draws its line with the same stroke, and its samples with the same diamond.
        let production = crate::core_ancestry_tests::production_rust(include_str!("composite.rs"));
        assert!(production.contains("let (sw, dash) = line_stroke(cs);"), "the track's line and its mark share one stroke");
        assert!(production.contains("pts: vec![(x, y - POINT_R), (x + POINT_R, y), (x, y + POINT_R), (x - POINT_R, y)],"), "the sample and its mark share one size");
    }

    /// A narrow track that lists nothing - a flag, a column of test labels - is titled UP its
    /// header, and a title written that way takes no line across it; any other track keeps its
    /// title across, over a rule where the header lists several entries. Across, such a title
    /// wrapped onto two or three lines, or was cut, above a note ("flag") that said less than
    /// the title, and every wrapped line made the band of the whole layout taller.
    #[test]
    fn a_narrow_track_that_lists_nothing_is_titled_up_its_header_and_any_other_across() {
        let track = |value: serde_json::Value| serde_json::from_value::<crate::layout::Track>(value).unwrap();
        let layout = |tracks: Vec<crate::layout::Track>| crate::layout::Layout { name: "t".into(), tracks };
        let flag = track(serde_json::json!({
            "title": "Reservoir flag", "width_weight": 1.0, "scale_type": "linear",
            "curves": [{ "curve_name": "RES_FLAG", "color": "#008000", "min": 0.0, "max": 1.0, "fill": "flag" }]
        }));
        let draw = |t: &crate::layout::Track, width: f64, band: f64| {
            let mut ops = Vec::new();
            draw_track_header(&mut ops, t, 0.0, width, 0.0, band, &|_| None, None, false, &[], 0, false);
            ops
        };
        let texts = |ops: &[DrawOp]| -> Vec<String> { ops.iter().filter_map(|op| match op { DrawOp::Text { s, .. } => Some(s.clone()), _ => None }).collect() };
        let upright = |ops: &[DrawOp]| -> Vec<(String, f64, f64)> { ops.iter().filter_map(|op| match op { DrawOp::TextUp { s, x, y, .. } => Some((s.clone(), *x, *y)), _ => None }).collect() };

        // Narrow: the whole title, up the header, inside the track; no note, no text across.
        let narrow = draw(&flag, 6.0, 20.0);
        let up = upright(&narrow);
        assert_eq!(up.len(), 1);
        assert_eq!(up[0].0, "Reservoir flag", "the title is whole");
        assert!(up[0].1 > 0.0 && up[0].1 < 6.0 && up[0].2 < 20.0, "inside the track: {:?}", up[0]);
        assert!(texts(&narrow).is_empty(), "no title across and no note under it: {:?}", texts(&narrow));
        // It adds nothing to the band, where across it wrapped onto two lines and added one.
        assert_eq!(track_header_h(&layout(vec![flag.clone()]), 6.0, &|_, _| None, &ClassKeys::new()), TRACK_HEADER_H);
        assert!(title_lines("Reservoir flag", 6.0 - 0.6).len() > 1, "the fixture is a title that does not fit across");

        // Wide enough: across, with its note, as it always printed.
        let wide = draw(&flag, 30.0, TRACK_HEADER_H);
        assert!(upright(&wide).is_empty());
        assert_eq!(texts(&wide), ["Reservoir flag", "flag"]);

        // A narrow track that LISTS something keeps its title across: the list is read under it.
        let curve = track(serde_json::json!({
            "title": "GR", "width_weight": 1.0, "scale_type": "linear",
            "curves": [{ "curve_name": "GR", "color": "#008000", "min": 0.0, "max": 150.0 }]
        }));
        assert!(upright(&draw(&curve, 6.0, TRACK_HEADER_H)).is_empty());
        // And a depth scale keeps its own header at any width.
        let depth = track(serde_json::json!({ "title": "MD", "kind": "depth", "width_weight": 1.0, "scale_type": "linear", "curves": [] }));
        assert!(upright(&draw(&depth, 6.0, TRACK_HEADER_H)).is_empty());

        // The rule under a title: where the header lists several entries, and not under a lone scale.
        let rules = |ops: &[DrawOp]| ops.iter().filter(|op| matches!(op, DrawOp::Line { .. })).count();
        let two = track(serde_json::json!({
            "title": "Porosity", "width_weight": 1.0, "scale_type": "linear",
            "curves": [
                { "curve_name": "NPHI", "color": "#0000ff", "min": 0.45, "max": -0.15 },
                { "curve_name": "RHOB", "color": "#ff0000", "min": 1.95, "max": 2.95 }
            ]
        }));
        let band = track_header_h(&layout(vec![two.clone()]), 30.0, &|_, _| None, &ClassKeys::new());
        assert_eq!(rules(&draw(&two, 30.0, band)), 1);
        assert_eq!(rules(&draw(&curve, 30.0, TRACK_HEADER_H)), 0, "one curve prints the header it always did");

        // Both files write the upright title: turned a quarter turn about its own start.
        let svg = svg_page(&narrow, 10.0, 30.0);
        assert!(svg.contains("transform=\"rotate(-90 "), "the SVG turns the title: {svg}");
        assert!(pdf_content(&narrow, 10.0, 30.0).contains("0 1 -1 0 "), "the PDF writes it with a turned text matrix");
    }

    /// The rule under the track titles is at ONE height for a layout: under the last line of
    /// the longest title written across, at the width that track has. Drawn under each track's
    /// own last line, the rules stepped up and down across the page. Pinned from both sides: a
    /// rule under each title's own last line fails the first check, and a band with no room for
    /// the longest title above the fullest list prints the rule through the list and fails the
    /// clearance check; a listing header of a layout whose titles are all one line prints what
    /// it always printed. The line is UNBROKEN: a track with one curve has the rule of its
    /// layout, and a layout in which no header lists anything has none (both pinned).
    #[test]
    fn the_rule_under_the_track_titles_is_at_one_height_set_by_the_longest_title_of_the_layout() {
        let track = |value: serde_json::Value| serde_json::from_value::<crate::layout::Track>(value).unwrap();
        let layout = |tracks: Vec<crate::layout::Track>| crate::layout::Layout { name: "t".into(), tracks };
        let listing = |title: &str, names: &[&str]| {
            let curves: Vec<serde_json::Value> = names.iter().map(|name| serde_json::json!({ "curve_name": name, "color": "#0000ff", "min": 0.0, "max": 1.0 })).collect();
            track(serde_json::json!({ "title": title, "width_weight": 1.0, "scale_type": "linear", "curves": curves }))
        };
        let wraps = listing("Density / Neutron / Sonic", &["NPHI", "RHOB"]);
        let short = listing("Porosity", &["PHIT", "PHIE"]);
        let column = listing("Lithology", &["VOL_A", "VOL_B", "VOL_C", "VOL_D", "VOL_E", "VOL_F"]);
        let single = listing("Caliper", &["CALI"]);
        let flag = track(serde_json::json!({
            "title": "Reservoir flag", "width_weight": 0.3, "scale_type": "linear",
            "curves": [{ "curve_name": "RES_FLAG", "color": "#008000", "min": 0.0, "max": 1.0, "fill": "flag" }]
        }));
        // Every header of a layout, drawn as a page draws it: the band and the title cell from
        // the one statement of them, each track at the width its weight gives it.
        let print = |l: &crate::layout::Layout, avail: f64, own_cell: bool| {
            let (band, cell) = header_band(l, avail, &|_, _| None, &ClassKeys::new());
            let headers: Vec<Vec<DrawOp>> = l.tracks.iter().zip(track_spans(l, 0.0, avail)).map(|(t, (x0, x1))| {
                let mut ops = Vec::new();
                draw_track_header(&mut ops, t, x0, x1, 0.0, band, &|_| None, None, layout_keys_a_hatch(l), &[], if own_cell { 0 } else { cell }, !own_cell && layout_rules_titles(l, &|_, _| None, &ClassKeys::new()));
                ops
            }).collect();
            (band, cell, headers)
        };
        let rules = |ops: &[DrawOp]| -> Vec<f64> { ops.iter().filter_map(|op| match op { DrawOp::Line { y1, .. } => Some(*y1), _ => None }).collect() };
        let titles = |ops: &[DrawOp]| -> Vec<f64> { ops.iter().filter_map(|op| match op { DrawOp::Text { y, bold: true, .. } => Some(*y), _ => None }).collect() };
        let listed = |t: &crate::layout::Track| HEADER_TITLE_H + HEADER_LINE_H * header_lines(&header_rows(t, &|_| None)).len() as f64;

        // Titles of one line beside a title that wraps, every listing track 20 mm wide.
        let mixed = layout(vec![wraps.clone(), short.clone(), column.clone(), single.clone(), flag.clone()]);
        let (band, cell, headers) = print(&mixed, 86.0, false);
        let longest = title_lines(&wraps.title, 20.0 - 0.6).len();
        assert!(longest > 1, "the fixture is a title that wraps");
        assert_eq!(cell, longest, "the title cell has the lines of the longest title");
        let rule = 5.0 + TITLE_LINE_H * (longest - 1) as f64;
        for (index, name) in [(0, "the title that wraps"), (1, "a one-line title"), (2, "a one-line title over a long list")] {
            assert_eq!(rules(&headers[index]), vec![rule], "{name}: the rule is under the longest title's last line");
        }
        assert_eq!(titles(&headers[1]), vec![4.0], "a one-line title starts on the first line, where it always printed");
        // The band has room for the longest title above the fullest list, and is still one height.
        assert_eq!(band, listed(&column) + TITLE_LINE_H * (longest - 1) as f64);
        assert!(band > listed(&column).max(listed(&wraps) + TITLE_LINE_H * (longest - 1) as f64), "more than either track needed for itself");
        for ops in &headers[..3] {
            assert!(ops.iter().all(|op| !matches!(op, DrawOp::Text { bold: false, size, y, .. } if *y - *size < rule)), "every line of a list is under the rule");
        }
        // The line is unbroken: a track with one curve has the rule too, at the same height, and
        // apart from the rule it prints what it prints alone. A title written up its header has
        // no rule and no text across.
        let (_, _, own) = print(&mixed, 86.0, true);
        assert_eq!(rules(&headers[3]), vec![rule], "a track with one curve has the rule of its layout");
        assert!(rules(&own[3]).is_empty(), "drawn alone it has none");
        assert_eq!(headers[3].len(), own[3].len() + 1, "the rule is the only thing added");
        assert_eq!(titles(&headers[3]), titles(&own[3]));
        assert!(rules(&headers[4]).is_empty() && titles(&headers[4]).is_empty());
        assert!(headers[4].iter().any(|op| matches!(op, DrawOp::TextUp { .. })));

        // Every title on one line: the band, the rule and the file are what they always were.
        let plain = layout(vec![short.clone(), column.clone(), single.clone()]);
        let (band, cell, headers) = print(&plain, 60.0, false);
        let (_, _, own) = print(&plain, 60.0, true);
        assert_eq!(cell, 1);
        assert_eq!(band, listed(&column));
        assert_eq!(rules(&headers[0]), vec![5.0]);
        for (with_cell, with_own) in headers.iter().zip(&own).take(2) {
            assert_eq!(svg_page(with_cell, 100.0, 60.0), svg_page(with_own, 100.0, 60.0), "a listing header of a layout of one-line titles prints as it did");
            assert_eq!(pdf_content(with_cell, 100.0, 60.0), pdf_content(with_own, 100.0, 60.0));
        }
        assert_eq!(rules(&headers[2]), vec![5.0], "the one-curve track beside them has the same rule");

        // From the other side: a layout in which no header lists anything has no rule anywhere
        // and prints what it always printed.
        let singles = layout(vec![single.clone(), listing("Quality", &["QUALITY"])]);
        assert!(!layout_rules_titles(&singles, &|_, _| None, &ClassKeys::new()));
        let (_, _, headers) = print(&singles, 40.0, false);
        let (_, _, own) = print(&singles, 40.0, true);
        for (with_cell, with_own) in headers.iter().zip(&own) {
            assert!(rules(with_cell).is_empty(), "no header lists anything, so none is ruled");
            assert_eq!(svg_page(with_cell, 100.0, 60.0), svg_page(with_own, 100.0, 60.0), "a layout of single curves prints as it did");
        }

        // A title written up its header takes no line across, so it does not make the cell taller.
        let beside_flag = layout(vec![flag.clone(), short.clone()]);
        assert!(title_lines(&flag.title, 6.0 - 0.6).len() > 1, "across, the flag's title would wrap");
        assert_eq!(header_band(&beside_flag, 26.0, &|_, _| None, &ClassKeys::new()), (listed(&short), 1));
    }
}
