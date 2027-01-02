use serde::{Deserialize, Serialize};

/// One curve's display style + scale within a track (curves in the same track can have
/// independent min/max, e.g. an NPHI/RHOB porosity overlay). Optional fill fields shade
/// the area between the curve and a track edge ("left" | "right"), between the curve and
/// another curve in the same track ("curve" — crossover), draw a discrete class curve
/// as full-width blocks ("blocks"), or make the curve one layer of the track's stack
/// ("stack"): it is drawn at the running total of the stack layers listed before it in the
/// track plus itself, and shaded back to the layer before (to zero for the first) - the
/// mineral or fluid volume column. Every layer is positioned with the FIRST layer's min/max,
/// because a running total is one quantity and has one scale. A layer that is missing at a
/// depth adds nothing there and draws nothing; where every layer is missing the column is a gap.
/// "flag" draws a yes/no curve as a full-width block wherever it is not zero, in `fill_color`
/// (the curve colour when none is given). Where it IS zero nothing is drawn unless `fill_color2`
/// names an off colour, and a missing sample is never painted either way - "not evaluated" must
/// not read as "evaluated and off".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurveStyle {
    pub curve_name: String,
    /// Explicit imported set to display on its own depth grid. None preserves the established
    /// current standard/computed/RAW resolution for every layout saved before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_name: Option<String>,
    pub color: String,
    pub min: f32,
    pub max: f32,
    /// "line" (default) joins consecutive sample centres with a straight segment; "step"
    /// holds each sample's value across its whole sampling interval and then jumps. Step is
    /// the honest display for anything that is genuinely piecewise-constant — block-averaged
    /// or upscaled logs, zone-constant parameter curves, coarse core-derived tracks — where a
    /// diagonal join would draw a gradient the data never measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draw_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<String>,
    /// `fill = "curve"`: the reference curve to shade against. It must be another curve in
    /// the SAME track, and it is positioned with ITS OWN min/max — that compatible-scaling
    /// is exactly what makes a neutron-density crossover mean anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_to: Option<String>,
    /// `fill = "curve"`: a FIXED VALUE to shade against instead of another curve, placed on this
    /// curve's own min, max and axis - a quality curve shaded from 1. Where it is given it is the
    /// reference and `fill_to` is not read. See `baseline`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_base: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_color: Option<String>,
    /// `fill = "curve"`: colour where this curve reads to the RIGHT of `fill_to`
    /// (`fill_color` covers the left side). On a compatible-scaled NPHI/RHOB overlay with
    /// NPHI carrying the style, right-of-RHOB is the gas-effect crossover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_color2: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_opacity: Option<f32>,
    /// "linear" or "log": this curve's OWN value axis. None follows the track, which is what
    /// every layout saved before this field did. It lets a log curve (a resistivity, a
    /// permeability) share a track with linear ones without the track having to pick one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<String>,
    /// Line thickness as a multiple of the standard curve line. None is the standard line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_width: Option<f32>,
    /// "dash" or "dot". None, or any other word, is a solid line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_dash: Option<String>,
    /// The curve whose value picks the COLOUR of a shading to a track edge (`fill` "left" or
    /// "right"): a gamma ray shaded by its own value, a clay volume shaded by the gamma ray. It
    /// must be a curve of the SAME track (its own name colours a curve by itself), because its
    /// own min, max and axis are what its value is read against. See `colour_by`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_by: Option<String>,
    /// The colour ramp `fill_by` reads through: "viridis" (the default) or "earth", pale sand
    /// to dark shale. Both darken or lighten steadily, so more always reads as more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_palette: Option<String>,
    /// A hatch drawn over this curve's shading - the lithology patterns of a mineral column:
    /// one of the names in `FILL_PATTERNS`. Left out, the shading is the plain colour it always
    /// was. Which shadings take one is answered by `pattern`, never at a call site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_pattern: Option<String>,
}

/// One hatch tile. It is stated ONCE, in screen pixels, and repeats in both directions; the
/// print converts it through `MM_PER_CSS_PX`, as it converts a dash, so a hatch is the same
/// size on the screen and on paper. `segs` are strokes one pixel wide with round ends
/// (x1, y1, x2, y2) and `dots` are filled circles (x, y, radius). A stroke may run past the
/// tile: the screen reads the neighbouring tiles and the print cuts each tile at its edge, so
/// a stroke that meets a tile edge is stated on both sides of it.
/// `src/fillPatterns.ts` holds the same table, and
/// `the_screen_and_the_print_draw_the_same_hatch_tiles` fails the build when they differ.
pub struct FillPattern {
    pub name: &'static str,
    pub w: f64,
    pub h: f64,
    pub segs: &'static [[f64; 4]],
    pub dots: &'static [[f64; 3]],
}

/// The hatch is drawn in one ink over the shading's own colour, on screen and in print.
pub const PATTERN_INK: &str = "#000000";
pub const PATTERN_INK_OPACITY: f64 = 0.6;
/// Stroke width of a hatch, in screen pixels.
pub const PATTERN_STROKE_PX: f64 = 1.0;

pub const FILL_PATTERNS: &[FillPattern] = &[
    FillPattern { name: "dots", w: 8.0, h: 8.0, segs: &[], dots: &[[2.0, 2.0, 0.9], [6.0, 6.0, 0.9]] },
    FillPattern { name: "dashes", w: 12.0, h: 8.0, segs: &[[0.5, 2.0, 5.5, 2.0], [6.5, 6.0, 11.5, 6.0]], dots: &[] },
    FillPattern { name: "bricks", w: 16.0, h: 10.0, segs: &[[-1.0, 2.5, 17.0, 2.5], [-1.0, 7.5, 17.0, 7.5], [4.0, 2.5, 4.0, 7.5], [12.0, 7.5, 12.0, 11.0], [12.0, -1.0, 12.0, 2.5]], dots: &[] },
    FillPattern { name: "slant_bricks", w: 16.0, h: 10.0, segs: &[[-1.0, 2.5, 17.0, 2.5], [-1.0, 7.5, 17.0, 7.5], [5.0, 2.5, 3.0, 7.5], [13.0, 7.5, 11.6, 11.0], [12.4, -1.0, 11.0, 2.5]], dots: &[] },
    FillPattern { name: "diagonal", w: 8.0, h: 8.0, segs: &[[-1.0, 9.0, 9.0, -1.0], [-1.0, 1.0, 1.0, -1.0], [7.0, 9.0, 9.0, 7.0]], dots: &[] },
    FillPattern { name: "cross", w: 8.0, h: 8.0, segs: &[[-1.0, 9.0, 9.0, -1.0], [-1.0, -1.0, 9.0, 9.0]], dots: &[] },
    FillPattern { name: "horizontal", w: 8.0, h: 6.0, segs: &[[-1.0, 3.0, 9.0, 3.0]], dots: &[] },
    FillPattern { name: "plus", w: 12.0, h: 12.0, segs: &[[1.0, 3.0, 5.0, 3.0], [3.0, 1.0, 3.0, 5.0], [7.0, 9.0, 11.0, 9.0], [9.0, 7.0, 9.0, 11.0]], dots: &[] },
];

/// The tile of a pattern by its name; `None` for no name or a name that is not a pattern.
pub fn fill_pattern(name: &str) -> Option<&'static FillPattern> {
    FILL_PATTERNS.iter().find(|pattern| pattern.name == name.trim())
}

/// One CSS pixel in millimetres. A dash is stated once, in screen pixels, and the print
/// converts it, so a dashed curve reads as the same line on the screen and on paper.
pub const MM_PER_CSS_PX: f64 = 25.4 / 96.0;

impl CurveStyle {
    /// The curve that colours this curve's shading, when it has one: `fill_by`, and only on a
    /// shading to a track edge. The ONE place that question is answered (`fillColourBy` in
    /// `plotCanvas.ts` on the screen side): a crossover, a stack, a flag and facies blocks each
    /// have colours of their own, and a `fill_by` left on one of them must colour nothing.
    pub fn colour_by(&self) -> Option<&str> {
        if !matches!(self.fill.as_deref(), Some("left" | "right")) {
            return None;
        }
        self.fill_by.as_deref().map(str::trim).filter(|name| !name.is_empty())
    }

    /// The fixed value this curve's shading is drawn against, when it has one: `fill_base`, and
    /// only on a shading between a curve and a reference (`fill` "curve"). The ONE place that
    /// question is answered (`fillBaseline` in `fillPatterns.ts` on the screen side). Where it
    /// answers, `fill_to` is not read: a shading has one reference. The value is placed on this
    /// curve's own min, max and axis, so on a log axis a value of zero or less has no place and
    /// shades nothing.
    pub fn baseline(&self) -> Option<f32> {
        if self.fill.as_deref() != Some("curve") {
            return None;
        }
        self.fill_base.filter(|value| value.is_finite())
    }

    /// The hatch drawn over this curve's shading, when it has one. The ONE place that question
    /// is answered (`fillPattern` in `fillPatterns.ts` on the screen side). A shading in one
    /// colour takes a hatch: to a track edge, between two curves, and a stack layer. A shading
    /// coloured by a curve's value does not - the hatch would sit on thirty-two colours - and
    /// facies blocks and a flag do not: their colour is the whole statement.
    pub fn pattern(&self) -> Option<&'static FillPattern> {
        if !matches!(self.fill.as_deref(), Some("left" | "right" | "curve" | "stack")) || self.colour_by().is_some() {
            return None;
        }
        self.fill_pattern.as_deref().and_then(fill_pattern)
    }

    /// The axis this curve is placed on: its own when it names one, otherwise the track's.
    /// Mirrored by `plotCanvas.ts::curveIsLog` - ask through these, never compare at a call site.
    pub fn scale_in(&self, track: ScaleType) -> ScaleType {
        match self.scale.as_deref() {
            Some("log") => ScaleType::Log,
            Some("linear") => ScaleType::Linear,
            _ => track,
        }
    }

    /// Line thickness as a multiple of the standard line, 1 when none is given or the value is
    /// not a usable number. Mirrored by `plotCanvas.ts::lineWidthFactor`.
    pub fn line_width_factor(&self) -> f64 {
        match self.line_width {
            Some(w) if w.is_finite() && w > 0.0 => (w as f64).clamp(0.25, 8.0),
            _ => 1.0,
        }
    }

    /// The dash as (drawn, gap) in CSS pixels, or None for a solid line. A thicker line gets a
    /// proportionally longer dash, or its gaps close up. Mirrored by `plotCanvas.ts::lineDashPx`.
    pub fn dash_px(&self) -> Option<(f64, f64)> {
        let (on, off) = match self.line_dash.as_deref() {
            Some("dash") => (6.0, 4.0),
            Some("dot") => (1.5, 3.0),
            _ => return None,
        };
        let k = self.line_width_factor().max(1.0);
        Some((on * k, off * k))
    }

    /// A curve drawn by CLASS rather than by value - facies blocks or a flag. It has no value
    /// axis, is never decimated, and never lends its scale to a track header.
    pub fn is_class_display(&self) -> bool {
        matches!(self.fill.as_deref(), Some("blocks" | "flag"))
    }
}

/// Plain curve line, no shading.
fn curve(name: &str, color: &str, min: f32, max: f32) -> CurveStyle {
    CurveStyle {
        curve_name: name.into(),
        set_name: None,
        color: color.into(),
        min,
        max,
        draw_style: None,
        fill: None,
        fill_to: None,
        fill_base: None,
        fill_color: None,
        fill_color2: None,
        fill_opacity: None,
        scale: None,
        line_width: None,
        line_dash: None,
        fill_by: None,
        fill_palette: None,
        fill_pattern: None,
    }
}

/// Discrete class curve (electrofacies, clusters) rendered as full-track-width colored
/// blocks. `fill = "blocks"` is the tag both the WebGPU viewer and the composite exporter
/// understand; per-class colors come from the shared facies palette, not `color`.
fn block_curve(name: &str, max_classes: f32) -> CurveStyle {
    CurveStyle {
        fill: Some("blocks".into()),
        fill_opacity: Some(0.85),
        ..curve(name, "#9c755f", 0.0, max_classes)
    }
}

/// Curve with edge shading ("left" | "right").
fn filled(name: &str, color: &str, min: f32, max: f32, fill: &str, opacity: f32) -> CurveStyle {
    CurveStyle {
        fill: Some(fill.into()),
        fill_color: Some(color.into()),
        fill_opacity: Some(opacity),
        ..curve(name, color, min, max)
    }
}

/// Crossover shading between this curve and another curve in the same track. `left` shades
/// where this curve reads left of `to`, `right` where it reads right of it — the two-colour
/// separation display every neutron-density overlay is read by.
fn crossover(
    name: &str,
    color: &str,
    min: f32,
    max: f32,
    to: &str,
    left: &str,
    right: &str,
) -> CurveStyle {
    CurveStyle {
        fill: Some("curve".into()),
        fill_to: Some(to.into()),
        fill_color: Some(left.into()),
        fill_color2: Some(right.into()),
        fill_opacity: Some(0.35),
        ..curve(name, color, min, max)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ScaleType {
    Linear,
    Log,
}

/// What a track draws. "curves" is the normal log track; "well_diagram" ignores curves and
/// instead draws casing / shoe / tubing / perforations from the well's COMPLETION + PERFORATION
/// aux datasets; "point_data" ignores curves too and draws the `points` block — measured
/// samples (core plugs, XRD, CEC, oil show, core extras) rather than a continuous log.
/// `#[serde(default)]` on the field keeps old saved layouts (no `kind`) loading.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    #[default]
    Curves,
    WellDiagram,
    PointData,
    ArrayLog,
    Image,
    /// A depth scale placed among the tracks: marks at round values of the track's FIRST curve
    /// (TVD, TVDSS), each at the measured depth where the well reaches that value. With no
    /// curve it counts in measured depth. See `Track::depth_reference`.
    Depth,
}

/// One picture series drawn in an `image` track — a petrographic thin section, a core
/// photograph, an SEM plate.
///
/// A picture has no value axis, so this shares nothing with `CurveStyle` or `PointStyle`
/// beyond the depth column. What it does share is their honesty rule about depth: a plate
/// is drawn where it was sampled, at the size the user asks for, and if two plates would
/// overlap at the current depth scale the second is SKIPPED rather than nudged — a
/// thin section moved 3 m to make room is a thin section attributed to the wrong sand.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageStyle {
    /// Which image dataset ('THIN SECTION', 'CORE PHOTO', …). The ACTIVE delivery of that
    /// dataset is what gets drawn, exactly as for core plugs and point data.
    pub dataset: String,
    /// "anchor" (default) draws a fixed-size plate centred on its depth — the honest display
    /// for a thin section, which is cut from one plug and has no thickness. "depth" stretches
    /// the picture across its depth_top..depth_base interval, which is what a core photograph
    /// of a measured run actually occupies; an image with no base depth falls back to anchor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Width as a fraction of the track (0.05..1.0, default 0.9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f32>,
    /// "contain" (default) fits the whole picture inside its box, "cover" crops it to fill,
    /// "stretch" fills it exactly.
    ///
    /// **"stretch" exists for depth STRIPS and nothing else.** A thin section is never stretched,
    /// because its delivered shape is the truth and a squashed plate misstates grain shape — that
    /// is the whole reason `contain` and `cover` are the only two honest choices for a plate. A
    /// depth strip is the opposite case: its vertical axis IS depth, set by the print scale, and
    /// its width IS the track. Neither is the picture's own, so there is no true aspect ratio to
    /// preserve, and `contain` would leave a strip as a hairline down the middle of the track while
    /// `cover` would show a couple of per cent of it blown up. Reserve it for pictures whose two
    /// axes are both imposed from outside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit: Option<String>,
    /// "left" | "center" (default) | "right" within the track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<String>,
    /// Draw the picture's name beside it (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<bool>,
    /// Draw a hairline frame around each picture (default true) — a pale core photograph
    /// otherwise bleeds into the track background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<bool>,
}

impl ImageStyle {
    /// "anchor" unless the style explicitly asks for depth-scaled placement.
    pub fn mode_kind(&self) -> &str {
        match self.mode.as_deref() {
            Some("depth") => "depth",
            _ => "anchor",
        }
    }
    /// Track-width fraction, clamped to something drawable.
    pub fn width_frac(&self) -> f32 {
        self.size.unwrap_or(0.9).clamp(0.05, 1.0)
    }
    pub fn fit_kind(&self) -> &str {
        match self.fit.as_deref() {
            Some("cover") => "cover",
            Some("stretch") => "stretch",
            _ => "contain",
        }
    }
    pub fn align_kind(&self) -> &str {
        match self.align.as_deref() {
            Some("left") => "left",
            Some("right") => "right",
            _ => "center",
        }
    }
}

/// One array log drawn in an `array_log` track — a curve that holds a whole DISTRIBUTION at
/// every depth (Monte Carlo realizations, an NMR T2 distribution, a sonic waveform) rather
/// than a single reading.
///
/// The three displays are three readings of the SAME stored matrix, which is the point: the
/// percentiles become a display setting you change, not a reason to re-run the study. All
/// three go through `crate::distribution`, so a band drawn here and a box plot drawn on a
/// point track answer the same question the same way.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArrayStyle {
    pub curve_name: String,
    /// Which array set to read. `None` takes whichever set holds the curve — array logs are
    /// produced outputs, so a well normally carries exactly one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_name: Option<String>,
    pub color: String,
    pub min: f32,
    pub max: f32,
    /// "band" (default) | "spaghetti" | "heatmap".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    /// Band edges as percentiles (defaults 10 / 90). These are the "adjustable" part: with the
    /// matrix stored, moving P10 to P5 is a redraw, not a re-run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_lo: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_hi: Option<f32>,
    /// Draw the P50 line inside the band (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_median: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_opacity: Option<f32>,
    /// "spaghetti": how many realizations to draw (default 40, clamped to what is stored).
    /// Traces are taken EVENLY across the stored set, never the first N — the first N of a
    /// Latin-hypercube design is a biased corner of the sampled space.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traces: Option<u32>,
    /// "heatmap": bins across the VALUE axis (default 32). Density is drawn as opacity of the
    /// series colour rather than a colour ramp, so there is no second palette to keep in sync
    /// between the viewer and the print exporter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hist_bins: Option<u32>,
}

impl ArrayStyle {
    pub fn display_kind(&self) -> &str {
        match self.display.as_deref() {
            Some("spaghetti") => "spaghetti",
            Some("heatmap") => "heatmap",
            _ => "band",
        }
    }

    /// Band edges, defaulting to the P10/P90 pair Monte Carlo results are conventionally
    /// reported at. Returned low-first even if the user typed them the other way round.
    pub fn band_edges(&self) -> (f32, f32) {
        let lo = self.band_lo.unwrap_or(10.0);
        let hi = self.band_hi.unwrap_or(90.0);
        if lo <= hi {
            (lo, hi)
        } else {
            (hi, lo)
        }
    }
}

/// One measured-sample series drawn in a `point_data` track.
///
/// The separation from `CurveStyle` is deliberate. A curve is a continuous reading with a
/// value at every depth; a point series is a set of discrete measurements at the depths
/// somebody actually sampled, and the honest displays for the two are different. Interpolating
/// between core plugs to draw a line would state a continuity the data does not have.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointStyle {
    /// "core" reads a plug property (CPOR, CPERM, CGD, CSW …) from the ACTIVE core set;
    /// "aux" reads an item from a point dataset (XRD, CEC, oil show, core extras …).
    pub source: String,
    /// For `source = "aux"`, which dataset. Ignored for core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset: Option<String>,
    /// The property (core) or item (aux) name within that source.
    pub item: String,
    pub color: String,
    pub min: f32,
    pub max: f32,
    /// "points" (default, one glyph per sample) | "box" (a box plot per depth bin) |
    /// "histogram" (a value-axis histogram per depth bin) | "text" (the sample's text value).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    /// Depth-bin height for "box" / "histogram", in the project's depth unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin: Option<f32>,
    /// Box edges as percentiles (defaults 25 / 75).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub box_lo: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub box_hi: Option<f32>,
    /// "tukey" (default) | "percentile" | "minmax". See `distribution::Whisker` — this is an
    /// interpretive choice, so it is stored with the layout rather than assumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whisker: Option<String>,
    /// Tukey multiplier (default 1.5) or, for "percentile", the low/high pair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whisker_k: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whisker_lo: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whisker_hi: Option<f32>,
    /// Bin count across the value axis for "histogram" (default 12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hist_bins: Option<u32>,
    /// Draw the individual samples on top of a box/histogram glyph. Off by default; on a
    /// sparse interval seeing the plugs behind the summary is often the point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_samples: Option<bool>,
}

impl PointStyle {
    /// Resolves the stored strings into the whisker rule the shared distribution module takes.
    pub fn whisker_rule(&self) -> crate::distribution::Whisker {
        match self.whisker.as_deref() {
            Some("minmax") => crate::distribution::Whisker::MinMax,
            Some("percentile") => crate::distribution::Whisker::Percentile(
                self.whisker_lo.unwrap_or(10.0),
                self.whisker_hi.unwrap_or(90.0),
            ),
            _ => crate::distribution::Whisker::Tukey(self.whisker_k.unwrap_or(1.5)),
        }
    }

    /// Box edges, defaulting to the conventional quartiles.
    pub fn box_edges(&self) -> (f32, f32) {
        (self.box_lo.unwrap_or(25.0), self.box_hi.unwrap_or(75.0))
    }
}

/// One vertical track in a layout, analogous to a track/scale layout block.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Track {
    pub title: String,
    pub width_weight: f32,
    pub scale_type: ScaleType,
    #[serde(default)]
    pub kind: TrackKind,
    pub curves: Vec<CurveStyle>,
    /// Measured-sample series, drawn only when `kind = "point_data"`. `#[serde(default)]`
    /// keeps every layout saved before point tracks existed loading unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<PointStyle>,
    /// Distribution-per-depth series, drawn only when `kind = "array_log"`. Defaulted for the
    /// same back-compatibility reason as `points`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arrays: Vec<ArrayStyle>,
    /// Depth-registered pictures, drawn only when `kind = "image"`. Defaulted for the same
    /// back-compatibility reason as `points`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageStyle>,
}

impl Track {
    /// What a depth-scale track counts in: its first curve that has a name, or `None` for
    /// measured depth. The ONE place that question is answered (`depthReference` in
    /// `depthScale.ts` on the screen side) - a reference read off `curves` at a call site is how
    /// a scale ends up titled TVDSS and numbered in measured depth.
    pub fn depth_reference(&self) -> Option<&CurveStyle> {
        if self.kind != TrackKind::Depth {
            return None;
        }
        self.curves.iter().find(|curve| !curve.curve_name.trim().is_empty())
    }
}

/// A named, reusable track layout — SandiBumi's reusable track-layout registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Layout {
    pub name: String,
    pub tracks: Vec<Track>,
}

/// The built-in "Standard Layout": GR (shaded) / deep resistivity (log) / NPHI-RHOB overlay.
pub fn standard_layout() -> Layout {
    Layout {
        name: "Standard Layout".into(),
        tracks: vec![
            Track {
                title: "GR".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![filled("GR", "#5f7350", 0.0, 150.0, "left", 0.25)],
            },
            Track {
                title: "RES_DEEP".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Log,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![curve("RES_DEEP", "#a83e2c", 0.2, 2000.0)],
            },
            Track {
                title: "NPHI / RHOB".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![
                    // NPHI runs right-to-left (porosity convention) via a reversed min/max.
                    // The two scales are the standard compatible pair (NPHI 0.45→-0.15 v/v
                    // against RHOB 1.95→2.95 g/cc), so the curves overlay in a clean
                    // water-bearing sand and separate either way for a reason: NPHI left of
                    // RHOB is shale/clay-bound water, NPHI right of RHOB is the gas effect.
                    // Colours follow that reading, not the curve colours.
                    crossover("NPHI", "#3d6a9e", 0.45, -0.15, "RHOB", "#9aa5ad", "#e8c33a"),
                    curve("RHOB", "#b5651d", 1.95, 2.95),
                ],
            },
        ],
    }
}

/// The built-in "Interpretation" layout: raw GR/RES plus the deterministic workflow's
/// output curves — VSH, PHIE/PHIT overlay, SWE, PERM (log), and the pay flags (shaded).
pub fn interpretation_layout() -> Layout {
    Layout {
        name: "Interpretation".into(),
        tracks: vec![
            Track {
                title: "GR".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![filled("GR", "#5f7350", 0.0, 150.0, "left", 0.25)],
            },
            Track {
                title: "RES_DEEP".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Log,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![curve("RES_DEEP", "#a83e2c", 0.2, 2000.0)],
            },
            Track {
                title: "VSH".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![filled("VSH", "#8d6e63", 0.0, 1.0, "left", 0.3)],
            },
            Track {
                title: "PHIE / PHIT".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![
                    // Porosity convention: decreasing to the right.
                    curve("PHIT", "#54a0ff", 0.5, 0.0),
                    filled("PHIE", "#1e5fb8", 0.5, 0.0, "right", 0.2),
                ],
            },
            Track {
                title: "SWE".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![curve("SWE", "#00b8d4", 0.0, 1.0)],
            },
            Track {
                title: "PERM".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Log,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![curve("PERM", "#b5651d", 0.01, 10000.0)],
            },
            Track {
                title: "PAY".into(),
                width_weight: 0.5,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![
                    filled("FLAG_PAY", "#5f7350", 0.0, 1.0, "left", 0.55),
                    filled("FLAG_RESERVOIR", "#c2ac81", 0.0, 1.0, "left", 0.35),
                ],
            },
        ],
    }
}

/// The built-in "Facies" layout: raw GR/RES/porosity context plus the FACIES cluster
/// index from the electrofacies module as a colored block track.
pub fn facies_layout() -> Layout {
    Layout {
        name: "Facies".into(),
        tracks: vec![
            Track {
                title: "GR".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![filled("GR", "#5f7350", 0.0, 150.0, "left", 0.25)],
            },
            Track {
                title: "RES_DEEP".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Log,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![curve("RES_DEEP", "#a83e2c", 0.2, 2000.0)],
            },
            Track {
                title: "NPHI / RHOB".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![
                    // Same compatible-scaled crossover as the Standard Layout — the porosity
                    // track reads identically wherever it appears.
                    crossover("NPHI", "#3d6a9e", 0.45, -0.15, "RHOB", "#9aa5ad", "#e8c33a"),
                    curve("RHOB", "#b5651d", 1.95, 2.95),
                ],
            },
            Track {
                title: "FACIES".into(),
                width_weight: 0.6,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![block_curve("FACIES", 12.0)],
            },
        ],
    }
}

/// The built-in "Core" layout: the core photograph itself, running down the page beside the log it
/// has to be registered against.
///
/// The picture track points at `CORE STRIP`, which Condition Core Photos ▸ Build depth strips
/// writes; a well without strips simply shows an empty track rather than failing, exactly as a
/// track naming a curve the well lacks does.
///
/// `CPHOTO_DARK` sits BESIDE gamma rather than on top of it. Overlaying the two would need a shared
/// scale, and there isn't one — darkness is dimensionless and gamma is API units — so a common axis
/// would be a picture of a calibration nobody has done. Side by side, the eye does the comparison
/// and the run's own signed correlation puts a number on it.
pub fn core_layout() -> Layout {
    Layout {
        name: "Core".into(),
        tracks: vec![
            Track {
                title: "GR".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![filled("GR", "#5f7350", 0.0, 150.0, "left", 0.25)],
            },
            Track {
                title: "Core".into(),
                width_weight: 1.2,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Image,
                points: Vec::new(),
                arrays: Vec::new(),
                images: vec![ImageStyle {
                    dataset: "CORE STRIP".into(),
                    mode: Some("depth".into()),
                    size: Some(1.0),
                    fit: Some("stretch".into()),
                    align: None,
                    // No label: a strip fills its whole depth interval, so a name printed above it
                    // would land on top of the box before it.
                    label: Some(false),
                    border: Some(true),
                }],
                curves: Vec::new(),
            },
            Track {
                title: "CPHOTO_DARK".into(),
                width_weight: 0.7,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![filled("CPHOTO_DARK", "#6b5a48", 0.0, 1.0, "left", 0.25)],
            },
            Track {
                title: "NPHI / RHOB".into(),
                width_weight: 1.0,
                scale_type: ScaleType::Linear,
                kind: TrackKind::Curves,
                points: Vec::new(),
                arrays: Vec::new(),
                images: Vec::new(),
                curves: vec![
                    crossover("NPHI", "#3d6a9e", 0.45, -0.15, "RHOB", "#9aa5ad", "#e8c33a"),
                    curve("RHOB", "#b5651d", 1.95, 2.95),
                ],
            },
        ],
    }
}

/// All built-in layouts (user-saved layouts live in the `documents` table).
pub fn list_layouts() -> Vec<Layout> {
    vec![standard_layout(), interpretation_layout(), facies_layout(), core_layout()]
}
