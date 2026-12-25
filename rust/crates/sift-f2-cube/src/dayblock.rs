//! Daily summary tables (`SiftScopeDayTable`), `dayblock_widen` widening,
//! `dayblock_sparse` singleton/key-packed DayBlock wire codecs, and LZ4 wrapper
//! matching `src/col/f2/cube/{dayblock.c,dayblock_sparse.c,dayblock_widen.c}`.

use sift_f2_wire::meas_mask::{SiftMeasMask, put_varint_vec};
use sift_host::{Host, SiftError};

use crate::le;
use crate::lz4;
use crate::shape::{
    SIFT_SLA_SKIP, ScopeRowInput, SiftScopeCubeAcc, SiftScopeLeafAgg, SiftScopeShape, day_time_ok,
    scope_day_of, scope_day_start, scope_month_of, scope_month_start,
};
use crate::wire::{WireCur, decode_cube, encode_cube};

pub const SIFT_DAYBLOCK_LZ4: u8 = 1 << 0;
pub const SIFT_DAYBLOCK_SPARSE: u8 = 1 << 1;
pub const SIFT_DAYBLOCK_KEY_PACK: u8 = 1 << 2;
pub const SIFT_DAYBLOCK_KNOWN: u8 =
    SIFT_DAYBLOCK_LZ4 | SIFT_DAYBLOCK_SPARSE | SIFT_DAYBLOCK_KEY_PACK;
pub const SIFT_DAYBLOCK_KEY_PACK_MAX_RAW: usize = 4096;
pub const DAYBLOCK_ENTRY_SIZE: usize = 32;

pub const SP_ALL_SINGLETON: u8 = 1 << 0;
pub const SP_ALL_MIDNIGHT: u8 = 1 << 1;
pub const SP_HAS_BINS: u8 = 1 << 2;
pub const SP_HAS_FLOATS: u8 = 1 << 3;
pub const SP_MINMAX: u8 = 1 << 4;
pub const SP_ALL_NORMAL: u8 = 1 << 5;
pub const SP_KNOWN: u8 =
    SP_ALL_SINGLETON | SP_ALL_MIDNIGHT | SP_HAS_BINS | SP_HAS_FLOATS | SP_MINMAX | SP_ALL_NORMAL;

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeDayBlockEntry {
    pub key_ord: u32,
    pub month_id: i32,
    pub day_mask: u32,
    pub len: u32,
    pub off: u64,
    pub raw_len: u32,
    pub flags: u8,
}

impl SiftScopeDayBlockEntry {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.key_ord.to_le_bytes());
        out.extend_from_slice(&self.month_id.to_le_bytes());
        out.extend_from_slice(&self.day_mask.to_le_bytes());
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(&self.off.to_le_bytes());
        out.extend_from_slice(&self.raw_len.to_le_bytes());
        out.push(self.flags);
        out.extend_from_slice(&[0u8; 3]);
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < DAYBLOCK_ENTRY_SIZE {
            return Err(SiftError::corrupt_data("truncated SiftScopeDayBlockEntry"));
        }
        Ok(Self {
            key_ord: le::u32_at(bytes, 0),
            month_id: le::i32_at(bytes, 4),
            day_mask: le::u32_at(bytes, 8),
            len: le::u32_at(bytes, 12),
            off: le::u64_at(bytes, 16),
            raw_len: le::u32_at(bytes, 24),
            flags: bytes[28],
        })
    }
}

#[derive(Clone, Debug)]
pub struct SiftScopeDayEntry {
    pub day_id: i32,
    pub row_count: u64,
    pub time_min: i64,
    pub time_max: i64,
    pub time_nn: u32,
    pub time_min_cnt: u32,
    pub time_max_cnt: u32,
    pub has_time: bool,
    pub leaves: Vec<SiftScopeLeafAgg>,
}

/// Daily summary table supporting `dayblock_widen` widening (`dayblock_widen.c`).
#[derive(Clone, Debug, Default)]
pub struct SiftScopeDayTable {
    pub shape: SiftScopeShape,
    pub entries: Vec<SiftScopeDayEntry>,
    initialized: bool,
}

impl SiftScopeDayTable {
    pub fn new(shape: SiftScopeShape) -> Self {
        Self {
            shape: day_only_shape(shape),
            entries: Vec::new(),
            initialized: true,
        }
    }

    pub fn sort(&mut self) {
        self.entries.sort_by_key(|e| e.day_id);
    }

    /// Widens the day table to include trailing measures as all-NULL (`sift_sday_widen`).
    pub fn widen(&mut self, to: &SiftScopeShape) {
        if !self.initialized {
            self.shape = day_only_shape(*to);
            self.initialized = true;
            return;
        }
        if to.nmeas <= self.shape.nmeas {
            return;
        }
        let from = usize::from(self.shape.nmeas);
        let kept = SiftMeasMask::low_bits(u32::from(self.shape.nmeas));
        let grown = SiftMeasMask::low_bits(u32::from(to.nmeas)).andnot(kept);
        self.shape.nmeas = to.nmeas;
        self.shape.float_meas = (self.shape.float_meas & kept) | (to.float_meas & grown);
        self.shape.bin_meas = (self.shape.bin_meas & kept) | (to.bin_meas & grown);
        for de in &mut self.entries {
            for m in from..usize::from(to.nmeas) {
                de.leaves.push(SiftScopeLeafAgg::empty_for(
                    &self.shape,
                    m as u32,
                    de.row_count,
                ));
            }
        }
    }

    fn slot_idx(&mut self, day_id: i32, shape: SiftScopeShape) -> usize {
        if !self.initialized {
            self.shape = day_only_shape(shape);
            self.initialized = true;
        } else if shape.nmeas > self.shape.nmeas {
            self.widen(&shape);
        }
        if let Some(pos) = self.entries.iter().position(|e| e.day_id == day_id) {
            return pos;
        }
        let nm = usize::from(self.shape.nmeas);
        let mut leaves = Vec::with_capacity(nm);
        for m in 0..nm {
            leaves.push(SiftScopeLeafAgg::empty_for(&self.shape, m as u32, 0));
        }
        self.entries.push(SiftScopeDayEntry {
            day_id,
            row_count: 0,
            time_min: 0,
            time_max: 0,
            time_nn: 0,
            time_min_cnt: 0,
            time_max_cnt: 0,
            has_time: false,
            leaves,
        });
        self.entries.len() - 1
    }

    pub fn add_row(
        &mut self,
        shape: SiftScopeShape,
        row: &ScopeRowInput<'_>,
        bin_cut: Option<&[[f64; 2]]>,
    ) {
        let Some(ts) = row.time else {
            return;
        };
        if !day_time_ok(ts) {
            return;
        }
        let day_id = scope_day_of(ts);
        let idx = self.slot_idx(day_id, shape);
        let tbl_shape = self.shape;
        let de = &mut self.entries[idx];
        let nm = usize::from(tbl_shape.nmeas);
        for m in 0..nm {
            match row.meas.get(m).copied().flatten() {
                None => de.leaves[m].nnull += 1,
                Some(Err(())) => de.leaves[m].zflags |= SIFT_SLA_SKIP,
                Some(Ok(v)) => {
                    let first = de.row_count == de.leaves[m].nnull;
                    de.leaves[m].add_val(&tbl_shape, bin_cut, m as u32, first, v);
                }
            }
        }
        merge_day_entry_time(de, ts, ts, 1, 1, 1);
        de.row_count += 1;
    }

    pub fn merge_cube(&mut self, day_id: i32, src: &SiftScopeCubeAcc) -> Result<(), SiftError> {
        if self.initialized && !self.shape.shape_compatible(&day_only_shape(src.shape)) {
            return Err(SiftError::corrupt_data(
                "dayblock merge incompatible cube shape",
            ));
        }
        let idx = self.slot_idx(day_id, src.shape);
        let tbl_shape = self.shape;
        let de = &mut self.entries[idx];
        let dst_rows = de.row_count;
        for m in 0..usize::from(tbl_shape.nmeas) {
            let other = if m < src.leaf.len() {
                src.leaf[m]
            } else {
                SiftScopeLeafAgg::empty_for(&tbl_shape, m as u32, src.row_count)
            };
            de.leaves[m].merge_from(&tbl_shape, m as u32, dst_rows, &other, src.row_count);
        }
        if src.has_time {
            merge_day_entry_time(
                de,
                src.time_min,
                src.time_max,
                src.time_nn,
                src.time_min_cnt,
                src.time_max_cnt,
            );
        }
        de.row_count += src.row_count;
        Ok(())
    }

    pub fn entry_to_cube(&self, idx: usize) -> SiftScopeCubeAcc {
        let de = &self.entries[idx];
        SiftScopeCubeAcc {
            shape: day_only_shape(self.shape),
            row_count: de.row_count,
            time_min: de.time_min,
            time_max: de.time_max,
            time_nn: u64::from(de.time_nn),
            time_min_cnt: u64::from(de.time_min_cnt),
            time_max_cnt: u64::from(de.time_max_cnt),
            has_time: de.has_time,
            partial: false,
            leaf: de.leaves.clone(),
            dims: Vec::new(),
            rollups: Vec::new(),
            dsets: Vec::new(),
        }
    }
}

#[inline]
fn day_only_shape(s: SiftScopeShape) -> SiftScopeShape {
    SiftScopeShape {
        nmeas: s.nmeas,
        float_meas: s.float_meas,
        bin_meas: s.bin_meas,
        minmax: s.minmax,
        ..SiftScopeShape::default()
    }
}

#[inline]
const fn clamp_u32_cnt(v: u64) -> u32 {
    if v <= u32::MAX as u64 { v as u32 } else { 0 }
}

pub use crate::dayblock_sparse::analyze_sparse;
use crate::dayblock_sparse::{
    read_sparse_day, read_sparse_header, write_sparse_day, write_sparse_header,
};

fn try_compress_dayblock(raw: &[u8], host: Option<&dyn Host>) -> Option<Vec<u8>> {
    if raw.len() < 128 {
        return None;
    }
    host.and_then(|h| lz4::try_compress(h, raw))
}

/// Packs one `(key_ord, month_id)` slice of a sorted `SiftScopeDayTable` into a
/// DayBlock (costed sparse vs dense + optional LZ4) matching `sift_dayblock_pack_month`.
pub fn pack_dayblock_month(
    key_ord: u32,
    month_id: i32,
    dt: &SiftScopeDayTable,
    start: usize,
    nentries: usize,
    host: Option<&dyn Host>,
) -> Result<(Vec<u8>, SiftScopeDayBlockEntry), SiftError> {
    let mstart_day = scope_day_of(scope_month_start(month_id));
    let mut dense_raw = Vec::new();
    let mut mask = 0u32;
    for i in 0..nentries {
        let de = &dt.entries[start + i];
        let d = de.day_id - mstart_day;
        if !(0..31).contains(&d) {
            return Err(SiftError::InvalidParam {
                msg: format!("day {} outside month {}", de.day_id, month_id),
            });
        }
        mask |= 1u32 << (d as u32);
        let cube = dt.entry_to_cube(start + i);
        let mut cb = Vec::new();
        encode_cube(&cube, host, &mut cb)?;
        put_varint_vec(&mut dense_raw, cb.len() as u64);
        dense_raw.extend_from_slice(&cb);
    }
    let dense_comp = try_compress_dayblock(&dense_raw, host);
    let dense_len = dense_comp.as_ref().map_or(dense_raw.len(), Vec::len);

    let mut sp_raw = Vec::new();
    let sp_comp = if nentries > 0 {
        let vf = analyze_sparse(dt, start, nentries);
        write_sparse_header(&mut sp_raw, &dt.shape, vf);
        for i in 0..nentries {
            write_sparse_day(&mut sp_raw, dt, start + i, vf, host)?;
        }
        try_compress_dayblock(&sp_raw, host)
    } else {
        None
    };
    let sp_len = sp_comp.as_ref().map_or(sp_raw.len(), Vec::len);
    let use_sparse = nentries > 0 && sp_len < dense_len;

    let (bytes, raw_len, flags) = if use_sparse {
        let is_lz4 = sp_comp.is_some();
        let b = sp_comp.unwrap_or(sp_raw.clone());
        (
            b,
            sp_raw.len() as u32,
            SIFT_DAYBLOCK_SPARSE | if is_lz4 { SIFT_DAYBLOCK_LZ4 } else { 0 },
        )
    } else {
        let is_lz4 = dense_comp.is_some();
        let b = dense_comp.unwrap_or(dense_raw.clone());
        (
            b,
            dense_raw.len() as u32,
            if is_lz4 { SIFT_DAYBLOCK_LZ4 } else { 0 },
        )
    };
    let entry = SiftScopeDayBlockEntry {
        key_ord,
        month_id,
        day_mask: mask,
        len: bytes.len() as u32,
        off: 0,
        raw_len,
        flags,
    };
    Ok((bytes, entry))
}

/// Packs all occupied months of a sorted `SiftScopeDayTable` into 1 key-packed DayBlock
/// matching `sift_dayblock_pack_key`. Returns `Ok(None)` if ineligible.
pub fn pack_dayblock_key(
    key_ord: u32,
    dt: &SiftScopeDayTable,
    host: Option<&dyn Host>,
) -> Result<Option<(Vec<u8>, SiftScopeDayBlockEntry)>, SiftError> {
    if dt.entries.is_empty() {
        return Ok(None);
    }
    let first_mid = scope_month_of(scope_day_start(dt.entries[0].day_id));
    let last_mid = scope_month_of(scope_day_start(dt.entries[dt.entries.len() - 1].day_id));
    let span = i64::from(last_mid) - i64::from(first_mid);
    if span < 0 || span > i64::from(u32::MAX) {
        return Ok(None);
    }
    let mut nmonths = 0u32;
    let mut k = 0usize;
    while k < dt.entries.len() {
        let mid = scope_month_of(scope_day_start(dt.entries[k].day_id));
        nmonths += 1;
        k += 1;
        while k < dt.entries.len() && scope_month_of(scope_day_start(dt.entries[k].day_id)) == mid {
            k += 1;
        }
    }
    if nmonths <= 1 {
        return Ok(None);
    }
    let vf = analyze_sparse(dt, 0, dt.entries.len());
    let mut raw = Vec::new();
    write_sparse_header(&mut raw, &dt.shape, vf);
    put_varint_vec(&mut raw, u64::from(nmonths));
    let mut prev_mid = first_mid;
    let mut i = 0usize;
    while i < dt.entries.len() {
        let mid = scope_month_of(scope_day_start(dt.entries[i].day_id));
        let mstart = scope_day_of(scope_month_start(mid));
        let mut j = i;
        let mut mask = 0u32;
        while j < dt.entries.len() && scope_month_of(scope_day_start(dt.entries[j].day_id)) == mid {
            let d = dt.entries[j].day_id - mstart;
            if !(0..31).contains(&d) {
                return Err(SiftError::corrupt_data(
                    "day outside month in key-packed dayblock",
                ));
            }
            mask |= 1u32 << (d as u32);
            j += 1;
        }
        if i > 0 {
            put_varint_vec(&mut raw, (i64::from(mid) - i64::from(prev_mid) - 1) as u64);
        }
        put_varint_vec(&mut raw, u64::from(mask));
        for idx in i..j {
            write_sparse_day(&mut raw, dt, idx, vf, host)?;
        }
        if raw.len() > SIFT_DAYBLOCK_KEY_PACK_MAX_RAW {
            return Ok(None);
        }
        prev_mid = mid;
        i = j;
    }
    let comp = try_compress_dayblock(&raw, host);
    let is_lz4 = comp.is_some();
    let raw_len = raw.len() as u32;
    let bytes = comp.unwrap_or(raw);
    let entry = SiftScopeDayBlockEntry {
        key_ord,
        month_id: first_mid,
        day_mask: span as u32,
        len: bytes.len() as u32,
        off: 0,
        raw_len,
        flags: SIFT_DAYBLOCK_KEY_PACK | if is_lz4 { SIFT_DAYBLOCK_LZ4 } else { 0 },
    };
    Ok(Some((bytes, entry)))
}

fn decompress_dayblock(
    bytes: &[u8],
    entry: &SiftScopeDayBlockEntry,
    host: Option<&dyn Host>,
) -> Result<Vec<u8>, SiftError> {
    if (entry.flags & SIFT_DAYBLOCK_LZ4) == 0 {
        if entry.raw_len != entry.len || bytes.len() != entry.len as usize {
            return Err(SiftError::corrupt_data(
                "uncompressed dayblock length mismatch",
            ));
        }
        return Ok(bytes.to_vec());
    }
    if entry.raw_len == 0
        || u64::from(entry.raw_len) > u64::from(entry.len).saturating_mul(255)
        || bytes.len() != entry.len as usize
    {
        return Err(SiftError::corrupt_data(
            "invalid LZ4 dayblock header lengths",
        ));
    }
    let h = host.ok_or_else(|| {
        SiftError::unsupported(
            "LZ4 dayblock requires Host decompression",
            "Pass a Host supporting LZ4.",
        )
    })?;
    let mut raw = vec![0u8; entry.raw_len as usize];
    lz4::decompress_exact(h, bytes, &mut raw)?;
    Ok(raw)
}

/// Unpacks a month or key-packed DayBlock into `dst` (`sift_dayblock_unpack_to_table`).
pub fn unpack_dayblock_to_table(
    bytes: &[u8],
    entry: &SiftScopeDayBlockEntry,
    dst: &mut SiftScopeDayTable,
    host: Option<&dyn Host>,
) -> Result<(), SiftError> {
    if (entry.flags & !SIFT_DAYBLOCK_KNOWN) != 0 {
        return Err(SiftError::corrupt_data("unknown dayblock flags"));
    }
    let raw = decompress_dayblock(bytes, entry, host)?;
    let mut c = WireCur::new(&raw);
    if (entry.flags & SIFT_DAYBLOCK_KEY_PACK) != 0 {
        let (sh, vf) = read_sparse_header(&mut c)?;
        let nmonths = c.get_var();
        if c.is_bad() || nmonths == 0 {
            return Err(SiftError::corrupt_data(
                "invalid key-packed dayblock month count",
            ));
        }
        let mut cur_mid = i64::from(entry.month_id);
        for mi in 0..nmonths {
            if mi > 0 {
                let dm = c.get_var();
                if c.is_bad()
                    || dm > i32::MAX as u64
                    || cur_mid + 1 + dm as i64 > i64::from(i32::MAX)
                {
                    return Err(SiftError::corrupt_data(
                        "invalid key-packed dayblock month delta",
                    ));
                }
                cur_mid += 1 + dm as i64;
            }
            let mask64 = c.get_var();
            if c.is_bad() || mask64 == 0 || (mask64 >> 31) != 0 {
                return Err(SiftError::corrupt_data(
                    "invalid key-packed dayblock day mask",
                ));
            }
            let mstart = scope_day_of(scope_month_start(cur_mid as i32));
            for d in 0..31u32 {
                if ((mask64 >> d) & 1) == 0 {
                    continue;
                }
                if let Some(cube) = read_sparse_day(&mut c, &sh, vf, mstart + d as i32, true, host)?
                {
                    dst.merge_cube(mstart + d as i32, &cube)?;
                }
            }
        }
    } else if (entry.flags & SIFT_DAYBLOCK_SPARSE) != 0 {
        let (sh, vf) = read_sparse_header(&mut c)?;
        let mstart = scope_day_of(scope_month_start(entry.month_id));
        for d in 0..31u32 {
            if ((entry.day_mask >> d) & 1) == 0 {
                continue;
            }
            if let Some(cube) = read_sparse_day(&mut c, &sh, vf, mstart + d as i32, true, host)? {
                dst.merge_cube(mstart + d as i32, &cube)?;
            }
        }
    } else {
        let mstart = scope_day_of(scope_month_start(entry.month_id));
        for d in 0..31u32 {
            if ((entry.day_mask >> d) & 1) == 0 {
                continue;
            }
            let clen = c.get_var() as usize;
            let cbytes = c.get_bytes(clen);
            if c.is_bad() {
                return Err(SiftError::corrupt_data("truncated dense dayblock cube"));
            }
            let cube = decode_cube(cbytes, host)?;
            dst.merge_cube(mstart + d as i32, &cube)?;
        }
    }
    if c.is_bad() || !c.at_end() {
        return Err(SiftError::corrupt_data(
            "trailing bytes in dayblock payload",
        ));
    }
    Ok(())
}

fn merge_day_entry_time(
    de: &mut SiftScopeDayEntry,
    tmin: i64,
    tmax: i64,
    tnn_in: u64,
    tlo_in: u64,
    thi_in: u64,
) {
    let mut dst = crate::shape::TimeAcc {
        has: de.has_time,
        min: de.time_min,
        max: de.time_max,
        nn: u64::from(de.time_nn),
        min_cnt: u64::from(de.time_min_cnt),
        max_cnt: u64::from(de.time_max_cnt),
    };
    dst.merge_from(crate::shape::TimeAcc {
        has: true,
        min: tmin,
        max: tmax,
        nn: tnn_in,
        min_cnt: tlo_in,
        max_cnt: thi_in,
    });
    de.has_time = dst.has;
    de.time_min = dst.min;
    de.time_max = dst.max;
    de.time_nn = clamp_u32_cnt(dst.nn);
    de.time_min_cnt = clamp_u32_cnt(dst.min_cnt);
    de.time_max_cnt = clamp_u32_cnt(dst.max_cnt);
}
