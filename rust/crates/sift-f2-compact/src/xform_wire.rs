//! Safe Rust wire codecs, sorted output-index merging, single-slot event byte cache,
//! and compaction slice/flush decision logic backing `src/col/f2/compact/{transform_log.c,
//! transform_root_cache.c, compact.c}`.

use sift_f2_wire::page::crc32c;
use sift_f2_wire::transform_log::{
    SIFT_TRANSFORM_CORR_MAGIC, SIFT_TRANSFORM_EVENT_MAGIC, SIFT_TRANSFORM_ROOT_MAGIC,
    SIFT_TRANSFORM_VERSION, SIFT_TRANSFORM_VERSION_V2, SIFT_XFORM_F_COL_LINEAGE,
    SIFT_XFORM_STATE_COL_LINEAGE, SIFT_XFORM_STATE_GRAN_FOLD,
};

const XFORM_EVENT_HDR_BYTES: usize = 80;
const XFORM_PART_BYTES: usize = 48;
const XFORM_RUN_BYTES: usize = 24;
const XFORM_STATE_BYTES: usize = 48;
const XFORM_DICT_BYTES: usize = 24;
const XFORM_COL_DIGEST_BYTES: usize = 24;
const XFORM_CORR_HDR_BYTES: usize = 16;
const XFORM_CORR_BYTES: usize = 40;
const XFORM_ROOT_BYTES: usize = 48;
const XFORM_DIR_HDR_BYTES: usize = 16;
const XFORM_DIR_ENTRY_BYTES: usize = 32;
const XFORM_OUT_ENTRY_BYTES: usize = 16;
const XFORM_EV_CACHE_MAX: usize = 64 * 1024;

use sift_abi::bytes::{u16_at as u16_le, u32_at as u32_le, u64_at as u64_le};

/// Error codes for `SEC_TRANSFORM_EVENT` wire parsing (`parse_event_bytes`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum EventParseErr {
    Truncated,
    InvalidHeader,
    InvalidV1DigestCount,
    LengthMismatch,
    ChecksumMismatch,
    PayloadSizeMismatch,
    DictOutOfRange,
    ColDigestOutOfRange,
}

/// Byte offsets of validated sub-arrays inside a raw `SEC_TRANSFORM_EVENT` buffer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ParsedEventLayout {
    pub version: u16,
    pub flags: u16,
    pub nsrc: u32,
    pub nout: u32,
    pub nruns: u32,
    pub nstates: u32,
    pub ndicts: u32,
    pub ncodes: u32,
    pub ncorrections: u32,
    pub ncol_digests: u32,
    pub srcs_off: usize,
    pub outs_off: usize,
    pub runs_off: usize,
    pub states_off: usize,
    pub dicts_off: usize,
    pub codes_off: usize,
    pub col_digests_off: usize,
}

/// Validates a raw `SEC_TRANSFORM_EVENT` v1/v2 buffer and returns sub-array offsets.
pub fn parse_event_bytes_layout(raw: &[u8]) -> Result<ParsedEventLayout, EventParseErr> {
    if raw.len() < XFORM_EVENT_HDR_BYTES {
        return Err(EventParseErr::Truncated);
    }
    let magic = u32_le(raw, 0);
    let version = u16_le(raw, 4);
    let flags = u16_le(raw, 6);
    let bytes = u32_le(raw, 8);
    let stored_crc = u32_le(raw, 12);
    let nsrc = u32_le(raw, 48);
    let nout = u32_le(raw, 52);
    let nruns = u32_le(raw, 56);
    let nstates = u32_le(raw, 60);
    let ndicts = u32_le(raw, 64);
    let ncodes = u32_le(raw, 68);
    let ncorrections = u32_le(raw, 72);
    let ncol_digests = u32_le(raw, 76);

    if magic != SIFT_TRANSFORM_EVENT_MAGIC
        || (version != SIFT_TRANSFORM_VERSION && version != SIFT_TRANSFORM_VERSION_V2)
    {
        return Err(EventParseErr::InvalidHeader);
    }
    if version == SIFT_TRANSFORM_VERSION && ncol_digests != 0 {
        return Err(EventParseErr::InvalidV1DigestCount);
    }
    if u64::from(bytes) != raw.len() as u64 {
        return Err(EventParseErr::LengthMismatch);
    }
    // `seq` begins at offset 16 inside `SiftTransformEvent`.
    if crc32c(&raw[16..]) != stored_crc {
        return Err(EventParseErr::ChecksumMismatch);
    }
    let sz0 = u64::from(nsrc) * (XFORM_PART_BYTES as u64);
    let sz1 = u64::from(nout) * (XFORM_PART_BYTES as u64);
    let sz2 = u64::from(nruns) * (XFORM_RUN_BYTES as u64);
    let sz3 = u64::from(nstates) * (XFORM_STATE_BYTES as u64);
    let sz4 = u64::from(ndicts) * (XFORM_DICT_BYTES as u64);
    let sz5 = u64::from(ncodes) * 4;
    let base_need = (XFORM_EVENT_HDR_BYTES as u64)
        .saturating_add(sz0)
        .saturating_add(sz1)
        .saturating_add(sz2)
        .saturating_add(sz3)
        .saturating_add(sz4)
        .saturating_add(sz5);
    let col_off_u64 = if ncol_digests > 0 {
        (base_need + 7) & !7
    } else {
        base_need
    };
    let need =
        col_off_u64.saturating_add(u64::from(ncol_digests) * (XFORM_COL_DIGEST_BYTES as u64));
    if need != raw.len() as u64 {
        return Err(EventParseErr::PayloadSizeMismatch);
    }
    let srcs_off = XFORM_EVENT_HDR_BYTES;
    let outs_off = srcs_off + sz0 as usize;
    let runs_off = outs_off + sz1 as usize;
    let states_off = runs_off + sz2 as usize;
    let dicts_off = states_off + sz3 as usize;
    let codes_off = dicts_off + sz4 as usize;
    let col_digests_off = col_off_u64 as usize;

    for i in 0..(ndicts as usize) {
        let base = dicts_off + i * XFORM_DICT_BYTES;
        let d_ncodes = u32_le(raw, base + 12);
        let d_off = u32_le(raw, base + 16);
        if u64::from(d_off) + u64::from(d_ncodes) > u64::from(ncodes) {
            return Err(EventParseErr::DictOutOfRange);
        }
    }
    if version >= SIFT_TRANSFORM_VERSION_V2 {
        for i in 0..(nstates as usize) {
            let base = states_off + i * XFORM_STATE_BYTES;
            let st_src = u32_le(raw, base);
            let dhi = u64_le(raw, base + 32);
            let st_flags = u32_le(raw, base + 44);
            if (st_flags & (SIFT_XFORM_STATE_GRAN_FOLD | SIFT_XFORM_STATE_COL_LINEAGE)) != 0 {
                let coff = (dhi & 0xFFFF_FFFF) as u32;
                let ccnt = (dhi >> 32) as u32;
                if st_src >= nsrc || u64::from(coff) + u64::from(ccnt) > u64::from(ncol_digests) {
                    return Err(EventParseErr::ColDigestOutOfRange);
                }
            }
        }
    }
    Ok(ParsedEventLayout {
        version,
        flags,
        nsrc,
        nout,
        nruns,
        nstates,
        ndicts,
        ncodes,
        ncorrections,
        ncol_digests,
        srcs_off,
        outs_off,
        runs_off,
        states_off,
        dicts_off,
        codes_off,
        col_digests_off,
    })
}

/// Error codes for `SEC_TRANSFORM_CORRECTIONS` wire parsing (`parse_corr_bytes`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CorrParseErr {
    Truncated,
    InvalidHeader,
    InvalidLength,
    PayloadOutOfRange,
}

/// Validated layout of a `SEC_TRANSFORM_CORRECTIONS` section.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ParsedCorrLayout {
    pub ncorrections: u32,
    pub corrs_off: usize,
    pub payload_off: usize,
    pub payload_bytes: u32,
}

/// Validates a raw `SEC_TRANSFORM_CORRECTIONS` section (`parse_corr_bytes`).
pub fn parse_corr_bytes_layout(
    raw: &[u8],
    expect_ncorrections: u32,
) -> Result<ParsedCorrLayout, CorrParseErr> {
    if raw.len() < XFORM_CORR_HDR_BYTES {
        return Err(CorrParseErr::Truncated);
    }
    let magic = u32_le(raw, 0);
    let version = u16_le(raw, 4);
    let ncorrections = u32_le(raw, 8);
    let payload_bytes = u32_le(raw, 12);
    if magic != SIFT_TRANSFORM_CORR_MAGIC || version != SIFT_TRANSFORM_VERSION {
        return Err(CorrParseErr::InvalidHeader);
    }
    let corrs_sz = u64::from(ncorrections) * (XFORM_CORR_BYTES as u64);
    let need = (XFORM_CORR_HDR_BYTES as u64)
        .saturating_add(corrs_sz)
        .saturating_add(u64::from(payload_bytes));
    if need != raw.len() as u64 || ncorrections != expect_ncorrections {
        return Err(CorrParseErr::InvalidLength);
    }
    let corrs_off = XFORM_CORR_HDR_BYTES;
    let payload_off = corrs_off + corrs_sz as usize;
    for i in 0..(ncorrections as usize) {
        let base = corrs_off + i * XFORM_CORR_BYTES;
        let poff = u32_le(raw, base + 32);
        let plen = u32_le(raw, base + 36);
        if u64::from(poff) + u64::from(plen) > u64::from(payload_bytes) {
            return Err(CorrParseErr::PayloadOutOfRange);
        }
    }
    Ok(ParsedCorrLayout {
        ncorrections,
        corrs_off,
        payload_off,
        payload_bytes,
    })
}

/// Error codes for `SiftTransformRoot` wire parsing (`sift_transform_parse_root_bytes`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RootParseErr {
    NotRoot,
    UnsupportedVersion(u16),
    Truncated,
    InvalidLength,
}

/// Validated byte offsets inside a `SiftTransformRoot` section.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ParsedRootLayout {
    pub ndir: u32,
    pub nout_idx: u32,
    pub dir_off: usize,
    pub out_idx_off: usize,
}

/// Validates a raw `SiftTransformRoot` section (`sift_transform_parse_root_bytes`).
pub fn parse_root_bytes_layout(raw: &[u8]) -> Result<ParsedRootLayout, RootParseErr> {
    if raw.len() < XFORM_ROOT_BYTES {
        return Err(RootParseErr::NotRoot);
    }
    let magic = u32_le(raw, 0);
    if magic != SIFT_TRANSFORM_ROOT_MAGIC {
        return Err(RootParseErr::NotRoot);
    }
    let version = u16_le(raw, 4);
    if version != SIFT_TRANSFORM_VERSION {
        return Err(RootParseErr::UnsupportedVersion(version));
    }
    if raw.len() < XFORM_ROOT_BYTES + XFORM_DIR_HDR_BYTES {
        return Err(RootParseErr::Truncated);
    }
    let ndir = u32_le(raw, XFORM_ROOT_BYTES);
    let nout_idx = u32_le(raw, XFORM_ROOT_BYTES + 4);
    let dir_sz = u64::from(ndir) * (XFORM_DIR_ENTRY_BYTES as u64);
    let out_sz = u64::from(nout_idx) * (XFORM_OUT_ENTRY_BYTES as u64);
    let need = (XFORM_ROOT_BYTES as u64 + XFORM_DIR_HDR_BYTES as u64)
        .saturating_add(dir_sz)
        .saturating_add(out_sz);
    if need != raw.len() as u64 {
        return Err(RootParseErr::InvalidLength);
    }
    let dir_off = XFORM_ROOT_BYTES + XFORM_DIR_HDR_BYTES;
    let out_idx_off = dir_off + dir_sz as usize;
    Ok(ParsedRootLayout {
        ndir,
        nout_idx,
        dir_off,
        out_idx_off,
    })
}

#[derive(Debug)]
pub struct EncodeEventWireBytesArgs<'a0, 'a1> {
    pub flags: u16,
    pub seq: u64,
    pub manifest_before: u64,
    pub manifest_after: u64,
    pub part_id: u64,
    pub nsrc: u32,
    pub nout: u32,
    pub nruns: u32,
    pub nstates: u32,
    pub ndicts: u32,
    pub ncodes: u32,
    pub ncorrections: u32,
    pub ncol_digests: u32,
    pub chunks: [&'a0 [u8]; 6],
    pub col_digests: &'a1 [u8],
}
/// Encodes a `SEC_TRANSFORM_EVENT` v1/v2 section from raw payload slices and appends its CRC32C.
pub fn encode_event_wire_bytes(
    EncodeEventWireBytesArgs {
        flags,
        seq,
        manifest_before,
        manifest_after,
        part_id,
        nsrc,
        nout,
        nruns,
        nstates,
        ndicts,
        ncodes,
        ncorrections,
        ncol_digests,
        chunks,
        col_digests,
    }: EncodeEventWireBytesArgs<'_, '_>,
) -> Vec<u8> {
    let use_v2 = (flags & SIFT_XFORM_F_COL_LINEAGE) != 0 || ncol_digests > 0;
    let version = if use_v2 {
        SIFT_TRANSFORM_VERSION_V2
    } else {
        SIFT_TRANSFORM_VERSION
    };
    let eff_ncol = if use_v2 { ncol_digests } else { 0 };
    let body_len: usize = chunks.iter().map(|c| c.len()).sum();
    let mut buf = Vec::with_capacity(XFORM_EVENT_HDR_BYTES + body_len + col_digests.len() + 8);
    buf.resize(XFORM_EVENT_HDR_BYTES, 0);
    for c in chunks {
        if !c.is_empty() {
            buf.extend_from_slice(c);
        }
    }
    if use_v2 && eff_ncol > 0 && !col_digests.is_empty() {
        let pad = (8 - (buf.len() & 7)) & 7;
        buf.resize(buf.len() + pad, 0);
        buf.extend_from_slice(col_digests);
    }
    let total_bytes = buf.len() as u32;
    let put_u16 = |b: &mut [u8], o: usize, v: u16| b[o..o + 2].copy_from_slice(&v.to_le_bytes());
    let put_u32 = |b: &mut [u8], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    let put_u64 = |b: &mut [u8], o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
    put_u32(&mut buf, 0, SIFT_TRANSFORM_EVENT_MAGIC);
    put_u16(&mut buf, 4, version);
    put_u16(&mut buf, 6, flags);
    put_u32(&mut buf, 8, total_bytes);
    put_u64(&mut buf, 16, seq);
    put_u64(&mut buf, 24, manifest_before);
    put_u64(&mut buf, 32, manifest_after);
    put_u64(&mut buf, 40, part_id);
    put_u32(&mut buf, 48, nsrc);
    put_u32(&mut buf, 52, nout);
    put_u32(&mut buf, 56, nruns);
    put_u32(&mut buf, 60, nstates);
    put_u32(&mut buf, 64, ndicts);
    put_u32(&mut buf, 68, ncodes);
    put_u32(&mut buf, 72, ncorrections);
    put_u32(&mut buf, 76, eff_ncol);
    let checksum = crc32c(&buf[16..]);
    put_u32(&mut buf, 12, checksum);
    buf
}

/// Output-index entry matching `SiftTransformOutEntry`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct OutIdxEntry {
    pub out_gen: u64,
    pub dir_idx: u32,
    pub dst_idx: u32,
}

/// Binary-searches sorted `out_idx` for `out_gen`, returning `(dir_idx, dst_idx)`.
pub fn find_output_entry(out_idx: &[OutIdxEntry], out_gen: u64) -> Option<(u32, u32)> {
    let pos = out_idx.partition_point(|e| e.out_gen < out_gen);
    out_idx
        .get(pos)
        .filter(|e| e.out_gen == out_gen)
        .map(|e| (e.dir_idx, e.dst_idx))
}

/// Merges two sorted [`OutIdxEntry`] slices in O(N + M) (`merge_out_idx`).
pub fn merge_out_idx_entries(prev: &[OutIdxEntry], new: &[OutIdxEntry]) -> Vec<OutIdxEntry> {
    if prev.is_empty() {
        return new.to_vec();
    }
    if new.is_empty() {
        return prev.to_vec();
    }
    let mut out = Vec::with_capacity(prev.len() + new.len());
    let cmp =
        |a: &OutIdxEntry, b: &OutIdxEntry| (a.out_gen, a.dir_idx).cmp(&(b.out_gen, b.dir_idx));
    if cmp(&prev[prev.len() - 1], &new[0]).is_le() {
        out.extend_from_slice(prev);
        out.extend_from_slice(new);
        return out;
    }
    let (mut i, mut j) = (0usize, 0usize);
    while i < prev.len() && j < new.len() {
        if cmp(&prev[i], &new[j]).is_le() {
            out.push(prev[i]);
            i += 1;
        } else {
            out.push(new[j]);
            j += 1;
        }
    }
    out.extend_from_slice(&prev[i..]);
    out.extend_from_slice(&new[j..]);
    out
}

/// Sorts [`OutIdxEntry`] slice by `(out_gen, dir_idx)`.
pub fn sort_out_idx_entries(entries: &mut [OutIdxEntry]) {
    sift_host::sort::sort_by_key(&mut entries[..], |e| (e.out_gen, e.dir_idx));
}

#[derive(Debug)]
pub struct BuildRootPartWireArgs<'a0, 'a1, 'a2, 'a3> {
    pub gen_val: u64,
    pub next_seq: u64,
    pub retired_seq: u64,
    pub prev_dir_bytes: &'a0 [u8],
    pub prev_ndir: u32,
    pub new_dir_bytes: &'a1 [u8],
    pub nnew_dir: u32,
    pub prev_out: &'a2 [OutIdxEntry],
    pub new_out: &'a3 [OutIdxEntry],
}
/// Assembles a complete `SiftTransformRoot` section (`sift_transform_write_root_part_merged`).
pub fn build_root_part_wire(
    BuildRootPartWireArgs {
        gen_val,
        next_seq,
        retired_seq,
        prev_dir_bytes,
        prev_ndir,
        new_dir_bytes,
        nnew_dir,
        prev_out,
        new_out,
    }: BuildRootPartWireArgs<'_, '_, '_, '_>,
) -> Vec<u8> {
    let ndir = prev_ndir + nnew_dir;
    let first_seq = if prev_ndir > 0 && prev_dir_bytes.len() >= 8 {
        u64_le(prev_dir_bytes, 0)
    } else if nnew_dir > 0 && new_dir_bytes.len() >= 8 {
        u64_le(new_dir_bytes, 0)
    } else {
        0
    };
    let last_seq = if nnew_dir > 0
        && new_dir_bytes.len() >= (nnew_dir as usize) * XFORM_DIR_ENTRY_BYTES
    {
        u64_le(
            new_dir_bytes,
            ((nnew_dir - 1) as usize) * XFORM_DIR_ENTRY_BYTES,
        )
    } else if prev_ndir > 0 && prev_dir_bytes.len() >= (prev_ndir as usize) * XFORM_DIR_ENTRY_BYTES
    {
        u64_le(
            prev_dir_bytes,
            ((prev_ndir - 1) as usize) * XFORM_DIR_ENTRY_BYTES,
        )
    } else {
        0
    };
    let merged_out = merge_out_idx_entries(prev_out, new_out);
    let total = XFORM_ROOT_BYTES
        + XFORM_DIR_HDR_BYTES
        + prev_dir_bytes.len()
        + new_dir_bytes.len()
        + merged_out.len() * XFORM_OUT_ENTRY_BYTES;
    let mut raw = Vec::with_capacity(total);
    // SiftTransformRoot (48 B)
    raw.extend_from_slice(&SIFT_TRANSFORM_ROOT_MAGIC.to_le_bytes());
    raw.extend_from_slice(&SIFT_TRANSFORM_VERSION.to_le_bytes());
    raw.extend_from_slice(&0u16.to_le_bytes());
    raw.extend_from_slice(&next_seq.to_le_bytes());
    raw.extend_from_slice(&first_seq.to_le_bytes());
    raw.extend_from_slice(&last_seq.to_le_bytes());
    raw.extend_from_slice(&u32::MAX.to_le_bytes());
    raw.extend_from_slice(&u32::MAX.to_le_bytes());
    raw.extend_from_slice(&gen_val.to_le_bytes());
    // SiftTransformDirHdr (16 B)
    raw.extend_from_slice(&ndir.to_le_bytes());
    raw.extend_from_slice(&(merged_out.len() as u32).to_le_bytes());
    raw.extend_from_slice(&retired_seq.to_le_bytes());
    raw.extend_from_slice(prev_dir_bytes);
    raw.extend_from_slice(new_dir_bytes);
    for e in merged_out {
        raw.extend_from_slice(&e.out_gen.to_le_bytes());
        raw.extend_from_slice(&e.dir_idx.to_le_bytes());
        raw.extend_from_slice(&e.dst_idx.to_le_bytes());
    }
    raw
}

/// Single-slot 64 KiB cache for immutable `SEC_TRANSFORM_EVENT` bytes (`xform_ev_cache`).
#[derive(Clone, Debug, Default)]
pub struct XformEvCache {
    locator: [u32; 3],
    gen_val: u64,
    header_blk: u32,
    data: Vec<u8>,
}

impl XformEvCache {
    pub const fn new() -> Self {
        Self {
            locator: [0; 3],
            gen_val: 0,
            header_blk: 0,
            data: Vec::new(),
        }
    }

    pub fn get(&self, locator: [u32; 3], gen_val: u64, header_blk: u32) -> Option<&[u8]> {
        if !self.data.is_empty()
            && self.locator == locator
            && self.gen_val == gen_val
            && self.header_blk == header_blk
        {
            Some(&self.data)
        } else {
            None
        }
    }

    pub fn put(&mut self, locator: [u32; 3], gen_val: u64, header_blk: u32, raw: &[u8]) {
        if raw.is_empty() || raw.len() > XFORM_EV_CACHE_MAX {
            return;
        }
        self.locator = locator;
        self.gen_val = gen_val;
        self.header_blk = header_blk;
        self.data.clear();
        self.data.extend_from_slice(raw);
    }
}

// ---------------------------------------------------------------------------
// Compaction slice & dominant-part decision logic (`src/col/f2/compact/compact.c`)
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct CompactSliceRowsArgs {
    pub nrows: i32,
    pub left: i32,
    pub force_slice: bool,
    pub cut_deferred: bool,
    pub row_bytes: usize,
    pub flush_bytes: usize,
    pub budget: usize,
    pub used: usize,
    pub held: usize,
    pub row_cap: i32,
    pub rows_in: u64,
    pub dropped: u64,
}
/// Computes the row slice length for one granule read (`slice_rows` in `compact.c`).
pub fn compact_slice_rows(
    CompactSliceRowsArgs {
        nrows,
        left,
        force_slice,
        cut_deferred,
        row_bytes,
        flush_bytes,
        budget,
        used,
        held,
        row_cap,
        rows_in,
        dropped,
    }: CompactSliceRowsArgs,
) -> i32 {
    let rb = row_bytes.max(1);
    let granule_sliced = (nrows.max(0) as usize).saturating_mul(rb) > flush_bytes;
    if !cut_deferred && !force_slice && !granule_sliced {
        return left.min(row_cap);
    }
    let limit = if cut_deferred { budget } else { flush_bytes };
    let mut room = limit.saturating_sub(used);
    if cut_deferred {
        room /= 2;
    } else if held < flush_bytes / 2 {
        let mut need = flush_bytes / 2 - held + rb;
        let cap = need.max(budget.saturating_sub(used) / 2);
        let live = rows_in.saturating_sub(dropped);
        if dropped > 0 && rows_in > 0 {
            need = if live == 0 || (need as f64) * (rows_in as f64) >= (cap as f64) * (live as f64)
            {
                cap
            } else {
                cap.min((((need as f64) * (rows_in as f64) / (live as f64)) as usize) + rb)
            };
        }
        room = room.max(need);
    } else if room == 0 && used < budget {
        room = (budget - used) / 2;
    }
    let rows_fit = (room / rb).max(1);
    row_cap.min((left.max(0) as usize).min(rows_fit) as i32)
}

/// One granule slice assigned to a parallel compaction share (`share_of` in `par.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ParShareSlice {
    pub input_idx: u32,
    pub off: u64,
    pub count: u32,
    pub lo: u32,
    pub hi: u32,
}

/// Partitions `granule_counts[0..nin)` into the slices belonging to share `s` of `nshares`.
pub fn compact_par_share_slices(
    granule_counts: &[u32],
    total: u64,
    s: u32,
    nshares: u32,
) -> Vec<ParShareSlice> {
    if nshares == 0 {
        return Vec::new();
    }
    let from = total.saturating_mul(u64::from(s)) / u64::from(nshares);
    let to = total.saturating_mul(u64::from(s + 1)) / u64::from(nshares);
    let mut off = 0u64;
    let mut out = Vec::new();
    for (i, &count) in granule_counts.iter().enumerate() {
        let first = off.max(from);
        let end = (off + u64::from(count)).min(to);
        if first < end {
            out.push(ParShareSlice {
                input_idx: i as u32,
                off,
                count,
                lo: (first - off) as u32,
                hi: (end - off) as u32,
            });
        }
        off += u64::from(count);
    }
    out
}
