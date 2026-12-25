//! Safe BM25 index-build planning, parallel shared-memory sizing, range-writer
//! admission, column-derived field names, and `tsvector` text conversion
//! (`src/bm25/build/{build,ranges,keys}.c`, `src/bm25/merge/ranges.c`,
//! `src/bm25/analyze/index.c`).

use sift_abi::align::align8;
use sift_host::SiftError;

use crate::SIFT_MAX_FIELDS;

/// Maximum bytes of a column-derived field name (`SIFT_FIELD_NAME_BYTES`).
pub const SIFT_FIELD_NAME_BYTES: usize = 16;

/// Parallel unique-key partition cap (`UNIQUE_PARTITIONS`).
pub const UNIQUE_PARTITIONS: usize = 8;

/// Budget threshold above which parallel build keeps per-participant scan workspace minimal.
pub const BUILD_LARGE_BUDGET: usize = 16 << 20;

/// Minimum range volume in bytes (`RANGE_BYTES`).
pub const RANGE_BYTES: u64 = 512 * 1024;

/// Maximum merge range volume in bytes (`RANGE_BYTES_MAX`).
pub const RANGE_BYTES_MAX: u64 = 4 << 20;

/// Maximum range pieces (`MAX_RANGES`).
pub const MAX_RANGES: usize = 64;

/// Maximum lexeme bytes in a PostgreSQL `tsvector` (`MAXSTRLEN`).
const TSVEC_MAXSTRLEN: usize = (1 << 11) - 1;

/// Maximum position entries per lexeme in a PostgreSQL `tsvector` (`MAXNUMPOS`).
const TSVEC_MAXNUMPOS: usize = 256;

/// Build subphase display name (`sift_ambuildphasename` in `build/build.c`).
#[must_use]
pub const fn build_phase_name(phase: i64) -> Option<&'static str> {
    match phase {
        1 => Some("initializing"),
        2 => Some("scanning table"),
        3 => Some("spilling runs"),
        4 => Some("merging runs"),
        5 => Some("writing segments"),
        _ => None,
    }
}

/// Forced segment block boundaries for `opts.build_segments` (`init_bounds`).
#[must_use]
pub fn build_bounds(nblocks: u32, nsegments: usize) -> Vec<u32> {
    let mut out = Vec::new();
    if nsegments <= 1 {
        return out;
    }
    let nb = u64::from(nblocks);
    let ns = nsegments as u64;
    for i in 1..nsegments {
        let b = (nb * (i as u64) / ns) as u32;
        if b > 0 && out.last().is_none_or(|&prev| b > prev) {
            out.push(b);
        }
    }
    out
}

/// Minimum per-participant memory for a BM25 build (`build_participant_minimum`).
#[must_use]
pub const fn build_participant_min(
    unique: bool,
    inv_space: usize,
    doc_space: usize,
    key_space: usize,
    blcksz: usize,
    alloc_small_max: usize,
) -> usize {
    let page = 2 * blcksz;
    let contexts = 6 * alloc_small_max;
    let writes = if unique { UNIQUE_PARTITIONS } else { 0 } * blcksz;
    let workspace = if inv_space > doc_space {
        inv_space
    } else {
        doc_space
    };
    let tail = if workspace > key_space {
        workspace
    } else {
        key_space
    };
    page + contexts + writes + tail
}

/// Splits total `maintenance_work_mem` into `(nworkers, scan_budget, spool_budget)`
/// for a parallel build (`budget_split`), or returns `None` when fewer than 2 participants fit.
#[must_use]
pub fn build_budget_split(
    total: usize,
    requested: i32,
    minimum: usize,
    blcksz: usize,
) -> Option<(i32, usize, usize)> {
    let overhead = (total / 8).min(32 * blcksz);
    let available = total.saturating_sub(overhead);
    let spool_floor = total / 16;
    if available <= spool_floor || minimum == 0 {
        return None;
    }
    let req_parts = (requested.max(0) as usize).saturating_add(1);
    let fit_parts = (available - spool_floor) / minimum;
    let participants = req_parts.min(fit_parts);
    if participants < 2 {
        return None;
    }
    let workspace = (total / 8).max(participants * minimum);
    let preferred = workspace.max((available - spool_floor).min(total * 5 / 6));
    let chosen = if total >= BUILD_LARGE_BUDGET {
        workspace
    } else {
        preferred
    };
    let scan = (chosen / participants) & !7;
    let spool = available - scan * participants;
    Some(((participants - 1) as i32, scan, spool))
}

/// Layout and per-participant budgets for a parallel build DSM segment (`begin_parallel`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ParallelBuildLayout {
    pub participants: usize,
    pub partitions: usize,
    pub unique_offset: usize,
    pub parts_offset: usize,
    pub spool_offset: usize,
    pub spool_budget: usize,
    pub queue_offset: usize,
    pub shared_size: usize,
    pub budget: usize,
    pub resident_budget: usize,
}

/// Computes the shared-memory layout of a parallel BM25 build (`begin_parallel`).
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn compute_parallel_layout(
    total: usize,
    scan_budget: usize,
    spool_budget: usize,
    nworkers: usize,
    unique: bool,
    testing: bool,
    scan_end: usize,
    spool_ref_size: usize,
    range_queue_bytes: usize,
    arena_size_fn: impl FnOnce(usize) -> usize,
) -> ParallelBuildLayout {
    let participants = nworkers + 1;
    let partitions = if unique {
        (participants * 2).min(UNIQUE_PARTITIONS)
    } else {
        0
    };
    let unique_offset = scan_end;
    let parts_offset = unique_offset + spool_ref_size * participants * partitions;
    let spool_offset = if testing {
        parts_offset + core::mem::size_of::<usize>() * participants
    } else {
        parts_offset
    };
    let adj_spool_budget = spool_budget.saturating_sub(nworkers * range_queue_bytes);
    let spool_size = arena_size_fn(adj_spool_budget);
    let queue_offset = align8(spool_offset + spool_size);
    let shared_size = queue_offset + nworkers * range_queue_bytes;
    let budget = if total >= BUILD_LARGE_BUDGET {
        scan_budget
    } else {
        (scan_budget / 2).min(256 << 10)
    };
    let resident_budget = adj_spool_budget / participants;
    ParallelBuildLayout {
        participants,
        partitions,
        unique_offset,
        parts_offset,
        spool_offset,
        spool_budget: adj_spool_budget,
        queue_offset,
        shared_size,
        budget,
        resident_budget,
    }
}

/// Computes `(reserve, workspace, inv_budget)` for a serial BM25 build (`sift_ambuild`).
#[must_use]
pub fn build_serial_budgets(
    total: usize,
    unique: bool,
    has_attrs: bool,
    inv_build_space: usize,
    blcksz: usize,
) -> (usize, usize, usize) {
    let reserve = if unique { (total / 8) & !7 } else { 0 };
    let workspace = total.saturating_sub(reserve);
    let spill = inv_build_space + 4 * blcksz;
    let denom = if has_attrs || unique { 8 } else { 4 };
    let inv_budget = spill.max(workspace / denom);
    (reserve, workspace, inv_budget)
}

/// Estimates per-document temporary allocations during build scan (`document_allocations`).
#[must_use]
pub fn estimate_doc_alloc_bytes(
    nkeys: usize,
    raw_sizes: &[usize],
    toast_sizes: &[usize],
    is_ext_or_comp: &[bool],
    varhdrsz: usize,
    alloc_small_max: usize,
) -> usize {
    let mut bytes = 0usize;
    let mut text = nkeys.saturating_sub(1);
    for i in 0..raw_sizes.len() {
        let raw = raw_sizes[i];
        text = text.saturating_add(raw.saturating_sub(varhdrsz));
        if is_ext_or_comp[i] {
            bytes = bytes
                .saturating_add(raw)
                .saturating_add(toast_sizes[i])
                .saturating_add(alloc_small_max);
        }
    }
    if nkeys > 1 {
        bytes.saturating_add(text).saturating_add(alloc_small_max)
    } else {
        bytes
    }
}

/// Computes average document length and per-field average lengths across runs (`runs_score_ref`).
#[must_use]
pub fn runs_score_ref_avgdl(
    ndocs: &[u64],
    sum_dl: &[u64],
    sum_fdl: &[[u64; SIFT_MAX_FIELDS]],
    nfields: &[i32],
    skip_fields: bool,
) -> (f32, [f32; SIFT_MAX_FIELDS]) {
    let mut docs = 0u64;
    let mut dl = 0u64;
    let mut fdl = [0u64; SIFT_MAX_FIELDS];
    for i in 0..ndocs.len() {
        docs += ndocs[i];
        dl += sum_dl[i];
        let nf = (nfields[i].max(0) as usize).min(SIFT_MAX_FIELDS);
        for f in 0..nf {
            fdl[f] += sum_fdl[i][f];
        }
    }
    let avgdl = (dl as f64 / docs as f64) as f32;
    let mut avgdl_ref = [0.0_f32; SIFT_MAX_FIELDS];
    if !skip_fields {
        for f in 0..SIFT_MAX_FIELDS {
            avgdl_ref[f] = (fdl[f] as f64 / docs as f64) as f32;
        }
    }
    (avgdl, avgdl_ref)
}

/// Computes `(writer_mem, admitted_writers)` for parallel range writing (`admit_writers`).
#[must_use]
pub fn admit_range_writers(
    workers: i32,
    budget: usize,
    reader_mem: usize,
    maxblobs: &[u64],
) -> (usize, i32) {
    let mut blob = 0u64;
    for &b in maxblobs {
        blob += b;
    }
    let writer_mem = reader_mem.saturating_add((4u64.saturating_mul(blob)) as usize);
    let w = workers.max(0) as usize;
    let admitted = budget
        .saturating_mul(w)
        .checked_div(writer_mem)
        .map_or(w, |q| w.min(q));
    (writer_mem, admitted as i32)
}

/// Computes the leader's local range-writing budget during `sift_ranges_stitch`.
#[must_use]
pub const fn stitch_leader_budget(
    shared_budget: usize,
    is_seg_merge: bool,
    min_maint_bytes: usize,
    plan_fits: bool,
    force_full: bool,
) -> usize {
    if force_full {
        return shared_budget;
    }
    if is_seg_merge {
        let b = if shared_budget >= 2 * min_maint_bytes {
            shared_budget - min_maint_bytes
        } else {
            0
        };
        if plan_fits { b } else { 0 }
    } else {
        shared_budget / 2
    }
}

/// Range byte threshold for parallel segment merges (`merge/ranges.c:range_bytes`).
#[must_use]
pub fn merge_range_bytes(budget: usize, test_knob: i32) -> u64 {
    if test_knob > 0 {
        test_knob as u64
    } else {
        let eighth = (budget as u64) / 8;
        RANGE_BYTES.max(eighth.min(RANGE_BYTES_MAX))
    }
}

/// Counts comma-separated field names in an explicit `fields` option (`analyze/index.c`).
#[must_use]
pub fn count_explicit_fields(explicit: &[u8]) -> usize {
    if explicit.is_empty() {
        return 0;
    }
    explicit.split(|&b| b == b',').count()
}

fn field_taken(names: &[u8], candidate: &[u8]) -> bool {
    if names.is_empty() {
        return false;
    }
    names.split(|&b| b == b',').any(|f| f == candidate)
}

/// Derives comma-separated field names from index key column names (`analyze/index.c:key_fields`).
#[must_use]
pub fn derive_key_field_names(attnames: &[&[u8]], max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for (k, &att) in attnames.iter().enumerate() {
        let mut name = Vec::with_capacity(SIFT_FIELD_NAME_BYTES);
        let mut word = false;
        for &b in att.iter().take(SIFT_FIELD_NAME_BYTES) {
            let ascii = b.is_ascii_alphanumeric();
            word |= ascii;
            name.push(if ascii { b.to_ascii_lowercase() } else { b'_' });
        }
        if name.first().is_some_and(u8::is_ascii_digit) {
            let keep = name.len().min(SIFT_FIELD_NAME_BYTES - 1);
            name.truncate(keep);
            name.insert(0, b'_');
        }
        if !word || field_taken(&out, &name) {
            name.clear();
            name.extend_from_slice(format!("f{}", k + 1).as_bytes());
        }
        while field_taken(&out, &name) {
            name.push(b'_');
        }
        if !out.is_empty() {
            out.push(b',');
        }
        out.extend_from_slice(&name);
    }
    if out.len() >= max_bytes {
        out.clear();
        for k in 0..attnames.len() {
            if k > 0 {
                out.push(b',');
            }
            out.extend_from_slice(format!("f{}", k + 1).as_bytes());
        }
    }
    out
}

/// Host callbacks for decoding a binary PostgreSQL `tsvector` datum into text (`build/keys.c`).
pub trait TsvectorHost {
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    fn read_datum(&mut self, off: i32, dst: &mut [u8]) -> Result<(), SiftError>;
    fn write_text(&mut self, bytes: &[u8]) -> Result<(), SiftError>;
}

/// Decodes a PostgreSQL `WordEntry` bitfield (`tsearch/ts_type.h`).
#[inline]
#[must_use]
pub const fn decode_tsvec_word_entry(raw: u32) -> (bool, usize, i32) {
    #[cfg(target_endian = "little")]
    {
        let haspos = (raw & 1) != 0;
        let len = ((raw >> 1) & 0x7ff) as usize;
        let pos = (raw >> 12) as i32;
        (haspos, len, pos)
    }
    #[cfg(target_endian = "big")]
    {
        let haspos = (raw >> 31) != 0;
        let len = ((raw >> 20) & 0x7ff) as usize;
        let pos = (raw & 0xfffff) as i32;
        (haspos, len, pos)
    }
}

/// Escapes one `tsvector` lexeme into single-quoted PostgreSQL `tsvector_out` text.
#[must_use]
pub fn escape_tsvec_lexeme(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 2);
    out.push(b'\'');
    for &b in raw {
        if b == b'\'' || b == b'\\' {
            out.push(b);
        }
        out.push(b);
    }
    out.push(b'\'');
    out
}

/// Formats one `tsvector` lexeme's `WordEntryPos` slice into `:pos[A|B|C],pos...`.
#[must_use]
pub fn format_tsvec_positions(positions: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(positions.len() * 6);
    for (i, &wep) in positions.iter().enumerate() {
        let sep = if i == 0 { ':' } else { ',' };
        let pos = wep & 0x3fff;
        let weight = wep >> 14;
        out.extend_from_slice(format!("{sep}{pos}").as_bytes());
        if weight != 0 {
            out.push(b'D' - (weight as u8));
        }
    }
    out
}

/// Streams a binary PostgreSQL `tsvector` datum into canonical `tsvector_out` text (`write_tsvector`).
pub fn decode_tsvector<H: TsvectorHost>(host: &mut H) -> Result<(), SiftError> {
    let mut hdr = [0u8; 4];
    host.read_datum(0, &mut hdr)?;
    let count = i32::from_ne_bytes(hdr);
    if count <= 0 {
        return Ok(());
    }
    let data_off = 4i32 + count * 4;
    let mut raw_buf = [0u8; TSVEC_MAXSTRLEN];
    let mut pos_bytes = [0u8; TSVEC_MAXNUMPOS * 2];
    let mut pos_u16 = [0u16; TSVEC_MAXNUMPOS];

    for i in 0..count {
        host.check_interrupts()?;
        let mut wbytes = [0u8; 4];
        host.read_datum(4 + i * 4, &mut wbytes)?;
        let (haspos, len, pos) = decode_tsvec_word_entry(u32::from_ne_bytes(wbytes));
        if len > TSVEC_MAXSTRLEN {
            return Err(SiftError::Invariant {
                msg: "sift: invalid tsvector lexeme length".to_owned(),
            });
        }
        if i > 0 {
            host.write_text(b" ")?;
        }
        host.read_datum(data_off + pos, &mut raw_buf[..len])?;
        let escaped = escape_tsvec_lexeme(&raw_buf[..len]);
        host.write_text(&escaped)?;
        if haspos {
            let aligned = ((pos + len as i32) + 1) & !1;
            let mut cnt_bytes = [0u8; 2];
            host.read_datum(data_off + aligned, &mut cnt_bytes)?;
            let npos = u16::from_ne_bytes(cnt_bytes) as usize;
            if npos > TSVEC_MAXNUMPOS {
                return Err(SiftError::Invariant {
                    msg: "sift: invalid tsvector position count".to_owned(),
                });
            }
            host.read_datum(data_off + aligned + 2, &mut pos_bytes[..npos * 2])?;
            for j in 0..npos {
                pos_u16[j] = u16::from_ne_bytes([pos_bytes[j * 2], pos_bytes[j * 2 + 1]]);
            }
            let formatted = format_tsvec_positions(&pos_u16[..npos]);
            host.write_text(&formatted)?;
        }
    }
    Ok(())
}
