use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ParseError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("csv error: {0}")]
    Csv(#[from] csv::Error),
    #[error("las parse error: {0}")]
    Las(String),
    /// SB-DIO-060: a binary table reader's failure (BIFF/OLE2). The message already
    /// names its file and record offset, so no prefix is added here.
    #[error("{0}")]
    Table(String),
    /// SB-DIO-061: a reader failure that names its artifact. "Which delivery broke?" must
    /// be answerable from the message alone — a probe found 23 reader failures that could
    /// not say, so every delimited-reader entry wraps its errors here.
    #[error("{source_file}: {inner}")]
    Named {
        source_file: String,
        inner: Box<ParseError>,
    },
}

impl ParseError {
    /// Wraps an error with the artifact it came from; an already-named error keeps its
    /// original attribution rather than acquiring a second prefix.
    pub fn named(self, path: &Path) -> ParseError {
        match self {
            already @ ParseError::Named { .. } => already,
            inner => ParseError::Named {
                source_file: path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string()),
                inner: Box::new(inner),
            },
        }
    }
}

pub type ParseResult<T> = Result<T, ParseError>;

/// cp1252's 0x80–0x9F block — the only place it differs from Latin-1, and the source of every
/// byte that breaks a real delivery: smart quotes, en/em dashes, the bullet. Above 0x9F,
/// cp1252 IS Latin-1 (byte value == Unicode code point), so no table is needed there.
/// Undefined slots (0x81/0x8D/0x8F/0x90/0x9D) map to their control code points, as browsers do.
const CP1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

/// Decodes file bytes into text the way real-world deliveries actually arrive.
///
/// Field data is not reliably UTF-8. A CSV that passed through Excel, Word or an operator's
/// reporting tool on a Windows machine carries **cp1252** bytes, and a single one of them used
/// to fail an entire import with the unhelpful `io error: stream did not contain valid UTF-8`.
/// The case that found this: a 330 KB field core table, pure ASCII apart from **two** 0x95
/// bullets that begin a lithology description — 20,000 good rows rejected over two characters
/// in a comment field.
///
/// Order matters: a BOM is authoritative, so it is honoured first (Excel's "Unicode text"
/// export is UTF-16LE, which decoded as cp1252 would silently yield NUL-riddled nonsense
/// rather than an error). Only when there is no BOM and the bytes are not valid UTF-8 do we
/// fall back to cp1252 — which cannot itself fail, so an import is never refused over encoding
/// again. A BOM-less UTF-16 table is recognised without a guessed percentage threshold: its
/// two-byte code units contain the file's actual CR/LF record separators in exactly one byte
/// order. Bytes are never rejected, only interpreted; the worst case is a mangled character
/// inside a description, not a lost delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedTextFile {
    pub text: String,
    pub encoding: String,
    /// Exact source bytes retained by the one mandatory read. This stays backend-local; IPC
    /// provenance exports a reversible hex string, never a JSON numeric array.
    pub original_bytes: Vec<u8>,
}

fn decode_text(bytes: Vec<u8>) -> DecodedTextFile {
    let utf16 = |chunks: &[u8], be: bool| -> String {
        let units: Vec<u16> = chunks
            .chunks_exact(2)
            .map(|p| if be { u16::from_be_bytes([p[0], p[1]]) } else { u16::from_le_bytes([p[0], p[1]]) })
            .collect();
        String::from_utf16_lossy(&units)
    };
    let (text, encoding) = match bytes.as_slice() {
        [0xEF, 0xBB, 0xBF, rest @ ..] => {
            (String::from_utf8_lossy(rest).into_owned(), "UTF-8 with BOM")
        }
        [0xFF, 0xFE, rest @ ..] => (utf16(rest, false), "UTF-16LE with BOM"),
        [0xFE, 0xFF, rest @ ..] => (utf16(rest, true), "UTF-16BE with BOM"),
        _ if bytes.len() >= 4 && bytes.len() % 2 == 0
            && bytes.chunks_exact(2).any(|pair| matches!(pair, [0x0A | 0x0D, 0x00])) =>
        {
            (utf16(&bytes, false), "UTF-16LE without BOM")
        }
        _ if bytes.len() >= 4 && bytes.len() % 2 == 0
            && bytes.chunks_exact(2).any(|pair| matches!(pair, [0x00, 0x0A | 0x0D])) =>
        {
            (utf16(&bytes, true), "UTF-16BE without BOM")
        }
        _ => match std::str::from_utf8(&bytes) {
            Ok(s) => (s.to_string(), "UTF-8"),
            Err(_) => (
                bytes
                .iter()
                .map(|&b| match b {
                    0x80..=0x9F => CP1252_HIGH[(b - 0x80) as usize],
                    _ => b as char, // ASCII and, above 0x9F, Latin-1 == Unicode
                })
                .collect(),
                "Windows-1252",
            ),
        },
    };
    DecodedTextFile {
        text,
        encoding: encoding.to_string(),
        original_bytes: bytes,
    }
}

/// SB-DIO-061 / DEC-052 constraint 3: a reader NOT converted to the chunked route declares
/// a maximum and refuses above it by name. 256 MiB is an ENGINEERING bound, documented, not
/// a petrophysical parameter: `db::tune_connection` floors DuckDB's own budget at 1 GiB on
/// the 8 GB field machine, and a whole-file decode transiently holds the raw bytes plus the
/// decoded `String` (~2x the file), so 256 MiB caps the reader's transient at ~half that
/// floor. The size-scaling formats (LAS curve data) stream through
/// [`stream_text_lines`] and have NO ceiling — DEC-052's ruled route.
pub const WHOLE_FILE_TEXT_READER_MAX_BYTES: u64 = 256 * 1024 * 1024;

fn refuse_oversize_whole_file(path: &Path) -> std::io::Result<()> {
    let size = std::fs::metadata(path)?.len();
    if size > WHOLE_FILE_TEXT_READER_MAX_BYTES {
        return Err(std::io::Error::other(format!(
            "{} is {size} bytes, above the {WHOLE_FILE_TEXT_READER_MAX_BYTES}-byte whole-file text reader limit (DEC-052): this format's reader decodes the whole delivery in memory and refuses above the declared bound rather than exhausting the field machine; LAS imports stream without a ceiling",
            path.display()
        )));
    }
    Ok(())
}

/// Reads a text/delimited file, decoding it per `decode_text`. **Every** text import must go
/// through this rather than `read_to_string`/`BufReader<File>`, both of which reject a file
/// outright on one stray byte. Whole-file readers are for per-well/per-delivery tables and
/// carry the DEC-052 declared bound above; the size-scaling LAS path streams instead.
pub fn read_text_file<P: AsRef<Path>>(path: P) -> std::io::Result<String> {
    Ok(read_text_file_with_encoding(path)?.text)
}

/// The same mandatory decoder as [`read_text_file`], with the chosen encoding retained
/// for an import result or preview. Callers must not re-decode bytes to obtain this report.
pub fn read_text_file_with_encoding<P: AsRef<Path>>(path: P) -> std::io::Result<DecodedTextFile> {
    refuse_oversize_whole_file(path.as_ref())?;
    Ok(decode_text(std::fs::read(path)?))
}

// --- SB-DIO-061 / DEC-052: the bounded streaming line reader ---------------------------
//
// DEC-052 ruled: read big files PIECE BY PIECE rather than declaring a maximum. The decoder
// contract (DEC-053's declared order — BOM, UTF-16 heuristic, UTF-8, cp1252 — decided per
// FILE, bytes interpreted never rejected) is preserved EXACTLY by deciding the encoding in a
// first bounded pass over the bytes, then streaming lines in a second pass. Memory stays
// flat: one read chunk plus the carry of the longest line, whatever the file size. A
// multi-byte character never splits across a chunk boundary because lines are split on the
// 0x0A byte, which cannot occur inside a UTF-8 multi-byte sequence, and cp1252 is
// single-byte by construction. UTF-16 deliveries (Excel "Unicode text" exports — small
// per-delivery tables) fall back to the whole-file decoder and its declared bound.

const STREAM_CHUNK_BYTES: usize = 1 << 20;

enum StreamEncoding {
    Utf8 { bom: bool },
    Cp1252,
    Utf16WholeFile,
}

/// Pass 1: the same per-file encoding decision `decode_text` makes, computed in O(chunk)
/// memory. The UTF-16-without-BOM heuristic scans even-offset newline pairs exactly as the
/// whole-file decoder does; UTF-8 validity is checked incrementally, carrying at most the
/// three bytes of an incomplete trailing sequence across chunks.
fn detect_stream_encoding(path: &Path) -> std::io::Result<StreamEncoding> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut head = [0u8; 4];
    let mut head_len = 0usize;
    while head_len < 4 {
        let n = file.read(&mut head[head_len..])?;
        if n == 0 {
            break;
        }
        head_len += n;
    }
    if head_len >= 3 && head[0..3] == [0xEF, 0xBB, 0xBF] {
        return Ok(StreamEncoding::Utf8 { bom: true });
    }
    if head_len >= 2 && (head[0..2] == [0xFF, 0xFE] || head[0..2] == [0xFE, 0xFF]) {
        return Ok(StreamEncoding::Utf16WholeFile);
    }
    let total_len = std::fs::metadata(path)?.len();
    let mut utf8_valid = true;
    let mut utf8_carry: Vec<u8> = Vec::new();
    let mut utf16_pair_hit = false;
    let mut pending_odd: Option<u8> = None;
    let mut scan = |bytes: &[u8]| {
        // UTF-16 newline-pair heuristic at even file offsets, tracked across chunks.
        let mut it = bytes.iter().copied();
        if let Some(first) = pending_odd.take() {
            if let Some(second) = it.next() {
                if matches!((first, second), (0x0A | 0x0D, 0x00) | (0x00, 0x0A | 0x0D)) {
                    utf16_pair_hit = true;
                }
            } else {
                pending_odd = Some(first);
            }
        }
        loop {
            let Some(a) = it.next() else { break };
            let Some(b) = it.next() else {
                pending_odd = Some(a);
                break;
            };
            if matches!((a, b), (0x0A | 0x0D, 0x00) | (0x00, 0x0A | 0x0D)) {
                utf16_pair_hit = true;
            }
        }
        // Incremental UTF-8 validation: an error with error_len() == None is an incomplete
        // sequence at the chunk edge (carried), anything else is a real invalid byte.
        if utf8_valid {
            utf8_carry.extend_from_slice(bytes);
            // One pass, not a loop: every arm below ended in `break`, so the shape said
            // "keep going" while the code never did.
            match std::str::from_utf8(&utf8_carry) {
                Ok(_) => utf8_carry.clear(),
                Err(error) => {
                    if error.error_len().is_some() {
                        utf8_valid = false;
                        utf8_carry.clear();
                    } else {
                        let keep = utf8_carry.len() - error.valid_up_to();
                        utf8_carry = utf8_carry[error.valid_up_to()..].to_vec();
                        debug_assert!(keep <= 3);
                    }
                }
            }
        }
    };
    scan(&head[..head_len]);
    let mut chunk = vec![0u8; STREAM_CHUNK_BYTES];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        scan(&chunk[..n]);
    }
    if !utf8_carry.is_empty() {
        utf8_valid = false; // file ends mid-sequence: the whole-file decoder calls that invalid
    }
    let utf16_heuristic = total_len >= 4 && total_len % 2 == 0 && utf16_pair_hit;
    if utf16_heuristic {
        // decode_text checks the UTF-16 heuristic BEFORE trying UTF-8 — preserve that order.
        return Ok(StreamEncoding::Utf16WholeFile);
    }
    if utf8_valid {
        Ok(StreamEncoding::Utf8 { bom: false })
    } else {
        Ok(StreamEncoding::Cp1252)
    }
}

/// Pass 2: chunked line iteration with `str::lines()` semantics (split on `\n`, trailing
/// `\r` stripped, final unterminated line yielded, no phantom empty line at EOF). The peak
/// carry is instrumented so the T91 memory pin asserts flat allocation instead of mere
/// success.
pub struct TextLineStream<R: std::io::Read> {
    inner: R,
    cp1252: bool,
    carry: Vec<u8>,
    eof: bool,
    /// Largest byte length the carry buffer ever reached — the ONLY allocation that scales.
    pub peak_carry_bytes: usize,
    ready: std::collections::VecDeque<String>,
}

impl<R: std::io::Read> TextLineStream<R> {
    pub fn new(inner: R, cp1252: bool) -> Self {
        Self {
            inner,
            cp1252,
            carry: Vec::new(),
            eof: false,
            peak_carry_bytes: 0,
            ready: std::collections::VecDeque::new(),
        }
    }

    fn decode(&self, mut bytes: &[u8]) -> String {
        if let [rest @ .., b'\r'] = bytes {
            bytes = rest;
        }
        if self.cp1252 {
            bytes
                .iter()
                .map(|&b| match b {
                    0x80..=0x9F => CP1252_HIGH[(b - 0x80) as usize],
                    _ => b as char,
                })
                .collect()
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        }
    }

    fn fill(&mut self) -> std::io::Result<()> {
        let mut chunk = vec![0u8; STREAM_CHUNK_BYTES];
        while self.ready.is_empty() && !self.eof {
            let n = self.inner.read(&mut chunk)?;
            if n == 0 {
                self.eof = true;
                if !self.carry.is_empty() {
                    let tail = std::mem::take(&mut self.carry);
                    let line = self.decode(&tail);
                    self.ready.push_back(line);
                }
                break;
            }
            self.carry.extend_from_slice(&chunk[..n]);
            self.peak_carry_bytes = self.peak_carry_bytes.max(self.carry.len());
            let mut start = 0usize;
            while let Some(offset) = self.carry[start..].iter().position(|&b| b == b'\n') {
                let end = start + offset;
                let line = self.decode(&self.carry[start..end]);
                self.ready.push_back(line);
                start = end + 1;
            }
            if start > 0 {
                self.carry.drain(..start);
            }
        }
        Ok(())
    }
}

impl<R: std::io::Read> Iterator for TextLineStream<R> {
    type Item = std::io::Result<String>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.ready.is_empty() {
            if let Err(error) = self.fill() {
                return Some(Err(error));
            }
        }
        self.ready.pop_front().map(Ok)
    }
}

/// The streaming entry: encodes DEC-052's ruled route for line-written formats. UTF-16
/// deliveries take the whole-file decoder (and its declared bound); everything else streams
/// with flat memory and NO size ceiling.
pub fn stream_text_lines<P: AsRef<Path>>(
    path: P,
) -> std::io::Result<Box<dyn Iterator<Item = std::io::Result<String>>>> {
    let path = path.as_ref();
    match detect_stream_encoding(path)? {
        StreamEncoding::Utf16WholeFile => {
            let decoded = read_text_file_with_encoding(path)?;
            let lines: Vec<String> = decoded.text.lines().map(str::to_string).collect();
            Ok(Box::new(lines.into_iter().map(Ok)))
        }
        StreamEncoding::Utf8 { bom } => {
            use std::io::{Read, Seek};
            let mut file = std::fs::File::open(path)?;
            if bom {
                let mut skip = [0u8; 3];
                file.read_exact(&mut skip)?;
            } else {
                file.seek(std::io::SeekFrom::Start(0))?;
            }
            Ok(Box::new(TextLineStream::new(file, false)))
        }
        StreamEncoding::Cp1252 => {
            let file = std::fs::File::open(path)?;
            Ok(Box::new(TextLineStream::new(file, true)))
        }
    }
}

/// A single deserialized row from a generic curve CSV export.
#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)] // CSV-export row DTO; paired with parse_csv_export below
pub struct LogDataRow {
    pub depth: f32,
    pub gr: Option<f32>,
    pub res: Option<f32>,
    pub nphi: Option<f32>,
    pub rhob: Option<f32>,
    pub dt: Option<f32>,
    pub sp: Option<f32>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AliasCandidateCoverage {
    pub mnemonic: String,
    pub finite_samples: usize,
    pub chosen: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AliasDecision {
    pub target: String,
    pub chosen: String,
    /// Every matched candidate in alias-priority order. `chosen = false` names the
    /// passed-over columns; the coverage beside each makes the decision auditable.
    pub candidates: Vec<AliasCandidateCoverage>,
    /// The exact alias-table row when the chosen source name differs from the applied target.
    pub table_entry: Option<String>,
}

/// How a reader established which column is the shared index. The mechanism is data,
/// not a note: callers can display and persist the exact resolution that fired.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IndexResolutionMechanism {
    StructuralDeclaration,
    PositionalGuarantee,
    NameAlias,
    UserDesignation,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct IndexResolution {
    pub column: usize,
    pub mnemonic: String,
    pub mechanism: IndexResolutionMechanism,
}

/// Semantic destination for a LAS `~W` record only where the chapter documents one.
/// Field and operator deliberately have no mnemonic mapping: `21_data-io.md` cites none,
/// so those records remain raw rather than acquiring a plausible-looking guess.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LasWellHeaderField {
    WellName,
    Uwi,
    Country,
    State,
    WellStatus,
    NullValue,
    Step,
}

/// One non-comment source record from the LAS well-information block. `raw` excludes only
/// the line terminator added by text decoding; its spacing, case, unit, value and description
/// are otherwise untouched.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LasWellHeader {
    pub raw: String,
    pub mnemonic: String,
    pub mapped_field: Option<LasWellHeaderField>,
}

fn mapped_las_well_header_field(mnemonic: &str) -> Option<LasWellHeaderField> {
    // Source: 21_data-io.md D-30 and sections 4.9/8.7. COUNT and CTRY are the two
    // documented country spellings; STAT is state and WSTA is well status. WELL, UWI,
    // NULL and STEP are the explicit identities already consumed by this reader or named
    // by T76. No undocumented synonym belongs in this table.
    match mnemonic {
        "WELL" => Some(LasWellHeaderField::WellName),
        "UWI" => Some(LasWellHeaderField::Uwi),
        "COUNT" | "CTRY" => Some(LasWellHeaderField::Country),
        "STAT" => Some(LasWellHeaderField::State),
        "WSTA" => Some(LasWellHeaderField::WellStatus),
        "NULL" => Some(LasWellHeaderField::NullValue),
        "STEP" => Some(LasWellHeaderField::Step),
        _ => None,
    }
}

fn parse_las_well_header(raw: &str) -> Option<LasWellHeader> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('~') {
        return None;
    }
    let declaration = trimmed.split(':').next().unwrap_or(trimmed);
    let mnemonic = declaration
        .split(|ch: char| ch == '.' || ch.is_whitespace())
        .next()
        .unwrap_or("")
        .trim()
        .to_uppercase();
    if mnemonic.is_empty() {
        return None;
    }
    Some(LasWellHeader {
        raw: raw.to_string(),
        mapped_field: mapped_las_well_header_field(&mnemonic),
        mnemonic,
    })
}

/// Columnar curve data ready to be handed to the DuckDB Appender.
#[derive(Debug, Clone, Default)]
pub struct CurveColumns {
    /// WELL value parsed from the same decoded LAS text as the curve data. Keeping it here
    /// prevents normal import from reading and decoding a large file a second time merely
    /// to recover its well name.
    pub well_name: Option<String>,
    /// Every non-comment `~W` record, including unmapped mnemonics, in source order.
    pub well_headers: Vec<LasWellHeader>,
    /// Declared LAS version, e.g. `2.0` or `3.0`.
    pub las_version: Option<String>,
    /// Section headers present in a LAS 3.0 delivery that this release did not consume.
    pub unread_sections: Vec<String>,
    /// Versioned policy identity and every non-fatal section tolerance that fired.
    pub section_policy: String,
    pub section_handling: Vec<LasSectionHandling>,
    /// Encoding chosen by the mandatory text reader, always reported by LAS import.
    pub text_encoding: String,
    /// The index column's declared unit, verbatim from the ~C block (e.g. "M", "FT").
    /// `None` when the file declares none. Resolved against the project's depth unit at
    /// ingest — see `units::resolve_index_unit`; storing a foot index in a metric project
    /// was a silent corruption before this was carried through.
    pub depth_unit: Option<String>,
    /// The `~W STEP` value as declared in the file. Kept as text so absence is not
    /// represented by `Option<f32>`; callers parse it only when performing the audit.
    pub declared_step: Option<String>,
    /// First exact source-decimal disagreement between `STEP` and adjacent index tokens.
    /// Computed before either token is reduced to f32, so storage precision cannot fabricate
    /// a re-gridding warning at large measured depths.
    pub declared_step_mismatch_note: Option<String>,
    pub depth: Vec<f32>,
    pub gr: Vec<f32>,
    pub res: Vec<f32>,
    pub nphi: Vec<f32>,
    pub rhob: Vec<f32>,
    pub dt: Vec<f32>,
    pub sp: Vec<f32>,
    /// Every non-index LAS channel at source mnemonic/unit, sharing `depth`. The six standard
    /// vectors above are selected views of these same parsed columns, not a second file read.
    pub raw_curves: Vec<RawLasCurve>,
    /// Which incoming mnemonic filled each standard slot, in the order GR, RES, NPHI, RHOB,
    /// DT, SP. `None` where the file carries no candidate for that slot.
    ///
    /// The slot is chosen by coverage among competing aliases, so the answer is not derivable
    /// from the target name - `RHOB` may have come from `RHOZ`. Ingest needs it to project the
    /// slot from the SAME channel the generic store converted, rather than converting a second
    /// time from a second source and trusting the two to agree.
    pub standard_sources: [Option<String>; 6],
    /// Present where aliases compete or where one incoming mnemonic is renamed.
    pub alias_decisions: Vec<AliasDecision>,
    /// The effective per-channel null decision exposed to the import result. `Unset` means
    /// ordinary file/global LAS screening applies; it is deliberately distinct from `NoNull`.
    pub null_resolutions: Vec<ChannelNullResolution>,
    pub index_resolution: Option<IndexResolution>,
    /// Per-file answers to unit symbols that have more than one legitimate quantity.
    pub unit_designations: Vec<crate::curves::UnitDesignation>,
    /// SB-CLY-034 (DEC-037): channels carrying the known vendor bad-hole sentinel WITHOUT a
    /// declaration, with the matching sample count. The detector reports, it never decides -
    /// the import layer owns the blocking question and the user owns the answer.
    pub undeclared_sentinel_candidates: Vec<(String, usize)>,
}

/// Parses a generic curve CSV export into columnar arrays, mapping missing values to `f32::NAN`.
#[allow(dead_code)] // generic-CSV importer, wired into the ribbon in a later increment
pub fn parse_csv_export<P: AsRef<Path>>(path: P) -> ParseResult<CurveColumns> {
    let path = path.as_ref();
    parse_csv_export_unnamed(path).map_err(|error| error.named(path))
}

fn parse_csv_export_unnamed<P: AsRef<Path>>(path: P) -> ParseResult<CurveColumns> {
    let text = read_text_file(path)?;
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(true)
        .from_reader(text.as_bytes());

    let mut cols = CurveColumns::default();
    for result in rdr.deserialize() {
        let row: LogDataRow = result?;
        cols.depth.push(row.depth);
        cols.gr.push(row.gr.unwrap_or(f32::NAN));
        cols.res.push(row.res.unwrap_or(f32::NAN));
        cols.nphi.push(row.nphi.unwrap_or(f32::NAN));
        cols.rhob.push(row.rhob.unwrap_or(f32::NAN));
        cols.dt.push(row.dt.unwrap_or(f32::NAN));
        cols.sp.push(row.sp.unwrap_or(f32::NAN));
    }
    Ok(cols)
}

/// SB-CLY-034 (DEC-037): the known vendor bad-hole sentinel one vendor writes into
/// double-indicator curves over bad hole WITHOUT declaring it (dossier F8). Detection only:
/// this value deliberately joins NO null list, and no code path converts on magnitude alone -
/// conversion happens only on the user's explicit confirmation at import.
pub const VENDOR_BADHOLE_SENTINEL: f32 = -999.0;

fn channel_is_no_null(channel: &str, nulls: &ChannelNullValues) -> bool {
    nulls
        .get(channel)
        .or_else(|| {
            nulls
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(channel))
                .map(|(_, mode)| mode)
        })
        .is_some_and(|mode| matches!(mode, ChannelNullMode::NoNull(_)))
}

/// Standard LAS null value sentinels, mapped strictly to `f32::NAN`.
const LAS_NULL_VALUES: [f32; 2] = [-999.25, -9999.0];

const NULL_REL_TOLERANCE: f32 = 1e-5;

fn matches_null(v: f32, null: f32) -> bool {
    (v - null).abs() <= null.abs().max(1.0) * NULL_REL_TOLERANCE
}

pub(crate) fn is_las_null(v: f32) -> bool {
    LAS_NULL_VALUES.iter().any(|&null| matches_null(v, null))
}

/// Null test honoring the file's own `~W NULL` declaration on top of the standard
/// sentinels — deliveries using e.g. -99999 or 999.25 otherwise import as data.
fn is_null_value(v: f32, declared: Option<f32>) -> bool {
    is_las_null(v) || declared.is_some_and(|null| matches_null(v, null))
}

/// The right-hand side of a null-exception rule: plural values, or the explicit statement
/// that a channel has no absent-value convention. The untagged representation is either a
/// JSON number array or the literal `"NoNull"`, matching the chapter's `[f64] | NoNull` shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ChannelNullMode {
    Values(Vec<f64>),
    NoNull(NoNullMarker),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoNullMarker {
    NoNull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelNullResolutionMode {
    Unset,
    NoNull,
    Values,
}

/// The resolved null contract for one actual source channel. `values` is populated only for
/// `Values`; the explicit mode prevents an empty list from collapsing `NoNull` into `Unset`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelNullResolution {
    pub channel: String,
    pub mode: ChannelNullResolutionMode,
    pub values: Vec<f64>,
}

/// The vendor-rule shape specified by SB-DIO-006. One entry owns every regex in `names`;
/// flattening this into one-name rules would recreate the Weatherford six-name loss.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NullExceptionRule {
    pub names: Vec<String>,
    pub nulls: ChannelNullMode,
}

/// Resolved per-channel null conventions supplied by an import rule set. An absent key means
/// the normal LAS file/global convention applies.
pub type ChannelNullValues = std::collections::HashMap<String, ChannelNullMode>;

pub fn resolve_null_exception_rules(
    channel_names: &[String],
    rules: &[NullExceptionRule],
) -> Result<ChannelNullValues, String> {
    let mut resolved = ChannelNullValues::new();
    for (rule_index, rule) in rules.iter().enumerate() {
        if rule.names.is_empty() {
            return Err(format!("null-exception rule {} has no name patterns", rule_index + 1));
        }
        if matches!(&rule.nulls, ChannelNullMode::Values(values) if values.is_empty()) {
            return Err(format!(
                "null-exception rule {} has an empty value list; use NoNull when the channel has no null convention",
                rule_index + 1
            ));
        }
        let patterns: Vec<regex::Regex> = rule
            .names
            .iter()
            .map(|pattern| {
                regex::RegexBuilder::new(pattern)
                    .case_insensitive(true)
                    .build()
                    .map_err(|e| format!("null-exception rule {} pattern '{pattern}' is invalid: {e}", rule_index + 1))
            })
            .collect::<Result<_, _>>()?;
        for channel in channel_names {
            if patterns.iter().any(|pattern| pattern.is_match(channel)) {
                if resolved.insert(channel.clone(), rule.nulls.clone()).is_some() {
                    return Err(format!(
                        "channel '{channel}' matches more than one null-exception rule"
                    ));
                }
            }
        }
    }
    Ok(resolved)
}

fn merge_null_configuration(
    explicit: &ChannelNullValues,
    channel_names: &[String],
    rules: &[NullExceptionRule],
) -> Result<ChannelNullValues, String> {
    let mut resolved = explicit.clone();
    for (channel, mode) in resolve_null_exception_rules(channel_names, rules)? {
        if resolved.keys().any(|key| key.eq_ignore_ascii_case(&channel)) {
            return Err(format!(
                "channel '{channel}' has both an explicit null list and a matching null-exception rule"
            ));
        }
        resolved.insert(channel, mode);
    }
    Ok(resolved)
}

fn is_null_value_for_channel(
    v: f32,
    declared: Option<f32>,
    channel: Option<&str>,
    channel_nulls: &ChannelNullValues,
) -> bool {
    let configured = channel.and_then(|name| {
        channel_nulls
            .get(name)
            .or_else(|| channel_nulls.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, mode)| mode))
    });
    match configured {
        Some(ChannelNullMode::Values(values)) if !values.is_empty() => {
            values.iter().any(|null| matches_null(v, *null as f32))
        }
        Some(ChannelNullMode::NoNull(_)) => false,
        None => is_null_value(v, declared),
        Some(ChannelNullMode::Values(_)) => is_null_value(v, declared),
    }
}

fn resolved_null_modes(
    channel_names: &[String],
    channel_nulls: &ChannelNullValues,
) -> Vec<ChannelNullResolution> {
    channel_names
        .iter()
        .map(|channel| {
            let configured = channel_nulls.get(channel).or_else(|| {
                channel_nulls
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(channel))
                    .map(|(_, mode)| mode)
            });
            match configured {
                Some(ChannelNullMode::Values(values)) => ChannelNullResolution {
                    channel: channel.clone(),
                    mode: ChannelNullResolutionMode::Values,
                    values: values.clone(),
                },
                Some(ChannelNullMode::NoNull(_)) => ChannelNullResolution {
                    channel: channel.clone(),
                    mode: ChannelNullResolutionMode::NoNull,
                    values: Vec::new(),
                },
                None => ChannelNullResolution {
                    channel: channel.clone(),
                    mode: ChannelNullResolutionMode::Unset,
                    values: Vec::new(),
                },
            }
        })
        .collect()
}

/// Parse the NULL value from a `~W` block line ("NULL .  -999.25 : NULL VALUE").
fn parse_null_line(trimmed: &str) -> Option<f32> {
    if !trimmed.to_uppercase().starts_with("NULL") {
        return None;
    }
    trimmed.split(':').next()?.split_whitespace().last()?.parse::<f32>().ok()
}

fn parse_wrap_line(trimmed: &str) -> Option<bool> {
    let declaration = trimmed.split(':').next().unwrap_or(trimmed);
    let (mnemonic, rest) = declaration.split_once('.')?;
    if !mnemonic.trim().eq_ignore_ascii_case("WRAP") {
        return None;
    }
    match rest.split_whitespace().next()?.to_ascii_uppercase().as_str() {
        "YES" => Some(true),
        "NO" => Some(false),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LasSection {
    Header,
    VersionBlock,
    WellBlock,
    CurveBlock,
    AsciiData,
}

/// Machine-visible identity of the LAS section policy specified by SB-DIO-044 / D-25.
/// Version 1 requires a valid ~V declaration and a ~W section before ~A; ignores and
/// reports unknown or malformed section headers; and accepts but reports recognized
/// pre-data sections that arrive out of V/W/C order. Both LAS parser entry points use
/// the same state machine below so the policy cannot drift by code path or LAS version.
pub const LAS_SECTION_POLICY_ID: &str = "las_sections_v1";

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LasSectionHandlingAction {
    UnknownSectionIgnored,
    MalformedHeaderIgnored,
    OutOfOrderSectionAccepted,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LasSectionHandling {
    pub line: usize,
    pub header: String,
    pub action: LasSectionHandlingAction,
}

impl LasSectionHandling {
    pub fn note(&self) -> String {
        match self.action {
            LasSectionHandlingAction::UnknownSectionIgnored => {
                format!("line {} ignored unknown section {}", self.line, self.header)
            }
            LasSectionHandlingAction::MalformedHeaderIgnored => {
                format!("line {} ignored malformed section header {}", self.line, self.header)
            }
            LasSectionHandlingAction::OutOfOrderSectionAccepted => {
                format!("line {} accepted out-of-order section {}", self.line, self.header)
            }
        }
    }
}

fn parse_well_value_text(trimmed: &str, wanted: &str) -> Option<String> {
    let declaration = trimmed.split(':').next().unwrap_or(trimmed);
    let (mnemonic, rest) = declaration.split_once('.')?;
    if !mnemonic.trim().eq_ignore_ascii_case(wanted) {
        return None;
    }
    rest.split_whitespace().last().map(str::to_string)
}

/// Compares a file's declared STEP with every finite adjacent index pair. This uses
/// exact comparison deliberately: §5 supplies no tolerance for this read-side check, so
/// introducing one here would be an uncited parameter. A mismatch is a warning, not an
/// automatic rewrite or refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExactDecimal {
    coefficient: i128,
    exponent: i32,
}

impl ExactDecimal {
    fn normalized(mut self) -> Self {
        if self.coefficient == 0 {
            self.exponent = 0;
            return self;
        }
        while self.coefficient % 10 == 0 {
            self.coefficient /= 10;
            self.exponent += 1;
        }
        self
    }

    fn subtract(self, other: Self) -> Option<Self> {
        let exponent = self.exponent.min(other.exponent);
        let left_power = u32::try_from(self.exponent - exponent).ok()?;
        let right_power = u32::try_from(other.exponent - exponent).ok()?;
        let left = self.coefficient.checked_mul(10_i128.checked_pow(left_power)?)?;
        let right = other.coefficient.checked_mul(10_i128.checked_pow(right_power)?)?;
        Some(Self { coefficient: left.checked_sub(right)?, exponent }.normalized())
    }

    fn display(self) -> String {
        let value = self.normalized();
        let sign = if value.coefficient < 0 { "-" } else { "" };
        let digits = value.coefficient.unsigned_abs().to_string();
        if value.exponent >= 0 {
            return format!("{sign}{digits}{}", "0".repeat(value.exponent as usize));
        }
        let decimals = (-value.exponent) as usize;
        if digits.len() > decimals {
            let split = digits.len() - decimals;
            format!("{sign}{}.{}", &digits[..split], &digits[split..])
        } else {
            format!("{sign}0.{}{}", "0".repeat(decimals - digits.len()), digits)
        }
    }
}

fn parse_exact_decimal(raw: &str) -> Option<ExactDecimal> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (mantissa, scientific_exponent) = match raw.find(['e', 'E']) {
        Some(index) => (&raw[..index], raw[index + 1..].parse::<i32>().ok()?),
        None => (raw, 0),
    };
    let (negative, unsigned) = match mantissa.as_bytes().first().copied() {
        Some(b'-') => (true, &mantissa[1..]),
        Some(b'+') => (false, &mantissa[1..]),
        _ => (false, mantissa),
    };
    let (whole, fraction) = match unsigned.split_once('.') {
        Some((whole, fraction)) if !fraction.contains('.') => (whole, fraction),
        Some(_) => return None,
        None => (unsigned, ""),
    };
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let magnitude = digits.parse::<i128>().ok()?;
    let coefficient = if negative { magnitude.checked_neg()? } else { magnitude };
    let exponent = scientific_exponent.checked_sub(i32::try_from(fraction.len()).ok()?)?;
    Some(ExactDecimal { coefficient, exponent }.normalized())
}

/// What verifying a written index's spacing across every adjacent pair found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WrittenStep {
    /// Fewer than two readable rows, so no interval exists to verify.
    NoInterval,
    /// Every interval is identical. Carries the step exactly as it should be declared.
    Uniform(String),
    /// The spacing changes. Carries a message naming where, and both spacings.
    Varies(String),
}

/// Verifies a step across the WHOLE index, on the exact decimal text a writer will emit.
///
/// `SB-DIO-056`: the step MUST be computed over every adjacent pair and the first interval
/// MUST NOT be declared as the step. Comparison is EXACT — no tolerance — for the same reason
/// stated for the read-side check above: none is cited, so introducing one would be an uncited
/// parameter (`DEC-055`).
///
/// The input is the emitted TEXT rather than the stored `f32`s, and that is the whole point. A
/// conforming reader may reconstruct depths from `STRT`/`STEP` instead of reading the `DEPT`
/// column, so the text is the thing that has to be uniform. It is also the only comparison that
/// works: at ~1000 m an `f32` resolves to about 0.00006, so successive differences of a perfect
/// 0.1524 m frame are not bit-identical and subtracting stored values would call it irregular.
pub(crate) fn verify_written_step(written_depths: &[String]) -> WrittenStep {
    let mut interval: Option<ExactDecimal> = None;
    let mut previous: Option<(ExactDecimal, &str)> = None;
    for token in written_depths {
        let Some(current) = parse_exact_decimal(token) else {
            // An unreadable row breaks adjacency. Never compare across it and invent a
            // change of spacing between two rows that were never neighbours.
            previous = None;
            continue;
        };
        if let Some((prior_value, prior_token)) = previous {
            if let Some(gap) = current.subtract(prior_value) {
                match interval {
                    None => interval = Some(gap),
                    Some(first) if gap != first => {
                        return WrittenStep::Varies(format!(
                            "index is not uniformly sampled: spacing {} changes to {} between {} and {}; STEP written as 0",
                            first.display(),
                            gap.display(),
                            prior_token,
                            token
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
        previous = Some((current, token));
    }
    match interval {
        Some(step) => WrittenStep::Uniform(step.display()),
        None => WrittenStep::NoInterval,
    }
}

fn las_section_header(trimmed: &str) -> Option<&str> {
    let body = trimmed.strip_prefix('~')?.trim_start();
    let name = body
        .split(|ch: char| ch.is_whitespace() || ch == '|')
        .next()?
        .trim();
    (!name.is_empty()).then_some(name)
}

fn classify_las_section(name: &str) -> Option<LasSection> {
    match name.to_ascii_uppercase().as_str() {
        "V" | "VERSION" => Some(LasSection::VersionBlock),
        "W" | "WELL" => Some(LasSection::WellBlock),
        "C" | "CURVE" => Some(LasSection::CurveBlock),
        "A" | "ASCII" => Some(LasSection::AsciiData),
        _ => None,
    }
}

fn parse_las_version_line(trimmed: &str) -> Option<String> {
    let declaration = trimmed.split(':').next().unwrap_or(trimmed);
    let (mnemonic, rest) = declaration.split_once('.')?;
    if !mnemonic.trim().eq_ignore_ascii_case("VERS") {
        return None;
    }
    rest.split_whitespace().next().map(str::to_string)
}

fn las_version_is_3(version: Option<&str>) -> bool {
    version.and_then(|value| value.trim().parse::<f32>().ok()) == Some(3.0)
}

/// Read the unit field from a LAS curve declaration without treating the
/// description delimiter as a unit when the field is deliberately empty.
fn parse_las_curve_unit(trimmed: &str) -> Option<String> {
    let (_, rest) = trimmed.split_once('.')?;
    let unit_field = rest.split_once(':').map_or(rest, |(before_description, _)| {
        before_description
    });
    unit_field
        .split_whitespace()
        .next()
        .map(str::trim)
        .filter(|unit| !unit.is_empty())
        .map(str::to_string)
}

fn numeric_las_version_is_declared(version: Option<&str>) -> bool {
    version
        .and_then(|value| value.trim().parse::<f32>().ok())
        .is_some_and(f32::is_finite)
}

fn record_unread_section(unread: &mut Vec<String>, name: &str) {
    if name.is_empty() {
        return;
    }
    let display = format!("~{name}");
    if !unread.iter().any(|held| held.eq_ignore_ascii_case(&display)) {
        unread.push(display);
    }
}

#[derive(Debug, Default)]
struct LasSectionScan {
    saw_well_section: bool,
    highest_pre_data_rank: Option<u8>,
    handling: Vec<LasSectionHandling>,
}

impl LasSectionScan {
    fn enter(
        &mut self,
        raw_header: &str,
        line: usize,
        source: &str,
        valid_version_declared: bool,
        unread: &mut Vec<String>,
    ) -> ParseResult<LasSection> {
        let Some(name) = las_section_header(raw_header) else {
            self.handling.push(LasSectionHandling {
                line,
                header: raw_header.to_string(),
                action: LasSectionHandlingAction::MalformedHeaderIgnored,
            });
            return Ok(LasSection::Header);
        };
        let Some(section) = classify_las_section(name) else {
            record_unread_section(unread, name);
            self.handling.push(LasSectionHandling {
                line,
                header: format!("~{name}"),
                action: LasSectionHandlingAction::UnknownSectionIgnored,
            });
            return Ok(LasSection::Header);
        };

        if section == LasSection::AsciiData {
            if !valid_version_declared {
                return Err(ParseError::Las(format!(
                    "{source}: line {line}: {LAS_SECTION_POLICY_ID} requires a valid ~V declaration before ~A"
                )));
            }
            if !self.saw_well_section {
                return Err(ParseError::Las(format!(
                    "{source}: line {line}: {LAS_SECTION_POLICY_ID} requires ~W before ~A"
                )));
            }
            self.highest_pre_data_rank = Some(3);
            return Ok(section);
        }

        let rank = match section {
            LasSection::VersionBlock => 0,
            LasSection::WellBlock => {
                self.saw_well_section = true;
                1
            }
            LasSection::CurveBlock => 2,
            // Unreachable today, and proven so by reading rather than assumed: `classify_las_section`
            // returns only the four block kinds or `None` (which returns `Header` above), and
            // `AsciiData` has already returned. It was an `unreachable!()`, which is a latent
            // whole-application kill - `[profile.release]` sets `panic = "abort"`, so a panic in an
            // import does not fail the import, it closes the window. Adding a `Header` arm to
            // `classify_las_section` would arm that silently. A parse error costs one line, changes
            // nothing for any file that parses today, and fails the IMPORT instead of the app.
            // SECURITY-REVIEW-2026-08-22 finding F3.
            LasSection::Header | LasSection::AsciiData => {
                return Err(ParseError::Las(format!(
                    "{source}: line {line}: ~{name} is not a section this reader ranks"
                )))
            }
        };
        if self.highest_pre_data_rank.is_some_and(|highest| rank < highest) {
            self.handling.push(LasSectionHandling {
                line,
                header: format!("~{name}"),
                action: LasSectionHandlingAction::OutOfOrderSectionAccepted,
            });
        }
        self.highest_pre_data_rank = Some(
            self.highest_pre_data_rank
                .map_or(rank, |held| held.max(rank)),
        );
        Ok(section)
    }
}

/// Priority-ordered mnemonic aliases per target curve, mirroring the alias tables commercial suites/IP
/// ship (e.g. IP's CurveAlias.txt). Among the aliases present in a file, the one with the
/// most populated (non-null) samples wins; priority order only breaks ties. So a raw GR is
/// preferred over a normalized GRN when both are populated, but an all-null placeholder
/// (e.g. an empty simulated NPHIED) is skipped in favour of its populated sibling NPHI_LS.
// Only the LAS 2.0 index mnemonics DEPT/DEPTH. TDEP (Schlumberger) / MD indexes are handled
// by the column-0 fallback in parse_las_2 / parse_las_2_all, NOT listed here: the LAS index
// is always the first column, and matching TDEP/MD by name would let an auxiliary MD or TDEP
// *track* sitting in a later column steal the depth role from the true first-column index. So
// depth resolves to the first DEPT/DEPTH curve, else column 0 — never an all-NaN depth that
// would trip the standard_curves (well_id, depth) PK.
// Source: `docs/PRD_v2/21_data-io.md` §5.3, LAS-path aliases `DEPT`, `DEPTH`.
const DEPTH_ALIASES: [&str; 2] = ["DEPT", "DEPTH"];
const GR_ALIASES: [&str; 3] = ["GR", "GRN", "SGR"];
const RES_ALIASES: [&str; 8] = ["RES_DEEP", "RESD", "RT", "RES", "DRES", "ILD", "LLD", "AT90"];
// Thermal (CNL-family) names lead so they win ties over epithermal/legacy tools;
// APS (APLC/FPLC) and sidewall (SNP) deliveries previously matched nothing and left
// the standard NPHI column all-NaN even though the curve was imported.
const NPHI_ALIASES: [&str; 11] =
    ["NPHI", "TNPH", "NPHIED", "NPHI_LS", "NPOR", "APLC", "HNPO", "NEUT", "FSTP", "FPLC", "SNP"];
const RHOB_ALIASES: [&str; 3] = ["RHOB", "RHOZ", "RHOBED"];
const DT_ALIASES: [&str; 5] = ["DT", "DTC", "DTCO", "AC", "DT24"];
const SP_ALIASES: [&str; 3] = ["SP", "SPC", "SPR"];

fn resolve_curve_index(curve_names: &[String], aliases: &[&str]) -> Option<usize> {
    aliases
        .iter()
        .find_map(|alias| curve_names.iter().position(|name| header_matches(name, alias)))
}

/// Resolve an index under the chapter's precedence rule. `classes` is a format-owned
/// per-column declaration such as Geolog flat ASCII's `REFERENCE | LOG`; `positional`
/// is used only by formats such as LAS whose specification guarantees the index slot.
pub fn resolve_index_column(
    headers: &[String],
    classes: Option<&[String]>,
    aliases: &[&str],
    positional: Option<usize>,
    designated: Option<usize>,
) -> Result<IndexResolution, String> {
    if let Some(classes) = classes {
        if classes.len() != headers.len() {
            return Err(format!(
                "structural index declaration has {} class entries for {} columns",
                classes.len(),
                headers.len()
            ));
        }
        let declared: Vec<usize> = classes
            .iter()
            .enumerate()
            .filter_map(|(index, class)| class.trim().eq_ignore_ascii_case("REFERENCE").then_some(index))
            .collect();
        match declared.as_slice() {
            [column] => {
                return Ok(IndexResolution {
                    column: *column,
                    mnemonic: headers[*column].clone(),
                    mechanism: IndexResolutionMechanism::StructuralDeclaration,
                })
            }
            [] => {}
            _ => return Err("structural declaration identifies more than one REFERENCE column".into()),
        }
    }
    // SB-DIO-010: the file's OWN declaration beats a positional assumption. A mnemonic the file
    // wrote is evidence; a column number the caller guessed is not. This check used to sit BELOW
    // the positional one, which made it unreachable for every production caller - all three pass
    // `positional: Some(0)` intending a FALLBACK - so a LAS declaring `DEPT` in column 1 had its
    // GR values read as depths. That shifts every curve against depth, and it still plots.
    if let Some(column) = resolve_curve_index(headers, aliases) {
        return Ok(IndexResolution {
            column,
            mnemonic: headers[column].clone(),
            mechanism: IndexResolutionMechanism::NameAlias,
        });
    }
    // Positional is the fallback it was always passed as: used only when no column names itself.
    if let Some(column) = positional {
        let mnemonic = headers
            .get(column)
            .ok_or_else(|| format!("positional index column {column} is outside the {} declared columns", headers.len()))?;
        return Ok(IndexResolution {
            column,
            mnemonic: mnemonic.clone(),
            mechanism: IndexResolutionMechanism::PositionalGuarantee,
        });
    }
    if let Some(column) = designated {
        let mnemonic = headers
            .get(column)
            .ok_or_else(|| format!("designated index column {column} is outside the {} declared columns", headers.len()))?;
        return Ok(IndexResolution {
            column,
            mnemonic: mnemonic.clone(),
            mechanism: IndexResolutionMechanism::UserDesignation,
        });
    }
    Err("no structural declaration or index name resolved; user designation is required".into())
}

/// Streams a LAS log array line-by-line (never loads the whole file into RAM), reading the
/// `~C` (Curve) block and `~A` (ASCII) rows. LAS 3.0 is identified, while associated sections
/// that this release cannot consume are returned by name.
pub fn parse_las_2<P: AsRef<Path>>(path: P) -> ParseResult<CurveColumns> {
    parse_las_2_with_channel_nulls(path, &ChannelNullValues::new())
}

pub fn parse_las_2_with_channel_nulls<P: AsRef<Path>>(
    path: P,
    channel_nulls: &ChannelNullValues,
) -> ParseResult<CurveColumns> {
    parse_las_2_with_null_rules(path, channel_nulls, &[])
}

pub fn parse_las_2_with_null_rules<P: AsRef<Path>>(
    path: P,
    channel_nulls: &ChannelNullValues,
    null_rules: &[NullExceptionRule],
) -> ParseResult<CurveColumns> {
    parse_las_2_with_unit_designation(path, channel_nulls, null_rules, None)
}

fn parse_well_name_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let upper = trimmed.to_uppercase();
    let well_line = upper.starts_with("WELL")
        && matches!(upper.as_bytes().get(4), None | Some(b'.') | Some(b' ') | Some(b'\t'));
    if !well_line {
        return None;
    }
    let value_end = trimmed.rfind(':').unwrap_or(trimmed.len());
    if value_end <= 4 {
        return None;
    }
    // "WELL .        MULTI WORD IDENTITY   : WELL" — the value is everything after
    // the mnemonic(+unit) and before an optional description, so multi-word identities survive.
    let after = trimmed[4..value_end].trim_start();
    let after = after.strip_prefix('.').unwrap_or(after);
    let value = match after.find(char::is_whitespace) {
        Some(i) => after[i..].trim(),
        None => after.trim(),
    };
    (!value.is_empty()).then(|| value.to_string())
}

pub fn parse_las_2_with_unit_designation<P: AsRef<Path>>(
    path: P,
    channel_nulls: &ChannelNullValues,
    null_rules: &[NullExceptionRule],
    ms_per_ft_meaning: Option<crate::curves::MsPerFtMeaning>,
) -> ParseResult<CurveColumns> {
    parse_las_2_import(path, channel_nulls, null_rules, ms_per_ft_meaning, false)
}

/// The primary import parse. `convert_undeclared_sentinels` carries the USER'S confirmed
/// decision from the SB-CLY-034 (DEC-037) blocking question - the parser itself only
/// detects; with the flag false every sentinel-shaped value is preserved and reported.
///
/// AUDIT-2026-08-20 finding 56: every public path parser names its refusal. A 40-file directory
/// import used to yield 40 identical anonymous messages, so a user could see WHAT was wrong and
/// had no way to know WHICH file said it. `ParseError::named` is idempotent, so the delegation
/// chain above can name freely - an already-named error keeps its first attribution.
pub fn parse_las_2_import<P: AsRef<Path>>(
    path: P,
    channel_nulls: &ChannelNullValues,
    null_rules: &[NullExceptionRule],
    ms_per_ft_meaning: Option<crate::curves::MsPerFtMeaning>,
    convert_undeclared_sentinels: bool,
) -> ParseResult<CurveColumns> {
    let path = path.as_ref();
    parse_las_2_import_unnamed(
        path,
        channel_nulls,
        null_rules,
        ms_per_ft_meaning,
        convert_undeclared_sentinels,
    )
    .map_err(|error| error.named(path))
}

fn parse_las_2_import_unnamed<P: AsRef<Path>>(
    path: P,
    channel_nulls: &ChannelNullValues,
    null_rules: &[NullExceptionRule],
    ms_per_ft_meaning: Option<crate::curves::MsPerFtMeaning>,
    convert_undeclared_sentinels: bool,
) -> ParseResult<CurveColumns> {
    let source = path.as_ref().display().to_string();
    let decoded = read_text_file_with_encoding(path.as_ref())?;
    let text = decoded.text;

    let mut section = LasSection::Header;
    let mut curve_names: Vec<String> = Vec::new();
    let mut curve_units: Vec<Option<String>> = Vec::new();
    let mut cols = CurveColumns::default();
    cols.text_encoding = decoded.encoding;
    cols.section_policy = LAS_SECTION_POLICY_ID.to_string();

    // Index lookup into curve_names for the columns we care about, resolved once the
    // ~C block is fully parsed and the first ~A line arrives. For the six standard curves
    // we keep *all* matching-alias columns as candidates and buffer each; the populated one
    // is chosen at the end (some deliveries carry an all-null placeholder — e.g. an empty
    // simulated NPHIED — ahead of the column that actually holds the data, NPHI_LS).
    let mut idx_depth: Option<usize> = None;
    // Per standard curve: the candidate column indices (alias-priority order) and a parallel
    // buffer of their sampled values.
    let mut cand: [Vec<usize>; 6] = Default::default();
    // Every source column is retained once. Standard aliases below select from these same
    // buffers, so the normal import path can feed both stores without reopening the LAS.
    let mut all_curve_buf: Vec<Vec<f32>> = Vec::new();
    let mut indices_resolved = false;

    // Some LAS exports (especially ones with many curves) wrap each logical depth row
    // across multiple physical lines rather than one line per row. Accumulate tokens and
    // drain a full row's worth at a time instead of assuming line == row.
    let mut token_buffer: Vec<&str> = Vec::new();
    let mut buffer_start_line: Option<usize> = None;
    let mut declared_null: Option<f32> = None;
    let mut declared_step: Option<String> = None;
    let mut wrapped = false;
    let mut resolved_channel_nulls = channel_nulls.clone();
    let mut las_version: Option<String> = None;
    let mut encountered_unread_sections = Vec::new();
    let mut section_scan = LasSectionScan::default();
    let mut previous_source_depth: Option<ExactDecimal> = None;
    let mut source_depth_rows = 0usize;
    let mut declared_step_mismatch_note = None;

    for (line_index, line) in text.lines().enumerate() {
        let line_number = line_index + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if trimmed.starts_with('~') {
            section = section_scan.enter(
                trimmed,
                line_number,
                &source,
                numeric_las_version_is_declared(las_version.as_deref()),
                &mut encountered_unread_sections,
            )?;
            continue;
        }

        match section {
            LasSection::Header => {
                continue;
            }
            LasSection::VersionBlock => {
                if let Some(version) = parse_las_version_line(trimmed) {
                    las_version = Some(version);
                }
                if let Some(value) = parse_wrap_line(trimmed) {
                    wrapped = value;
                }
                continue;
            }
            LasSection::WellBlock => {
                if let Some(header) = parse_las_well_header(line) {
                    cols.well_headers.push(header);
                }
                if cols.well_name.is_none() {
                    cols.well_name = parse_well_name_line(trimmed);
                }
                if let Some(n) = parse_null_line(trimmed) {
                    declared_null = Some(n);
                }
                if let Some(step) = parse_well_value_text(trimmed, "STEP") {
                    declared_step = Some(step);
                }
                continue;
            }
            LasSection::CurveBlock => {
                if trimmed.starts_with('#') {
                    continue;
                }
                // LAS curve line format: "MNEM .UNIT  VALUE : DESCRIPTION"
                if let Some(mnem) = trimmed.split('.').next() {
                    curve_names.push(mnem.trim().to_uppercase());
                    // Same extraction as parse_las_2_all, kept parallel to curve_names so
                    // the index column's unit can be read once the depth column resolves.
                    curve_units.push(parse_las_curve_unit(trimmed));
                }
            }
            LasSection::AsciiData => {
                if trimmed.starts_with('#') {
                    continue;
                }
                if !indices_resolved {
                    resolved_channel_nulls = merge_null_configuration(
                        channel_nulls,
                        &curve_names,
                        null_rules,
                    )
                    .map_err(|error| ParseError::Las(format!("{source}: {error}")))?;
                    // LAS declares its index structurally by position: column 0. A later MD or
                    // TDEP track is data, never a stronger claim than the format guarantee.
                    let resolution = resolve_index_column(
                        &curve_names,
                        None,
                        &DEPTH_ALIASES,
                        Some(0),
                        None,
                    )
                    .map_err(|error| ParseError::Las(format!("{source}: {error}")))?;
                    idx_depth = Some(resolution.column);
                    cols.index_resolution = Some(resolution);
                    cols.depth_unit = idx_depth.and_then(|i| curve_units.get(i).cloned().flatten());
                    let ambiguous: Vec<usize> = curve_units
                        .iter()
                        .enumerate()
                        .filter(|(index, unit)| {
                            Some(*index) != idx_depth && crate::curves::is_ms_per_ft(unit.as_deref())
                        })
                        .map(|(index, _)| index)
                        .collect();
                    if let Some(first) = ambiguous.first() {
                        let Some(meaning) = ms_per_ft_meaning else {
                            return Err(ParseError::Las(format!(
                                "{source}: curve {} declares {}; this can mean microseconds per foot or millisiemens per foot, so a per-file user designation is required before commit",
                                curve_names[*first],
                                curve_units[*first].as_deref().unwrap_or("MS/FT")
                            )));
                        };
                        cols.unit_designations.extend(ambiguous.iter().map(|index| {
                            crate::curves::ms_per_ft_designation(
                                &curve_names[*index],
                                curve_units[*index].as_deref().unwrap_or("MS/FT"),
                                meaning,
                            )
                        }));
                    }
                    let alias_sets =
                        [&GR_ALIASES[..], &RES_ALIASES, &NPHI_ALIASES, &RHOB_ALIASES, &DT_ALIASES, &SP_ALIASES];
                    for (k, aliases) in alias_sets.iter().enumerate() {
                        cand[k] = resolve_curve_candidates(&curve_names, aliases);
                        // Finding D-14 / SB-DIO-027: a density mnemonic carrying PPG must
                        // not populate the standard RHOB channel. The full-curve reader keeps
                        // it familyless and reports the rejected vendor entry for designation.
                        if k == 3 {
                            cand[k].retain(|index| {
                                crate::curves::family_for_import(
                                    &curve_names[*index],
                                    curve_units[*index].as_deref(),
                                )
                                .1
                                .is_none()
                            });
                        }
                        if k == 4
                            && ms_per_ft_meaning
                                == Some(crate::curves::MsPerFtMeaning::MillisiemensPerFoot)
                        {
                            cand[k].retain(|index| {
                                !crate::curves::is_ms_per_ft(curve_units[*index].as_deref())
                            });
                        }
                    }
                    all_curve_buf = vec![Vec::new(); curve_names.len()];
                    indices_resolved = true;
                }
                let expected_per_row = curve_names.len();
                if expected_per_row == 0 {
                    continue;
                }

                let tokens: Vec<&str> = trimmed.split_whitespace().collect();
                if !wrapped && tokens.len() != expected_per_row {
                    return Err(ParseError::Las(format!(
                        "{source}: line {line_number}: ASCII row has {} value(s), but ~C declares {expected_per_row} columns (truncated or corrupt LAS)",
                        tokens.len()
                    )));
                }
                if token_buffer.is_empty() && !tokens.is_empty() {
                    buffer_start_line = Some(line_number);
                }
                token_buffer.extend(tokens);

                while token_buffer.len() >= expected_per_row {
                    let source_tokens: Vec<&str> = token_buffer.drain(0..expected_per_row).collect();
                    let row: Vec<f32> = source_tokens
                        .iter()
                        .map(|tok| {
                            let value: f32 = tok.parse().map_err(|e| {
                                ParseError::Las(format!(
                                    "{source}: line {line_number}: bad numeric token '{tok}': {e}"
                                ))
                            })?;
                            // `f32::from_str` accepts infinities; every compute path treats only
                            // NaN as missing, so normalize non-finite cells at the intake boundary.
                            Ok(if value.is_finite() { value } else { f32::NAN })
                        })
                        .collect::<ParseResult<Vec<_>>>()?;
                    let get = |idx: Option<usize>| -> f32 {
                        idx.and_then(|i| row.get(i).copied())
                            .map(|v| {
                                let channel = idx.and_then(|i| curve_names.get(i)).map(String::as_str);
                                if is_null_value_for_channel(v, declared_null, channel, &resolved_channel_nulls) {
                                    f32::NAN
                                } else {
                                    v
                                }
                            })
                            .unwrap_or(f32::NAN)
                    };

                    cols.depth.push(get(idx_depth));
                    for column in 0..expected_per_row {
                        if Some(column) != idx_depth {
                            all_curve_buf[column].push(get(Some(column)));
                        }
                    }
                    source_depth_rows += 1;
                    if declared_step_mismatch_note.is_none() {
                        if let (Some(declared_raw), Some(depth_index)) =
                            (declared_step.as_deref(), idx_depth)
                        {
                            let current = cols
                                .depth
                                .last()
                                .copied()
                                .filter(|depth| depth.is_finite())
                                .and_then(|_| source_tokens.get(depth_index))
                                .and_then(|token| parse_exact_decimal(token));
                            if let (Some(declared), Some(current)) =
                                (parse_exact_decimal(declared_raw), current)
                            {
                                if let Some(previous) = previous_source_depth {
                                    if let Some(actual) = current.subtract(previous) {
                                        if actual != declared {
                                            declared_step_mismatch_note = Some(format!(
                                                "possibly re-gridded: declared STEP {declared_raw} disagrees with actual spacing {} between data rows {} and {}",
                                                actual.display(),
                                                source_depth_rows - 1,
                                                source_depth_rows
                                            ));
                                        }
                                    }
                                }
                                previous_source_depth = Some(current);
                            } else {
                                // A missing/unparseable index breaks adjacency. Never compare
                                // across that gap and invent a STEP mismatch from non-neighbours.
                                previous_source_depth = None;
                            }
                        }
                    }
                    if token_buffer.is_empty() {
                        buffer_start_line = None;
                    }
                }
            }
        }
    }

    // A short/truncated ~A row leaves tokens that never fill a complete column set; from
    // that point on every value is shifted a column left (GR lands in RES, etc.). Fail
    // loudly rather than silently mis-columning the rest of the file.
    if !token_buffer.is_empty() {
        return Err(ParseError::Las(format!(
            "{source}: line {}: ASCII data ended with {} leftover token(s) not forming a full {}-column row (truncated or corrupt LAS?)",
            buffer_start_line.unwrap_or(0),
            token_buffer.len(),
            curve_names.len()
        )));
    }

    // SB-CLY-034 (DEC-037): detect undeclared vendor bad-hole sentinels BEFORE the standard
    // columns are selected, so a confirmed conversion reaches every view of the data. An
    // explicit NoNull channel is never a candidate - its sentinel-shaped values are
    // measurements by declaration (SB-DIO-003/005) - and a declared ~W NULL or per-channel
    // value list equal to -999 was already screened above, so any surviving match is
    // undeclared by construction. Cells convert ONLY when the caller carries the user's
    // explicit decision; the detector itself never decides.
    for index in 0..curve_names.len() {
        if Some(index) == idx_depth
            || channel_is_no_null(&curve_names[index], &resolved_channel_nulls)
        {
            continue;
        }
        let matching = all_curve_buf[index]
            .iter()
            .filter(|value| matches_null(**value, VENDOR_BADHOLE_SENTINEL))
            .count();
        if matching > 0 {
            cols.undeclared_sentinel_candidates
                .push((curve_names[index].clone(), matching));
            if convert_undeclared_sentinels {
                for value in all_curve_buf[index].iter_mut() {
                    if matches_null(*value, VENDOR_BADHOLE_SENTINEL) {
                        *value = f32::NAN;
                    }
                }
            }
        }
    }

    // Choose, per standard curve, the candidate column with the most finite samples (ties
    // broken by alias priority, since we scan in priority order and only replace on strictly
    // greater coverage). This skips all-null placeholder columns in favour of a populated one.
    let n = cols.depth.len();
    let pick = |target: &str, indices: &[usize]| -> (Vec<f32>, Option<AliasDecision>, Option<String>) {
        let mut best: Option<usize> = None;
        let mut best_finite: i64 = -1;
        let mut coverages = Vec::with_capacity(indices.len());
        for (slot, index) in indices.iter().enumerate() {
            let c = &all_curve_buf[*index];
            let finite = c.iter().filter(|v| !v.is_nan()).count() as i64;
            if finite > best_finite {
                best_finite = finite;
                best = Some(slot);
            }
            coverages.push(finite as usize);
        }
        let values = best
            .map(|slot| all_curve_buf[indices[slot]].clone())
            .unwrap_or_else(|| vec![f32::NAN; n]);
        let chosen_slot = best;
        let chosen_mnemonic = chosen_slot.map(|slot| curve_names[indices[slot]].clone());
        let renamed = chosen_slot.is_some_and(|slot| !curve_names[indices[slot]].eq_ignore_ascii_case(target));
        let decision = (indices.len() > 1 || renamed).then(|| {
            let chosen_slot = chosen_slot.expect("a reported alias decision always chooses one");
            let candidates = indices
                .iter()
                .enumerate()
                .map(|(slot, index)| AliasCandidateCoverage {
                    mnemonic: curve_names[*index].clone(),
                    finite_samples: coverages[slot],
                    chosen: slot == chosen_slot,
                })
                .collect();
            AliasDecision {
                target: target.to_string(),
                chosen: curve_names[indices[chosen_slot]].clone(),
                candidates,
                table_entry: renamed.then(|| {
                    format!(
                        "{}_ALIASES: {} -> {}",
                        target,
                        curve_names[indices[chosen_slot]],
                        target
                    )
                }),
            }
        });
        (values, decision, chosen_mnemonic)
    };
    let targets = ["GR", "RES_DEEP", "NPHI", "RHOB", "DT", "SP"];
    let mut picked = Vec::with_capacity(6);
    for k in 0..6 {
        let (values, decision, source) = pick(targets[k], &cand[k]);
        picked.push(values);
        cols.standard_sources[k] = source;
        if let Some(decision) = decision {
            cols.alias_decisions.push(decision);
        }
    }
    cols.gr = picked.remove(0);
    cols.res = picked.remove(0);
    cols.nphi = picked.remove(0);
    cols.rhob = picked.remove(0);
    cols.dt = picked.remove(0);
    cols.sp = picked.remove(0);
    cols.null_resolutions = resolved_null_modes(&curve_names, &resolved_channel_nulls);
    cols.declared_step = declared_step;
    cols.declared_step_mismatch_note = declared_step_mismatch_note;
    for index in 0..curve_names.len() {
        if Some(index) == idx_depth {
            continue;
        }
        cols.raw_curves.push(RawLasCurve {
            mnemonic: curve_names[index].clone(),
            unit: curve_units[index].clone(),
            values: std::mem::take(&mut all_curve_buf[index]),
        });
    }
    cols.unread_sections = if las_version_is_3(las_version.as_deref()) {
        encountered_unread_sections
    } else {
        Vec::new()
    };
    cols.section_handling = section_scan.handling;
    cols.las_version = las_version;

    Ok(cols)
}

/// Summary of what `sanitize_curve_columns` removed, so the importer can report it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DepthSanitizeReport {
    /// Rows dropped because the depth index was non-finite (unresolved/blank/NaN sentinel).
    pub nonfinite: usize,
    /// Rows dropped because their depth duplicated an earlier kept row.
    pub duplicate: usize,
}

impl DepthSanitizeReport {
    pub fn total(&self) -> usize {
        self.nonfinite + self.duplicate
    }
    pub fn is_clean(&self) -> bool {
        self.total() == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DuplicateDepthPolicy {
    KeepFirst,
    KeepLast,
    Mean,
    Refuse,
}

impl DuplicateDepthPolicy {
    pub fn label(self) -> &'static str {
        match self {
            Self::KeepFirst => "keep-first",
            Self::KeepLast => "keep-last",
            Self::Mean => "mean",
            Self::Refuse => "refuse",
        }
    }
}

fn finite_depth_key(depth: f32) -> Option<u32> {
    depth.is_finite().then_some(if depth == 0.0 { 0 } else { depth.to_bits() })
}

pub fn duplicate_depth_count(depth: &[f32]) -> usize {
    let mut seen = std::collections::HashSet::with_capacity(depth.len());
    depth
        .iter()
        .filter_map(|depth| finite_depth_key(*depth))
        .filter(|key| !seen.insert(*key))
        .count()
}

fn resolve_duplicate_rows(
    depth: &[f32],
    columns: &[&[f32]],
    policy: DuplicateDepthPolicy,
) -> (Vec<f32>, Vec<Vec<f32>>, usize) {
    let mut group_by_depth = std::collections::HashMap::<u32, usize>::new();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (row, value) in depth.iter().copied().enumerate() {
        let group = finite_depth_key(value).and_then(|key| group_by_depth.get(&key).copied());
        if let Some(group) = group {
            groups[group].push(row);
        } else {
            let group = groups.len();
            groups.push(vec![row]);
            if let Some(key) = finite_depth_key(value) {
                group_by_depth.insert(key, group);
            }
        }
    }
    let duplicates = groups.iter().map(|rows| rows.len().saturating_sub(1)).sum();
    let resolved_depth: Vec<f32> = groups.iter().map(|rows| depth[rows[0]]).collect();
    let resolved_columns = columns
        .iter()
        .map(|column| {
            groups
                .iter()
                .map(|rows| match policy {
                    DuplicateDepthPolicy::KeepFirst => column.get(rows[0]).copied().unwrap_or(f32::NAN),
                    DuplicateDepthPolicy::KeepLast => {
                        column.get(*rows.last().expect("every group has a row")).copied().unwrap_or(f32::NAN)
                    }
                    DuplicateDepthPolicy::Mean => {
                        let values: Vec<f32> = rows
                            .iter()
                            .filter_map(|row| column.get(*row).copied())
                            .filter(|value| value.is_finite())
                            .collect();
                        if values.is_empty() {
                            f32::NAN
                        } else {
                            values.iter().sum::<f32>() / values.len() as f32
                        }
                    }
                    DuplicateDepthPolicy::Refuse => unreachable!("refuse is handled before resolution"),
                })
                .collect()
        })
        .collect();
    (resolved_depth, resolved_columns, duplicates)
}

pub fn resolve_curve_column_duplicates(
    columns: &mut CurveColumns,
    policy: DuplicateDepthPolicy,
) -> usize {
    let mut companions: Vec<&[f32]> = vec![
        &columns.gr,
        &columns.res,
        &columns.nphi,
        &columns.rhob,
        &columns.dt,
        &columns.sp,
    ];
    companions.extend(
        columns
            .raw_curves
            .iter()
            .map(|curve| curve.values.as_slice()),
    );
    let (depth, mut resolved, duplicates) =
        resolve_duplicate_rows(&columns.depth, &companions, policy);
    columns.depth = depth;
    columns.gr = resolved.remove(0);
    columns.res = resolved.remove(0);
    columns.nphi = resolved.remove(0);
    columns.rhob = resolved.remove(0);
    columns.dt = resolved.remove(0);
    columns.sp = resolved.remove(0);
    for (curve, values) in columns.raw_curves.iter_mut().zip(resolved) {
        curve.values = values;
    }
    duplicates
}

pub fn resolve_las_frame_duplicates(frame: &mut LasFrame, policy: DuplicateDepthPolicy) -> usize {
    let companions: Vec<&[f32]> = frame.curves.iter().map(|curve| curve.values.as_slice()).collect();
    let (depth, resolved, duplicates) = resolve_duplicate_rows(&frame.depth, &companions, policy);
    frame.depth = depth;
    for (curve, values) in frame.curves.iter_mut().zip(resolved) {
        curve.values = values;
    }
    duplicates
}

/// Row indices to keep so a depth column can satisfy a `(…, depth)` PRIMARY KEY: drops
/// non-finite depths and depths duplicating an earlier kept row (first occurrence wins, file
/// order preserved). Shared by [`sanitize_curve_columns`] and [`sanitize_las_frame`] so the
/// standard-curves and generic-store import paths drop identical rows for the same file.
pub(crate) fn depth_keep_indices(depth: &[f32]) -> (Vec<usize>, DepthSanitizeReport) {
    let n = depth.len();
    let mut keep: Vec<usize> = Vec::with_capacity(n);
    let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::with_capacity(n);
    let mut report = DepthSanitizeReport::default();
    for (i, &d) in depth.iter().enumerate() {
        if !d.is_finite() {
            report.nonfinite += 1;
            continue;
        }
        // Normalize signed zero: +0.0 and -0.0 have distinct bit patterns but DuckDB's FLOAT
        // PK treats them equal, so a +0.0/-0.0 pair must dedup here too. NaN already excluded.
        let key = if d == 0.0 { 0u32 } else { d.to_bits() };
        if !seen.insert(key) {
            report.duplicate += 1;
            continue;
        }
        keep.push(i);
    }
    (keep, report)
}

/// Drops rows the `standard_curves` (well_id, depth) PRIMARY KEY cannot accept: a non-finite
/// depth (an unrecognized/blank index that resolved to NaN) or a depth that duplicates an
/// earlier row (a spliced/merged LAS with repeat sections). Without this, a single such file
/// aborts the whole import with a cryptic PK-constraint error and leaves an orphan well row.
/// The first occurrence of each finite depth is kept in file order; reads re-sort by depth
/// (`fetch_curve_frame … ORDER BY depth`), so storage order here is irrelevant. A clean
/// column is left untouched (no reallocation).
pub fn sanitize_curve_columns(cols: &mut CurveColumns) -> DepthSanitizeReport {
    let (keep, report) = depth_keep_indices(&cols.depth);
    if report.is_clean() {
        return report;
    }
    let take = |src: &[f32]| -> Vec<f32> { keep.iter().map(|&i| src[i]).collect() };
    cols.depth = take(&cols.depth);
    cols.gr = take(&cols.gr);
    cols.res = take(&cols.res);
    cols.nphi = take(&cols.nphi);
    cols.rhob = take(&cols.rhob);
    cols.dt = take(&cols.dt);
    cols.sp = take(&cols.sp);
    for curve in &mut cols.raw_curves {
        curve.values = take(&curve.values);
    }
    report
}

/// All curve-column indices whose mnemonic matches one of `aliases`, in alias-priority order.
fn resolve_curve_candidates(curve_names: &[String], aliases: &[&str]) -> Vec<usize> {
    aliases
        .iter()
        .filter_map(|alias| curve_names.iter().position(|n| n == alias))
        .collect()
}

/// One curve read verbatim from a LAS `~C` block plus its column of samples — the raw
/// material for the generic curve store (Phase 6). Unlike `CurveColumns` (fixed 6
/// mnemonics), this keeps **every** curve the file carries, at whatever mnemonic and unit
/// it was recorded under.
#[derive(Debug, Clone)]
pub struct RawLasCurve {
    pub mnemonic: String,
    pub unit: Option<String>,
    pub values: Vec<f32>,
}

/// A full LAS file decomposed into its depth column and every other curve, preserving
/// original mnemonics and units (Phase 6 generic import). Depth is separated out because
/// it's the shared index every other curve is sampled against.
#[derive(Debug, Clone, Default)]
pub struct LasFrame {
    /// Declared LAS version, e.g. `2.0` or `3.0`.
    pub las_version: Option<String>,
    /// Section headers present in a LAS 3.0 delivery that this release did not consume.
    pub unread_sections: Vec<String>,
    pub section_policy: String,
    pub section_handling: Vec<LasSectionHandling>,
    /// Every non-comment `~W` record, including unmapped mnemonics, in source order.
    pub well_headers: Vec<LasWellHeader>,
    // depth_mnemonic/depth_unit feed the Phase 6c TVD-scale + well-header UI (is the file's
    // index depth in metres or feet?); captured now with the rest of the frame.
    #[allow(dead_code)]
    pub depth_mnemonic: String,
    /// Read at ingest to reconcile the file's index against the project's depth unit
    /// (`units::resolve_index_unit`). Deliberately NOT `#[allow(dead_code)]` any more —
    /// it was silenced here for a whole release cycle, which is precisely what hid the
    /// fact that nothing ever consulted it.
    pub depth_unit: Option<String>,
    pub depth: Vec<f32>,
    pub curves: Vec<RawLasCurve>,
    pub index_resolution: Option<IndexResolution>,
}

/// Applies the same depth sanitation as [`sanitize_curve_columns`] to a full [`LasFrame`]:
/// drops rows with a non-finite or duplicate depth from `depth` and every curve's `values`
/// in lockstep, so the generic `curve_samples` (curve_id, depth) PK can't trip on the same
/// spliced/merged LAS the standard-curves path guards against. A clean frame is untouched.
pub fn sanitize_las_frame(frame: &mut LasFrame) -> DepthSanitizeReport {
    let (keep, report) = depth_keep_indices(&frame.depth);
    if report.is_clean() {
        return report;
    }
    let take = |src: &[f32]| -> Vec<f32> {
        keep.iter().map(|&i| src.get(i).copied().unwrap_or(f32::NAN)).collect()
    };
    frame.depth = take(&frame.depth);
    for c in &mut frame.curves {
        c.values = take(&c.values);
    }
    report
}

/// Parses a LAS log array keeping **all** curves (mnemonic + unit + values), streaming the
/// same way as `parse_las_2` but without collapsing to the fixed standard set. LAS's
/// positionally guaranteed first column becomes the shared index; every other column is
/// returned as its own `RawLasCurve`.
#[allow(dead_code)] // compatibility entry point for tests/callers with no channel override
pub fn parse_las_2_all<P: AsRef<Path>>(path: P) -> ParseResult<LasFrame> {
    parse_las_2_all_with_channel_nulls(path, &ChannelNullValues::new())
}

pub fn parse_las_2_all_with_channel_nulls<P: AsRef<Path>>(
    path: P,
    channel_nulls: &ChannelNullValues,
) -> ParseResult<LasFrame> {
    parse_las_2_all_with_null_rules(path, channel_nulls, &[])
}

/// AUDIT-2026-08-20 finding 56: every public path parser names its refusal. A 40-file directory
/// import used to yield 40 identical anonymous messages, so a user could see WHAT was wrong and
/// had no way to know WHICH file said it. `ParseError::named` is idempotent, so the delegation
/// chain above can name freely - an already-named error keeps its first attribution.
pub fn parse_las_2_all_with_null_rules<P: AsRef<Path>>(
    path: P,
    channel_nulls: &ChannelNullValues,
    null_rules: &[NullExceptionRule],
) -> ParseResult<LasFrame> {
    let path = path.as_ref();
    parse_las_2_all_with_null_rules_unnamed(path, channel_nulls, null_rules)
        .map_err(|error| error.named(path))
}

fn parse_las_2_all_with_null_rules_unnamed<P: AsRef<Path>>(
    path: P,
    channel_nulls: &ChannelNullValues,
    null_rules: &[NullExceptionRule],
) -> ParseResult<LasFrame> {
    let source = path.as_ref().display().to_string();
    // SB-DIO-061 / DEC-052: the ONE size-scaling text reader streams — bounded chunks, no
    // ceiling, the same per-file encoding decision the whole-file decoder makes.
    let lines = stream_text_lines(path.as_ref())?;

    let mut section = LasSection::Header;
    let mut curve_names: Vec<String> = Vec::new();
    let mut curve_units: Vec<Option<String>> = Vec::new();
    // One value column per curve, filled in ~A order.
    let mut columns: Vec<Vec<f32>> = Vec::new();
    let mut idx_depth: Option<usize> = None;
    let mut index_resolution: Option<IndexResolution> = None;
    let mut indices_resolved = false;
    let mut token_buffer: Vec<f32> = Vec::new();
    let mut buffer_start_line: Option<usize> = None;
    let mut declared_null: Option<f32> = None;
    let mut wrapped = false;
    let mut resolved_channel_nulls = channel_nulls.clone();
    let mut las_version: Option<String> = None;
    let mut encountered_unread_sections = Vec::new();
    let mut section_scan = LasSectionScan::default();
    let mut well_headers = Vec::new();

    for (line_index, line) in lines.enumerate() {
        let line = line?;
        let line_number = line_index + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('~') {
            section = section_scan.enter(
                trimmed,
                line_number,
                &source,
                numeric_las_version_is_declared(las_version.as_deref()),
                &mut encountered_unread_sections,
            )?;
            continue;
        }

        match section {
            LasSection::Header => continue,
            LasSection::VersionBlock => {
                if let Some(version) = parse_las_version_line(trimmed) {
                    las_version = Some(version);
                }
                if let Some(value) = parse_wrap_line(trimmed) {
                    wrapped = value;
                }
                continue;
            }
            LasSection::WellBlock => {
                if let Some(header) = parse_las_well_header(&line) {
                    well_headers.push(header);
                }
                if let Some(n) = parse_null_line(trimmed) {
                    declared_null = Some(n);
                }
                continue;
            }
            LasSection::CurveBlock => {
                if trimmed.starts_with('#') {
                    continue;
                }
                // "MNEM .UNIT  VALUE : DESCRIPTION" — mnemonic before the first '.',
                // unit is the token immediately after it (may be empty).
                let mnem = trimmed.split('.').next().unwrap_or("").trim().to_uppercase();
                if mnem.is_empty() {
                    continue;
                }
                let unit = parse_las_curve_unit(trimmed);
                curve_names.push(mnem);
                curve_units.push(unit);
            }
            LasSection::AsciiData => {
                if trimmed.starts_with('#') {
                    continue;
                }
                if !indices_resolved {
                    resolved_channel_nulls = merge_null_configuration(
                        channel_nulls,
                        &curve_names,
                        null_rules,
                    )
                    .map_err(|error| ParseError::Las(format!("{source}: {error}")))?;
                    let resolution = resolve_index_column(
                        &curve_names,
                        None,
                        &DEPTH_ALIASES,
                        Some(0),
                        None,
                    )
                    .map_err(|error| ParseError::Las(format!("{source}: {error}")))?;
                    idx_depth = Some(resolution.column);
                    index_resolution = Some(resolution);
                    columns = vec![Vec::new(); curve_names.len()];
                    indices_resolved = true;
                }
                let expected_per_row = curve_names.len();
                if expected_per_row == 0 {
                    continue;
                }
                let tokens: Vec<&str> = trimmed.split_whitespace().collect();
                if !wrapped && tokens.len() != expected_per_row {
                    return Err(ParseError::Las(format!(
                        "{source}: line {line_number}: ASCII row has {} value(s), but ~C declares {expected_per_row} columns (truncated or corrupt LAS)",
                        tokens.len()
                    )));
                }
                if token_buffer.is_empty() && !tokens.is_empty() {
                    buffer_start_line = Some(line_number);
                }
                for tok in tokens {
                    let v: f32 =
                        tok.parse().map_err(|e| ParseError::Las(format!("{source}: line {line_number}: bad numeric token '{tok}': {e}")))?;
                    token_buffer.push(v);
                }
                while token_buffer.len() >= expected_per_row {
                    let row: Vec<f32> = token_buffer.drain(0..expected_per_row).collect();
                    for (i, raw) in row.iter().enumerate() {
                        let channel = curve_names.get(i).map(String::as_str);
                        let v = if is_null_value_for_channel(
                            *raw,
                            declared_null,
                            channel,
                            &resolved_channel_nulls,
                        ) {
                            f32::NAN
                        } else {
                            *raw
                        };
                        columns[i].push(v);
                    }
                    if token_buffer.is_empty() {
                        buffer_start_line = None;
                    }
                }
            }
        }
    }

    // A short/truncated ~A row leaves tokens that never fill a complete column set; from
    // that point on every value is shifted a column left. Fail loudly rather than silently
    // mis-columning the rest of the file.
    if !token_buffer.is_empty() {
        return Err(ParseError::Las(format!(
            "{source}: line {}: ASCII data ended with {} leftover token(s) not forming a full {}-column row (truncated or corrupt LAS?)",
            buffer_start_line.unwrap_or(0),
            token_buffer.len(),
            curve_names.len()
        )));
    }

    let depth_idx = idx_depth.unwrap_or(0);
    if curve_names.is_empty() || depth_idx >= curve_names.len() {
        return Err(ParseError::Las("LAS file has no curve columns".into()));
    }

    let mut frame = LasFrame {
        las_version: las_version.clone(),
        unread_sections: if las_version_is_3(las_version.as_deref()) {
            encountered_unread_sections
        } else {
            Vec::new()
        },
        section_policy: LAS_SECTION_POLICY_ID.to_string(),
        section_handling: section_scan.handling,
        well_headers,
        depth_mnemonic: curve_names[depth_idx].clone(),
        depth_unit: curve_units[depth_idx].clone(),
        depth: columns.get(depth_idx).cloned().unwrap_or_default(),
        curves: Vec::new(),
        index_resolution,
    };
    for i in 0..curve_names.len() {
        if i == depth_idx {
            continue;
        }
        frame.curves.push(RawLasCurve {
            mnemonic: curve_names[i].clone(),
            unit: curve_units[i].clone(),
            values: columns.get(i).cloned().unwrap_or_default(),
        });
    }
    Ok(frame)
}

/// Read-only preflight result for the LAS identity boundary. The filename is deliberately
/// represented as a proposal rather than being collapsed into the container-owned identity.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LasWellIdentityProbe {
    pub path: String,
    pub container_well_name: Option<String>,
    pub filename_proposal: Option<String>,
}

pub(crate) fn las_well_identity_from_container(
    path: &Path,
    container_well_name: Option<String>,
) -> LasWellIdentityProbe {
    let container_well_name = container_well_name
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let filename_proposal = if container_well_name.is_none() {
        path.file_stem()
            .map(|stem| stem.to_string_lossy().trim().to_string())
            .filter(|stem| !stem.is_empty())
    } else {
        None
    };
    LasWellIdentityProbe {
        path: path.display().to_string(),
        container_well_name,
        filename_proposal,
    }
}

/// Reads only the LAS well-information block through the mandatory byte-tolerant text reader.
/// A missing `WELL` mnemonic yields a filename proposal for explicit confirmation, never an
/// inferred identity.
pub fn probe_las_well_identity<P: AsRef<Path>>(path: P) -> ParseResult<LasWellIdentityProbe> {
    let path = path.as_ref();
    probe_las_well_identity_unnamed(path).map_err(|error| error.named(path))
}

fn probe_las_well_identity_unnamed<P: AsRef<Path>>(path: P) -> ParseResult<LasWellIdentityProbe> {
    let path = path.as_ref();
    let text = read_text_file(path)?;
    let mut in_well_block = false;
    let mut container_well_name = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('~') {
            in_well_block = las_section_header(trimmed)
                .and_then(classify_las_section)
                == Some(LasSection::WellBlock);
            continue;
        }
        if in_well_block {
            if let Some(value) = parse_well_name_line(trimmed) {
                container_well_name = Some(value);
                break;
            }
        }
    }

    Ok(las_well_identity_from_container(path, container_well_name))
}

/// Columnar core plug data ready for the DuckDB Appender. Missing/unparseable cells map
/// to `f32::NAN` (never `Option<f32>`, per this project's missing-value convention).
#[derive(Debug, Clone, Default)]
pub struct CoreColumns {
    pub depth: Vec<f32>,
    pub cpor: Vec<f32>,
    pub cperm: Vec<f32>,
    pub cgd: Vec<f32>,
    pub csw: Vec<f32>,
    pub index_resolution: Option<IndexResolution>,
    /// How each column's percent-versus-fraction scale was settled. Carried so the import can
    /// tell the user which columns the FILE declared and which SandiBumi had to guess — the
    /// guessed-fraction case is the one that can be silently wrong.
    pub cpor_scale: ScaleEvidence,
    pub csw_scale: ScaleEvidence,
}

impl Default for ScaleEvidence {
    fn default() -> Self {
        ScaleEvidence::Empty
    }
}

// Source: `docs/PRD_v2/21_data-io.md` §5.3, core-table path. Unlike LAS, a
// core table has no positional guarantee, and MD is unambiguous in this namespace.
const CORE_DEPTH_ALIASES: [&str; 3] = ["DEPTH", "DEPT", "MD"];
const CORE_CPOR_ALIASES: [&str; 7] = ["CPOR", "CORE_POR", "PHI_CORE", "CPHI", "POROSITY", "PORO", "POR"];
const CORE_CPERM_ALIASES: [&str; 8] = ["CPERM", "CORE_PERM", "KAIR", "KL", "KH", "PERMEABILITY", "PERM", "K"];
// GDEN: a real core-log delivery header (`GDEN_1`, resolved via the `_` boundary rule).
const CORE_CGD_ALIASES: [&str; 5] = ["CGD", "GRAIN_DENSITY", "GRAIN_DEN", "RHOG", "GDEN"];
const CORE_CSW_ALIASES: [&str; 3] = ["CSW", "CORE_SW", "SW"];

/// True when `header` is `alias` on its own or followed by a unit/qualifier
/// ("CPOR (%)", "KAIR MD") — but not when the alias is merely a prefix of a longer
/// word ("K" must not match "KB", "POR" must not match "POROSITY"'s tail).
fn header_matches(header: &str, alias: &str) -> bool {
    header == alias
        || (header.starts_with(alias)
            && header[alias.len()..].chars().next().is_some_and(|c| !c.is_ascii_alphanumeric()))
}

fn resolve_header_index(headers: &[String], aliases: &[&str]) -> Option<usize> {
    aliases
        .iter()
        .find_map(|alias| headers.iter().position(|h| header_matches(h, alias)))
}

/// What a porosity or saturation column DECLARES it is measured in.
///
/// Read from the units row or the column's own header — the same two places, in the same order,
/// that the depth column's unit has always been read from (`declared_unit` below). The percent
/// question was the one that never consulted them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FractionScale {
    /// The file says percent: `%`, `PCT`, `PERCENT`, or `p.u.` — porosity units, which ARE percent.
    Percent,
    /// The file says it is already a fraction: `v/v`, `frac`, `dec`.
    Fraction,
}

/// Reads a declared scale out of a header or units cell.
///
/// Deliberately NOT `unit_token_guess`: that splits on every non-alphanumeric character, so `%`
/// is consumed as a delimiter and `V/V` arrives as two `V`s. The character that matters most here
/// is the one that function cannot see.
pub(crate) fn fraction_scale_token(s: &str) -> Option<FractionScale> {
    let t = s.trim().to_ascii_uppercase();
    if t.contains('%') {
        return Some(FractionScale::Percent);
    }
    // Keep `/` and `.` so `V/V` and `P.U.` survive tokenisation.
    for tok in t.split(|c: char| !(c.is_ascii_alphanumeric() || c == '/' || c == '.')) {
        match tok.trim_matches('.') {
            "PCT" | "PERCENT" | "PU" | "P.U" => return Some(FractionScale::Percent),
            "V/V" | "VV" | "FRAC" | "FRACTION" | "DEC" | "DECIMAL" => {
                return Some(FractionScale::Fraction)
            }
            _ => {}
        }
    }
    None
}

/// How a column's scale was settled, so a caller can tell the user whether the file said it or
/// SandiBumi guessed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleEvidence {
    /// Nothing to convert — the column is empty.
    Empty,
    /// The file declared it, in the units row or the header.
    Declared(FractionScale),
    /// The file declared a FRACTION and its own values refute it — something exceeds 1.0, and
    /// porosity and saturation are bounded at 1.0 by definition. The declaration is not evidence
    /// here, it is an error in the file, so it is overruled and the column is read as percent.
    /// Always worth saying out loud: it often means the wrong column was mapped.
    DeclarationContradicted,
    /// Nothing was declared and the median put it above the fraction range.
    GuessedPercent,
    /// Nothing was declared, but reading it as a fraction is IMPOSSIBLE — a value exceeded 1.0,
    /// and porosity and saturation are both bounded at 1.0 by definition.
    ImpossibleAsFraction,
    /// Nothing was declared and it was left as a fraction. **This is the reading that can be
    /// silently wrong**, and the only one a caller needs to pass on to the user.
    GuessedFraction,
}

/// Converts a porosity or saturation column to v/v, and says what it based that on.
///
/// **The declaration wins.** RCAL reports usually quote percent (22.5) while every curve in
/// SandiBumi is v/v, and the old rule was a median above 1.5 means percent. That inference is
/// sound; its CONVERSE was assumed and is false. Tight rock quoted in percent — `PORO (%)` with
/// values 0.8, 1.0, 1.2 — has a median of 1.0, so it was stored verbatim as 0.8, 1.0 and 1.2 v/v:
/// 80%, 100% and 120% porosity, a hundred times too high, and the first two even pass the later
/// `<= 1.0` validity gate. No downstream guard can reconstruct the lost factor of 100.
///
/// So the order is: what the file DECLARES, then what is definitionally possible, then the median.
/// The middle test invents nothing — porosity and saturation are bounded at 1.0 by their own
/// definitions, so a column carrying 1.2 cannot be a fraction whatever its median says. Where all
/// three are silent the old behaviour stands, and the caller is told it was a guess.
fn percent_to_fraction_declared(vals: &mut [f32], declared: Option<FractionScale>) -> ScaleEvidence {
    let mut finite: Vec<f32> = vals.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.is_empty() {
        return ScaleEvidence::Empty;
    }
    let divide = |vals: &mut [f32]| {
        for v in vals.iter_mut() {
            *v /= 100.0;
        }
    };
    finite.sort_by(|a, b| a.partial_cmp(b).unwrap());
    // The definitional bound outranks EVERYTHING, the declaration included. Porosity and
    // saturation are both bounded at 1.0 by their own definitions, so a column carrying 22 is not
    // a fraction however loudly the units row says `V/V` — and real deliveries do say exactly
    // that. A declaration that its own numbers refute is not evidence, it is a mistake in the
    // file, and honouring it would store 2200% porosity: worse than the guess it replaced.
    let impossible_as_fraction = finite[finite.len() - 1] > 1.0;
    if let Some(scale) = declared {
        if scale == FractionScale::Percent {
            divide(vals);
            return ScaleEvidence::Declared(scale);
        }
        if impossible_as_fraction {
            divide(vals);
            return ScaleEvidence::DeclarationContradicted;
        }
        return ScaleEvidence::Declared(scale);
    }
    if finite[finite.len() / 2] > 1.5 {
        divide(vals);
        return ScaleEvidence::GuessedPercent;
    }
    if impossible_as_fraction {
        divide(vals);
        return ScaleEvidence::ImpossibleAsFraction;
    }
    ScaleEvidence::GuessedFraction
}

/// What a SCAL delivery's own header says a column is in — units row first, then the column
/// header, the same two sources in the same order the core path and the depth unit already use.
///
/// AUDIT-2026-08-20 finding 47. The three SCAL parsers ran the magnitude heuristic ALONE, on the
/// stated grounds that they had no header context. They all do: every one of them resolves its
/// columns by header alias, so a delivery writing `SW (%)` or `PORO, %` was declaring the scale
/// one field away from the code deciding it by median. The heuristic's converse is false — tight
/// rock quoted in percent has a small median — so a Pc plug set reading 0.5, 0.8, 1.0 %PV stayed
/// verbatim and every Sw in the file became a hundred times what the lab measured, which no
/// downstream guard can reconstruct.
///
/// `None` is still a legitimate answer where a format genuinely states nothing, but it is now
/// something a call site SAYS rather than something it gets by calling the shorter function.
fn declared_scale(units_cell: Option<&str>, header: Option<&str>) -> Option<FractionScale> {
    units_cell.and_then(fraction_scale_token).or_else(|| header.and_then(fraction_scale_token))
}

/// Parses a routine-core-analysis CSV (arbitrary column order, alias-resolved headers —
/// same convention as the LAS mnemonic aliases above) into columnar arrays. Depths that
/// don't line up with the log's standard depth grid are expected and fine: core data is
/// stored and fetched independently, not aligned onto `standard_curves`.
pub fn parse_core_csv<P: AsRef<Path>>(path: P) -> ParseResult<CoreColumns> {
    parse_core_csv_with_depth_column(path, None)
}

pub fn parse_core_csv_with_depth_column<P: AsRef<Path>>(path: P, designated_depth_column: Option<usize>) -> ParseResult<CoreColumns> {
    let path = path.as_ref();
    parse_core_csv_with_depth_column_unnamed(path, designated_depth_column).map_err(|error| error.named(path))
}

fn parse_core_csv_with_depth_column_unnamed<P: AsRef<Path>>(
    path: P,
    designated_depth_column: Option<usize>,
) -> ParseResult<CoreColumns> {
    let text = read_text_file(path)?;
    let mut rdr = csv::ReaderBuilder::new().has_headers(true).from_reader(text.as_bytes());

    let headers: Vec<String> =
        rdr.headers()?.iter().map(|h| h.trim().to_uppercase()).collect();
    let index_resolution = resolve_index_column(
        &headers,
        None,
        &CORE_DEPTH_ALIASES,
        None,
        designated_depth_column,
    )
    .map_err(|error| ParseError::Las(format!("core CSV: {error}")))?;
    let idx_depth = index_resolution.column;
    let idx_cpor = resolve_header_index(&headers, &CORE_CPOR_ALIASES);
    let idx_cperm = resolve_header_index(&headers, &CORE_CPERM_ALIASES);
    let idx_cgd = resolve_header_index(&headers, &CORE_CGD_ALIASES);
    let idx_csw = resolve_header_index(&headers, &CORE_CSW_ALIASES);

    let mut cols = CoreColumns::default();
    cols.index_resolution = Some(index_resolution);
    // A units row is dropped below as a row whose depth will not parse. Its CELLS are read first:
    // that row is where a delivery states `%` or `v/v`, and dropping it unread is what left the
    // percent question to a guess. Same two sources, same order, as the depth unit above.
    let mut units_row: Option<Vec<String>> = None;
    for result in rdr.records() {
        let record = result?;
        let get = |idx: Option<usize>| -> f32 {
            idx.and_then(|i| record.get(i))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(f32::NAN)
        };
        let depth = get(Some(idx_depth));
        if depth.is_nan() {
            if units_row.is_none() && cols.depth.is_empty() {
                let row: Vec<String> = record.iter().map(|c| c.to_string()).collect();
                if is_units_row(&row, idx_depth) {
                    units_row = Some(row);
                }
            }
            continue; // a row with no depth can't be stored (PRIMARY KEY includes depth)
        }
        cols.depth.push(depth);
        cols.cpor.push(get(idx_cpor));
        cols.cperm.push(get(idx_cperm));
        cols.cgd.push(get(idx_cgd));
        cols.csw.push(get(idx_csw));
    }
    let declared = |idx: Option<usize>| -> Option<FractionScale> {
        let i = idx?;
        units_row
            .as_ref()
            .and_then(|r| r.get(i))
            .and_then(|c| fraction_scale_token(c))
            .or_else(|| headers.get(i).and_then(|h| fraction_scale_token(h)))
    };
    cols.cpor_scale = percent_to_fraction_declared(&mut cols.cpor, declared(idx_cpor));
    cols.csw_scale = percent_to_fraction_declared(&mut cols.csw, declared(idx_csw));
    // Dedup duplicate depths (first occurrence wins, file order kept) so a repeated plug depth
    // can't abort the whole well's core import on the core_data (well_id, depth) PK — mirrors the
    // LAS sanitize path. (NaN depths were already skipped above.)
    let (keep, report) = depth_keep_indices(&cols.depth);
    if !report.is_clean() {
        let take = |src: &[f32]| -> Vec<f32> { keep.iter().map(|&i| src[i]).collect() };
        cols.depth = take(&cols.depth);
        cols.cpor = take(&cols.cpor);
        cols.cperm = take(&cols.cperm);
        cols.cgd = take(&cols.cgd);
        cols.csw = take(&cols.csw);
    }
    Ok(cols)
}

/// One row of a SCAL capillary-pressure delivery: a Pc/Sw point with its plug's
/// perm/poro repeated per row (the usual flat lab-report export shape).
#[derive(Debug, Clone)]
pub struct ScalPcRecord {
    pub sample_no: Option<i32>,
    pub depth: Option<f32>,
    pub perm: f32,
    pub poro: f32,
    pub pc: f32,
    pub sw: f32,
}

const SCAL_SAMPLE_ALIASES: [&str; 4] = ["SAMPLE", "SAMPLE_NO", "PLUG", "NO"];
const SCAL_PC_ALIASES: [&str; 4] = ["PC", "PCAP", "CAP_PRESSURE", "PRESSURE"];
const SCAL_SW_ALIASES: [&str; 4] = ["SW", "SAT", "WATER_SATURATION", "SWI"];

/// Parses a SCAL Pc CSV (alias-resolved headers like the core CSV parser): needs PC and
/// SW columns; SAMPLE/DEPTH/PERM/PORO are optional per-plug context. Sw in percent is
/// detected and divided down; porosity likewise.
pub fn parse_scal_csv<P: AsRef<Path>>(path: P) -> ParseResult<Vec<ScalPcRecord>> {
    let path = path.as_ref();
    parse_scal_csv_unnamed(path).map_err(|error| error.named(path))
}

fn parse_scal_csv_unnamed<P: AsRef<Path>>(path: P) -> ParseResult<Vec<ScalPcRecord>> {
    let delim = scal_delimiter(&path)?;
    let text = read_text_file(&path)?;
    let mut rdr =
        csv::ReaderBuilder::new().delimiter(delim).has_headers(true).from_reader(text.as_bytes());

    let headers: Vec<String> = rdr.headers()?.iter().map(|h| h.trim().to_uppercase()).collect();
    let idx_pc = resolve_header_index(&headers, &SCAL_PC_ALIASES)
        .ok_or_else(|| ParseError::Las("SCAL CSV has no recognizable PC column".into()))?;
    let idx_sw = resolve_header_index(&headers, &SCAL_SW_ALIASES)
        .ok_or_else(|| ParseError::Las("SCAL CSV has no recognizable SW column".into()))?;
    let idx_sample = resolve_header_index(&headers, &SCAL_SAMPLE_ALIASES);
    let idx_depth = resolve_header_index(&headers, &CORE_DEPTH_ALIASES);
    let idx_perm = resolve_header_index(&headers, &CORE_CPERM_ALIASES);
    let idx_poro = resolve_header_index(&headers, &CORE_CPOR_ALIASES);

    let mut out = Vec::new();
    // Merged-cell lab exports write the plug context (sample/depth/perm/poro) only on
    // each plug's FIRST row; forward-fill blanks from the previous row when the file has
    // a SAMPLE column at all. A row naming a DIFFERENT sample starts a new plug and
    // inherits nothing.
    let mut last: Option<(Option<i32>, Option<f32>, f32, f32)> = None;
    // A units row under the header is a DECLARATION (finding 47). It is skipped as data either
    // way — its Pc cell will not parse — so it has to be caught on the way past or it is lost.
    let mut units_row: Option<Vec<String>> = None;
    for result in rdr.records() {
        let record = result?;
        let get = |idx: Option<usize>| -> f32 {
            idx.and_then(|i| record.get(i)).and_then(parse_f32_cell).unwrap_or(f32::NAN)
        };
        let pc = get(Some(idx_pc));
        let sw = get(Some(idx_sw));
        if pc.is_nan() || sw.is_nan() {
            if units_row.is_none() && out.is_empty() {
                let row: Vec<String> = record.iter().map(|c| c.to_string()).collect();
                if is_units_row(&row, idx_pc) {
                    units_row = Some(row);
                }
            }
            continue;
        }
        let mut sample_no = idx_sample.and_then(|i| record.get(i)).and_then(parse_sample_no);
        let mut depth = {
            let d = get(idx_depth);
            if d.is_nan() { None } else { Some(d) }
        };
        let mut perm = get(idx_perm);
        let mut poro = get(idx_poro);
        if idx_sample.is_some() {
            if let Some((ls, ld, lk, lp)) = last {
                if sample_no.is_none() || sample_no == ls {
                    if sample_no.is_none() {
                        sample_no = ls;
                    }
                    if depth.is_none() {
                        depth = ld;
                    }
                    if perm.is_nan() {
                        perm = lk;
                    }
                    if poro.is_nan() {
                        poro = lp;
                    }
                }
            }
            last = Some((sample_no, depth, perm, poro));
        }
        out.push(ScalPcRecord { sample_no, depth, perm, poro, pc, sw });
    }

    // What the FILE says, then the definitional bound, then the median — the core path's order
    // (finding 47). This format resolves both columns by header alias, so both declarations are
    // right there.
    let declared = |idx: Option<usize>| -> Option<FractionScale> {
        let i = idx?;
        declared_scale(
            units_row.as_ref().and_then(|r| r.get(i)).map(String::as_str),
            headers.get(i).map(String::as_str),
        )
    };
    let mut sws: Vec<f32> = out.iter().map(|r| r.sw).collect();
    percent_to_fraction_declared(&mut sws, declared(Some(idx_sw)));
    for (r, s) in out.iter_mut().zip(&sws) {
        r.sw = *s;
    }
    let mut poros: Vec<f32> = out.iter().map(|r| r.poro).collect();
    percent_to_fraction_declared(&mut poros, declared(idx_poro));
    for (r, p) in out.iter_mut().zip(&poros) {
        r.poro = *p;
    }
    Ok(out)
}

/// Sample/plug ids in SCAL deliveries are usually plain numbers ("4") but centrifuge
/// workbooks often letter them ("12A", "S-16A"): fall back to the first run of digits.
fn parse_sample_no(s: &str) -> Option<i32> {
    let t = s.trim();
    if let Ok(n) = t.parse::<i32>() {
        return Some(n);
    }
    let start = t.find(|c: char| c.is_ascii_digit())?;
    let digits: String = t[start..].chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<i32>().ok()
}

/// Parses a numeric cell tolerantly: plain f32 first, then the Excel regional shapes lab
/// exports actually contain — thousands separators ("1,250", "2,695.3": every comma group
/// is exactly 3 digits) and a lone decimal comma ("98,5" → 98.5, only in ';'-delimited or
/// quoted cells). Anything ambiguous stays unparsed (None) rather than guessed.
fn parse_f32_cell(s: &str) -> Option<f32> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(v) = t.parse::<f32>() {
        return Some(v);
    }
    // Thousands groups: "1,250" / "2,695.3" — the last group may carry the decimal point.
    let groups: Vec<&str> = t.split(',').collect();
    if groups.len() >= 2
        && !groups[0].is_empty()
        && groups[1..].iter().enumerate().all(|(i, g)| {
            let last = i + 1 == groups.len() - 1;
            let int_part = if last { g.split('.').next().unwrap_or("") } else { g };
            int_part.len() == 3
                && int_part.chars().all(|c| c.is_ascii_digit())
                && (!last || g.chars().all(|c| c.is_ascii_digit() || c == '.'))
        })
    {
        if let Ok(v) = t.replace(',', "").parse::<f32>() {
            return Some(v);
        }
    }
    // Regional decimal comma: exactly one comma, no dot ("98,5", "2,1").
    if t.matches(',').count() == 1 && !t.contains('.') {
        if let Ok(v) = t.replace(',', ".").parse::<f32>() {
            return Some(v);
        }
    }
    None
}

/// Detects a SCAL file's delimiter: Excel under Indonesian/European regional settings
/// writes ';' as the list separator. Decided from the first non-empty line only, so
/// decimal commas inside data cells cannot outvote the real separator.
fn scal_delimiter<P: AsRef<Path>>(path: P) -> ParseResult<u8> {
    let text = read_text_file(&path)?;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let semis = line.matches(';').count();
        let commas = line.matches(',').count();
        return Ok(if semis > commas { b';' } else { b',' });
    }
    Ok(b',')
}

/// Parses a pressure-column header cell ("8", "45 psi", "1,000") to psi. Trailing unit
/// words and parens are stripped; a cell with no leading number ("Remarks") is not a
/// pressure column.
fn parse_pressure_header(s: &str) -> Option<f32> {
    let t = s
        .trim()
        .trim_end_matches(|c: char| c.is_ascii_alphabetic() || c.is_whitespace() || c == '(' || c == ')');
    parse_f32_cell(t).filter(|p| *p > 0.0)
}

/// How many usable cells a raw CSV row has (flexible readers keep trailing empties).
fn non_empty_cells(record: &csv::StringRecord) -> usize {
    record.iter().filter(|c| !c.trim().is_empty()).count()
}

/// Parses a porous-plate capillary-pressure table in the wide lab-report shape
/// (Corelab-style): free-form preamble lines (company/well/OB-stress), then a header row
/// with SAMPLE / DEPTH / PERM / PORO columns plus one column per pressure step whose
/// header IS the pressure in psi (1, 2, 4, 8, ... 150), then one row per plug whose cells
/// are brine saturation in %PV. Unpivots to the long Pc/Sw records `scal_pc` stores.
pub fn parse_scal_wide_csv<P: AsRef<Path>>(path: P) -> ParseResult<Vec<ScalPcRecord>> {
    let path = path.as_ref();
    parse_scal_wide_csv_unnamed(path).map_err(|error| error.named(path))
}

fn parse_scal_wide_csv_unnamed<P: AsRef<Path>>(path: P) -> ParseResult<Vec<ScalPcRecord>> {
    let delim = scal_delimiter(&path)?;
    let text = read_text_file(&path)?;
    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delim)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());

    // Locate the header row: the first row with a recognizable SAMPLE column AND at least
    // three numeric-headed pressure columns (a real porous-plate table has ~12; requiring 3
    // keeps preamble rows that merely contain a stray number from matching).
    let mut idx_sample = None;
    let mut idx_depth = None;
    let mut idx_perm = None;
    let mut idx_poro = None;
    let mut pressure_cols: Vec<(usize, f32)> = Vec::new(); // (column index, Pc psi)
    let mut poro_header: Option<String> = None;
    let mut out = Vec::new();
    let mut header_found = false;

    for result in rdr.records() {
        let record = result?;
        if !header_found {
            let headers: Vec<String> = record.iter().map(|h| h.trim().to_uppercase()).collect();
            let s = resolve_header_index(&headers, &SCAL_SAMPLE_ALIASES);
            if s.is_none() {
                continue;
            }
            let d = resolve_header_index(&headers, &CORE_DEPTH_ALIASES);
            let k = resolve_header_index(&headers, &CORE_CPERM_ALIASES);
            let p = resolve_header_index(&headers, &CORE_CPOR_ALIASES);
            let meta: Vec<usize> = [s, d, k, p].iter().flatten().copied().collect();
            let pcols: Vec<(usize, f32)> = headers
                .iter()
                .enumerate()
                .filter(|(i, _)| !meta.contains(i))
                .filter_map(|(i, h)| parse_pressure_header(h).map(|pc| (i, pc)))
                .collect();
            if pcols.len() < 3 {
                continue; // not the table header — keep scanning the preamble
            }
            (idx_sample, idx_depth, idx_perm, idx_poro) = (s, d, k, p);
            // The porosity column's own header, kept because it can say `PORO (%)` (finding 47).
            poro_header = p.and_then(|i| headers.get(i)).cloned();
            pressure_cols = pcols;
            header_found = true;
            continue;
        }

        // Data row: one plug.
        let get = |idx: Option<usize>| -> f32 {
            idx.and_then(|i| record.get(i)).and_then(parse_f32_cell).unwrap_or(f32::NAN)
        };
        let sample_no = idx_sample.and_then(|i| record.get(i)).and_then(parse_sample_no);
        let depth = {
            let d = get(idx_depth);
            if d.is_nan() { None } else { Some(d) }
        };
        // A real plug row always identifies itself (sample and/or depth). Rows that don't —
        // repeated per-page header rows (whose pressure headers ARE numbers and would
        // otherwise import as phantom Sw points), "Average"/stat footers, units rows —
        // are layout, not data.
        if sample_no.is_none() && depth.is_none() {
            continue;
        }
        let perm = get(idx_perm);
        let poro = get(idx_poro);
        for &(col, pc) in &pressure_cols {
            let sw = record.get(col).and_then(parse_f32_cell);
            if let Some(sw) = sw {
                out.push(ScalPcRecord { sample_no, depth, perm, poro, pc, sw });
            }
        }
    }

    if !header_found {
        return Err(ParseError::Las(
            "porous-plate CSV: no header row with a SAMPLE column and pressure (psi) columns".into(),
        ));
    }

    // %PV → v/v. The saturations sit UNDER the pressure columns in this wide format, so their
    // headers state a pressure and never a saturation scale — `None` here is the honest answer
    // and not the default that finding 47 is about. Porosity has a column of its own and a
    // header that can say `PORO (%)`, so it is read.
    let mut sws: Vec<f32> = out.iter().map(|r| r.sw).collect();
    percent_to_fraction_declared(&mut sws, None);
    for (r, s) in out.iter_mut().zip(&sws) {
        r.sw = *s;
    }
    let mut poros: Vec<f32> = out.iter().map(|r| r.poro).collect();
    percent_to_fraction_declared(
        &mut poros,
        declared_scale(None, poro_header.as_deref()),
    );
    for (r, p) in out.iter_mut().zip(&poros) {
        r.poro = *p;
    }
    Ok(out)
}

/// Parses a centrifuge capillary-pressure delivery: one or more per-plug blocks, each a
/// short key-value header (SAMPLE / DEPTH / PERM / PORO lines, one per row) followed by a
/// Pc/Sw table (extra columns like speed-RPM are ignored). A new SAMPLE line starts the
/// next plug — the shape of the digitized per-plug workbooks merged into one CSV; a file
/// holding a single plug (one block) is the same format.
pub fn parse_scal_centrifuge_csv<P: AsRef<Path>>(path: P) -> ParseResult<Vec<ScalPcRecord>> {
    let path = path.as_ref();
    parse_scal_centrifuge_csv_unnamed(path).map_err(|error| error.named(path))
}

fn parse_scal_centrifuge_csv_unnamed<P: AsRef<Path>>(path: P) -> ParseResult<Vec<ScalPcRecord>> {
    let delim = scal_delimiter(&path)?;
    let text = read_text_file(&path)?;
    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delim)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());

    let mut sample_no: Option<i32> = None;
    let mut depth: Option<f32> = None;
    let mut perm = f32::NAN;
    let mut poro = f32::NAN;
    let mut idx_pc: Option<usize> = None;
    let mut idx_sw: Option<usize> = None;
    let mut out: Vec<ScalPcRecord> = Vec::new();
    // What the file declares for each, gathered as the blocks go past (finding 47).
    let mut sw_scale: Option<FractionScale> = None;
    let mut poro_scale: Option<FractionScale> = None;

    for result in rdr.records() {
        let record = result?;
        let cells: Vec<String> = record.iter().map(|c| c.trim().to_uppercase()).collect();
        if non_empty_cells(&record) == 0 {
            continue;
        }

        // Key-value metadata line: exactly (key, value) — never a table row, which has
        // its Pc AND Sw cells (plus usually a speed column) populated.
        if non_empty_cells(&record) <= 2 && !cells.is_empty() {
            let key = &cells[0];
            let val_kv: Option<&str> = record.iter().skip(1).map(str::trim).find(|s| !s.is_empty());
            if SCAL_SAMPLE_ALIASES.iter().any(|a| header_matches(key, a)) {
                // New plug block: reset the per-plug metadata but CARRY OVER idx_pc/idx_sw —
                // hand-merged workbooks often paste the (Speed, Pc, Sw) table header only
                // above the first block; resetting it here would silently drop every
                // later plug's rows.
                sample_no = val_kv.and_then(parse_sample_no);
                depth = None;
                perm = f32::NAN;
                poro = f32::NAN;
                continue;
            }
            if CORE_DEPTH_ALIASES.iter().any(|a| header_matches(key, a)) {
                depth = val_kv.and_then(parse_f32_cell);
                continue;
            }
            if CORE_CPERM_ALIASES.iter().any(|a| header_matches(key, a)) {
                perm = val_kv.and_then(parse_f32_cell).unwrap_or(f32::NAN);
                continue;
            }
            if CORE_CPOR_ALIASES.iter().any(|a| header_matches(key, a)) {
                poro = val_kv.and_then(parse_f32_cell).unwrap_or(f32::NAN);
                // "POROSITY (%)" is the key naming the value — the declaration this format has.
                poro_scale = poro_scale.or_else(|| fraction_scale_token(key));
                continue;
            }
        }

        // Table header row (PC + SW columns present).
        let pc_col = resolve_header_index(&cells, &SCAL_PC_ALIASES);
        let sw_col = resolve_header_index(&cells, &SCAL_SW_ALIASES);
        if let (Some(p), Some(s)) = (pc_col, sw_col) {
            idx_pc = Some(p);
            idx_sw = Some(s);
            // Finding 47: the header cell that named this column can also say what it is in.
            // Kept from the FIRST block that declares one — a merged workbook often pastes the
            // header once, and a later block that omits it has not changed its mind.
            sw_scale = sw_scale.or_else(|| fraction_scale_token(&cells[s]));
            continue;
        }

        // Data row under the current block's table header.
        if let (Some(ip), Some(is)) = (idx_pc, idx_sw) {
            let num = |i: usize| -> f32 { record.get(i).and_then(parse_f32_cell).unwrap_or(f32::NAN) };
            let (pc, sw) = (num(ip), num(is));
            if !pc.is_nan() && !sw.is_nan() {
                out.push(ScalPcRecord { sample_no, depth, perm, poro, pc, sw });
            }
        }
    }

    if out.is_empty() {
        return Err(ParseError::Las(
            "centrifuge CSV: no Pc/Sw rows found (expected SAMPLE/DEPTH/PERM/PORO key-value lines then a PC/SW table per plug)".into(),
        ));
    }

    let mut sws: Vec<f32> = out.iter().map(|r| r.sw).collect();
    percent_to_fraction_declared(&mut sws, sw_scale);
    for (r, s) in out.iter_mut().zip(&sws) {
        r.sw = *s;
    }
    let mut poros: Vec<f32> = out.iter().map(|r| r.poro).collect();
    percent_to_fraction_declared(&mut poros, poro_scale);
    for (r, p) in out.iter_mut().zip(&poros) {
        r.poro = *p;
    }
    Ok(out)
}

/// Sniffs which SCAL Pc shape a file is, scanning the first rows for each format's
/// structural signature: a SAMPLE header row with ≥3 numeric pressure columns
/// (porous-plate wide), a header row with PC and SW columns (flat long table), or the
/// centrifuge block signature. A 2-cell `SAMPLE, <id>` line alone is NOT proof of the
/// block format — cover sheets write "No. of Samples,6" / "Sample Type,plug" too — so it
/// only ARMS a candidate; the centrifuge verdict needs corroboration: a following
/// DEPTH/PERM/PORO key-value line with a numeric value, or a PC/SW table header WITHOUT
/// per-row SAMPLE/DEPTH columns.
pub fn sniff_scal_format<P: AsRef<Path>>(path: P) -> ParseResult<&'static str> {
    let path = path.as_ref();
    sniff_scal_format_unnamed(path).map_err(|error| error.named(path))
}

fn sniff_scal_format_unnamed<P: AsRef<Path>>(path: P) -> ParseResult<&'static str> {
    let delim = scal_delimiter(&path)?;
    let text = read_text_file(&path)?;
    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delim)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());

    let mut armed = false; // saw a `SAMPLE, <id>` key-value line
    for (i, result) in rdr.records().enumerate() {
        if i >= 50 {
            break;
        }
        let record = result?;
        let cells: Vec<String> = record.iter().map(|c| c.trim().to_uppercase()).collect();
        if cells.is_empty() || non_empty_cells(&record) == 0 {
            continue;
        }

        // Exactly (key, value) rows — a lone "Sample preparation:" preamble cell must not match.
        if non_empty_cells(&record) == 2 && !cells[0].is_empty() {
            if SCAL_SAMPLE_ALIASES.iter().any(|a| header_matches(&cells[0], a)) {
                armed = true;
                continue;
            }
            // An armed SAMPLE line followed by a numeric DEPTH/PERM/PORO key-value line
            // is the per-plug block header — that combination doesn't occur in cover sheets.
            let is_meta_key = [&CORE_DEPTH_ALIASES[..], &CORE_CPERM_ALIASES[..], &CORE_CPOR_ALIASES[..]]
                .iter()
                .any(|al| al.iter().any(|a| header_matches(&cells[0], a)));
            let val_numeric =
                record.iter().skip(1).map(str::trim).find(|s| !s.is_empty()).and_then(parse_f32_cell);
            if armed && is_meta_key && val_numeric.is_some() {
                return Ok("centrifuge");
            }
        }

        if let Some(s) = resolve_header_index(&cells, &SCAL_SAMPLE_ALIASES) {
            let d = resolve_header_index(&cells, &CORE_DEPTH_ALIASES);
            let k = resolve_header_index(&cells, &CORE_CPERM_ALIASES);
            let p = resolve_header_index(&cells, &CORE_CPOR_ALIASES);
            let meta: Vec<usize> = [Some(s), d, k, p].iter().flatten().copied().collect();
            let n_pressure = cells
                .iter()
                .enumerate()
                .filter(|(i, _)| !meta.contains(i))
                .filter(|(_, h)| parse_pressure_header(h).is_some())
                .count();
            if n_pressure >= 3 {
                return Ok("porous_plate");
            }
        }
        if resolve_header_index(&cells, &SCAL_PC_ALIASES).is_some()
            && resolve_header_index(&cells, &SCAL_SW_ALIASES).is_some()
        {
            // A PC/SW header carrying per-row SAMPLE or DEPTH columns is a flat long
            // table even after a sample-ish cover line; a bare (Speed,)PC,SW header
            // inside an armed block is the centrifuge table.
            let flat = resolve_header_index(&cells, &SCAL_SAMPLE_ALIASES).is_some()
                || resolve_header_index(&cells, &CORE_DEPTH_ALIASES).is_some();
            return Ok(if armed && !flat { "centrifuge" } else { "long" });
        }
    }
    Ok("long")
}

#[cfg(test)]
mod core_csv_tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    fn write_temp_csv(name: &str, body: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(name);
        let mut f = File::create(&path).unwrap();
        f.write_all(body.as_bytes()).unwrap();
        path
    }

    #[test]
    fn core_csv_aliases_percent_and_missing() {
        // Realistic RCAL delivery: units in headers, porosity/SW in percent, a gap,
        // an extra unrecognized column, and one row without a depth.
        let path = write_temp_csv(
            "arshilla_core_test.csv",
            "Sample,Depth (m),CPOR (%),Kair (mD),Grain_Density,SW (%),Remarks\n\
             1,2001.5,22.5,150.0,2.65,45.0,good plug\n\
             2,2002.0,18.0,,2.66,50.0,no perm\n\
             3,,10.0,5.0,2.64,60.0,lost depth\n\
             4,2003.2,25.0,300.0,2.65,40.0,\n",
        );
        let cols = parse_core_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();

        assert_eq!(cols.depth.len(), 3, "row without depth must be skipped");
        assert!((cols.cpor[0] - 0.225).abs() < 1e-6, "percent porosity must convert to v/v");
        assert!((cols.csw[2] - 0.40).abs() < 1e-6);
        assert!(cols.cperm[1].is_nan(), "empty cell must be NaN");
        assert!((cols.cperm[2] - 300.0).abs() < 1e-3, "perm stays in mD");
        assert!((cols.cgd[0] - 2.65).abs() < 1e-6);
    }

    /// A tight-rock RCAL table headed `PORO (%)` whose values are 0.8, 1.0 and 1.2 has a MEDIAN
    /// OF 1.0, so the old median-above-1.5 rule left it verbatim: 0.8, 1.0 and 1.2 v/v, which is
    /// 80%, 100% and 120% porosity - a hundred times too high, and the first two even pass the
    /// later `<= 1.0` validity gate. Nothing downstream can reconstruct the lost factor of 100.
    ///
    /// The old rule was not wrong, its CONVERSE was assumed: a median above 1.5 does mean percent,
    /// but a median below it does not mean fraction. Pinned from BOTH sides, because either half
    /// alone still ships the bug - honouring the declaration does nothing for a file that declares
    /// nothing, and the definitional bound does nothing for a column that never exceeds 1.0.
    #[test]
    fn a_percent_column_is_read_as_percent_when_the_file_says_so_and_when_a_fraction_is_impossible()
    {
        // (a) THE DECLARATION. `PORO (%)` with tight-rock values - the finding's own scenario.
        let path = write_temp_csv(
            "sandi_scale_declared.csv",
            "Depth,PORO (%),SW (%)
             2001.0,0.8,1.1
             2002.0,1.0,1.3
             2003.0,1.2,1.5
",
        );
        let cols = parse_core_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(
            cols.cpor_scale,
            ScaleEvidence::Declared(FractionScale::Percent),
            "the header says percent and that must be what decides it"
        );
        assert!(
            (cols.cpor[0] - 0.008).abs() < 1e-6,
            "0.8 percent is 0.008 v/v, not 0.8 - got {}",
            cols.cpor[0]
        );

        // (b) THE UNITS ROW, which is where a delivery usually states it. Headers say nothing.
        let path = write_temp_csv(
            "sandi_scale_units_row.csv",
            "Depth,PORO,SW
             m,%,%
             2001.0,0.8,1.1
             2002.0,1.0,1.3
             2003.0,1.2,1.5
",
        );
        let cols = parse_core_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(cols.depth.len(), 3, "the units row is not a plug");
        assert_eq!(cols.cpor_scale, ScaleEvidence::Declared(FractionScale::Percent));
        assert!((cols.cpor[0] - 0.008).abs() < 1e-6, "got {}", cols.cpor[0]);

        // (c) NOTHING DECLARED, but the fraction reading is impossible: 1.2 exceeds 1.0, and both
        // porosity and saturation are bounded at 1.0 by definition. This invents no threshold.
        let path = write_temp_csv(
            "sandi_scale_impossible.csv",
            "Depth,PORO,SW
             2001.0,0.8,1.1
             2002.0,1.0,1.3
             2003.0,1.2,1.5
",
        );
        let cols = parse_core_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(
            cols.cpor_scale,
            ScaleEvidence::ImpossibleAsFraction,
            "1.2 v/v is not a porosity, so the column cannot be a fraction whatever its median"
        );
        assert!((cols.cpor[0] - 0.008).abs() < 1e-6, "got {}", cols.cpor[0]);

        // (d) THE CONTROL, and the reason neither rule may be applied harder. An ordinary
        // fractional delivery declaring `v/v` must pass through untouched, and so must an
        // undeclared one that is unambiguously already a fraction.
        let path = write_temp_csv(
            "sandi_scale_fraction.csv",
            "Depth,PORO (v/v),SW
             2001.0,0.225,0.45
             2002.0,0.180,0.50
             2003.0,0.250,0.40
",
        );
        let cols = parse_core_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(cols.cpor_scale, ScaleEvidence::Declared(FractionScale::Fraction));
        assert!((cols.cpor[0] - 0.225).abs() < 1e-6, "a declared fraction is not divided");
        assert_eq!(
            cols.csw_scale,
            ScaleEvidence::GuessedFraction,
            "SW declares nothing and is a plain fraction - guessed, and the caller is told so"
        );
        assert!((cols.csw[0] - 0.45).abs() < 1e-6);

        // (e) THE DECLARATION THAT ITS OWN NUMBERS REFUTE - a real delivery shape, and the case
        // that says the definitional bound outranks the declaration and not merely the median.
        // A units row saying `V/V` beside a value of 22 is not evidence, it is a mistake in the
        // file; honouring it would store 2200% porosity, worse than the guess it replaced.
        let path = write_temp_csv(
            "sandi_scale_contradicted.csv",
            "Depth,PORO,SW
             m,V/V,V/V
             2001.0,24.5,45.0
             2002.0,22.0,50.0
             2003.0,18.0,40.0
",
        );
        let cols = parse_core_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(
            cols.cpor_scale,
            ScaleEvidence::DeclarationContradicted,
            "a declared v/v carrying 22 must be overruled, not obeyed"
        );
        assert!((cols.cpor[0] - 0.245).abs() < 1e-6, "got {}", cols.cpor[0]);

        // (f) And the ordinary percent delivery the median rule was written for still works with
        // nothing declared, so this change cannot have moved any existing import.
        let path = write_temp_csv(
            "sandi_scale_ordinary.csv",
            "Depth,PORO,SW
             2001.0,22.5,45.0
             2002.0,18.0,50.0
",
        );
        let cols = parse_core_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(cols.cpor_scale, ScaleEvidence::GuessedPercent);
        assert!((cols.cpor[0] - 0.225).abs() < 1e-6);
    }

    /// SB-DIO-013, `docs/record_data_tools.md` and `21_data-io.md` §5.3: the
    /// named depth column carries its unit as a boundary-qualified header; position alone
    /// remains insufficient when no approved alias is present.
    #[test]
    fn unit_qualified_and_bare_depth_aliases_resolve_while_an_unrelated_column_is_not_guessed() {
        for (case, header) in [
            ("metres", "Depth (m)"),
            ("feet", "DEPTH (FT)"),
            ("bare", "DEPTH"),
        ] {
            let path = write_temp_csv(
                &format!("sandibumi_depth_alias_{case}.csv"),
                &format!("SAMPLE,{header},CPOR\n1,2001.5,0.225\n"),
            );
            let columns = parse_core_csv(&path).unwrap_or_else(|error| {
                panic!("{header} must resolve as a named depth alias: {error}")
            });
            std::fs::remove_file(&path).ok();
            let resolution = columns.index_resolution.expect("the chosen index must be reported");
            assert_eq!(resolution.column, 1, "{header} is the second column, not a positional default");
            assert_eq!(resolution.mnemonic, header.to_uppercase());
            assert_eq!(resolution.mechanism, IndexResolutionMechanism::NameAlias);
            assert_eq!(columns.depth, vec![2001.5]);
        }

        let path = write_temp_csv(
            "sandibumi_depth_alias_unrelated.csv",
            "SAMPLE,MEASURE,CPOR\n1,2001.5,0.225\n",
        );
        let error = parse_core_csv(&path).expect_err("an unrelated second column must not be guessed");
        std::fs::remove_file(&path).ok();
        assert!(
            error.to_string().contains("user designation is required"),
            "the refusal must preserve the explicit-designation contract: {error}"
        );
    }

    #[test]
    fn core_csv_fraction_input_left_alone() {
        let path = write_temp_csv(
            "arshilla_core_frac_test.csv",
            "DEPTH,POR,K\n2001.0,0.225,150\n2002.0,0.18,20\n2003.0,0.25,300\n",
        );
        let cols = parse_core_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert!((cols.cpor[0] - 0.225).abs() < 1e-6, "already-fractional porosity must not be rescaled");
    }

    /// The exact header shape of a real core-log delivery
    /// (one-CSV-per-field core delivery): suffixed mnemonics (`CPOR_2`, `GDEN_1`) that resolve
    /// via the `_` boundary rule, and a UNITS row as the first record — skipped because
    /// its depth cell ("FEET") is not numeric, never imported as a phantom plug.
    #[test]
    fn core_csv_delivery_header_resolves() {
        let path = write_temp_csv(
            "sandibumi_core_delivery_test.csv",
            "TAPE_NAME,TOOL_STRING,WN,DEPTH,CPERM_1,CPOR_2,CSO_1,CSW_1,GDEN_1\n\
             \"\",\"\",\"\",FEET,MD,V/V,V/V,V/V,G/C3\n\
             \"\",\"\",SANDI00001,850.5,120.0,0.24,0.15,0.55,2.66\n\
             \"\",\"\",SANDI00001,851.5,85.0,0.22,0.20,0.60,2.65\n",
        );
        let cols = parse_core_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(cols.depth.len(), 2, "units row must be skipped, both plugs kept");
        assert!((cols.cperm[0] - 120.0).abs() < 1e-3, "CPERM_1 resolves");
        assert!((cols.cpor[0] - 0.24).abs() < 1e-6, "CPOR_2 resolves, fraction untouched");
        assert!((cols.csw[1] - 0.60).abs() < 1e-6, "CSW_1 resolves");
        assert!((cols.cgd[0] - 2.66).abs() < 1e-6, "GDEN_1 resolves to grain density");
    }

    #[test]
    fn header_alias_boundaries() {
        assert!(header_matches("CPOR (%)", "CPOR"));
        assert!(header_matches("KAIR MD", "KAIR"));
        assert!(!header_matches("KB", "K"), "'K' must not match 'KB'");
        assert!(!header_matches("POROSITY", "POR"), "'POR' must not swallow other words (POROSITY has its own alias)");
    }
}

#[cfg(test)]
mod scal_import_format_tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    fn write_temp_csv(name: &str, body: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(name);
        let mut f = File::create(&path).unwrap();
        f.write_all(body.as_bytes()).unwrap();
        path
    }

    /// AUDIT-2026-08-20 finding 47. A SCAL delivery states its scale in the same two places a
    /// core table does — a units row under the header, then the column header itself — and all
    /// three SCAL parsers decided it by median alone while resolving those very headers to find
    /// the columns.
    ///
    /// The median rule is sound in one direction only. Tight rock quoted in percent has a SMALL
    /// median, so a plug set at 0.5, 0.8 and 1.0 %PV was stored verbatim as fractions: 50%, 80%
    /// and 100% porosity, and every one of them passes the later `<= 1.0` validity gate. Nothing
    /// downstream can reconstruct the lost factor of a hundred.
    #[test]
    fn a_scal_delivery_that_states_its_scale_is_believed_before_the_median_and_after_the_definition() {
        // Header declaration. Porosity sub-1% is tight rock, not a typo, and the median cannot
        // tell it from a fraction; the Sw column declares v/v while carrying 95, which no
        // saturation can be.
        let path = write_temp_csv(
            "sandibumi_scal_scale_header.csv",
            "Sample,Depth,Perm,Poro (%),Pc,Sw (V/V)\n\
             4,2001.5,0.01,0.5,1,95\n\
             4,2001.5,0.01,0.5,10,60\n\
             7,2010.2,0.02,0.8,1,96\n\
             7,2010.2,0.02,0.8,10,62\n\
             9,2020.0,0.03,1.0,1,97\n\
             9,2020.0,0.03,1.0,10,63\n",
        );
        let recs = parse_scal_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert!(
            (recs[0].poro - 0.005).abs() < 1e-6,
            "a declared percent is believed where the median cannot see it: {}",
            recs[0].poro,
        );
        assert!(
            (recs[0].sw - 0.95).abs() < 1e-6,
            "and the definitional bound still outranks a declaration its own numbers refute: {}",
            recs[0].sw,
        );

        // Units row under the header — checked FIRST, as everywhere else, so a delivery whose
        // header names the column and whose units row states the scale is read whole.
        let path = write_temp_csv(
            "sandibumi_scal_scale_units_row.csv",
            "Sample,Depth,Perm,Poro,Pc,Sw\n\
             ,m,mD,%,psi,%\n\
             4,2001.5,0.01,0.5,1,95\n\
             4,2001.5,0.01,0.5,10,60\n\
             7,2010.2,0.02,0.8,1,96\n\
             7,2010.2,0.02,0.8,10,62\n",
        );
        let recs = parse_scal_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(recs.len(), 4, "the units row is a declaration, never a Pc point");
        assert!(
            (recs[0].poro - 0.005).abs() < 1e-6,
            "the units row states the scale the header left out: {}",
            recs[0].poro,
        );
    }

    /// The Corelab-style porous-plate delivery: preamble lines, OB stress note, pressure
    /// columns as headers, %PV cells, one missing cell, a units row, and a footer.
    const WIDE_BODY: &str = "\
TOTAL INDONESIE,,,\n\
POROUS PLATE CAPILLARY PRESSURE,,,\n\
OVERBURDEN PRESSURE: 4915 PSI,,,\n\
,,,\n\
Sample,Depth (m),Perm (mD),Poro (%),1,2,4,8,10,20\n\
,m,mD,%,psi,psi,psi,psi,psi,psi\n\
4,2001.5,150.0,22.5,98.5,95.2,88.1,79.4,76.0,68.2\n\
7,2010.2,12.0,18.0,99.0,97.5,93.0,,86.5,80.1\n\
AVERAGE,,,,,,,,,\n";

    #[test]
    fn scal_wide_porous_plate_unpivots() {
        let path = write_temp_csv("sandibumi_scal_wide_test.csv", WIDE_BODY);
        let recs = parse_scal_wide_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();

        assert_eq!(recs.len(), 11, "6 + 5 cells (one missing) unpivot to 11 Pc points");
        let s4: Vec<&ScalPcRecord> = recs.iter().filter(|r| r.sample_no == Some(4)).collect();
        assert_eq!(s4.len(), 6);
        assert!((s4[0].pc - 1.0).abs() < 1e-6, "Pc comes from the column header");
        assert!((s4[5].pc - 20.0).abs() < 1e-6);
        assert!((s4[0].sw - 0.985).abs() < 1e-4, "%PV cells convert to v/v");
        assert!((s4[0].perm - 150.0).abs() < 1e-3, "plug perm repeats on every point");
        assert!((s4[0].poro - 0.225).abs() < 1e-4, "percent poro converts to v/v");
        assert_eq!(s4[0].depth, Some(2001.5));
        let s7: Vec<&ScalPcRecord> = recs.iter().filter(|r| r.sample_no == Some(7)).collect();
        assert_eq!(s7.len(), 5, "the empty 8-psi cell yields no point");
        assert!(!s7.iter().any(|r| (r.pc - 8.0).abs() < 1e-6));
    }

    #[test]
    fn scal_wide_without_header_errors() {
        let path = write_temp_csv("sandibumi_scal_wide_bad_test.csv", "just,some,text\n1,2,3\n");
        let err = parse_scal_wide_csv(&path);
        std::fs::remove_file(&path).ok();
        assert!(err.is_err(), "a file with no porous-plate header must error, not import 0 rows");
    }

    /// Two per-plug centrifuge blocks merged into one CSV (the digitized-workbook shape):
    /// key-value plug headers, a speed column the importer must ignore, Sw in %PV.
    const CENTRIFUGE_BODY: &str = "\
SAMPLE,12A\n\
DEPTH (m),2695.3\n\
PERM (mD),45.2\n\
PORO (%),18.3\n\
Speed (RPM),Pc (psi),Sw (%PV)\n\
500,2.1,95.0\n\
1000,8.4,78.2\n\
2000,33.6,55.4\n\
,,\n\
SAMPLE,S-16A\n\
DEPTH,2701.8\n\
PERM,3.4\n\
PORO,12.1\n\
Speed (RPM),Pc (psi),Sw (%PV)\n\
500,2.0,99.0\n\
2000,32.0,71.5\n";

    #[test]
    fn scal_centrifuge_blocks_parse() {
        let path = write_temp_csv("sandibumi_scal_cf_test.csv", CENTRIFUGE_BODY);
        let recs = parse_scal_centrifuge_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();

        assert_eq!(recs.len(), 5);
        let b1: Vec<&ScalPcRecord> = recs.iter().filter(|r| r.sample_no == Some(12)).collect();
        assert_eq!(b1.len(), 3, "lettered plug id '12A' keeps its numeric part");
        assert_eq!(b1[0].depth, Some(2695.3));
        assert!((b1[0].perm - 45.2).abs() < 1e-3);
        assert!((b1[0].poro - 0.183).abs() < 1e-4, "percent poro converts to v/v");
        assert!((b1[1].pc - 8.4).abs() < 1e-3);
        assert!((b1[1].sw - 0.782).abs() < 1e-4, "%PV Sw converts to v/v");
        let b2: Vec<&ScalPcRecord> = recs.iter().filter(|r| r.sample_no == Some(16)).collect();
        assert_eq!(b2.len(), 2, "'S-16A' → 16; second block's metadata does not leak from the first");
        assert_eq!(b2[0].depth, Some(2701.8));
        assert!((b2[0].perm - 3.4).abs() < 1e-3);
    }

    #[test]
    fn scal_centrifuge_without_table_errors() {
        let path = write_temp_csv("sandibumi_scal_cf_bad_test.csv", "SAMPLE,12A\nDEPTH,2695.3\n");
        let err = parse_scal_centrifuge_csv(&path);
        std::fs::remove_file(&path).ok();
        assert!(err.is_err(), "a block with no Pc/Sw table must error");
    }

    #[test]
    fn scal_sniff_detects_all_three_formats() {
        let wide = write_temp_csv("sandibumi_scal_sniff_wide.csv", WIDE_BODY);
        let cf = write_temp_csv("sandibumi_scal_sniff_cf.csv", CENTRIFUGE_BODY);
        let long = write_temp_csv(
            "sandibumi_scal_sniff_long.csv",
            "SAMPLE,DEPTH,PERM,PORO,PC,SW\n1,2000.5,150,22,5,0.55\n",
        );
        let w = sniff_scal_format(&wide).unwrap();
        let c = sniff_scal_format(&cf).unwrap();
        let l = sniff_scal_format(&long).unwrap();
        for p in [&wide, &cf, &long] {
            std::fs::remove_file(p).ok();
        }
        assert_eq!(w, "porous_plate");
        assert_eq!(c, "centrifuge");
        assert_eq!(l, "long");
    }

    #[test]
    fn scal_sample_no_letter_suffixes() {
        assert_eq!(parse_sample_no("4"), Some(4));
        assert_eq!(parse_sample_no("12A"), Some(12));
        assert_eq!(parse_sample_no("S-16A"), Some(16));
        assert_eq!(parse_sample_no("plug"), None);
    }

    // ---- post-review hardening (ultracode review 2026-07-22) ----

    /// Repeated per-page header rows (whose pressure headers ARE numbers) and numeric
    /// "Average" footer rows must not import as phantom plugs.
    #[test]
    fn scal_wide_skips_repeated_headers_and_numeric_footers() {
        let body = "\
Sample,Depth (m),Perm (mD),Poro (%),1,2,4,8,10,20\n\
4,2001.5,150.0,22.5,98.5,95.2,88.1,79.4,76.0,68.2\n\
Sample,Depth (m),Perm (mD),Poro (%),1,2,4,8,10,20\n\
7,2010.2,12.0,18.0,99.0,97.5,93.0,,86.5,80.1\n\
Average,,132.5,20.3,96.2,94.1,88.0,79.0,76.0,68.0\n";
        let path = write_temp_csv("sandibumi_scal_wide_phantom_test.csv", body);
        let recs = parse_scal_wide_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(recs.len(), 11, "only the two real plugs import (6 + 5 points)");
        assert!(recs.iter().all(|r| r.sample_no.is_some()), "no phantom sample-less rows");
    }

    /// Hand-merged centrifuge workbooks often paste the table header only above the first
    /// block — later blocks must reuse it, not silently vanish.
    #[test]
    fn scal_centrifuge_header_carries_over_blocks() {
        let body = "\
SAMPLE,12A\nDEPTH,2695.3\nPERM,45.2\nPORO,18.3\n\
Speed (RPM),Pc (psi),Sw (%PV)\n500,2.1,95.0\n1000,8.4,78.2\n\
SAMPLE,S-16A\nDEPTH,2701.8\nPERM,3.4\nPORO,12.1\n\
500,2.0,99.0\n2000,32.0,71.5\n";
        let path = write_temp_csv("sandibumi_scal_cf_carry_test.csv", body);
        let recs = parse_scal_centrifuge_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(recs.len(), 4, "block 2 rows parse via the carried-over header");
        let b2: Vec<&ScalPcRecord> = recs.iter().filter(|r| r.sample_no == Some(16)).collect();
        assert_eq!(b2.len(), 2);
        assert_eq!(b2[0].depth, Some(2701.8), "block 2 keeps its own metadata");
        assert!((b2[1].pc - 32.0).abs() < 1e-3);
    }

    /// Cover-sheet key-value lines ("No. of Samples,6", "Sample Type,plug") must not trip
    /// the centrifuge signature; the real header decides. A bare PC/SW table under a
    /// SAMPLE line still sniffs centrifuge.
    #[test]
    fn scal_sniff_ignores_cover_sheet_kv_lines() {
        let wide = format!("No. of Samples,2\nSample Type,Horizontal plug\n{WIDE_BODY}");
        let long = "Sample Type,plug\nSAMPLE,DEPTH,PERM,PORO,PC,SW\n1,2000.5,150,22,5,0.55\n";
        let cf_min = "SAMPLE,12A\nPc (psi),Sw (%PV)\n2.1,95.0\n8.4,78.2\n";
        let pw = write_temp_csv("sandibumi_scal_sniff_cover_wide.csv", &wide);
        let pl = write_temp_csv("sandibumi_scal_sniff_cover_long.csv", long);
        let pc = write_temp_csv("sandibumi_scal_sniff_min_cf.csv", cf_min);
        let w = sniff_scal_format(&pw).unwrap();
        let l = sniff_scal_format(&pl).unwrap();
        let c = sniff_scal_format(&pc).unwrap();
        for p in [&pw, &pl, &pc] {
            std::fs::remove_file(p).ok();
        }
        assert_eq!(w, "porous_plate", "cover KV lines must not hijack a wide file");
        assert_eq!(l, "long", "a PC/SW header with per-row SAMPLE columns is flat");
        assert_eq!(c, "centrifuge", "SAMPLE line + bare PC/SW header is a block file");
    }

    /// Indonesian/European Excel exports: ';' list separator with ',' decimals.
    #[test]
    fn scal_semicolon_and_decimal_comma_parse() {
        let body = "\
SAMPLE;12A\nDEPTH;2695,3\nPERM;45,2\nPORO;18,3\n\
Speed (RPM);Pc (psi);Sw (%PV)\n500;2,1;95,0\n1000;8,4;78,2\n2000;33,6;55,4\n";
        let path = write_temp_csv("sandibumi_scal_semicolon_test.csv", body);
        assert_eq!(sniff_scal_format(&path).unwrap(), "centrifuge");
        let recs = parse_scal_centrifuge_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(recs.len(), 3);
        assert_eq!(recs[0].depth, Some(2695.3), "decimal-comma depth parses");
        assert!((recs[0].perm - 45.2).abs() < 1e-3);
        assert!((recs[1].pc - 8.4).abs() < 1e-3);
        assert!((recs[1].sw - 0.782).abs() < 1e-4, "%PV with decimal comma converts");
    }

    #[test]
    fn scal_numeric_cell_regional_formats() {
        assert_eq!(parse_f32_cell("98.5"), Some(98.5));
        assert_eq!(parse_f32_cell("2,695.3"), Some(2695.3), "thousands + decimal point");
        assert_eq!(parse_f32_cell("1,250"), Some(1250.0), "thousands group");
        assert_eq!(parse_f32_cell("1,000"), Some(1000.0), "3-digit group reads as thousands");
        assert_eq!(parse_f32_cell("98,5"), Some(98.5), "lone decimal comma");
        assert_eq!(parse_f32_cell("1,0"), Some(1.0), "short group reads as decimal comma");
        assert_eq!(parse_f32_cell("Remarks"), None);
        assert_eq!(parse_f32_cell(""), None);
    }

    /// The flat/long parser keeps lettered plug ids the same way the other formats do.
    #[test]
    fn scal_long_lettered_sample_ids() {
        let path = write_temp_csv("sandibumi_scal_long_letter_test.csv", "SAMPLE,PC,SW\n12A,5,0.55\n12A,10,0.45\n");
        let recs = parse_scal_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].sample_no, Some(12), "'12A' keeps its numeric part in the long parser too");
    }

    /// Merged-cell long exports (plug context only on each plug's first row) forward-fill,
    /// so continuation rows stay with their plug and keep its perm/poro.
    #[test]
    fn scal_long_forward_fills_merged_cells() {
        let body = "\
SAMPLE,DEPTH,PERM,PORO,PC,SW\n\
1,2000.5,150,0.22,1,0.95\n\
,,,,5,0.70\n\
,,,,20,0.45\n\
2,2010.0,12,0.18,1,0.98\n\
,,,,20,0.60\n";
        let path = write_temp_csv("sandibumi_scal_long_ffill_test.csv", body);
        let recs = parse_scal_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(recs.len(), 5);
        assert!(recs[..3].iter().all(|r| r.sample_no == Some(1) && (r.poro - 0.22).abs() < 1e-5));
        assert_eq!(recs[1].depth, Some(2000.5), "continuation rows inherit the plug depth");
        assert!(recs[3..].iter().all(|r| r.sample_no == Some(2) && (r.perm - 12.0).abs() < 1e-3));
        assert!((recs[4].poro - 0.18).abs() < 1e-5, "plug 2 keeps its own context, no bleed from plug 1");
    }
}

/// A deviation survey as parsed from CSV: measured depth, inclination (deg), azimuth (deg).
///
/// `dropped` names the stations that carried no usable geometry and were left out, with the
/// reason — the import turns them into a warning rather than swallowing them, because a
/// silently shortened survey is its own quiet failure.
///
/// `no_azimuth` names the DEVIATED stations that were kept without an azimuth (their `azi` is
/// NaN). They are reported too: the station is real, its direction is not known.
#[derive(Debug, Clone, Default)]
pub struct DeviationSurvey {
    pub md: Vec<f32>,
    pub inc: Vec<f32>,
    pub azi: Vec<f32>,
    pub dropped: Vec<(f32, &'static str)>,
    pub no_azimuth: Vec<f32>,
}

// Source: `docs/takeover/DRAFT_DIO011_dev_md_aliases.md`, SIGNED per DEC-076 (2026-08-19).
// Per-value bases as signed: DEPTH = the IP ASCII loader's mandated literal (T2) plus real
// Geolog `alias.alias:14`'s head symbol (T1); DEPT = the LAS 2.0 index convention the
// chapter already adjudicated (`21_data-io.md:669`); MEASURED_DEPTH = IP's tops column
// literal through header normalization (T2); MD = the chapter's CORE_DEPTH context rule
// (`21_data-io.md:686`) extended by signed analogy. TVD is deliberately EXCLUDED — a survey
// file routinely carries both MD and TVD columns, and the chapter records TOPS admitting
// TVD as a defect (`21_data-io.md:690`).
const DEV_MD_ALIASES: [&str; 4] = ["MD", "DEPTH", "DEPT", "MEASURED_DEPTH"];
const DEV_INC_ALIASES: [&str; 4] = ["INC", "INCL", "INCLINATION", "DEVI"];
const DEV_AZI_ALIASES: [&str; 5] = ["AZI", "AZIM", "AZIMUTH", "HAZI", "AZM"];

/// Parses a deviation-survey CSV (MD/INC/AZI columns, alias-tolerant, arbitrary order).
/// Rows sort by MD ascending.
///
/// **A missing inclination is not a vertical station.** INC used to be optional and every gap —
/// an absent column, a blank cell, an unparseable one — was replaced by 0, so a station whose
/// cell was lost in export was silently read as vertical and the whole path below it computed on
/// the wrong TVD. It is finite, plausible and persists as a normal curve (CLAUDE.md rule 2:
/// missing continuous data is NaN, never zero).
///
/// Such a station is **DROPPED and reported**, not substituted and not fatal (Jauhar's ruling,
/// 2026-08-20). Dropping is not a guess: minimum curvature already draws a circular arc between
/// consecutive stations, so leaving one out simply draws that arc between the neighbours that
/// were actually measured — for a constant build it reproduces the full survey's TVD exactly,
/// and it degrades only in proportion to how non-uniform the real build was and how far apart
/// the survivors are. Substituting 0° asserted a vertical station instead, which is wrong
/// essentially always. An absent INC COLUMN is still refused: there are no neighbours to draw
/// between.
///
/// **A missing AZIMUTH never costs a station** (Jauhar's ruling, 2026-12-28; until then a
/// deviated station without one was dropped). An inclination-only survey is a real delivery, and
/// dropping left wells with no TVD at all. The station is kept with its azimuth MISSING (NaN),
/// and `deviation::minimum_curvature` reads a missing azimuth as 0 deg in the dogleg term - the
/// reference suite's convention, identified from its own stations (see that function). A deviated
/// station kept this way is listed in `no_azimuth` and reported; a station declared exactly
/// vertical is not, because `sin(inc) = 0` multiplies its azimuth out of the answer entirely.
pub fn parse_deviation_csv<P: AsRef<Path>>(path: P) -> ParseResult<DeviationSurvey> {
    let path = path.as_ref();
    parse_deviation_csv_unnamed(path).map_err(|error| error.named(path))
}

fn parse_deviation_csv_unnamed<P: AsRef<Path>>(path: P) -> ParseResult<DeviationSurvey> {
    let text = read_text_file(path)?;
    let mut rdr = csv::ReaderBuilder::new().has_headers(true).from_reader(text.as_bytes());
    let headers: Vec<String> = rdr.headers()?.iter().map(|h| h.trim().to_uppercase()).collect();
    let idx_md = resolve_header_index(&headers, &DEV_MD_ALIASES)
        .ok_or_else(|| ParseError::Las("deviation CSV has no recognizable MD column".into()))?;
    let idx_inc = resolve_header_index(&headers, &DEV_INC_ALIASES).ok_or_else(|| {
        ParseError::Las(
            "deviation CSV has no recognizable INC column - a file that states no inclination \
             states no geometry, and reading it as vertical would put every TVD on the driller's \
             depth. Expected one of INC, INCL, INCLINATION or DEVI."
                .into(),
        )
    })?;
    let idx_azi = resolve_header_index(&headers, &DEV_AZI_ALIASES);

    let mut rows: Vec<(f32, f32, f32)> = Vec::new();
    let mut dropped: Vec<(f32, &'static str)> = Vec::new();
    let mut no_azimuth: Vec<f32> = Vec::new();
    for result in rdr.records() {
        let record = result?;
        let get = |idx: Option<usize>| -> f32 {
            idx.and_then(|i| record.get(i))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(f32::NAN)
        };
        let md = get(Some(idx_md));
        if md.is_nan() {
            continue;
        }
        let inc = get(Some(idx_inc));
        let azi = get(idx_azi);
        if inc.is_nan() {
            dropped.push((md, "no inclination"));
            continue;
        }
        // A missing azimuth stays MISSING in the survey and the station is kept. Exactly-zero
        // inclination is the DECLARED vertical station, where minimum curvature multiplies the
        // azimuth by sin(inc) = 0 and it cannot reach the answer, so only a deviated station is
        // worth reporting. No tolerance is invented here: a threshold would be a silent decision
        // about how vertical counts as vertical.
        if azi.is_nan() && inc != 0.0 {
            no_azimuth.push(md);
        }
        rows.push((md, inc, azi));
    }
    rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    dropped.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    no_azimuth.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if rows.is_empty() && !dropped.is_empty() {
        // Every station lost its geometry, so there is nothing to draw an arc between. Said by
        // name rather than left to surface as the generic "no survey stations found", which
        // would be a puzzling thing to read about a file full of rows.
        return Err(ParseError::Las(format!(
            "deviation CSV: not one of its {} stations carries a usable inclination, so the file \
             states no geometry at all",
            dropped.len()
        )));
    }

    let mut survey = DeviationSurvey { dropped, no_azimuth, ..Default::default() };
    for (md, inc, azi) in rows {
        survey.md.push(md);
        survey.inc.push(inc);
        survey.azi.push(azi);
    }
    // Dedup duplicate station MDs (first kept) so a repeated MD can't abort the whole survey on
    // the well_path (well_id, md) PK. MD is already sorted; a duplicated MD carries no new geometry.
    let (keep, report) = depth_keep_indices(&survey.md);
    if !report.is_clean() {
        let take = |src: &[f32]| -> Vec<f32> { keep.iter().map(|&i| src[i]).collect() };
        survey.md = take(&survey.md);
        survey.inc = take(&survey.inc);
        survey.azi = take(&survey.azi);
    }
    Ok(survey)
}

/// Parses every LAS file in `dir` concurrently across all CPU threads via `rayon`.
/// Returns a `(path, result)` pair per file so individual parse failures don't abort the batch.
#[allow(dead_code)] // batch/folder LAS import, wired into the ribbon in a later increment
/// AUDIT-2026-08-20 finding 56: every public path parser names its refusal. A 40-file directory
/// import used to yield 40 identical anonymous messages, so a user could see WHAT was wrong and
/// had no way to know WHICH file said it. `ParseError::named` is idempotent, so the delegation
/// chain above can name freely - an already-named error keeps its first attribution.
///
/// The per-FILE results already carry their own path in the tuple; what this names is the
/// directory-level refusal - the folder that could not be read at all.
pub fn parse_las_directory<P: AsRef<Path>>(dir: P) -> ParseResult<Vec<(String, ParseResult<CurveColumns>)>> {
    let dir = dir.as_ref();
    parse_las_directory_unnamed(dir).map_err(|error| error.named(dir))
}

fn parse_las_directory_unnamed<P: AsRef<Path>>(dir: P) -> ParseResult<Vec<(String, ParseResult<CurveColumns>)>> {
    let paths: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|p| p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("las")))
        .collect();

    let results: Vec<(String, ParseResult<CurveColumns>)> = paths
        .par_iter()
        .map(|path| {
            let name = path.display().to_string();
            (name, parse_las_2(path))
        })
        .collect();

    Ok(results)
}

// ---------------------------------------------------------------------------
// P2 tops-style imports: formation tops (CSV/TXT) + generic point/interval
// datasets (petrography, XRD, perforations)
// ---------------------------------------------------------------------------

/// One formation-top row from a tops file. `well` is None when the file has no
/// well column (single-well export) — the importer falls back to the selected well.
#[derive(Debug, Clone)]
pub struct TopsRecord {
    pub well: Option<String>,
    pub top_name: String,
    pub depth: f32,
    pub depth_datum: crate::schema_vocab::DepthDatum,
}

// WN: a real core-log delivery's well-name column.
const TOPS_WELL_ALIASES: [&str; 8] =
    ["WELL", "WELLNAME", "WELL_NAME", "WELLBORE", "BOREHOLE", "UWI", "WELL_ID", "WN"];
const TOPS_NAME_ALIASES: [&str; 9] =
    ["TOP", "TOP_NAME", "TOPS", "MARKER", "SURFACE", "FORMATION", "HORIZON", "ZONE", "NAME"];
// Source: `docs/PRD_v2/21_data-io.md` §5.3. MD-like tops labels are one
// namespace; Geolog `alias.alias:891` places TVD under `# aliases for welltie`,
// not the reference namespace, so it remains resolvable only through its own list.
const TOPS_MD_ALIASES: [&str; 6] = ["DEPTH", "MD", "TOP_MD", "MD_TOP", "TOP_DEPTH", "DEPT"];
const TOPS_TVD_ALIASES: [&str; 1] = ["TVD"];

/// Reads a delimited text file into (headers, rows), auto-detecting the delimiter from
/// the first non-comment line: tab, then semicolon, then comma, else runs of whitespace.
/// Quoted fields are honoured for the csv-crate delimiters; whitespace mode is a plain
/// split (well names with spaces need a tab or comma file). Lines starting with '#' skip.
fn read_delimited<P: AsRef<Path>>(path: P) -> ParseResult<(Vec<String>, Vec<Vec<String>>)> {
    let text = read_text_file(path)?;
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .collect();
    let Some(first) = lines.first() else {
        return Ok((Vec::new(), Vec::new()));
    };

    let delim: Option<u8> = if first.contains('\t') {
        Some(b'\t')
    } else if first.contains(';') {
        Some(b';')
    } else if first.contains(',') {
        Some(b',')
    } else {
        None // whitespace mode
    };

    let mut table: Vec<Vec<String>> = Vec::with_capacity(lines.len());
    match delim {
        Some(d) => {
            let joined = lines.join("\n");
            let mut rdr = csv::ReaderBuilder::new()
                .delimiter(d)
                .has_headers(false)
                .flexible(true)
                .from_reader(joined.as_bytes());
            for rec in rdr.records() {
                let rec = rec?;
                table.push(rec.iter().map(|s| s.trim().to_string()).collect());
            }
        }
        None => {
            for line in &lines {
                table.push(line.split_whitespace().map(str::to_string).collect());
            }
        }
    }
    if table.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let headers: Vec<String> = table.remove(0).iter().map(|h| h.trim().to_uppercase()).collect();
    Ok((headers, table))
}

/// Parses a formation-tops file (CSV or TXT — Petrel-style exports). Needs a
/// recognizable top-name and depth column; a well column makes it multi-well. Headerless
/// two-column "NAME DEPTH" (or three-column "WELL NAME DEPTH") files are also accepted:
/// if no known headers are found and the last column of the first line parses as a
/// number, the first line is treated as data.
/// Returns `(has_well_column, declared_depth_unit, records)`. The flag lets the importer tell a
/// genuinely column-less single-well file (fall back to the selected well) from a multi-well file
/// with a blank WELL cell (skip the row instead of misrouting it), both of which yield
/// `record.well == None`. Mirrors `parse_locations_file`.
///
/// `declared_depth_unit` is `"m"` / `"ft"` when the file states one on the DEPTH column it was
/// actually read from — a units row under the header, else a unit token in that column's own
/// header (`TOP_MD_FT`, `DEPTH (m)`). It is read off the resolved column rather than sniffed from
/// the file at large, because a unit read off a different column than the numbers is worse than
/// no unit at all. `None` means the file states nothing, which is not a licence to guess: the
/// importer treats it as the project's own unit, exactly as it always has.
pub fn parse_tops_file<P: AsRef<Path>>(
    path: P,
) -> ParseResult<(bool, Option<&'static str>, Vec<TopsRecord>)> {
    let path = path.as_ref();
    parse_tops_file_unnamed(path).map_err(|error| error.named(path))
}

fn parse_tops_file_unnamed<P: AsRef<Path>>(
    path: P,
) -> ParseResult<(bool, Option<&'static str>, Vec<TopsRecord>)> {
    let (headers, mut rows) = read_delimited(path)?;
    if headers.is_empty() {
        return Err(ParseError::Las("tops file is empty".into()));
    }

    // Depth resolves FIRST and is excluded from the name search — otherwise a header
    // like "TOP_MD" would satisfy the name alias "TOP" (boundary rule allows '_').
    let resolved_depth = resolve_header_index(&headers, &TOPS_MD_ALIASES)
        .map(|index| (index, crate::schema_vocab::DepthDatum::Md))
        .or_else(|| {
            resolve_header_index(&headers, &TOPS_TVD_ALIASES)
                .map(|index| (index, crate::schema_vocab::DepthDatum::Tvd))
        });
    let idx_depth = resolved_depth.map(|(index, _)| index);
    let idx_name = TOPS_NAME_ALIASES.iter().find_map(|alias| {
        headers
            .iter()
            .enumerate()
            .find(|(i, h)| Some(*i) != idx_depth && header_matches(h, alias))
            .map(|(i, _)| i)
    });
    let (idx_well, idx_name, idx_depth, depth_datum) = match (idx_name, resolved_depth) {
        (Some(n), Some((d, datum))) => {
            (resolve_header_index(&headers, &TOPS_WELL_ALIASES), n, d, datum)
        }
        _ => {
            // Headerless fallback: NAME DEPTH or WELL NAME DEPTH, first line is data.
            let last_is_num =
                headers.last().is_some_and(|h| h.replace(',', ".").parse::<f32>().is_ok());
            if !last_is_num || headers.len() < 2 {
                return Err(ParseError::Las(
                    "tops file needs TOP/MARKER/FORMATION and DEPTH/MD columns (or headerless NAME DEPTH lines)"
                        .into(),
                ));
            }
            rows.insert(0, headers.clone());
            match headers.len() {
                2 => (None, 0usize, 1usize, crate::schema_vocab::DepthDatum::Md),
                _ => (Some(0usize), 1usize, 2usize, crate::schema_vocab::DepthDatum::Md),
            }
        }
    };

    // The unit the file declares on THIS depth column: a units row under the header first (the
    // delivery convention `,,FEET,`), else a unit token in the column's own header. Same order
    // `probe_core_table` uses. The units row is removed here rather than left to be dropped as an
    // unparsable depth further down, so it can never be counted as a skipped marker.
    let header_unit = headers.get(idx_depth).and_then(|h| unit_token_guess(h));
    let declared_unit = if rows.first().is_some_and(|r| is_units_row(r, idx_depth)) {
        let units = rows.remove(0);
        units.get(idx_depth).and_then(|c| unit_token_guess(c)).or(header_unit)
    } else {
        header_unit
    };

    let mut out = Vec::new();
    for row in rows {
        let depth = row
            .get(idx_depth)
            .map(|s| s.replace(',', "."))
            .and_then(|s| s.parse::<f32>().ok())
            // A literal `NaN` cell is exactly what pandas (`na_rep='NaN'`) and numpy write for a
            // missing marker, and it parses cleanly to f32::NAN. A non-finite top depth cannot be
            // ordered, so drop the row here rather than store a top that panics a later sort.
            .filter(|d| d.is_finite());
        let name = row.get(idx_name).map(|s| s.trim()).filter(|s| !s.is_empty());
        let (Some(depth), Some(name)) = (depth, name) else { continue };
        let well = idx_well
            .and_then(|i| row.get(i))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        out.push(TopsRecord { well, top_name: name.to_string(), depth, depth_datum });
    }
    if out.is_empty() {
        return Err(ParseError::Las("tops file has no parsable rows".into()));
    }
    Ok((idx_well.is_some(), declared_unit, out))
}

/// One well-surface-location row. `well` is None when this row carries no well name —
/// either the file has no WELL column at all (single-well export), or it has one but this
/// row's cell is blank/ragged. `parse_locations_file` returns a separate `has_well_column`
/// flag so the importer can tell those apart (fall back to the selected well only for a
/// genuinely column-less file; skip a blank cell in a multi-well file). `zone` is None when
/// the file has no zone column, letting the importer apply a dialog-picked default.
#[derive(Debug, Clone)]
pub struct LocationRecord {
    pub well: Option<String>,
    pub x: f64,
    pub y: f64,
    pub zone: Option<String>,
}

// Easting/northing aliases, most-specific first so a bare "X"/"Y" never wins over an
// explicit column. `read_delimited` upper-cases headers, so these compare case-blind.
const LOC_X_ALIASES: [&str; 8] = ["EASTING", "UTM_X", "SURFACE_X", "X_COORD", "XCOORD", "UTMX", "EAST", "X"];
const LOC_Y_ALIASES: [&str; 8] = ["NORTHING", "UTM_Y", "SURFACE_Y", "Y_COORD", "YCOORD", "UTMY", "NORTH", "Y"];
// Bare "UTM" is deliberately NOT a zone alias — it would swallow "UTM_X" via the boundary
// rule; the zone search also excludes the resolved X/Y columns as a second guard.
const LOC_ZONE_ALIASES: [&str; 4] = ["UTM_ZONE", "UTMZONE", "GRID_ZONE", "ZONE"];

/// Parses a well-surface-location file (CSV/TXT). Needs recognizable easting and northing
/// columns; a WELL column makes it multi-well; an optional ZONE column carries a per-well
/// UTM zone (the importer supplies a default for rows/files without one). Rows whose X or
/// Y is missing or non-numeric are skipped. Returns `(has_well_column, records)` — the flag
/// lets the importer distinguish a headerless single-well file from a multi-well file with a
/// blank WELL cell (both yield `record.well == None`).
/// AUDIT-2026-08-20 finding 56: every public path parser names its refusal. A 40-file directory
/// import used to yield 40 identical anonymous messages, so a user could see WHAT was wrong and
/// had no way to know WHICH file said it. `ParseError::named` is idempotent, so the delegation
/// chain above can name freely - an already-named error keeps its first attribution.
pub fn parse_locations_file<P: AsRef<Path>>(path: P) -> ParseResult<(bool, Vec<LocationRecord>)> {
    let path = path.as_ref();
    parse_locations_file_unnamed(path).map_err(|error| error.named(path))
}

fn parse_locations_file_unnamed<P: AsRef<Path>>(path: P) -> ParseResult<(bool, Vec<LocationRecord>)> {
    let (headers, rows) = read_delimited(path)?;
    if headers.is_empty() {
        return Err(ParseError::Las("locations file is empty".into()));
    }
    let idx_x = resolve_header_index(&headers, &LOC_X_ALIASES)
        .ok_or_else(|| ParseError::Las("file has no X / EASTING column".into()))?;
    let idx_y = resolve_header_index(&headers, &LOC_Y_ALIASES)
        .ok_or_else(|| ParseError::Las("file has no Y / NORTHING column".into()))?;
    let idx_well = resolve_header_index(&headers, &TOPS_WELL_ALIASES);
    // Zone must never resolve to the easting/northing columns already claimed above.
    let idx_zone = LOC_ZONE_ALIASES.iter().find_map(|alias| {
        headers
            .iter()
            .enumerate()
            .find(|(i, h)| *i != idx_x && *i != idx_y && header_matches(h, alias))
            .map(|(i, _)| i)
    });

    let mut out = Vec::new();
    for row in &rows {
        let x = row.get(idx_x).map(|s| s.replace(',', ".")).and_then(|s| s.parse::<f64>().ok());
        let y = row.get(idx_y).map(|s| s.replace(',', ".")).and_then(|s| s.parse::<f64>().ok());
        let (Some(x), Some(y)) = (x, y) else { continue };
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        let well = idx_well.and_then(|i| row.get(i)).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let zone = idx_zone.and_then(|i| row.get(i)).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        out.push(LocationRecord { well, x, y, zone });
    }
    if out.is_empty() {
        return Err(ParseError::Las("locations file has no parsable rows".into()));
    }
    Ok((idx_well.is_some(), out))
}

/// A generic point/interval dataset (petrography, XRD, perforations): TOP (+optional
/// BASE) depth per row, every other column an item whose values may be numeric or text.
#[derive(Debug, Clone, Default)]
pub struct IntervalData {
    /// Value column headers, upper-cased, file order.
    pub items: Vec<String>,
    /// (top, base, raw values parallel to `items`; None = empty cell).
    pub rows: Vec<(f32, Option<f32>, Vec<Option<String>>)>,
    /// Parallel to `rows`: the WELL cell, when the file has a well column and the cell is
    /// non-blank (T-IMP-11 — multi-well aux files route rows by name, like tops).
    pub wells: Vec<Option<String>>,
    pub has_well_column: bool,
    /// `"m"` / `"ft"` when the file STATES a unit on the TOP column it was read from — a units
    /// row under the header, else a unit token in that column's own header. Read off the resolved
    /// depth column rather than sniffed from the file at large, exactly as `parse_tops_file` does:
    /// a unit taken from a different column converts with confidence and is worse than none.
    /// `None` means the file says nothing, which the importer treats as the project's own unit.
    pub depth_unit: Option<&'static str>,
}

// Source: aux point-data interval labels (T-IMP-10/-11 import path). The depth-bearing
// members (MD/DEPT/DEPTH/TOP_MD) follow the same non-LAS-context rule the chapter
// adjudicated for CORE_DEPTH_ALIASES (`21_data-io.md:686`) and DEC-076 signed for
// DEV_MD_ALIASES: a delimited table with no ambient index convention. TVD is excluded here
// for the same `21_data-io.md:690` reason. Surfaced by the mechanical index-alias
// discovery below — these two lists are exactly the kind the old three-list test missed.
const AUX_TOP_ALIASES: [&str; 7] = ["TOP", "DEPTH", "TOP_MD", "FROM", "TOP_DEPTH", "MD", "DEPT"];
const AUX_BASE_ALIASES: [&str; 6] = ["BASE", "BOTTOM", "TO", "BASE_MD", "BOT", "BOTTOM_DEPTH"];

/// Parses a tops-style dataset file (CSV/TXT, same delimiter detection as tops): needs a
/// TOP/DEPTH column; BASE/BOTTOM makes rows intervals; a WELL column is captured per
/// row so the importer can route multi-well files by name (T-IMP-11) — it never becomes
/// an item. All remaining columns become items.
/// AUDIT-2026-08-20 finding 56: every public path parser names its refusal. A 40-file directory
/// import used to yield 40 identical anonymous messages, so a user could see WHAT was wrong and
/// had no way to know WHICH file said it. `ParseError::named` is idempotent, so the delegation
/// chain above can name freely - an already-named error keeps its first attribution.
pub fn parse_interval_file<P: AsRef<Path>>(path: P) -> ParseResult<IntervalData> {
    let path = path.as_ref();
    parse_interval_file_unnamed(path).map_err(|error| error.named(path))
}

fn parse_interval_file_unnamed<P: AsRef<Path>>(path: P) -> ParseResult<IntervalData> {
    let (headers, rows) = read_delimited(path)?;
    if headers.is_empty() {
        return Err(ParseError::Las("data file is empty".into()));
    }
    let idx_top = resolve_header_index(&headers, &AUX_TOP_ALIASES)
        .ok_or_else(|| ParseError::Las("file has no recognizable TOP/DEPTH column".into()))?;
    let idx_base = resolve_header_index(&headers, &AUX_BASE_ALIASES);
    let idx_well = resolve_header_index(&headers, &TOPS_WELL_ALIASES);

    let skip: Vec<usize> =
        [Some(idx_top), idx_base, idx_well].iter().flatten().copied().collect();
    let item_idx: Vec<usize> = (0..headers.len()).filter(|i| !skip.contains(i)).collect();
    let items: Vec<String> = item_idx.iter().map(|&i| headers[i].clone()).collect();
    if items.is_empty() {
        return Err(ParseError::Las("file has no value columns besides depth".into()));
    }

    // The unit this file declares on the TOP column, read before the rows so a units row is
    // consumed here rather than silently dropped below as an unparsable depth.
    let mut rows = rows;
    let header_unit = headers.get(idx_top).and_then(|h| unit_token_guess(h));
    let depth_unit = if rows.first().is_some_and(|r| is_units_row(r, idx_top)) {
        let units = rows.remove(0);
        units.get(idx_top).and_then(|c| unit_token_guess(c)).or(header_unit)
    } else {
        header_unit
    };

    let mut out = IntervalData {
        items,
        rows: Vec::new(),
        wells: Vec::new(),
        has_well_column: idx_well.is_some(),
        depth_unit,
    };
    for row in rows {
        let top = row
            .get(idx_top)
            .map(|s| s.replace(',', "."))
            .and_then(|s| s.parse::<f32>().ok());
        let Some(top) = top else { continue };
        let base = idx_base
            .and_then(|i| row.get(i))
            .map(|s| s.replace(',', "."))
            .and_then(|s| s.parse::<f32>().ok());
        let values: Vec<Option<String>> = item_idx
            .iter()
            .map(|&i| row.get(i).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
            .collect();
        out.wells.push(
            idx_well
                .and_then(|i| row.get(i))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        );
        out.rows.push((top, base, values));
    }
    if out.rows.is_empty() {
        return Err(ParseError::Las("data file has no parsable rows".into()));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Core import v2 (T-IMP-07): probe → confirm → commit.
//
// A real core delivery is a wide lab export — well name inside the data (WN /
// WELL NAME), a units row under the headers, percent porosities, feet depths —
// and the old single-well, comma-only path imported it half-blind. The wizard
// flow: `probe_core_table` reads the file once and reports everything the
// dialog needs to CONFIRM (headers, guessed roles, column types, sample rows,
// distinct wells, percent + depth-unit detection); the user adjusts;
// `parse_core_table_mapped` then extracts rows under the CONFIRMED mapping.
// ---------------------------------------------------------------------------

/// Confirmed column mapping for a core table: indices into the file's columns.
/// Serialized both ways — the probe suggests one, the dialog returns one.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct CoreMapping {
    pub well: Option<usize>,
    pub depth: usize,
    pub cpor: Option<usize>,
    pub cperm: Option<usize>,
    pub cgd: Option<usize>,
    pub csw: Option<usize>,
    /// Columns to carry as EXTRA point data (lithology text, So, Kv/Kh, sample ids …).
    /// `core_data` has a fixed four-measurement schema; a real lab export is wider than
    /// that, so the leftovers land in the open-schema `aux_data` store at the same plug
    /// depths — numeric cells as numbers, everything else as text.
    #[serde(default)]
    pub extras: Vec<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WellRowCount {
    pub name: String,
    pub rows: usize,
}

/// A write-boundary precision declaration. `values_reduced` counts only finite numeric
/// values whose destination representation differs from the source representation; an
/// exactly representable value must not be reported as truncated merely because the two
/// sides use different types or formats.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SamplePrecisionReport {
    pub source_precision: String,
    pub destination_precision: String,
    pub reduced: bool,
    pub values_reduced: usize,
}

impl SamplePrecisionReport {
    pub fn new(source_precision: &str, destination_precision: &str, values_reduced: usize) -> Self {
        Self {
            source_precision: source_precision.to_string(),
            destination_precision: destination_precision.to_string(),
            reduced: values_reduced > 0,
            values_reduced,
        }
    }

}

/// Core-table numeric text is first interpreted as f64, then deliberately narrowed to
/// the repository's cited f32 sample storage. Returning the comparison beside the value
/// makes the narrowing inspectable instead of letting `parse::<f32>()` hide it.
pub(crate) fn parse_numeric_text_to_f32(raw: &str) -> Option<(f32, bool)> {
    let source = raw.trim().replace(',', ".").parse::<f64>().ok()?;
    let stored = source as f32;
    Some((stored, source.is_finite() && stored as f64 != source))
}

fn mapped_numeric_cell(row: &[String], col: Option<usize>, reduced_values: &mut usize) -> f32 {
    col.and_then(|c| row.get(c))
        .filter(|c| !c.trim().is_empty())
        .and_then(|c| parse_numeric_text_to_f32(c))
        .map(|(stored, reduced)| {
            *reduced_values += usize::from(reduced);
            stored
        })
        .unwrap_or(f32::NAN)
}

/// Everything the import dialog shows before anything is written.
#[derive(Debug, Clone, Serialize)]
pub struct TableProbe {
    /// Upper-cased headers, file order.
    pub headers: Vec<String>,
    /// Data rows (units row, when detected, excluded).
    pub n_rows: usize,
    /// Guessed role → column index; None where no alias resolved. `depth` is a guess
    /// here (Option) — the confirmed `CoreMapping` requires it.
    pub well: Option<usize>,
    pub depth: Option<usize>,
    pub cpor: Option<usize>,
    pub cperm: Option<usize>,
    pub cgd: Option<usize>,
    pub csw: Option<usize>,
    /// "number" | "text" | "empty" per column, sniffed from up to 200 data rows.
    pub column_kind: Vec<String>,
    /// Up to 5 raw data rows for the dialog's preview grid.
    pub sample_rows: Vec<Vec<String>>,
    /// Distinct well-cell values with row counts (capped at 100), when a well column
    /// was guessed. The dialog shows these so routing is confirmed, not assumed.
    pub wells: Vec<WellRowCount>,
    /// Roles ("CPOR"/"CSW") whose values read as percent (median > 1.5) — the import
    /// will divide them to v/v, and the dialog says so out loud.
    pub percent_roles: Vec<String>,
    /// "ft" / "m" when the units row or the depth header names one, else None.
    pub depth_unit_guess: Option<String>,
    /// True when the first data row was a units row (non-numeric depth cell) — skipped.
    pub units_row_skipped: bool,
}

/// Splits `s` into alphanumeric tokens and looks for a depth-unit word.
fn unit_token_guess(s: &str) -> Option<&'static str> {
    for tok in s.split(|c: char| !c.is_ascii_alphanumeric()) {
        match tok.to_ascii_uppercase().as_str() {
            "FT" | "FEET" | "FOOT" => return Some("ft"),
            "M" | "METRE" | "METRES" | "METER" | "METERS" => return Some("m"),
            _ => {}
        }
    }
    None
}

/// True when the first data row is a UNITS row (delivery-style: `,,,FEET,MD,V/V,…`):
/// the depth cell exists but does not parse as a number.
fn is_units_row(row: &[String], depth_col: usize) -> bool {
    row.get(depth_col)
        .map(|c| c.trim())
        .is_some_and(|c| !c.is_empty() && c.replace(',', ".").parse::<f32>().is_err())
}

/// Reads a core table (CSV/TXT, delimiter auto-detected) and reports everything the
/// import dialog needs to confirm the mapping. Writes nothing.
pub fn probe_core_table<P: AsRef<Path>>(path: P) -> ParseResult<TableProbe> {
    let path = path.as_ref();
    probe_core_table_unnamed(path).map_err(|error| error.named(path))
}

fn probe_core_table_unnamed<P: AsRef<Path>>(path: P) -> ParseResult<TableProbe> {
    let (headers, mut rows) = read_delimited(path)?;
    if headers.is_empty() {
        return Err(ParseError::Las("file is empty".into()));
    }

    let depth = resolve_header_index(&headers, &CORE_DEPTH_ALIASES);
    // Well column: several headers can satisfy the aliases (some exports carry both a
    // numeric WELL and a textual WELL NAME). Prefer the first candidate whose values are
    // mostly NON-numeric — a well NAME routes rows; a bare pad number usually doesn't.
    let well_candidates: Vec<usize> = (0..headers.len())
        .filter(|&i| TOPS_WELL_ALIASES.iter().any(|a| header_matches(&headers[i], a)))
        .collect();
    let mostly_text = |col: usize| -> bool {
        let mut num = 0usize;
        let mut txt = 0usize;
        for row in rows.iter().take(200) {
            let Some(cell) = row.get(col).map(|c| c.trim()).filter(|c| !c.is_empty()) else { continue };
            if cell.replace(',', ".").parse::<f32>().is_ok() { num += 1 } else { txt += 1 }
        }
        txt > num
    };
    let well = well_candidates
        .iter()
        .copied()
        .find(|&c| mostly_text(c))
        .or(well_candidates.first().copied());

    let units_row = depth.is_some_and(|d| rows.first().is_some_and(|r| is_units_row(r, d)));
    let units_cells = if units_row { Some(rows.remove(0)) } else { None };

    // Depth unit: the units row's depth cell first, else the depth header itself.
    let depth_unit_guess = depth.and_then(|d| {
        units_cells
            .as_ref()
            .and_then(|u| u.get(d))
            .and_then(|c| unit_token_guess(c))
            .or_else(|| unit_token_guess(&headers[d]))
            .map(str::to_string)
    });

    // Column kinds from up to 200 data rows.
    let column_kind: Vec<String> = (0..headers.len())
        .map(|col| {
            let mut num = 0usize;
            let mut txt = 0usize;
            for row in rows.iter().take(200) {
                let Some(cell) = row.get(col).map(|c| c.trim()).filter(|c| !c.is_empty()) else { continue };
                if cell.replace(',', ".").parse::<f32>().is_ok() { num += 1 } else { txt += 1 }
            }
            if num == 0 && txt == 0 { "empty" } else if num >= txt { "number" } else { "text" }.to_string()
        })
        .collect();

    // Distinct wells (row counts), file order, capped for the dialog.
    let mut wells: Vec<WellRowCount> = Vec::new();
    if let Some(w) = well {
        for row in &rows {
            let Some(name) = row.get(w).map(|c| c.trim()).filter(|c| !c.is_empty()) else { continue };
            if let Some(e) = wells.iter_mut().find(|e| e.name == name) {
                e.rows += 1;
            } else if wells.len() < 100 {
                wells.push(WellRowCount { name: name.to_string(), rows: 1 });
            }
        }
    }

    // Percent detection on the roles percent_to_fraction would touch.
    let median_of = |col: Option<usize>| -> Option<f32> {
        let mut vals: Vec<f32> = rows
            .iter()
            .filter_map(|r| col.and_then(|c| r.get(c)).and_then(|c| c.trim().replace(',', ".").parse::<f32>().ok()))
            .filter(|v| v.is_finite())
            .collect();
        if vals.is_empty() { return None }
        vals.sort_by(|a, b| a.partial_cmp(b).unwrap());
        Some(vals[vals.len() / 2])
    };
    let cpor = resolve_header_index(&headers, &CORE_CPOR_ALIASES);
    let csw = resolve_header_index(&headers, &CORE_CSW_ALIASES);
    let mut percent_roles = Vec::new();
    if median_of(cpor).is_some_and(|m| m > 1.5) {
        percent_roles.push("CPOR".to_string());
    }
    if median_of(csw).is_some_and(|m| m > 1.5) {
        percent_roles.push("CSW".to_string());
    }

    Ok(TableProbe {
        n_rows: rows.len(),
        sample_rows: rows.iter().take(5).cloned().collect(),
        well,
        depth,
        cpor,
        cperm: resolve_header_index(&headers, &CORE_CPERM_ALIASES),
        cgd: resolve_header_index(&headers, &CORE_CGD_ALIASES),
        csw,
        column_kind,
        wells,
        percent_roles,
        depth_unit_guess,
        units_row_skipped: units_row,
        headers,
    })
}

/// One core-table row under a confirmed mapping. `well` is the raw cell (None when the
/// mapping has no well column or the cell is blank) — the importer routes/reports it.
#[derive(Debug, Clone)]
pub struct MappedCoreRow {
    pub well: Option<String>,
    pub depth: f32,
    pub cpor: f32,
    pub cperm: f32,
    pub cgd: f32,
    pub csw: f32,
    /// Raw cells of `mapping.extras`, in that order — blank cells are `None`. Kept as
    /// TEXT on purpose: typing happens per cell at the write, so one column may hold
    /// numbers on some plugs and a remark ("below detection") on others.
    pub extras: Vec<Option<String>>,
}

/// One core table read under a confirmed mapping: the rows plus the header names of the
/// extra columns (they become the `item` of each aux row, so they travel with the data).
#[derive(Debug, Clone)]
pub struct MappedCoreTable {
    pub rows: Vec<MappedCoreRow>,
    pub extra_names: Vec<String>,
    pub precision_reduced_values: usize,
    /// How each column's percent-versus-fraction scale was settled, so the import can tell the
    /// user which the FILE declared and which SandiBumi had to guess.
    pub cpor_scale: ScaleEvidence,
    pub csw_scale: ScaleEvidence,
}

/// Extracts core rows under the dialog-confirmed `mapping`. The units row (when present)
/// is skipped by the same rule the probe used; rows whose depth cell doesn't parse are
/// dropped; CPOR/CSW get the file-wide percent→fraction conversion. Extra columns come
/// back as raw text (typed per cell at the write). Depth-unit conversion is NOT done here
/// — the importer owns it (it knows the project unit).
pub fn parse_core_table_mapped<P: AsRef<Path>>(path: P, mapping: &CoreMapping) -> ParseResult<MappedCoreTable> {
    let path = path.as_ref();
    parse_core_table_mapped_unnamed(path, mapping).map_err(|error| error.named(path))
}

fn parse_core_table_mapped_unnamed<P: AsRef<Path>>(
    path: P,
    mapping: &CoreMapping,
) -> ParseResult<MappedCoreTable> {
    let (headers, mut rows) = read_delimited(path)?;
    if mapping.depth >= headers.len() {
        return Err(ParseError::Las(format!(
            "depth column {} is out of range for this file ({} columns)",
            mapping.depth,
            headers.len()
        )));
    }
    // The units row is KEPT here rather than discarded: it is where a delivery states `%` or
    // `v/v`, and this is the route the import wizard actually takes. Removing it unread is what
    // left the percent question to a median guess on the very path a user goes through.
    let units_row: Option<Vec<String>> =
        if rows.first().is_some_and(|r| is_units_row(r, mapping.depth)) {
            Some(rows.remove(0))
        } else {
            None
        };

    let mut precision_reduced_values = 0usize;
    // Extra columns out of range for THIS file are dropped (multi-file imports confirm the
    // mapping by header name, so a file that simply lacks a column must not abort).
    let extras: Vec<usize> = mapping.extras.iter().copied().filter(|&c| c < headers.len()).collect();
    let extra_names: Vec<String> = extras.iter().map(|&c| headers[c].clone()).collect();

    let mut out: Vec<MappedCoreRow> = Vec::new();
    for row in &rows {
        let depth = mapped_numeric_cell(row, Some(mapping.depth), &mut precision_reduced_values);
        if !depth.is_finite() {
            continue;
        }
        let cpor = mapped_numeric_cell(row, mapping.cpor, &mut precision_reduced_values);
        let cperm = mapped_numeric_cell(row, mapping.cperm, &mut precision_reduced_values);
        let cgd = mapped_numeric_cell(row, mapping.cgd, &mut precision_reduced_values);
        let csw = mapped_numeric_cell(row, mapping.csw, &mut precision_reduced_values);
        let extra_cells = extras
            .iter()
            .map(|&c| {
                row.get(c).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).inspect(|raw| {
                    if parse_numeric_text_to_f32(raw).is_some_and(|(_, reduced)| reduced) {
                        precision_reduced_values += 1;
                    }
                })
            })
            .collect();
        let well = mapping
            .well
            .and_then(|c| row.get(c))
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty());
        out.push(MappedCoreRow {
            well,
            depth,
            cpor,
            cperm,
            cgd,
            csw,
            extras: extra_cells,
        });
    }
    // File-wide percent→fraction on porosity and saturation. Scope is unchanged - one decision
    // per FILE, never per well, so a well whose few plugs all sit under 1.0 can't dodge a
    // conversion the rest of the file clearly needs. What changed is the EVIDENCE: the units row
    // and the column header are consulted before the median, exactly as in `parse_core_csv`.
    let declared = |idx: Option<usize>| -> Option<FractionScale> {
        let i = idx?;
        units_row
            .as_ref()
            .and_then(|r| r.get(i))
            .and_then(|c| fraction_scale_token(c))
            .or_else(|| headers.get(i).and_then(|h| fraction_scale_token(h)))
    };
    let mut cpor: Vec<f32> = out.iter().map(|r| r.cpor).collect();
    let mut csw: Vec<f32> = out.iter().map(|r| r.csw).collect();
    let cpor_scale = percent_to_fraction_declared(&mut cpor, declared(mapping.cpor));
    let csw_scale = percent_to_fraction_declared(&mut csw, declared(mapping.csw));
    for (r, (p, s)) in out.iter_mut().zip(cpor.into_iter().zip(csw)) {
        r.cpor = p;
        r.csw = s;
    }
    Ok(MappedCoreTable { rows: out, extra_names, precision_reduced_values, cpor_scale, csw_scale })
}

#[cfg(test)]
mod encoding_tests {
    use super::*;
    use std::io::Write;

    fn write_bytes(name: &str, body: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(body).unwrap();
        path
    }

    /// AUDIT-2026-08-20 finding 80. Two consecutive `if utf16_heuristic` branches returned the
    /// same answer, the first guarded by `&& !utf8_valid` and so wholly subsumed by the second.
    /// The case that told them apart is not exotic: NUL-interleaved text IS valid UTF-8, because
    /// NUL is an ordinary UTF-8 character. So a UTF-16 file of plain ASCII satisfies BOTH
    /// conditions, and the answer must be the same either way - which is what made the first
    /// branch removable, and what this pins so a later reader cannot re-derive the wrong order.
    #[test]
    fn a_utf16_file_whose_bytes_are_also_valid_utf8_is_still_read_as_utf16() {
        // "a" then a newline, in UTF-16LE with no BOM: four bytes, even length, and the newline
        // pair sits at an even offset, which is the whole heuristic. Every byte of it is also a
        // legal UTF-8 sequence on its own, so the file satisfies both readings at once.
        let body: &[u8] = &[b'a', 0, 0x0A, 0];
        assert!(
            std::str::from_utf8(body).is_ok(),
            "the fixture only tells the two branches apart if it is genuinely valid UTF-8 too",
        );
        let path = write_bytes("sandibumi_utf16_also_valid_utf8.txt", body);
        assert!(
            matches!(detect_stream_encoding(&path).unwrap(), StreamEncoding::Utf16WholeFile),
            "the UTF-16 heuristic decides before UTF-8 validity, whatever UTF-8 validity says",
        );
        let _ = std::fs::remove_file(&path);
    }

    /// The encoding regression, byte-for-byte. A 330 KB core table that was pure ASCII except for
    /// TWO 0x95 bullets opening a lithology description was refused outright with
    /// "io error: stream did not contain valid UTF-8" — 20,000 good plugs lost to two
    /// characters in a comment field. cp1252 0x95 is "•", and the import must now simply read.
    #[test]
    fn cp1252_bullet_in_a_description_does_not_fail_the_import() {
        let mut body: Vec<u8> = b"WELL,DEPTH,CPOR,CPERM,LITH\n".to_vec();
        body.extend_from_slice(b"SANDI-1,661.0,0.266,0.415,");
        body.push(0x95); // the byte that broke it
        body.extend_from_slice(b" Sst gry f m gr fri wl srt\n");
        let path = write_bytes("sandibumi_cp1252_core.csv", &body);

        let probe = probe_core_table(&path).expect("a cp1252 byte must not fail the import");
        assert_eq!(probe.headers.len(), 5, "every column still parses");
        let text = read_text_file(&path).unwrap();
        assert!(text.contains('\u{2022}'), "0x95 must decode to a real bullet, not a replacement char");
        assert!(text.contains("Sst gry f m gr fri wl srt"), "the description survives intact");
        let _ = std::fs::remove_file(&path);
    }

    /// A BOM is authoritative and must win over the cp1252 fallback: Excel's "Unicode text"
    /// export is UTF-16LE, and decoding those bytes as cp1252 would yield NUL-riddled nonsense
    /// that parses as one giant column instead of erroring — a silently wrong import.
    /// SB-DIO-062 / SB-DIO-T95. Source: `docs/PRD_v2/21_data-io.md:1970-1978` — a text reader MUST
    /// detect UTF-8, UTF-16 in both byte orders with and without BOM, and the Windows single-byte
    /// code pages, and MUST report the encoding it chose. `DEC-053` (2026-08-17) publishes today's
    /// decode order as the declared contract and adds no further code page: BOM first, then valid
    /// UTF-8, then Windows-1252 as a fallback that cannot fail. No ambiguity rule is needed or
    /// invented, because the order is total — there is no point at which the reader picks between
    /// two candidates.
    ///
    /// The fallback's inability to fail is the FEATURE, not an accident, and is pinned as a
    /// property rather than by one example: a real 330 KB core table of pure ASCII carrying two
    /// `0x95` bullets in a comment field was refused outright by a strict decode, losing 3,045
    /// plugs to two characters. Bytes are interpreted, never rejected.
    #[test]
    fn the_declared_text_encoding_inventory_is_total_and_every_file_reports_the_encoding_it_was_read_as(
    ) {
        let payload = "WELL,DEPTH\nSANDI-1,10.5\n";
        let utf16 = |be: bool, bom: bool| -> Vec<u8> {
            let mut out: Vec<u8> = Vec::new();
            if bom {
                out.extend_from_slice(if be { &[0xFE, 0xFF] } else { &[0xFF, 0xFE] });
            }
            for unit in payload.encode_utf16() {
                out.extend_from_slice(&if be { unit.to_be_bytes() } else { unit.to_le_bytes() });
            }
            out
        };
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(payload.as_bytes());

        // A. Every member of the declared inventory is detected AND reported by its declared name.
        //    Reporting is half the requirement: a reader that silently guesses right is still
        //    wrong, because a UTF-16 LAS read as UTF-8 presents as "this is not a LAS file" and
        //    sends the user to the wrong problem. Without this arm a reader that returned one
        //    fixed label for everything would pass.
        let declared: Vec<(&str, Vec<u8>)> = vec![
            ("UTF-8 with BOM", utf8_bom),
            ("UTF-16LE with BOM", utf16(false, true)),
            ("UTF-16BE with BOM", utf16(true, true)),
            ("UTF-16LE without BOM", utf16(false, false)),
            ("UTF-16BE without BOM", utf16(true, false)),
            ("UTF-8", payload.as_bytes().to_vec()),
        ];
        for (expected, bytes) in &declared {
            let path = write_bytes(&format!("sandibumi_enc_{}.csv", expected.replace(' ', "_")), bytes);
            let decoded = read_text_file_with_encoding(&path).unwrap();
            assert_eq!(
                &decoded.encoding, expected,
                "the reader must report the encoding it chose, not merely decode correctly"
            );
            assert!(
                decoded.text.starts_with("WELL"),
                "{expected}: a BOM must be stripped and the payload decoded, got {:?}",
                decoded.text.chars().take(12).collect::<String>()
            );
        }

        // B. The fallback CANNOT FAIL, pinned as a property over every possible byte rather than by
        //    one bullet character. This is what makes bytes interpreted rather than rejected; a
        //    future "stricter" reader would pass a test that only checked the happy path.
        let every_byte: Vec<u8> = (0u8..=255).collect();
        let path = write_bytes("sandibumi_enc_every_byte.csv", &every_byte);
        let decoded = read_text_file_with_encoding(&path)
            .expect("the declared fallback must decode any byte sequence rather than erroring");
        assert_eq!(
            decoded.encoding, "Windows-1252",
            "an arbitrary byte sequence falls to the declared single-byte page"
        );
        assert!(
            !decoded.text.is_empty(),
            "every byte maps to some character in the fallback page"
        );

        // C. The order is TOTAL: a declared BOM is believed over content sniffing. Same bytes, one
        //    with a BOM and one without, must report DIFFERENT encodings - which fails a reader
        //    that ignores the BOM and sniffs everything, and equally one that ignores content and
        //    only ever honours a BOM.
        let with_bom = write_bytes("sandibumi_enc_order_bom.csv", &utf16(false, true));
        let without_bom = write_bytes("sandibumi_enc_order_sniff.csv", &utf16(false, false));
        assert_eq!(read_text_file_with_encoding(&with_bom).unwrap().encoding, "UTF-16LE with BOM");
        assert_eq!(
            read_text_file_with_encoding(&without_bom).unwrap().encoding,
            "UTF-16LE without BOM",
            "detection must still reach a BOM-less UTF-16 file - the failure this requirement names"
        );
    }
    /// SB-DIO-010 / SB-DIO-T15. Source: `DEC-029` (2026-08-17) — keep the rule, move the proof.
    /// The depth index is whichever column the FILE declares, never an assumed first column, and it
    /// is proven on the formats the pilot actually imports rather than on a Geolog flat-ASCII file
    /// the product does not read. `parse_las_2_all_with_null_rules` passes `positional: Some(0)` to
    /// `resolve_index_column`, so column zero is a FALLBACK and a declared index must beat it.
    ///
    /// The failure this prevents is silent: assuming column one on a file that declares otherwise
    /// reads a curve's values as depths, which shifts every other curve against depth and still
    /// plots.
    #[test]
    fn the_depth_index_is_the_column_the_file_declares_not_the_first_one() {
        fn parse_depths(curves: &[&str], rows: &[&str], tag: &str) -> Vec<f32> {
            let mut las = String::from(
                "~Version Information\nVERS. 2.0\nWRAP. NO\n~Well Information\nWELL. SANDI-IDX\nNULL. -999.25\n~Curve Information\n",
            );
            for c in curves {
                las.push_str(&format!("{c} : curve\n"));
            }
            las.push_str("~ASCII\n");
            for r in rows {
                las.push_str(r);
                las.push('\n');
            }
            let path = std::env::temp_dir().join(format!("sandibumi-idx-{tag}-{}.las", std::process::id()));
            std::fs::write(&path, las).unwrap();
            let parsed = parse_las_2_all(&path).expect("the fixture is a well-formed LAS 2.0 file");
            let _ = std::fs::remove_file(&path);
            parsed.depth
        }

        // A. The declaration is NOT first. DEPT sits in column 1, so the index must be read from
        //    there. If the reader assumed column zero it would read GR's values as depths - and
        //    the two are deliberately far apart so that mistake cannot pass as rounding.
        let declared_second = parse_depths(
            &["GR.GAPI", "DEPT.M", "NPHI.V/V"],
            &["55.0 1000.0 0.25", "60.0 1000.5 0.26", "65.0 1001.0 0.27"],
            "second",
        );
        assert_eq!(
            declared_second,
            vec![1000.0f32, 1000.5, 1001.0],
            "the index must come from the declared DEPT column, not from column one"
        );

        // B. The declaration IS first. Pinned from this side too, because a reader that had simply
        //    stopped honouring the positional fallback - or that always took the LAST alias match -
        //    would satisfy arm A while breaking every ordinary file.
        let declared_first = parse_depths(
            &["DEPT.M", "GR.GAPI", "NPHI.V/V"],
            &["2000.0 55.0 0.25", "2000.5 60.0 0.26"],
            "first",
        );
        assert_eq!(
            declared_first,
            vec![2000.0f32, 2000.5],
            "an ordinary depth-first file must still resolve to its own first column"
        );
    }
    #[test]
    fn boms_are_honoured_utf8_and_utf16() {
        let mut u8bom: Vec<u8> = vec![0xEF, 0xBB, 0xBF];
        u8bom.extend_from_slice("WELL,DEPTH\nSANDI-1,10.5\n".as_bytes());
        let p1 = write_bytes("sandibumi_bom8.csv", &u8bom);
        let t1 = read_text_file(&p1).unwrap();
        assert!(t1.starts_with("WELL"), "the UTF-8 BOM must be stripped, not parsed as a header char");

        let mut u16le: Vec<u8> = vec![0xFF, 0xFE];
        for u in "WELL,DEPTH\nSANDI-1,10.5\n".encode_utf16() {
            u16le.extend_from_slice(&u.to_le_bytes());
        }
        let p2 = write_bytes("sandibumi_bom16.csv", &u16le);
        let t2 = read_text_file(&p2).unwrap();
        assert!(t2.starts_with("WELL,DEPTH"), "UTF-16LE must decode as text, got {:?}", &t2[..t2.len().min(24)]);
        assert!(!t2.contains('\u{0}'), "must not fall through to cp1252 and leave NULs");

        let probe = probe_core_table(&p2).expect("a UTF-16 export must import");
        assert_eq!(probe.headers.len(), 2);
        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
    }

    /// Probe against the real core delivery that reported this bug — a 330 KB table, pure
    /// ASCII apart from two 0x95 bullets in a lithology description, which the old reader
    /// refused outright. Ignored, and skipped with a printed reason when no core folder is
    /// configured (`SANDIBUMI_FIELD_FIXTURES/core/`). Run with:
    ///   cargo test parsers::encoding_tests::probe_real_field_core -- --ignored --nocapture
    #[test]
    #[ignore]
    fn probe_real_field_core() {
        let Some(path) = crate::field_fixtures::core_table() else {
            crate::field_fixtures::skip("probe_real_field_core", 0, 1);
            return;
        };
        let path = path.to_string_lossy().into_owned();
        let p = probe_core_table(&path).expect("the real file must import");
        eprintln!("headers ({}): {:?}", p.headers.len(), p.headers);
        eprintln!("data rows: {}", p.n_rows);
        eprintln!(
            "roles  well={:?} depth={:?} cpor={:?} cperm={:?} cgd={:?} csw={:?}",
            p.well, p.depth, p.cpor, p.cperm, p.cgd, p.csw
        );
        eprintln!("percent roles: {:?}  depth unit: {:?}", p.percent_roles, p.depth_unit_guess);
        eprintln!("wells routed: {}", p.wells.len());
        for w in p.wells.iter().take(8) {
            eprintln!("   {:?}", w);
        }
    }

    /// Plain UTF-8 (the common case) must be untouched by the fallback — including real
    /// multi-byte characters, which cp1252 decoding would mangle into mojibake.
    #[test]
    fn valid_utf8_is_passed_through_unchanged() {
        let body = "WELL,DEPTH,NOTE\nSANDI-1,10.5,µ-porosity 30°C – ok\n";
        let path = write_bytes("sandibumi_utf8.csv", body.as_bytes());
        assert_eq!(read_text_file(&path).unwrap(), body);
        let _ = std::fs::remove_file(&path);
    }

    /// SUPPORTING REGRESSION — the mandatory decoder and shared LAS parser must hand the
    /// product ingestion layer the exact evidence it needs for SB-INS-T21/T22. Acceptance is
    /// owned by the product-path tests in `ingest.rs` and `parameter_pack.rs`.
    #[test]
    fn raw_unit_spellings_and_decoded_encoding_survive_the_shared_parser_before_registry_interpretation() {
        let mut body = b"~VERSION\nVERS. 2.0 :\n~WELL\nNULL. -999.25 :\n~CURVE\n\
                         DEPT.M :\nRAW_A.mV :\nRAW_B.mv :\n".to_vec();
        body.extend_from_slice(b"# CP1252 punctuation ");
        body.push(0x92);
        body.extend_from_slice(b" retained\n~ASCII\n1000.0 1.0 2.0\n");
        let path = write_bytes("sandibumi_raw_unit_encoding.las", &body);

        let decoded = read_text_file_with_encoding(&path).expect("the mandatory decoder reports encoding");
        assert_eq!(decoded.encoding, "Windows-1252");
        assert!(decoded.text.contains('\u{2019}'), "CP1252 byte 0x92 is retained as its decoded character");

        let columns = parse_las_2(&path).expect("standard LAS view reads the same decoded delivery");
        assert_eq!(columns.text_encoding, "Windows-1252");
        let frame = parse_las_2_all(&path).expect("generic LAS view retains every raw curve");
        let units = frame
            .curves
            .iter()
            .map(|curve| curve.unit.as_deref())
            .collect::<Vec<_>>();
        assert_eq!(units, [Some("mV"), Some("mv")]);

        let first = crate::curves::resolve_unit_token(units[0].unwrap()).unwrap();
        assert_eq!(first.canonical_unit, "mV");
        assert!(
            crate::curves::resolve_unit_token(units[1].unwrap()).is_none(),
            "the parser preserves `mv`, but no explicit registry alias interprets it"
        );

        std::fs::remove_file(&path).expect("remove isolated encoding fixture");
    }
}

#[cfg(test)]
mod tops_aux_tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    fn temp(name: &str, body: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(name);
        let mut f = File::create(&path).unwrap();
        f.write_all(body.as_bytes()).unwrap();
        path
    }

    #[test]
    fn tops_csv_multiwell_aliases() {
        let p = temp(
            "arshilla_tops_test.csv",
            "# exported tops\nWell Name,Surface,MD\nSANDI-1,TOP_A,1000.5\nSANDI-1,TOP_B,1100.0\nSANDI-2,TOP_A,1010.0\n,BAD_ROW,\n",
        );
        let (has_well, unit, recs) = parse_tops_file(&p).unwrap();
        std::fs::remove_file(&p).ok();
        assert!(has_well, "multi-well file has a WELL column");
        assert_eq!(unit, None, "a bare MD header declares no unit");
        assert_eq!(recs.len(), 3, "row without depth skipped");
        assert_eq!(recs[0].well.as_deref(), Some("SANDI-1"));
        assert_eq!(recs[2].well.as_deref(), Some("SANDI-2"));
        assert_eq!(recs[1].top_name, "TOP_B");
        assert!((recs[1].depth - 1100.0).abs() < 1e-3);
    }

    /// `pandas.to_csv(na_rep='NaN')` and `np.savetxt` write a literal `NaN` for a missing marker,
    /// and `f32::from_str` parses it happily. Nothing between the parser and `db::upsert_top`
    /// tested finiteness, so the NaN reached Auto-correlate's `markers.sort_by(partial_cmp
    /// .unwrap())` and panicked it — while the DB mutex was held, poisoning it for the rest of
    /// the session. An unorderable depth is not a top, so the row is dropped at the door.
    #[test]
    fn tops_csv_drops_nonfinite_depths() {
        let p = temp(
            "arshilla_tops_nonfinite_test.csv",
            "Well Name,Surface,MD\n\
             SANDI-1,TOP_A,1000.5\n\
             SANDI-1,TOP_MISSING,NaN\n\
             SANDI-1,TOP_NAN_LOWER,nan\n\
             SANDI-1,TOP_INF,inf\n\
             SANDI-1,TOP_OVERFLOW,1.0E+40\n\
             SANDI-1,TOP_B,1100.0\n",
        );
        let (_, _, recs) = parse_tops_file(&p).unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(recs.len(), 2, "only the two real tops survive, got {recs:?}");
        assert!(
            recs.iter().all(|r| r.depth.is_finite()),
            "no non-finite depth may be stored, got {:?}",
            recs.iter().map(|r| r.depth).collect::<Vec<_>>()
        );
        let names: Vec<&str> = recs.iter().map(|r| r.top_name.as_str()).collect();
        assert_eq!(names, ["TOP_A", "TOP_B"]);
    }

    #[test]
    fn tops_txt_headerless_whitespace() {
        let p = temp("arshilla_tops_test.txt", "TOP_A  1000.5\nTOP_B\t1100\n");
        let (has_well, _unit, recs) = parse_tops_file(&p).unwrap();
        std::fs::remove_file(&p).ok();
        assert!(!has_well, "headerless 2-column file has no WELL column");
        assert_eq!(recs.len(), 2);
        assert!(recs[0].well.is_none());
        assert_eq!(recs[0].top_name, "TOP_A");
        assert!((recs[1].depth - 1100.0).abs() < 1e-3);
    }

    #[test]
    fn interval_file_xrd_mixed_types() {
        let p = temp(
            "arshilla_xrd_test.csv",
            "Depth,Quartz,Illite,Remarks\n2000.0,45.2,12.1,clean\n2001.0,40.0,,silty\n",
        );
        let d = parse_interval_file(&p).unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(d.items, vec!["QUARTZ", "ILLITE", "REMARKS"]);
        assert_eq!(d.rows.len(), 2);
        assert_eq!(d.rows[0].0, 2000.0);
        assert!(d.rows[0].1.is_none(), "no BASE column means point rows");
        assert_eq!(d.rows[1].2[1], None, "empty cell stays None");
        assert_eq!(d.rows[1].2[2].as_deref(), Some("silty"));
    }

    #[test]
    fn interval_file_perforation_intervals() {
        let p = temp(
            "arshilla_perf_test.csv",
            "FROM,TO,STATUS\n2050.0,2055.0,OPEN\n2100.0,2104.0,SQUEEZED\n",
        );
        let d = parse_interval_file(&p).unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(d.items, vec!["STATUS"]);
        assert_eq!(d.rows[0].1, Some(2055.0));
        assert_eq!(d.rows[1].2[0].as_deref(), Some("SQUEEZED"));
    }
}

#[cfg(test)]
mod las_depth_tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    fn temp(name: &str, body: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(name);
        let mut f = File::create(&path).unwrap();
        f.write_all(body.as_bytes()).unwrap();
        path
    }

    fn rust_sources() -> Vec<(std::path::PathBuf, String)> {
        fn collect(dir: &std::path::Path, paths: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read Rust source directory") {
                let path = entry.expect("read Rust source entry").path();
                if path.is_dir() {
                    collect(&path, paths);
                } else if path.extension().and_then(|extension| extension.to_str()) == Some("rs") {
                    paths.push(path);
                }
            }
        }

        let mut paths = Vec::new();
        collect(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut paths,
        );
        paths.sort();
        paths
            .into_iter()
            .map(|path| {
                let source = read_text_file(&path).expect("mandatory decoder reads Rust source");
                (path, source)
            })
            .collect()
    }

    // Build a CurveColumns whose companion curves carry their row index as a marker value, so
    // a test can prove the companion columns were filtered in lockstep with the depth column.
    fn cols_from(depth: Vec<f32>) -> CurveColumns {
        let seq: Vec<f32> = (0..depth.len()).map(|i| i as f32).collect();
        CurveColumns {
            standard_sources: Default::default(),
            well_name: None,
            well_headers: Vec::new(),
            las_version: None,
            unread_sections: Vec::new(),
            section_policy: LAS_SECTION_POLICY_ID.to_string(),
            section_handling: Vec::new(),
            text_encoding: "test fixture".into(),
            depth_unit: None,
            declared_step: None,
            declared_step_mismatch_note: None,
            depth,
            gr: seq.clone(),
            res: seq.clone(),
            nphi: seq.clone(),
            rhob: seq.clone(),
            dt: seq.clone(),
            sp: seq,
            raw_curves: Vec::new(),
            alias_decisions: Vec::new(),
            null_resolutions: Vec::new(),
            index_resolution: None,
            unit_designations: Vec::new(),
            undeclared_sentinel_candidates: Vec::new(),
        }
    }

    /// SB-DIO-004 / SB-DIO-T06..T08. The relative tolerance and its 1.0 floor are
    /// specified in `docs/PRD_v2/21_data-io.md` §5.2. Recognition changes a matched
    /// sentinel to the internal missing representation; it never canonicalises one
    /// finite sentinel into another finite value.
    #[test]
    fn null_recognition_is_one_relative_tolerance_transform_and_recognition_never_rewrites() {
        let helper_signature = ["fn matches", "_null("].concat();
        let relative_transform = [
            "(v - null).abs() <= null.abs().max(1.0) * NULL_REL_",
            "TOLERANCE",
        ]
        .concat();
        let retired_absolute_form = ["f32::", "EPSILON"].concat();
        let sources = rust_sources();
        let owners: Vec<_> = sources
            .iter()
            .filter(|(_, source)| source.contains(&helper_signature))
            .collect();
        assert_eq!(
            owners.len(),
            1,
            "the Rust source tree must have exactly one null-comparison helper owner: {:?}",
            owners.iter().map(|(path, _)| path).collect::<Vec<_>>()
        );
        assert_eq!(
            owners[0].0.file_name().and_then(|name| name.to_str()),
            Some("parsers.rs"),
            "null recognition belongs to the mandatory parser boundary"
        );
        assert_eq!(
            owners[0].1.matches(&relative_transform).count(),
            1,
            "the one owner must contain the cited relative transform exactly once"
        );
        assert!(
            !owners[0].1.contains(&retired_absolute_form),
            "the retired absolute epsilon comparison must stay absent from parsers.rs"
        );

        let represented = (-999.250_06_f32 as f64) as f32;
        assert!(is_las_null(represented), "one f32/f64 representation change stays within tolerance");
        assert!(is_las_null(-999.251), "the relative tolerance accepts a nearby formatter result");
        assert!(!is_las_null(-999.20), "a nearby real reading outside the tolerance must survive");

        let body = "~VERSION\nVERS. 2.0 :\n~WELL\nNULL. -12345 :\nWELL. SANDI-NULL :\n\
                    ~CURVE\nDEPT.M :\nGR.API :\n~ASCII\n1000 -12345.1\n1001 -12344.0\n";
        let p = temp("sandibumi_relative_null_test.las", body);
        let cols = parse_las_2(&p).unwrap();
        std::fs::remove_file(&p).ok();
        assert!(cols.gr[0].is_nan(), "a declared near-sentinel becomes the internal absent value");
        assert_eq!(cols.gr[1], -12344.0, "recognition must not rewrite a surviving value to another sentinel");
    }

    /// SB-DIO-005 / SB-DIO-T09. `-999`, `-999.25` and `-32767` are the cited
    /// per-channel conventions in `docs/PRD_v2/21_data-io.md` §5.2.
    #[test]
    fn two_channels_with_different_plural_nulls_are_screened_against_their_own_values_only() {
        let body = "~VERSION\nVERS. 2.0 :\n~WELL\nNULL. -999.25 :\nWELL. NULLS :\n\
                    ~CURVE\nDEPT.M :\nA.UNIT :\nB.UNIT :\n~ASCII\n\
                    1000.0 -999 -999\n1000.5 -999.25 -999.25\n1001.0 -32767 -32767\n";
        let path = temp("sandibumi_per_channel_plural_nulls.las", body);
        let channel_nulls = ChannelNullValues::from([
            ("A".into(), ChannelNullMode::Values(vec![-999.0, -999.25])),
            ("B".into(), ChannelNullMode::Values(vec![-32767.0])),
        ]);
        let frame = parse_las_2_all_with_channel_nulls(&path, &channel_nulls).unwrap();
        let columns = parse_las_2_with_channel_nulls(&path, &channel_nulls).unwrap();
        std::fs::remove_file(&path).ok();
        let assert_reader = |reader: &str, curves: &[RawLasCurve]| {
            let a = &curves.iter().find(|curve| curve.mnemonic == "A").unwrap().values;
            let b = &curves.iter().find(|curve| curve.mnemonic == "B").unwrap().values;

            assert!(
                a[0].is_nan() && a[1].is_nan(),
                "{reader}: both nulls declared for A are active"
            );
            assert_eq!(a[2], -32767.0, "{reader}: B's null remains a real value on A");
            assert_eq!(b[0], -999.0, "{reader}: A's first null remains a real value on B");
            assert_eq!(
                b[1],
                -999.25,
                "{reader}: A's second and the LAS-global null remain real on overridden B"
            );
            assert!(b[2].is_nan(), "{reader}: B's own null is screened");
        };
        assert_reader("all-curves reader", &frame.curves);
        assert_reader("standard reader", &columns.raw_curves);
    }

    /// SB-DIO-006 / SB-DIO-T10. The six-name Weatherford CXD shape and its explicit
    /// no-null declaration are cited in `docs/PRD_v2/21_data-io.md` §5.2.
    #[test]
    fn one_null_exception_entry_keeps_all_six_name_patterns_active_and_no_null_is_not_unset() {
        let names: Vec<String> = ["WF1I", "WF2I", "WF3T", "WF4T", "WF5R", "WF6R"]
            .iter()
            .map(|name| name.to_string())
            .collect();
        let document = serde_json::json!([{
            "names": names.iter().map(|name| format!("^{name}$")).collect::<Vec<_>>(),
            "nulls": "NoNull"
        }]);
        let rules: Vec<NullExceptionRule> = serde_json::from_value(document)
            .expect("the one-entry many-to-many rule document must load");
        assert_eq!(rules.len(), 1, "six patterns remain one rule entry");
        let rule = rules.into_iter().next().unwrap();
        assert_eq!(rule.names.len(), 6, "the loader must not flatten or drop name patterns");
        let mut channels = names.clone();
        channels.push("OTHER".into());
        let resolved = resolve_null_exception_rules(&channels, &[rule.clone()]).unwrap();
        assert_eq!(resolved.len(), 6, "none of the six patterns may be dropped");
        assert!(names.iter().all(|name| matches!(
            resolved.get(name),
            Some(ChannelNullMode::NoNull(NoNullMarker::NoNull))
        )));
        assert!(!resolved.contains_key("OTHER"));

        let body = "~VERSION\nVERS. 2.0 :\n~WELL\nNULL. -999.25 :\nWELL. NO-NULL :\n\
                    ~CURVE\nDEPT.M :\nWF1I.UNIT :\n~ASCII\n1000.0 -999.25\n";
        let path = temp("sandibumi_many_to_many_no_null.las", body);
        let screened = parse_las_2_all(&path).unwrap();
        assert!(screened.curves[0].values[0].is_nan(), "unset uses normal LAS screening");
        let excepted = parse_las_2_all_with_null_rules(&path, &ChannelNullValues::new(), &[rule]).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(
            excepted.curves[0].values[0],
            -999.25,
            "NoNull is explicit and preserves the genuine amplitude"
        );
    }

    /// CHARACTERIZATION — SB-DIO-008 / SB-DIO-T12/T13. The coverage rule and
    /// strictly-greater tie-break are characterized as requested by chapter §6; the
    /// declared deep-resistivity priority comes from chapter §5.3. Fixture values are
    /// row markers, not petrophysical expected values.
    #[test]
    fn characterizes_greater_finite_coverage_as_winner_and_an_equal_coverage_tie_as_declared_alias_priority() {
        let populated_body = "~VERSION\nVERS. 2.0 :\n~WELL\nNULL. -999.25 :\nWELL. COVERAGE :\n\
                              ~CURVE\nDEPT.M :\nNPHIED.V/V :\nNPHI_LS.V/V :\n~ASCII\n\
                              1000.0 -999.25 0.20\n1000.5 -999.25 0.21\n";
        let populated_path = temp("sandibumi_alias_greater_coverage.las", populated_body);
        let populated = parse_las_2(&populated_path).unwrap();
        std::fs::remove_file(&populated_path).ok();
        assert_eq!(
            populated.nphi,
            vec![0.20, 0.21],
            "the populated later alias wins over the all-null earlier alias"
        );

        assert_eq!(
            &RES_ALIASES[..2],
            &["RES_DEEP", "RESD"],
            "the tie expectation is the chapter's declared alias priority"
        );
        let tied_body = "~VERSION\nVERS. 2.0 :\n~WELL\nNULL. -999.25 :\nWELL. TIE :\n\
                         ~CURVE\nDEPT.M :\nRESD.OHMM :\nRES_DEEP.OHMM :\n~ASCII\n\
                         1000.0 101.0 11.0\n1000.5 102.0 12.0\n";
        let tied_path = temp("sandibumi_alias_equal_coverage.las", tied_body);
        let first = parse_las_2(&tied_path).unwrap();
        let second = parse_las_2(&tied_path).unwrap();
        std::fs::remove_file(&tied_path).ok();
        assert_eq!(
            first.res,
            vec![11.0, 12.0],
            "equal coverage follows alias priority even when source-column order is reversed"
        );
        assert_eq!(second.res, first.res, "re-importing the same tie makes the identical choice");
    }

    /// Supporting evidence for SB-DIO-011. The three index lists documented in chapter §5.3
    /// cite that source and preserve Geolog's separate reference/welltie namespaces. The
    /// deviation list's citation gap this docstring once recorded is closed: DEC-076 signed
    /// the DRAFT_DIO011 attributions, and the mechanical discovery test below now finds
    /// EVERY index-bearing list rather than enumerating three by name.
    #[test]
    fn the_three_documented_index_alias_lists_cite_their_sources_and_tvd_is_not_in_an_md_namespace() {
        let source = include_str!("parsers.rs");
        for declaration in [
            "Source: `docs/PRD_v2/21_data-io.md` §5.3, LAS-path aliases",
            "Source: `docs/PRD_v2/21_data-io.md` §5.3, core-table path",
            "Source: `docs/PRD_v2/21_data-io.md` §5.3. MD-like tops labels",
        ] {
            assert!(source.contains(declaration), "missing source comment: {declaration}");
        }
        assert!(!DEPTH_ALIASES.contains(&"TVD"));
        assert!(!CORE_DEPTH_ALIASES.contains(&"TVD"));
        assert!(!TOPS_MD_ALIASES.contains(&"TVD"));
        assert_eq!(TOPS_TVD_ALIASES, ["TVD"], "TVD stays supported in its own namespace");
    }

    /// CORRECTNESS — SB-DIO-011 / T17 in its DEC-076 form. Index-bearing alias lists are
    /// DISCOVERED from the source, never enumerated by name: any `*_ALIASES` constant whose
    /// members include a depth-bearing token must carry a `Source:` comment, so a new list
    /// cannot ship uncited the way `DEV_MD_ALIASES` once did — and the discovery is pinned
    /// from both sides by asserting it actually finds the seven known lists. The TVD
    /// negative controls above are untouched: `DEV_MD_ALIASES` and the aux interval lists
    /// must never admit TVD (`21_data-io.md:690` records TOPS admitting it as a defect).
    #[test]
    fn every_index_bearing_alias_list_is_discovered_mechanically_and_cites_its_source() {
        // The whole file is scanned: `#[cfg(test)]` modules are interleaved through this
        // file, and no test declares a `const *_ALIASES`, so a whole-file scan discovers
        // every production list without an early cut at the first test module.
        let production = include_str!("parsers.rs");
        let depth_tokens = [
            "\"DEPT\"",
            "\"DEPTH\"",
            "\"MD\"",
            "\"MEASURED_DEPTH\"",
            "\"TOP_MD\"",
            "\"BASE_MD\"",
            "\"TVD\"",
        ];
        let lines: Vec<&str> = production.lines().collect();
        let mut discovered: Vec<String> = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            if !trimmed.starts_with("const ") || !trimmed.contains("_ALIASES") {
                continue;
            }
            let name = trimmed
                .trim_start_matches("const ")
                .split(':')
                .next()
                .expect("a const declaration names its constant")
                .trim()
                .to_string();
            // A declaration's member list may wrap onto the next line.
            let mut declaration = (*line).to_string();
            if let Some(next) = lines.get(index + 1) {
                declaration.push_str(next);
            }
            if !depth_tokens.iter().any(|token| declaration.contains(token)) {
                continue;
            }
            let lookback_start = index.saturating_sub(9);
            let has_source = lines[lookback_start..index]
                .iter()
                .any(|preceding| preceding.trim_start().starts_with("// Source:"));
            assert!(
                has_source,
                "index-bearing alias list {name} has no Source: comment — a depth-resolving \
                 list cannot ship uncited (SB-DIO-011/DEC-076)"
            );
            discovered.push(name);
        }
        // The discovery itself is proven, not assumed: it must find every known
        // index-bearing list, including the two aux interval lists the old three-list
        // enumeration missed entirely.
        for expected in [
            "DEPTH_ALIASES",
            "CORE_DEPTH_ALIASES",
            "TOPS_MD_ALIASES",
            "TOPS_TVD_ALIASES",
            "DEV_MD_ALIASES",
            "AUX_TOP_ALIASES",
            "AUX_BASE_ALIASES",
        ] {
            assert!(
                discovered.iter().any(|name| name == expected),
                "the mechanical discovery must find {expected}; found {discovered:?}"
            );
        }
        assert!(
            !DEV_MD_ALIASES.contains(&"TVD") && !AUX_TOP_ALIASES.contains(&"TVD"),
            "the TVD exclusion holds on the newly cited lists too"
        );
    }

    #[test]
    fn sanitize_drops_nonfinite_and_duplicate_depths() {
        // depths: 2000, NaN, 2001, 2000 (dup of row 0), 2002 → keep rows 0, 2, 4.
        let mut c = cols_from(vec![2000.0, f32::NAN, 2001.0, 2000.0, 2002.0]);
        let rep = sanitize_curve_columns(&mut c);
        assert_eq!(rep.nonfinite, 1, "one NaN depth dropped");
        assert_eq!(rep.duplicate, 1, "one duplicate depth dropped");
        assert!(!rep.is_clean());
        assert_eq!(c.depth, vec![2000.0, 2001.0, 2002.0]);
        // Companion columns must follow the same kept indices (0, 2, 4), not slide.
        assert_eq!(c.gr, vec![0.0, 2.0, 4.0]);
        assert_eq!(c.sp, vec![0.0, 2.0, 4.0]);
    }

    #[test]
    fn sanitize_leaves_clean_columns_untouched() {
        let mut c = cols_from(vec![2000.0, 2000.5, 2001.0]);
        let rep = sanitize_curve_columns(&mut c);
        assert!(rep.is_clean() && rep.total() == 0);
        assert_eq!(c.depth.len(), 3);
        assert_eq!(c.gr, vec![0.0, 1.0, 2.0]);
    }

    #[test]
    fn parse_las_2_tdep_index_populates_depth() {
        // Index mnemonic is TDEP (Schlumberger), not DEPT/DEPTH; -999.25 sentinel in GR.
        let body = "~VERSION\nVERS. 2.0 :\n~WELL\nNULL. -999.25 :\nWELL. XX : NAME\n\
                    ~CURVE\nTDEP.M :\nGR.API :\n~ASCII\n2000.0 55.0\n2000.5 60.0\n2001.0 -999.25\n";
        let p = temp("arshilla_tdep_test.las", body);
        let cols = parse_las_2(&p).unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(cols.depth.len(), 3);
        assert!(
            cols.depth.iter().all(|d| d.is_finite()),
            "a TDEP-indexed file must populate depth, got {:?}",
            cols.depth
        );
        assert!((cols.depth[2] - 2001.0).abs() < 1e-3);
        assert!(cols.gr[2].is_nan(), "-999.25 sentinel must map to NaN");
    }

    /// `f32::from_str` returns `Ok(inf)` for an overflowing cell like `1.0E+40` and for the
    /// literal tokens `inf`/`-inf`. Everything downstream screens for missing with `is_nan()`
    /// only (`modules::is_missing`), so an infinity used to survive into the compute cores, where
    /// `inf - inf` made a z-score NaN and panicked the KNN neighbour sort on `partial_cmp`. The
    /// DLIS importer already stripped exactly this; the LAS path did not.
    #[test]
    fn parse_las_2_maps_nonfinite_values_to_missing() {
        let body = "~VERSION\nVERS. 2.0 :\n~WELL\nNULL. -999.25 :\nWELL. XX : NAME\n\
                    ~CURVE\nDEPT.M :\nGR.API :\n~ASCII\n\
                    2000.0 55.0\n2000.5 1.0E+40\n2001.0 -inf\n2001.5 60.0\n";
        let p = temp("arshilla_nonfinite_value_test.las", body);
        let cols = parse_las_2(&p).unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(cols.depth.len(), 4, "no ROW is dropped — only the value reads missing");
        assert!(cols.gr[1].is_nan(), "1.0E+40 overflows to +inf and must read missing");
        assert!(cols.gr[2].is_nan(), "the literal token -inf must read missing");
        assert!(
            cols.gr.iter().all(|v| v.is_nan() || v.is_finite()),
            "no infinity may survive the importer, got {:?}",
            cols.gr
        );
        assert!((cols.gr[0] - 55.0).abs() < 1e-3, "good values are untouched");
        assert!((cols.gr[3] - 60.0).abs() < 1e-3);
    }

    /// The primary LAS parse is also the full-curve parse used by ingest. Retaining a
    /// non-standard channel here prevents the normal import path from reopening a large file.
    #[test]
    fn primary_las_parse_retains_every_non_index_curve() {
        let path = std::env::temp_dir().join("sandibumi-primary-full-curve.las");
        std::fs::write(
            &path,
            "~VERSION\nVERS. 2.0 :\n~WELL\nWELL .        JM-101 WEST : well name\n~CURVE\nDEPT.M : depth\nGR.GAPI : gamma\nPEF.B/E : photoelectric\n~ASCII\n1000.0 50.0 5.1\n1000.5 51.0 -999.25\n",
        )
        .unwrap();
        let parsed = parse_las_2(&path).unwrap();
        std::fs::remove_file(&path).ok();

        assert_eq!(parsed.well_name.as_deref(), Some("JM-101 WEST"));
        let pef = parsed
            .raw_curves
            .iter()
            .find(|curve| curve.mnemonic == "PEF")
            .expect("PEF retained");
        assert_eq!(pef.unit.as_deref(), Some("B/E"));
        assert_eq!(pef.values[0], 5.1);
        assert!(
            pef.values[1].is_nan(),
            "LAS null semantics apply once in the primary parse"
        );
    }

    /// SB-DIO-053 / SB-DIO-T75. CORRECTNESS.
    /// Source: `docs/PRD_v2/21_data-io.md` sections 4.9 and 6.9 require an unmapped
    /// `~W` mnemonic to survive verbatim while documented mappings remain explicit.
    #[test]
    fn an_unmapped_las_well_header_is_carried_verbatim_beside_an_explicitly_mapped_header() {
        let unknown = "  XHDR .TXT  SOURCE VALUE : delivery-owned extension";
        let body = format!(
            "~VERSION\nVERS. 2.0 :\n~WELL\nWELL. HEADER-PRESERVATION-CONTROL : source identity\nCOUNT. SOURCE-DECLARED : country\n{unknown}\nNULL. -999.25 : null\n~CURVE\nDEPT.M : depth\nGR.GAPI : gamma\n~ASCII\n1000 50\n"
        );
        let path = temp("well-header-preservation-control.las", &body);

        let primary = parse_las_2(&path).expect("the primary LAS reader accepts the fixture");
        let full = parse_las_2_all(&path).expect("the full-curve LAS reader accepts the fixture");
        let conn = duckdb::Connection::open_in_memory().unwrap();
        crate::db::create_schema(&conn).unwrap();
        crate::units::set_project_depth_unit(&conn, crate::units::DepthUnit::Metres).unwrap();
        let imported = crate::ingest::import_las_files_with(
            &conn,
            &[path.to_string_lossy().into_owned()],
            None,
            &crate::ingest::LasImportOptions::default(),
        )
        .remove(0);
        std::fs::remove_file(&path).ok();
        assert!(imported.error.is_none(), "the source header must survive a successful import");

        for headers in [&primary.well_headers, &full.well_headers, &imported.well_headers] {
            let unmapped = headers
                .iter()
                .find(|header| header.mnemonic == "XHDR")
                .expect("the unknown source mnemonic is carried");
            assert_eq!(unmapped.raw, unknown, "spacing, value and description stay verbatim");
            assert_eq!(
                unmapped.mapped_field, None,
                "an unknown mnemonic must not acquire a guessed semantic identity"
            );

            let country = headers
                .iter()
                .find(|header| header.mnemonic == "COUNT")
                .expect("the documented COUNT mapping is carried beside the raw record");
            assert_eq!(country.mapped_field, Some(LasWellHeaderField::Country));
        }
    }

    #[test]
    fn parse_las_2_unrecognized_index_falls_back_to_column0() {
        // No DEPT/DEPTH mnemonic — the first column is still the LAS index.
        let body = "~VERSION\nVERS. 2.0 :\n~WELL\nWELL. POSITIONAL-INDEX-CONTROL :\n~CURVE\nXREF.M :\nGR.API :\n~ASCII\n1000.0 10.0\n1000.5 12.0\n";
        let p = temp("arshilla_xref_test.las", body);
        let cols = parse_las_2(&p).unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(cols.depth, vec![1000.0, 1000.5], "unrecognized index must fall back to column 0");
    }

    #[test]
    fn parse_las_2_auxiliary_md_curve_does_not_steal_depth() {
        // Column 0 is the true index under an unrecognized mnemonic (TVDSS); a real MD curve
        // sits at column 2. Depth must come from column 0, NOT the MD auxiliary curve — MD is
        // deliberately absent from DEPTH_ALIASES so it can't override the column-0 index.
        let body = "~VERSION\nVERS. 2.0 :\n~WELL\nWELL. AUXILIARY-INDEX-CONTROL :\n~CURVE\nTVDSS.M :\nGR.API :\nMD.M :\n~ASCII\n\
                    1000.0 55.0 3000.0\n1000.5 60.0 3000.5\n1001.0 62.0 3001.0\n";
        let p = temp("arshilla_aux_md_test.las", body);
        let cols = parse_las_2(&p).unwrap();
        std::fs::remove_file(&p).ok();
        assert_eq!(
            cols.depth,
            vec![1000.0, 1000.5, 1001.0],
            "depth must be the column-0 index (TVDSS), not the MD curve at column 2"
        );
    }

    /// T-IMP-08. A repeated plug depth must be dropped at PARSE time, first occurrence kept.
    ///
    /// `depth_keep_indices` is shared with the LAS path and is well tested there — but a shared
    /// helper being correct says nothing about this caller being wired to it. Remove the dedup
    /// call from `parse_core_csv` and every existing test still passes, while a real core table
    /// with one repeated depth aborts the whole well's import on the `core_data (well_id, depth)`
    /// primary key. One duplicated row in a 3000-plug delivery, and none of it lands.
    ///
    /// **First occurrence wins and file order is kept.** A laboratory that lists a plug twice is
    /// almost always repeating the same measurement, not reporting a second plug at the identical
    /// depth — two plugs cannot occupy one depth. Taking the last would silently prefer whichever
    /// copy the typist edited most recently, which is not a rule anyone can reason about.
    #[test]
    fn a_repeated_plug_depth_is_dropped_not_a_failed_import() {
        let path = std::env::temp_dir().join("sandibumi_core_dup_depth.csv");
        // Row 3 repeats row 1's depth with a DIFFERENT porosity, so which one survives is visible.
        std::fs::write(
            &path,
            "DEPTH,CPOR,CPERM\n\
             2000.00,18.0,50.0\n\
             2000.50,20.0,80.0\n\
             2000.00,31.0,999.0\n\
             2001.00,22.0,120.0\n",
        )
        .unwrap();
        let cols = parse_core_csv(&path).expect("a duplicated depth must not fail the parse");
        std::fs::remove_file(&path).ok();

        assert_eq!(cols.depth, vec![2000.0, 2000.5, 2001.0], "the repeat is dropped, order kept");
        assert_eq!(cols.depth.len(), 3, "four rows in, three plugs out");
        // Percent input converts to v/v, so 18% is the survivor to look for — not 31%.
        assert!(
            (cols.cpor[0] - 0.18).abs() < 1e-4,
            "the FIRST occurrence must win: got {} where 0.18 was expected",
            cols.cpor[0]
        );
        assert!(
            (cols.cperm[0] - 50.0).abs() < 1e-3,
            "and every companion column must follow the same kept row, not slide: {}",
            cols.cperm[0]
        );
    }

    /// T-IMP-12's other half. A repeated station MD is dropped so it cannot abort the survey on
    /// the `well_path (well_id, md)` primary key — the same argument as the plug depth above, and
    /// a duplicated station carries no geometry the first one did not.
    ///
    /// The duplicate here has a **different inclination**, so silently keeping the wrong one would
    /// bend the well: minimum curvature integrates station to station, and an inclination swapped
    /// at one station moves every TVD below it. TVD then feeds saturation-height, so this does not
    /// stay in the survey.
    #[test]
    fn a_repeated_survey_station_is_dropped_not_a_failed_survey() {
        let path = std::env::temp_dir().join("sandibumi_dev_dup_md.csv");
        std::fs::write(
            &path,
            "MD,INC,AZI\n0,0,0\n1000,0,0\n2000,60,45\n2000,5,45\n3000,60,45\n",
        )
        .unwrap();
        let survey = parse_deviation_csv(&path).expect("a duplicated MD must not fail the parse");
        std::fs::remove_file(&path).ok();

        let mds: Vec<f32> = survey.md.clone();
        assert_eq!(mds, vec![0.0, 1000.0, 2000.0, 3000.0], "the repeated station is dropped");
        let at_2000 = mds.iter().position(|m| *m == 2000.0).unwrap();
        assert!(
            (survey.inc[at_2000] - 60.0).abs() < 1e-3,
            "the FIRST station at 2000 m must win — the 5 deg copy would straighten the well \
             and move every TVD below it, got {}",
            survey.inc[at_2000]
        );
    }

    /// Codex whole-repository review, P1. INC and AZI used to be OPTIONAL and every gap — an
    /// absent column, a blank cell, an unparseable one — was replaced by 0, i.e. read as a
    /// measured vertical/north station. A cell lost in export therefore straightened the well
    /// silently, and minimum curvature integrates station to station, so every TVD below it moved.
    /// The result is finite, plausible, persisted and plotted, and it reaches saturation-height
    /// through the TVD curve. CLAUDE.md rule 2 already said missing continuous data is NaN and
    /// never zero; this is that rule reaching the survey parser.
    ///
    /// **Jauhar ruled the remedy (2026-08-20): drop the station, do not refuse the file.** That is
    /// not a guess — minimum curvature already draws a circular arc between consecutive stations,
    /// so leaving one out draws that arc between the neighbours that were actually measured. Arm
    /// (e) proves the point numerically: on a constant build the survey WITHOUT the middle station
    /// reproduces the full survey's TVD exactly, while substituting 0° misses it by 173 m.
    ///
    /// The azimuth half changed on 2026-12-28 (Jauhar's ruling): a blank azimuth no longer costs
    /// a station anywhere. It is pinned from BOTH sides here - the station is kept and reported
    /// where it is deviated, and kept and NOT reported where it is exactly vertical, because
    /// there `sin(inc) = 0` multiplies the azimuth out of the answer. Either way the azimuth
    /// comes back missing, never as a direction nobody measured. What the kept station does to
    /// TVD is pinned in `deviation.rs` by
    /// `a_station_with_no_azimuth_is_kept_for_tvd_and_its_azimuth_stays_missing`.
    #[test]
    fn a_survey_station_with_no_inclination_is_dropped_and_reported_never_read_as_vertical() {
        let write = |name: &str, body: &str| {
            let path = std::env::temp_dir().join(format!("sandibumi_dev_{name}.csv"));
            std::fs::write(&path, body).unwrap();
            path
        };
        let run = |name: &str, body: &str| {
            let path = write(name, body);
            let out = parse_deviation_csv(&path);
            std::fs::remove_file(&path).ok();
            out
        };

        // (a) The review's own scenario: the middle station's inclination was lost in export.
        // The station leaves the survey and is REPORTED by MD; the file still imports.
        let blank_inc = run("blank_inc", "MD,INC,AZI\n0,0,90\n1000,,90\n2000,60,90\n")
            .expect("one blank cell must not cost the whole delivery");
        assert_eq!(blank_inc.md, vec![0.0, 2000.0], "the station without geometry is left out");
        assert_eq!(
            blank_inc.dropped,
            vec![(1000.0, "no inclination")],
            "and it is named, with its reason, so the shortened survey cannot be silent"
        );
        assert!(
            blank_inc.inc.iter().all(|v| v.is_finite()) && blank_inc.md.len() == blank_inc.inc.len(),
            "no invented station is left behind: {blank_inc:?}"
        );

        // (b) No inclination column at all — an arbitrarily deviated well would import as vertical.
        let no_inc = run("no_inc", "MD,AZI\n0,90\n1000,90\n2000,90\n")
            .expect_err("a file with no INC column states no geometry");
        assert!(
            no_inc.to_string().contains("INC"),
            "the refusal must name the missing column: {no_inc}"
        );

        // (c) A VERTICAL well surveyed with no azimuth column must still import, whole and with
        // nothing to report: at a declared-vertical station the azimuth cannot reach the answer.
        let vertical = run("vertical_no_azi", "MD,INC\n0,0\n1000,0\n2000,0\n")
            .expect("a vertical survey carries no azimuth and must still import");
        assert_eq!(vertical.md.len(), 3, "every station must survive");
        assert!(vertical.azi.iter().all(|a| a.is_nan()), "an azimuth nobody measured stays missing: {:?}", vertical.azi);
        assert!(vertical.no_azimuth.is_empty() && vertical.dropped.is_empty(), "and a vertical station is not worth a warning");

        // (d) The same blank azimuth where the station is deviated: the station is KEPT, its
        // azimuth stays missing, and it is named so the import can say so.
        let deviated = run("deviated_no_azi", "MD,INC,AZI\n0,0,90\n1000,30,\n2000,60,90\n")
            .expect("a blank azimuth costs nothing");
        assert_eq!(deviated.md, vec![0.0, 1000.0, 2000.0], "the station is kept");
        assert!(deviated.dropped.is_empty(), "nothing is dropped for a missing azimuth: {:?}", deviated.dropped);
        assert_eq!(deviated.no_azimuth, vec![1000.0], "and the deviated station without a direction is named");
        assert!(deviated.azi[1].is_nan() && deviated.azi[2] == 90.0, "missing stays missing; measured is untouched: {:?}", deviated.azi);

        // (d2) An inclination-only survey of a deviated well - the delivery the old rule lost.
        let inc_only = run("inc_only", "MD,INC\n0,0\n1000,2\n2000,3\n").expect("an inclination-only survey imports");
        assert_eq!(inc_only.md.len(), 3, "every station is kept");
        assert_eq!(inc_only.no_azimuth, vec![1000.0, 2000.0]);

        // (f) Dropping has a floor: if NOTHING carries geometry there are no neighbours to draw
        // an arc between, so the file is refused by name rather than importing as an empty survey.
        let all_blank = run("all_blank_inc", "MD,INC,AZI\n0,,90\n1000,,90\n2000,,90\n")
            .expect_err("a file where every station lost its inclination states no geometry");
        assert!(
            all_blank.to_string().contains("not one of its 3 stations"),
            "and it says so in those terms rather than as an empty-file error: {all_blank}"
        );

        // (e) WHY dropping is a remedy and substituting was not, in metres. Three stations on a
        // constant build: dropping the middle one reproduces the full survey's TVD EXACTLY,
        // because minimum curvature's arc from 0 to 60 deg passes through 30 deg at 1000 m by
        // construction. Reading the blank cell as 0 deg asserts a vertical station instead and
        // misses by 173 m. Both numbers are computed here, not quoted.
        let azi = [90.0, 90.0, 90.0];
        let truth =
            crate::deviation::minimum_curvature(&[0.0, 1000.0, 2000.0], &[0.0, 30.0, 60.0], &azi, 0.0);
        let dropped_station =
            crate::deviation::minimum_curvature(&[0.0, 2000.0], &[0.0, 60.0], &azi[..2], 0.0);
        let coerced =
            crate::deviation::minimum_curvature(&[0.0, 1000.0, 2000.0], &[0.0, 0.0, 60.0], &azi, 0.0);
        let (a, keep, bad) = (truth[2].tvd, dropped_station[1].tvd, coerced[2].tvd);
        assert!(
            (keep - a).abs() < 0.05,
            "dropping the station must reproduce the surveyed TVD on a constant build: {keep} vs {a}"
        );
        assert!(
            (bad - a) > 100.0,
            "while reading the blank as vertical misses it by enough to matter: {bad} vs {a}. If \
             this ever shrinks, the survey geometry changed, not the fix."
        );
    }

    #[test]
    fn sanitize_dedups_signed_zero_depths() {
        // +0.0 and -0.0 have distinct bit patterns but DuckDB's FLOAT PK treats them equal,
        // so the -0.0 must be dropped as a duplicate of the +0.0 (row 0), keeping rows 0 and 2.
        let mut c = cols_from(vec![0.0, -0.0, 1.0]);
        let rep = sanitize_curve_columns(&mut c);
        assert_eq!(rep.nonfinite, 0);
        assert_eq!(rep.duplicate, 1, "-0.0 duplicates +0.0 under DuckDB FLOAT equality");
        assert_eq!(c.depth.len(), 2);
        assert_eq!(c.gr, vec![0.0, 2.0], "companion follows kept indices 0 and 2");
    }
}

/// SB-DIO-061 / DEC-052: the chunked reader is pinned by MEMORY and by equivalence with the
/// whole-file decoder — a test that only proves a large file parses would pass for the
/// whole-file reader the stream replaced (DEC-052 constraint 4).
#[cfg(test)]
mod streaming_reader_tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("sandibumi-stream-{}-{}.txt", tag, std::process::id()))
    }

    /// A synthetic source far larger than any buffer the reader is allowed to keep: 32 MiB
    /// of LAS-shaped rows delivered through `Read`, no file involved.
    struct SyntheticRows {
        remaining: usize,
        pattern: &'static [u8],
        at: usize,
    }
    impl std::io::Read for SyntheticRows {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.remaining == 0 {
                return Ok(0);
            }
            let mut written = 0usize;
            while written < buf.len() && self.remaining > 0 {
                buf[written] = self.pattern[self.at];
                self.at = (self.at + 1) % self.pattern.len();
                written += 1;
                self.remaining -= 1;
            }
            Ok(written)
        }
    }

    #[test]
    fn the_streaming_reader_holds_flat_memory_while_the_input_grows_and_never_drops_a_line() {
        let pattern = b" 2000.5000     40.1250      2.0000\n";
        let total = 32 * 1024 * 1024;
        let mut stream = TextLineStream::new(
            SyntheticRows { remaining: total, pattern, at: 0 },
            false,
        );
        let mut lines = 0usize;
        let mut last = String::new();
        for line in &mut stream {
            last = line.unwrap();
            lines += 1;
        }
        let full_rows = total / pattern.len();
        let tail_bytes = total % pattern.len();
        assert_eq!(lines, full_rows + usize::from(tail_bytes > 0), "every line arrives once");
        if tail_bytes > 0 {
            assert_eq!(last.len(), tail_bytes, "the unterminated tail is yielded, not dropped");
        }
        // The memory pin: the carry never exceeds one read chunk plus one line, however
        // large the input grows. The whole-file reader this replaces would have held all
        // 32 MiB at once.
        assert!(
            stream.peak_carry_bytes <= STREAM_CHUNK_BYTES + pattern.len(),
            "peak carry {} must stay bounded by one chunk, not scale with the {}-byte input",
            stream.peak_carry_bytes,
            total
        );
    }

    #[test]
    fn the_stream_matches_the_whole_file_decoder_on_utf8_cp1252_crlf_and_an_unterminated_tail()
    {
        // cp1252: two 0x95 bullets (the real Duri delivery's bytes), CRLF endings, and no
        // trailing newline — the exact shapes the encoding contract exists for.
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("utf8", "~Version\r\nGR.gAPI 45.5 : gamma\ntail without newline".as_bytes().to_vec()),
            ("cp1252", b"DEPTH,LITH\r\n1000.5,\x95 bullet lithology\r\n1001.0,clean".to_vec()),
            ("utf8-bom", [b"\xEF\xBB\xBF".to_vec(), b"a\nb\n".to_vec()].concat()),
        ];
        for (tag, bytes) in cases {
            let path = tmp(tag);
            std::fs::write(&path, &bytes).unwrap();
            let whole = read_text_file(&path).unwrap();
            let expected: Vec<String> = whole.lines().map(str::to_string).collect();
            let streamed: Vec<String> =
                stream_text_lines(&path).unwrap().map(Result::unwrap).collect();
            let _ = std::fs::remove_file(&path);
            assert_eq!(streamed, expected, "case {tag}: the stream and the whole-file decoder must agree line for line");
        }
    }

    #[test]
    fn a_whole_file_reader_refuses_an_oversize_delivery_by_name_and_before_reading_it() {
        let path = tmp("oversize");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(WHOLE_FILE_TEXT_READER_MAX_BYTES + 1).unwrap();
        drop(file);
        let error = read_text_file(&path).unwrap_err().to_string();
        let _ = std::fs::remove_file(&path);
        assert!(
            error.contains("sandibumi-stream-oversize"),
            "the refusal names the delivery: {error}"
        );
        assert!(error.contains("DEC-052"), "and cites the ruling: {error}");
        assert!(
            error.contains("stream"),
            "and points at the route that has no ceiling: {error}"
        );
    }
    /// AUDIT-2026-08-20 finding 56. Twelve of the public parsers lost the filename: a 40-file
    /// directory import produced 40 identical anonymous refusals, so a user could see WHAT was
    /// wrong and had no way to tell WHICH file said it.
    ///
    /// Naming is a wrapper somebody has to remember to write, and twelve times somebody did not.
    /// This is what makes it structural instead: a public parser that takes a path either names
    /// its errors or fails this test. The alternative - one `in_file(path, |path| ...)`
    /// combinator at every boundary - would mean re-indenting a 450-line LAS body for no change
    /// in behaviour, and would still be a thing to remember.
    ///
    /// Pinned from BOTH sides: a parser the behaviour half exercises, and a parser only the
    /// structural half can see - otherwise "structural" is a comment.
    ///
    /// Deliberately NOT asserted: that the filename appears exactly once. `ParseError::named` is
    /// idempotent, but nothing currently exercises it - each delegation chain names only at its
    /// terminus, so no error passes through two `named` calls. Making that a test would be an
    /// assertion that cannot fail.
    #[test]
    fn every_public_parser_that_takes_a_path_says_which_file_refused() {
        // A - the behaviour, on the parser the finding named: a LAS the reader cannot open.
        let missing = std::path::Path::new("no_such_directory_audit_56").join("BLSO_ABSENT.las");
        let error = parse_las_2(&missing).expect_err("a missing LAS must refuse");
        let message = error.to_string();
        assert!(
            message.contains("BLSO_ABSENT.las"),
            "the refusal must name the file, got: {message}"
        );

        // A2 - a parser the first half does not reach, so the structural check below is not the
        // only thing standing between a well-locations import and an anonymous refusal.
        let missing_csv = std::path::Path::new("no_such_directory_audit_56").join("SURVEY.csv");
        let locations = parse_locations_file(&missing_csv)
            .expect_err("a missing locations file must refuse")
            .to_string();
        assert!(
            locations.contains("SURVEY.csv"),
            "the locations refusal must name the file, got: {locations}"
        );

        // B - and structurally, so the next parser cannot quietly go back to anonymous. Every
        // `pub fn` in this file that takes a path must REACH `named` - itself, or through the
        // function it delegates to. The LAS family is a four-hop chain on purpose (each hop adds
        // one defaulted argument), so "reaches" is transitive and computed, not eyeballed.
        let source = include_str!("parsers.rs");
        let lines: Vec<&str> = source.split('\n').collect();

        // Top-level function bodies: from the `fn` line to the next `}` in column 0.
        let mut bodies: Vec<(String, bool, String)> = Vec::new(); // (name, public + takes a path, body)
        for (index, line) in lines.iter().enumerate() {
            let rest = match line.strip_prefix("pub fn ") {
                Some(rest) => rest,
                None => match line.strip_prefix("fn ") {
                    Some(rest) => rest,
                    None => continue,
                },
            };
            let public = line.starts_with("pub fn ");
            let Some(name) = rest.split(['<', '(']).next() else { continue };
            let end = lines[index + 1..]
                .iter()
                .position(|l| l.starts_with('}'))
                .map(|offset| index + 1 + offset)
                .unwrap_or(lines.len() - 1);
            let body = lines[index..=end].join("\n");
            // The byte-level readers return std::io::Result, so they have no ParseError to name -
            // their caller is what attributes the failure.
            let byte_reader = matches!(
                name,
                "read_text_file" | "read_text_file_with_encoding" | "stream_text_lines"
            );
            let takes_path = body.contains("path: P") || body.contains("dir: P");
            bodies.push((name.to_string(), public && takes_path && !byte_reader, body));
        }

        // Seed with the functions that name, then close over delegation to a fixed point.
        let mut reaches: std::collections::HashSet<String> = bodies
            .iter()
            .filter(|(_, _, body)| body.contains(".named("))
            .map(|(name, _, _)| name.clone())
            .collect();
        loop {
            let before = reaches.len();
            for (name, _, body) in &bodies {
                if reaches.contains(name) {
                    continue;
                }
                if reaches.iter().any(|callee| body.contains(&format!("{callee}("))) {
                    reaches.insert(name.clone());
                }
            }
            if reaches.len() == before {
                break;
            }
        }

        let anonymous: Vec<&str> = bodies
            .iter()
            .filter(|(name, checked, _)| *checked && !reaches.contains(name))
            .map(|(name, _, _)| name.as_str())
            .collect();
        assert!(
            anonymous.is_empty(),
            "these public parsers refuse without naming the file they were given: {anonymous:?}"
        );
    }
}
