//! `SEC_DYN_JSONB` Format 2.1/2.5 dynamic-key builder, key-directory lookup,
//! and JSONB row reconstruction matching `src/col/shred/dyn.c` and `dyn_io.c`.

use core::cmp::Ordering;
use sift_abi::hash::fmix64;
use std::collections::HashMap;

use sift_host::SiftError;

pub use crate::dyn_types::{
    DYN_RES_WIRE_SIZE, DYN_VARIANT_WIRE_SIZE, DYN_WIRE_HDR_SIZE, DYN_WIRE_SUBCOL_SIZE,
    DYN_ZONE_WIRE_SIZE, DynConfig, DynStats, DynTypeTag, DynValue, DynZone,
    SIFT_DYN_BLOB_THRESHOLD, SIFT_DYN_COMPRESS_MIN, SIFT_DYN_DEFAULT_GRAN_ROWS, SIFT_DYN_MAGIC,
    SIFT_DYN_SC_INT8, SIFT_DYN_SC_INT32, SIFT_DYN_SC_SLEN_U8, SIFT_DYN_SC_SLEN_U16,
    SIFT_DYN_SC_SOFF_U16, SIFT_DYN_SC_SOFF_U32, SIFT_DYN_SC_UNIFORM_TAG, SIFT_DYN_SUBCOL_DEFAULT,
    SIFT_DYN_VERSION, SIFT_DYN_WIRE_COMPACT_BOOL, SIFT_DYN_WIRE_COMPACT_RES, SIFT_DYN_WIRE_LZ4,
    SIFT_DYN_WIRE_ZONES_ONLY, SIFT_DYN_WIRE_ZSTD, SIFT_DYN_Z_HAS_BLOB, SIFT_DYN_Z_HAS_FLOAT,
    SIFT_DYN_Z_HAS_INT, SIFT_DYN_Z_HAS_MIXED, SIFT_DYN_Z_HAS_STR, dyn_bloom_i64, dyn_bloom_str,
};

pub(crate) use crate::dyn_types::{DynResEntry, DynSubcol, DynVariantSlot};

use crate::jsonb::{JsonbContainer, JsonbOwned, JsonbValueRef};

const DYN_STR_DEDUP_SLOTS: usize = 4096;
const DYN_STR_DEDUP_MASK: usize = DYN_STR_DEDUP_SLOTS - 1;
const DYN_STR_DEDUP_MAX: usize = 256;

#[inline]
fn key_hash(s: &[u8]) -> u32 {
    let mut h = 14_695_981_039_346_656_037u64;
    for &b in s {
        h ^= u64::from(b);
        h = h.wrapping_mul(1_099_511_628_211);
    }
    fmix64(h) as u32
}

#[derive(Copy, Clone, Debug)]
struct DynCell {
    key_id: u32,
    tag: DynTypeTag,
    b: u8,
    i: i64,
    f: f64,
    off: u64,
    len: u32,
}

#[derive(Clone, Debug)]
struct DynKeyStat {
    name_off: u32,
    name_len: u32,
    count: u32,
    count_by_tag: [u32; 9],
    total_bytes: u64,
    type_mask: u16,
    subcol_id: i32,
}

#[derive(Copy, Clone, Debug, Default)]
struct DedupSlot {
    off: u64,
    len: u32,
    hash: u32,
}

fn append_arena_dedup(buf: &mut Vec<u8>, src: &[u8], dedup: Option<&mut Vec<DedupSlot>>) -> u64 {
    if src.is_empty() {
        return 0;
    }
    let len = src.len() as u32;
    let mut h = 0u32;
    let mut chosen_slot = 0usize;
    if src.len() <= DYN_STR_DEDUP_MAX
        && let Some(tbl) = dedup.as_deref()
    {
        h = key_hash(src);
        for p in 0..4usize {
            let idx = (h as usize).wrapping_add(p) & DYN_STR_DEDUP_MASK;
            let ds = tbl[idx];
            if ds.len == 0 {
                chosen_slot = idx;
                break;
            }
            if ds.hash == h
                && ds.len == len
                && buf
                    .get(ds.off as usize..ds.off as usize + src.len())
                    .is_some_and(|slice| slice == src)
            {
                return ds.off;
            }
            if p == 0 {
                chosen_slot = idx;
            }
        }
    }
    let off = buf.len() as u64;
    buf.extend_from_slice(src);
    if src.len() <= DYN_STR_DEDUP_MAX
        && let Some(tbl) = dedup
    {
        tbl[chosen_slot] = DedupSlot { off, len, hash: h };
    }
    off
}

/// Builder accumulating rows before promoting top-K dynamic subcolumns (`SiftDynBuilder`).
#[derive(Clone, Debug)]
pub struct DynBuilder {
    cfg: DynConfig,
    key_names: Vec<u8>,
    keys: Vec<DynKeyStat>,
    key_map: HashMap<Vec<u8>, u32>,
    arena: Vec<u8>,
    arena_dedup: Vec<DedupSlot>,
    cells: Vec<DynCell>,
    row_off: Vec<u64>,
    nrows: u32,
    raw_input_bytes: u64,
}

impl DynBuilder {
    pub fn new(mut cfg: DynConfig) -> Self {
        if cfg.max_subcols == 0 {
            cfg.max_subcols = SIFT_DYN_SUBCOL_DEFAULT;
        }
        if cfg.min_rows_promote == 0 {
            cfg.min_rows_promote = 2;
        }
        if cfg.granule_rows == 0 {
            cfg.granule_rows = SIFT_DYN_DEFAULT_GRAN_ROWS;
        }
        if cfg.blob_threshold == 0 {
            cfg.blob_threshold = SIFT_DYN_BLOB_THRESHOLD;
        }
        Self {
            cfg,
            key_names: Vec::new(),
            keys: Vec::new(),
            key_map: HashMap::new(),
            arena: Vec::new(),
            arena_dedup: vec![DedupSlot::default(); DYN_STR_DEDUP_SLOTS],
            cells: Vec::new(),
            row_off: vec![0],
            nrows: 0,
            raw_input_bytes: 0,
        }
    }

    pub fn begin_row(&mut self) {
        if self.row_off.len() == self.nrows as usize {
            self.row_off.push(self.cells.len() as u64);
        } else {
            self.row_off[self.nrows as usize] = self.cells.len() as u64;
        }
    }

    pub fn end_row(&mut self) {
        self.nrows += 1;
        let end = self.cells.len() as u64;
        if self.row_off.len() <= self.nrows as usize {
            self.row_off.push(end);
        } else {
            self.row_off[self.nrows as usize] = end;
        }
    }

    fn intern_key(&mut self, key: &[u8]) -> u32 {
        if let Some(&kid) = self.key_map.get(key) {
            return kid;
        }
        let kid = self.keys.len() as u32;
        let off = self.key_names.len() as u32;
        self.key_names.extend_from_slice(key);
        self.key_names.push(0);
        self.keys.push(DynKeyStat {
            name_off: off,
            name_len: key.len() as u32,
            count: 0,
            count_by_tag: [0; 9],
            total_bytes: 0,
            type_mask: 0,
            subcol_id: -1,
        });
        self.key_map.insert(key.to_vec(), kid);
        kid
    }

    fn push_cell(&mut self, key: &[u8], mut cell: DynCell, raw_bytes: u32) {
        let kid = self.intern_key(key);
        cell.key_id = kid;
        let ks = &mut self.keys[kid as usize];
        ks.count += 1;
        ks.count_by_tag[cell.tag as usize] += 1;
        ks.type_mask |= cell.tag.bit();
        ks.total_bytes += key.len() as u64 + u64::from(raw_bytes);
        self.raw_input_bytes += key.len() as u64 + u64::from(raw_bytes) + 4;
        self.cells.push(cell);
    }

    pub fn put_null(&mut self, key: &[u8]) {
        self.push_cell(
            key,
            DynCell {
                key_id: 0,
                tag: DynTypeTag::Null,
                b: 0,
                i: 0,
                f: 0.0,
                off: 0,
                len: 0,
            },
            4,
        );
    }

    pub fn put_bool(&mut self, key: &[u8], v: bool) {
        self.push_cell(
            key,
            DynCell {
                key_id: 0,
                tag: DynTypeTag::Bool,
                b: u8::from(v),
                i: 0,
                f: 0.0,
                off: 0,
                len: 0,
            },
            4,
        );
    }

    pub fn put_i64(&mut self, key: &[u8], v: i64) {
        self.push_cell(
            key,
            DynCell {
                key_id: 0,
                tag: DynTypeTag::Int64,
                b: 0,
                i: v,
                f: 0.0,
                off: 0,
                len: 0,
            },
            8,
        );
    }

    pub fn put_f64(&mut self, key: &[u8], v: f64) {
        self.push_cell(
            key,
            DynCell {
                key_id: 0,
                tag: DynTypeTag::Float64,
                b: 0,
                i: 0,
                f: v,
                off: 0,
                len: 0,
            },
            8,
        );
    }

    pub fn put_str(&mut self, key: &[u8], s: &[u8]) {
        let off = append_arena_dedup(&mut self.arena, s, Some(&mut self.arena_dedup));
        let tag = if s.len() as u32 > self.cfg.blob_threshold {
            DynTypeTag::Blob
        } else {
            DynTypeTag::String
        };
        self.push_cell(
            key,
            DynCell {
                key_id: 0,
                tag,
                b: 0,
                i: 0,
                f: 0.0,
                off,
                len: s.len() as u32,
            },
            s.len() as u32,
        );
    }

    pub fn put_raw_json(&mut self, key: &[u8], tag: DynTypeTag, raw: &[u8]) {
        let off = append_arena_dedup(&mut self.arena, raw, Some(&mut self.arena_dedup));
        self.push_cell(
            key,
            DynCell {
                key_id: 0,
                tag,
                b: 0,
                i: 0,
                f: 0.0,
                off,
                len: raw.len() as u32,
            },
            raw.len() as u32,
        );
    }

    pub fn put_jbv(&mut self, key: &[u8], v: &JsonbValueRef<'_>) {
        match *v {
            JsonbValueRef::Null => self.put_null(key),
            JsonbValueRef::Bool(b) => self.put_bool(key, b),
            JsonbValueRef::String(s) => self.put_str(key, s),
            JsonbValueRef::Numeric(num) => {
                if num.dscale == 0
                    && let Some(iv) = num.to_exact_i64()
                {
                    self.put_i64(key, iv);
                } else {
                    self.put_f64(key, num.to_f64());
                }
            }
            JsonbValueRef::Container(c) => {
                let tag = if c.is_array() {
                    DynTypeTag::Array
                } else {
                    DynTypeTag::Object
                };
                self.put_raw_json(key, tag, c.as_bytes());
            }
        }
    }

    pub fn add_jsonb(&mut self, jb: Option<&JsonbContainer<'_>>) -> Result<(), SiftError> {
        self.begin_row();
        let Some(c) = jb else {
            self.end_row();
            return Ok(());
        };
        if !c.is_object() {
            self.put_raw_json(b"$root", DynTypeTag::Blob, c.as_bytes());
            self.end_row();
            return Ok(());
        }
        for entry in c.object_iter()? {
            let (k, v) = entry?;
            self.put_jbv(k, &v);
        }
        self.end_row();
        Ok(())
    }

    pub fn finish(mut self) -> DynPart {
        let nrows = self.nrows;
        let grows = self.cfg.granule_rows;
        let ngran = if !self.cfg.granule_ends.is_empty() {
            self.cfg.granule_ends.len() as u32
        } else if nrows > 0 {
            nrows.div_ceil(grows)
        } else {
            0
        };

        let mut cands: Vec<(u32, u32, u64)> = Vec::new();
        for (k_idx, ks) in self.keys.iter_mut().enumerate() {
            ks.subcol_id = -1;
            if ks.count >= self.cfg.min_rows_promote {
                cands.push((k_idx as u32, ks.count, ks.total_bytes));
            }
        }
        cands.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.0.cmp(&b.0))
        });
        let npromo = cands.len().min(self.cfg.max_subcols as usize);

        let key_names = self.key_names;
        let mut subcols: Vec<DynSubcol> = cands[..npromo]
            .iter()
            .map(|&(kid, _, _)| {
                let ks = &self.keys[kid as usize];
                DynSubcol {
                    name_off: ks.name_off,
                    name_len: ks.name_len,
                    dominant_tag: pick_dominant_tag(ks),
                    type_mask: ks.type_mask,
                    tags: Vec::new(),
                    iv: Vec::new(),
                    fv: Vec::new(),
                    soff: Vec::new(),
                    slen: Vec::new(),
                    variants: Vec::new(),
                    zones: Vec::new(),
                }
            })
            .collect();
        subcols.sort_by(|a, b| {
            let ka = &key_names[a.name_off as usize..(a.name_off + a.name_len) as usize];
            let kb = &key_names[b.name_off as usize..(b.name_off + b.name_len) as usize];
            ka.cmp(kb)
        });

        let mut mixed_type_subcols = 0u32;
        for (s_idx, sc) in subcols.iter_mut().enumerate() {
            let nm = &key_names[sc.name_off as usize..(sc.name_off + sc.name_len) as usize];
            if let Some(&kid) = self.key_map.get(nm) {
                self.keys[kid as usize].subcol_id = s_idx as i32;
            }
            sc.tags = vec![0u8; nrows as usize];
            match sc.dominant_tag {
                DynTypeTag::Int64 | DynTypeTag::Bool => sc.iv = vec![0i64; nrows as usize],
                DynTypeTag::Float64 => sc.fv = vec![0.0f64; nrows as usize],
                _ => {
                    sc.soff = vec![0u64; nrows as usize];
                    sc.slen = vec![0u32; nrows as usize];
                }
            }
            sc.zones = (0..ngran).map(|_| DynZone::empty()).collect();
            let vt = sc.type_mask & !(DynTypeTag::Absent.bit() | DynTypeTag::Null.bit());
            if vt != 0 && (vt & (vt - 1)) != 0 {
                mixed_type_subcols += 1;
            }
        }

        let mut str_arena = Vec::new();
        let mut blob_arena = Vec::new();
        let mut str_dedup = vec![DedupSlot::default(); DYN_STR_DEDUP_SLOTS];
        let mut res_row_off = vec![0u64; nrows as usize + 1];
        let mut res_entries: Vec<DynResEntry> = Vec::new();
        let mut residual_bytes = 0u64;
        let mut blob_values = 0u32;
        let mut blob_bytes = 0u64;

        let mut cur_g = 0u32;
        for r in 0..nrows {
            let g = if !self.cfg.granule_ends.is_empty() {
                while cur_g + 1 < ngran && r >= self.cfg.granule_ends[cur_g as usize] {
                    cur_g += 1;
                }
                cur_g
            } else {
                r / grows
            };

            res_row_off[r as usize] = res_entries.len() as u64;
            let start = self.row_off[r as usize] as usize;
            let end = self.row_off[r as usize + 1] as usize;
            for c in &self.cells[start..end] {
                let ks = &self.keys[c.key_id as usize];
                if ks.subcol_id >= 0 {
                    let sc = &mut subcols[ks.subcol_id as usize];
                    let z = &mut sc.zones[g as usize];
                    sc.tags[r as usize] = c.tag as u8;
                    z.n_present += 1;
                    z.type_mask |= c.tag.bit();
                    if c.tag == DynTypeTag::Null {
                        z.n_null += 1;
                        continue;
                    }
                    update_zone(z, c, &self.arena, &mut blob_values, &mut blob_bytes);
                    if c.tag != sc.dominant_tag {
                        z.flags |= SIFT_DYN_Z_HAS_MIXED;
                    }
                    if c.tag == sc.dominant_tag {
                        store_dominant(
                            sc,
                            r as usize,
                            c,
                            &self.arena,
                            &mut str_arena,
                            &mut str_dedup,
                        );
                    } else {
                        let (val_u64, val_len) = pack_cell_payload(
                            c,
                            &self.arena,
                            &mut str_arena,
                            &mut blob_arena,
                            &mut str_dedup,
                        );
                        sc.variants.push(DynVariantSlot {
                            row: r,
                            tag: c.tag,
                            b: c.b,
                            val_u64,
                            val_len,
                        });
                    }
                } else {
                    let (val_u64, val_len) = pack_cell_payload(
                        c,
                        &self.arena,
                        &mut str_arena,
                        &mut blob_arena,
                        &mut str_dedup,
                    );
                    if c.tag == DynTypeTag::Blob {
                        blob_values += 1;
                        blob_bytes += u64::from(c.len);
                    }
                    res_entries.push(DynResEntry {
                        key_off: ks.name_off,
                        key_len: ks.name_len,
                        tag: c.tag,
                        b: c.b,
                        val_u64,
                        val_len,
                    });
                    residual_bytes += u64::from(ks.name_len)
                        + if c.tag.is_varlen() {
                            u64::from(c.len)
                        } else {
                            8
                        };
                }
            }
        }
        res_row_off[nrows as usize] = res_entries.len() as u64;

        let mut subcol_bytes = (str_arena.len() + blob_arena.len()) as u64;
        for sc in &subcols {
            subcol_bytes += u64::from(nrows)
                + (sc.variants.len() as u64) * (DYN_VARIANT_WIRE_SIZE as u64)
                + u64::from(ngran) * (DYN_ZONE_WIRE_SIZE as u64);
        }

        DynPart {
            stats: DynStats {
                nrows,
                ngranules: ngran,
                n_distinct_keys: self.keys.len() as u32,
                n_subcols: subcols.len() as u32,
                raw_input_bytes: self.raw_input_bytes,
                subcol_bytes,
                residual_bytes,
                blob_bytes,
                mixed_type_subcols,
                blob_values,
            },
            granule_rows: grows,
            blob_threshold: self.cfg.blob_threshold,
            jsonb_att: self.cfg.jsonb_att,
            zones_only: false,
            key_names,
            subcols,
            str_arena,
            blob_arena,
            res_row_off,
            res_entries,
        }
    }
}

fn update_zone(
    z: &mut DynZone,
    c: &DynCell,
    arena: &[u8],
    blob_values: &mut u32,
    blob_bytes: &mut u64,
) {
    match c.tag {
        DynTypeTag::Int64 => {
            z.n_int += 1;
            z.flags |= SIFT_DYN_Z_HAS_INT;
            z.imin = z.imin.min(c.i);
            z.imax = z.imax.max(c.i);
            z.bloom |= dyn_bloom_i64(c.i);
        }
        DynTypeTag::Float64 => {
            z.n_float += 1;
            if !c.f.is_nan() {
                z.flags |= SIFT_DYN_Z_HAS_FLOAT;
                if c.f < z.fmin {
                    z.fmin = c.f;
                }
                if c.f > z.fmax {
                    z.fmax = c.f;
                }
            }
        }
        DynTypeTag::String => {
            z.n_str += 1;
            z.flags |= SIFT_DYN_Z_HAS_STR;
            z.str_min_len = z.str_min_len.min(c.len);
            z.str_max_len = z.str_max_len.max(c.len);
            z.bloom |= dyn_bloom_str(&arena[c.off as usize..c.off as usize + c.len as usize]);
        }
        DynTypeTag::Blob => {
            z.n_blob += 1;
            z.flags |= SIFT_DYN_Z_HAS_BLOB;
            *blob_values += 1;
            *blob_bytes += u64::from(c.len);
        }
        _ => {}
    }
}

fn store_dominant(
    sc: &mut DynSubcol,
    r: usize,
    c: &DynCell,
    arena: &[u8],
    str_arena: &mut Vec<u8>,
    str_dedup: &mut Vec<DedupSlot>,
) {
    match c.tag {
        DynTypeTag::Int64 => sc.iv[r] = c.i,
        DynTypeTag::Bool => sc.iv[r] = i64::from(c.b),
        DynTypeTag::Float64 => sc.fv[r] = c.f,
        DynTypeTag::String | DynTypeTag::Array | DynTypeTag::Object => {
            let src = &arena[c.off as usize..c.off as usize + c.len as usize];
            sc.soff[r] = append_arena_dedup(str_arena, src, Some(str_dedup));
            sc.slen[r] = c.len;
        }
        _ => {}
    }
}

fn pack_cell_payload(
    c: &DynCell,
    arena: &[u8],
    str_arena: &mut Vec<u8>,
    blob_arena: &mut Vec<u8>,
    str_dedup: &mut Vec<DedupSlot>,
) -> (u64, u32) {
    match c.tag {
        DynTypeTag::Int64 => (c.i as u64, 0),
        DynTypeTag::Float64 => (c.f.to_bits(), 0),
        DynTypeTag::Blob => {
            let src = &arena[c.off as usize..c.off as usize + c.len as usize];
            (append_arena_dedup(blob_arena, src, None), c.len)
        }
        tag if tag.is_varlen() => {
            let src = &arena[c.off as usize..c.off as usize + c.len as usize];
            (append_arena_dedup(str_arena, src, Some(str_dedup)), c.len)
        }
        _ => (0, 0),
    }
}

fn pick_dominant_tag(ks: &DynKeyStat) -> DynTypeTag {
    const ORDER: [DynTypeTag; 6] = [
        DynTypeTag::Int64,
        DynTypeTag::Float64,
        DynTypeTag::String,
        DynTypeTag::Bool,
        DynTypeTag::Array,
        DynTypeTag::Object,
    ];
    let mut best = DynTypeTag::String;
    let mut best_c = 0u32;
    for &t in &ORDER {
        if ks.count_by_tag[t as usize] > best_c {
            best_c = ks.count_by_tag[t as usize];
            best = t;
        }
    }
    best
}

/// Finalized or deserialized `SEC_DYN_JSONB` dynamic-key part (`SiftDynPart`).
#[derive(Clone, Debug, PartialEq)]
pub struct DynPart {
    pub(crate) stats: DynStats,
    pub(crate) granule_rows: u32,
    pub(crate) blob_threshold: u32,
    pub(crate) jsonb_att: i16,
    pub(crate) zones_only: bool,
    pub(crate) key_names: Vec<u8>,
    pub(crate) subcols: Vec<DynSubcol>,
    pub(crate) str_arena: Vec<u8>,
    pub(crate) blob_arena: Vec<u8>,
    pub(crate) res_row_off: Vec<u64>,
    pub(crate) res_entries: Vec<DynResEntry>,
}

impl DynPart {
    #[inline]
    pub const fn stats(&self) -> DynStats {
        self.stats
    }

    #[inline]
    pub const fn attno(&self) -> i16 {
        self.jsonb_att
    }

    #[inline]
    pub const fn is_zones_only(&self) -> bool {
        self.zones_only
    }

    #[inline]
    pub fn subcol_count(&self) -> usize {
        self.subcols.len()
    }

    pub fn subcol_name(&self, subcol: usize) -> Option<&[u8]> {
        let sc = self.subcols.get(subcol)?;
        self.key_names
            .get(sc.name_off as usize..sc.name_off as usize + sc.name_len as usize)
    }

    pub fn find_subcol(&self, key: &[u8]) -> Option<usize> {
        let mut lo = 0usize;
        let mut hi = self.subcols.len();
        while lo < hi {
            let mid = lo + ((hi - lo) >> 1);
            let sc = &self.subcols[mid];
            let name =
                &self.key_names[sc.name_off as usize..sc.name_off as usize + sc.name_len as usize];
            match name.cmp(key) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    #[inline]
    pub fn subcol_type_mask(&self, subcol: usize) -> u16 {
        self.subcols.get(subcol).map_or(0, |sc| sc.type_mask)
    }

    #[inline]
    pub fn subcol_dominant_tag(&self, subcol: usize) -> Option<DynTypeTag> {
        self.subcols.get(subcol).map(|sc| sc.dominant_tag)
    }

    #[inline]
    pub fn subcol_zone(&self, subcol: usize, granule: u32) -> Option<&DynZone> {
        self.subcols
            .get(subcol)
            .and_then(|sc| sc.zones.get(granule as usize))
    }

    fn subcol_read_row(&self, sc: &DynSubcol, row: u32) -> Option<DynValue<'_>> {
        if self.zones_only || sc.tags.is_empty() {
            return None;
        }
        let r = row as usize;
        let tag = DynTypeTag::from_u8(*sc.tags.get(r)?)?;
        if tag == DynTypeTag::Absent {
            return None;
        }
        if tag == DynTypeTag::Null {
            return Some(DynValue::Null);
        }
        if tag == sc.dominant_tag {
            return match tag {
                DynTypeTag::Int64 => Some(DynValue::Int64(sc.iv[r])),
                DynTypeTag::Bool => Some(DynValue::Bool(sc.iv[r] != 0)),
                DynTypeTag::Float64 => Some(DynValue::Float64(sc.fv[r])),
                DynTypeTag::String => Some(DynValue::String(
                    &self.str_arena[sc.soff[r] as usize..sc.soff[r] as usize + sc.slen[r] as usize],
                )),
                DynTypeTag::Array => Some(DynValue::Array(
                    &self.str_arena[sc.soff[r] as usize..sc.soff[r] as usize + sc.slen[r] as usize],
                )),
                DynTypeTag::Object => Some(DynValue::Object(
                    &self.str_arena[sc.soff[r] as usize..sc.soff[r] as usize + sc.slen[r] as usize],
                )),
                _ => None,
            };
        }
        let idx = sc.variants.binary_search_by_key(&row, |vs| vs.row).ok()?;
        let vs = &sc.variants[idx];
        Some(self.decode_tagged_payload(tag, vs.b, vs.val_u64, vs.val_len))
    }

    fn decode_tagged_payload(
        &self,
        tag: DynTypeTag,
        b: u8,
        val_u64: u64,
        val_len: u32,
    ) -> DynValue<'_> {
        let range = val_u64 as usize..val_u64 as usize + val_len as usize;
        match tag {
            DynTypeTag::Null | DynTypeTag::Absent => DynValue::Null,
            DynTypeTag::Bool => DynValue::Bool(b != 0),
            DynTypeTag::Int64 => DynValue::Int64(val_u64 as i64),
            DynTypeTag::Float64 => DynValue::Float64(f64::from_bits(val_u64)),
            DynTypeTag::Blob => DynValue::Blob(&self.blob_arena[range]),
            DynTypeTag::String => DynValue::String(&self.str_arena[range]),
            DynTypeTag::Array => DynValue::Array(&self.str_arena[range]),
            DynTypeTag::Object => DynValue::Object(&self.str_arena[range]),
        }
    }

    pub fn get_value(&self, row: u32, key: &[u8]) -> Option<DynValue<'_>> {
        if row >= self.stats.nrows || self.zones_only {
            return None;
        }
        if let Some(sc_idx) = self.find_subcol(key) {
            return self.subcol_read_row(&self.subcols[sc_idx], row);
        }
        let start = *self.res_row_off.get(row as usize)? as usize;
        let end = *self.res_row_off.get(row as usize + 1)? as usize;
        for re in &self.res_entries[start..end] {
            let k = &self.key_names[re.key_off as usize..re.key_off as usize + re.key_len as usize];
            if k == key {
                return Some(self.decode_tagged_payload(re.tag, re.b, re.val_u64, re.val_len));
            }
        }
        None
    }

    pub fn reconstruct_jsonb(&self, row: u32) -> Result<Option<Vec<u8>>, SiftError> {
        if row >= self.stats.nrows || self.zones_only {
            return Ok(None);
        }
        let mut pairs: Vec<(String, JsonbOwned)> = Vec::new();
        for sc in &self.subcols {
            if let Some(v) = self.subcol_read_row(sc, row) {
                let k = &self.key_names
                    [sc.name_off as usize..sc.name_off as usize + sc.name_len as usize];
                pairs.push((String::from_utf8_lossy(k).into_owned(), dyn_val_to_owned(v)));
            }
        }
        if let (Some(&start), Some(&end)) = (
            self.res_row_off.get(row as usize),
            self.res_row_off.get(row as usize + 1),
        ) {
            for re in &self.res_entries[start as usize..end as usize] {
                let k =
                    &self.key_names[re.key_off as usize..re.key_off as usize + re.key_len as usize];
                let v = self.decode_tagged_payload(re.tag, re.b, re.val_u64, re.val_len);
                pairs.push((String::from_utf8_lossy(k).into_owned(), dyn_val_to_owned(v)));
            }
        }
        Ok(Some(JsonbOwned::Object(pairs).to_container_bytes()?))
    }
}

fn dyn_val_to_owned(val: DynValue<'_>) -> JsonbOwned {
    match val {
        DynValue::Null => JsonbOwned::Null,
        DynValue::Bool(b) => JsonbOwned::Bool(b),
        DynValue::Int64(i) => JsonbOwned::Int64(i),
        DynValue::Float64(f) => JsonbOwned::Float64(f),
        DynValue::String(s) | DynValue::Blob(s) => {
            JsonbOwned::String(String::from_utf8_lossy(s).into_owned())
        }
        DynValue::Array(raw) | DynValue::Object(raw) => JsonbOwned::RawContainer(raw.to_vec()),
    }
}
