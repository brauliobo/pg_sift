//! `SEC_POINT` (`0x0209`, `PNTD` v2) hash-partitioned point lookup directory
//! for single and composite (up to 4 columns) keys matching
//! `src/col/f2/point_dir.{h,c}`.

use sift_codec::{fib64, fmix64};
use sift_f2_wire::tags::{SiftSecDirEntry, SiftSectionTag};
use sift_host::{RelHandle, SiftError};

use crate::container::Part;
use crate::{PartHost, corrupt_data, invalid, le, rup8};

pub const SIFT_POINT_MAGIC: u32 = 0x4454_4E50; // "PNTD"
pub const SIFT_POINT_VERSION: u16 = 2;
pub const SIFT_POINT_MAX_COLS: usize = 8;
pub const SIFT_POINT_MAX_COMP: usize = 4;
pub const SIFT_POINT_NO_LEAF: u16 = u16::MAX;
pub const SIFT_POINT_MIN_ROWS: u32 = 16_384;
pub const SIFT_POINT_LOAD: u32 = 8;
pub const SIFT_POINT_MAX_VALUES: usize = 4096;
pub const SIFT_POINT_ROW_BITS: u32 = 13;
pub const SIFT_POINT_MAX_PCT: u64 = 25;
pub const SIFT_PCOL_UNIQUE: u16 = 1u16 << 0;

/// Key storage kind (`SiftPointKeyKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum PointKeyKind {
    Int64 = 1,
    Uuid16 = 2,
    Text = 3,
    Composite = 4,
}

impl PointKeyKind {
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Int64),
            2 => Some(Self::Uuid16),
            3 => Some(Self::Text),
            4 => Some(Self::Composite),
            _ => None,
        }
    }
}

/// Exact format hash of an integer value (`sift_point_hash_i64`).
#[inline]
pub const fn point_hash_i64(v: i64) -> u64 {
    fmix64(v as u64)
}

/// Exact format hash of a byte slice (`sift_point_hash_bytes`).
pub fn point_hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = fmix64(bytes.len() as u64);
    let chunks = bytes.chunks_exact(8);
    let rem = chunks.remainder();
    for c in chunks {
        let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h = fmix64(h ^ w);
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        h = fmix64(h ^ u64::from_le_bytes(tail));
    }
    h
}

/// Exact composite key hash fold (`sift_point_hash_combine`).
#[inline]
pub const fn point_hash_combine(h: u64, x: u64) -> u64 {
    let fib = fib64(1);
    fmix64(
        h ^ x
            .wrapping_add(fib)
            .wrapping_add(h << 6)
            .wrapping_add(h >> 2),
    )
}

/// Bucket index for `hash` in a table of `1 << log2_buckets` (`sift_point_bucket`).
#[inline]
pub const fn point_bucket(hash: u64, log2_buckets: u32) -> u32 {
    (hash >> (64 - log2_buckets)) as u32
}

#[inline]
pub const fn point_column_buckets(nnz: u32) -> u32 {
    let mut log2_buckets = 4u32;
    while (1u64 << log2_buckets) * (SIFT_POINT_LOAD as u64) < (nnz as u64) {
        log2_buckets += 1;
    }
    log2_buckets
}

/// Estimated section bytes for one key of `nnz` rows (`sift_point_col_bytes`).
#[inline]
pub const fn point_col_bytes(nnz: u32) -> u64 {
    (PointCol::WIRE_SIZE as u64)
        + ((1u64 << point_column_buckets(nnz)) + 1) * 4
        + (nnz as u64) * 4
        + 16
}

/// Budget check keeping `SEC_POINT` within `SIFT_POINT_MAX_PCT` of part bytes.
#[inline]
pub const fn point_dir_fits(spent: u64, cost: u64, part_bytes: u64, out_len: usize) -> bool {
    let max_sec: u64 = (1u64 << 30) - 1024;
    let pct_cap = if part_bytes <= u64::MAX / SIFT_POINT_MAX_PCT {
        (part_bytes * SIFT_POINT_MAX_PCT) / 100
    } else {
        (part_bytes / 100) * SIFT_POINT_MAX_PCT
    };
    let budget = if max_sec < pct_cap { max_sec } else { pct_cap };
    cost <= budget && spent <= budget - cost && (out_len as u64) <= max_sec - (spent + cost)
}

/// 8-byte `SEC_POINT` header (`SiftPointHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PointHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
}

const _: () = assert!(core::mem::size_of::<PointHdr>() == 8);

impl PointHdr {
    pub const WIRE_SIZE: usize = 8;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt_data("SEC_POINT header truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            ncols: le::u16_at(b, 6),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.ncols);
    }
}

/// 32-byte per-key descriptor (`SiftPointCol`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PointCol {
    pub leaves: [u16; SIFT_POINT_MAX_COMP],
    pub key_kind: u8,
    pub nleaves: u8,
    pub flags: u16,
    pub log2_buckets: u32,
    pub nentries: u32,
    pub off_buckets: u32,
    pub off_entries: u32,
    pub pad: u32,
}

const _: () = assert!(core::mem::size_of::<PointCol>() == 32);

impl PointCol {
    pub const WIRE_SIZE: usize = 32;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt_data("SiftPointCol truncated"));
        }
        Ok(Self {
            leaves: [
                le::u16_at(b, 0),
                le::u16_at(b, 2),
                le::u16_at(b, 4),
                le::u16_at(b, 6),
            ],
            key_kind: b[8],
            nleaves: b[9],
            flags: le::u16_at(b, 10),
            log2_buckets: le::u32_at(b, 12),
            nentries: le::u32_at(b, 16),
            off_buckets: le::u32_at(b, 20),
            off_entries: le::u32_at(b, 24),
            pad: le::u32_at(b, 28),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        for i in 0..SIFT_POINT_MAX_COMP {
            le::put_u16_at(dst, i * 2, self.leaves[i]);
        }
        dst[8] = self.key_kind;
        dst[9] = self.nleaves;
        le::put_u16_at(dst, 10, self.flags);
        le::put_u32_at(dst, 12, self.log2_buckets);
        le::put_u32_at(dst, 16, self.nentries);
        le::put_u32_at(dst, 20, self.off_buckets);
        le::put_u32_at(dst, 24, self.off_entries);
        le::put_u32_at(dst, 28, self.pad);
    }

    #[inline]
    pub fn active_leaves(&self) -> &[u16] {
        &self.leaves[..usize::from(self.nleaves).min(SIFT_POINT_MAX_COMP)]
    }
}

/// Key value used for probing a [`PointDir`] column.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PointLookupKey<'a> {
    Int64(i64),
    Bytes(&'a [u8]),
    Composite(Vec<PointLookupKey<'a>>),
}

impl PointLookupKey<'_> {
    pub fn hash(&self) -> u64 {
        match self {
            Self::Int64(v) => point_hash_i64(*v),
            Self::Bytes(b) => point_hash_bytes(b),
            Self::Composite(parts) => {
                let mut h = 0u64;
                for (i, p) in parts.iter().enumerate() {
                    let x = p.hash();
                    h = if i == 0 { x } else { point_hash_combine(h, x) };
                }
                h
            }
        }
    }
}

struct PendingPointCol {
    leaves: [u16; SIFT_POINT_MAX_COMP],
    nleaves: u8,
    key_kind: PointKeyKind,
    hashes: Vec<u64>,
    refs: Vec<u32>,
}

/// Builder for `SEC_POINT` (`0x0209`, `PNTD` v2).
#[derive(Default)]
pub struct PointDirBuilder {
    cols: Vec<PendingPointCol>,
}

impl core::fmt::Debug for PointDirBuilder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PointDirBuilder")
            .field("ncols", &self.cols.len())
            .finish()
    }
}

impl PointDirBuilder {
    pub fn new() -> Self {
        Self { cols: Vec::new() }
    }

    /// Adds a key column (or composite key of up to 4 leaves) with pre-packed
    /// `(granule << 13) | row_in_granule` refs and corresponding key hashes.
    pub fn add_key(
        &mut self,
        leaves: &[u16],
        key_kind: PointKeyKind,
        hashes: Vec<u64>,
        refs: Vec<u32>,
    ) -> Result<(), SiftError> {
        if self.cols.len() >= SIFT_POINT_MAX_COLS {
            return Err(invalid("SEC_POINT exceeds SIFT_POINT_MAX_COLS"));
        }
        if leaves.is_empty() || leaves.len() > SIFT_POINT_MAX_COMP {
            return Err(invalid("SEC_POINT key must have 1..=4 leaves"));
        }
        if hashes.len() != refs.len() {
            return Err(invalid("SEC_POINT hashes and refs length mismatch"));
        }
        let mut arr = [SIFT_POINT_NO_LEAF; SIFT_POINT_MAX_COMP];
        for (i, &leaf) in leaves.iter().enumerate() {
            arr[i] = leaf;
        }
        self.cols.push(PendingPointCol {
            leaves: arr,
            nleaves: leaves.len() as u8,
            key_kind,
            hashes,
            refs,
        });
        Ok(())
    }

    /// Packs `(granule, row_in_granule)` into a `SEC_POINT` entry reference.
    #[inline]
    pub const fn pack_ref(granule: u32, row_in_granule: u16) -> u32 {
        (granule << SIFT_POINT_ROW_BITS) | (row_in_granule as u32)
    }

    /// Serializes the `SEC_POINT` section bytes.
    pub fn finish(self) -> Result<Vec<u8>, SiftError> {
        if self.cols.is_empty() {
            return Err(invalid("cannot serialize empty SEC_POINT"));
        }
        let ncols = self.cols.len();
        let hdr = PointHdr {
            magic: SIFT_POINT_MAGIC,
            version: SIFT_POINT_VERSION,
            ncols: ncols as u16,
        };
        let mut out = vec![0u8; PointHdr::WIRE_SIZE + ncols * PointCol::WIRE_SIZE];
        hdr.encode(&mut out[..PointHdr::WIRE_SIZE]);

        let mut col_descs = Vec::with_capacity(ncols);
        for pc in self.cols {
            let n = pc.hashes.len();
            let log2_buckets = point_column_buckets(n as u32);
            let (starts, b_refs, _b_hashes, unique) =
                scatter_point_buckets(&pc.hashes, &pc.refs, log2_buckets);

            let pad_b = rup8(out.len());
            out.resize(pad_b, 0);
            let off_buckets = out.len() as u32;
            for &s in &starts {
                out.extend_from_slice(&s.to_le_bytes());
            }
            let pad_e = rup8(out.len());
            out.resize(pad_e, 0);
            let off_entries = out.len() as u32;
            for &r in &b_refs {
                out.extend_from_slice(&r.to_le_bytes());
            }

            col_descs.push(PointCol {
                leaves: pc.leaves,
                key_kind: pc.key_kind as u8,
                nleaves: pc.nleaves,
                flags: if unique { SIFT_PCOL_UNIQUE } else { 0 },
                log2_buckets,
                nentries: n as u32,
                off_buckets,
                off_entries,
                pad: 0,
            });
        }

        for (k, cd) in col_descs.iter().enumerate() {
            let off = PointHdr::WIRE_SIZE + k * PointCol::WIRE_SIZE;
            cd.encode(&mut out[off..off + PointCol::WIRE_SIZE]);
        }
        Ok(out)
    }
}

/// Candidate row set returned by [`PointDir::lookup`] (`SiftPointCands`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PointCands {
    /// Sorted, deduplicated `(granule << 13) | row_in_granule` refs.
    pub refs: Vec<u32>,
}

impl PointCands {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.refs.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.refs.len()
    }

    fn first_at(&self, g: u32) -> usize {
        self.refs
            .partition_point(|&r| (r >> SIFT_POINT_ROW_BITS) < g)
    }

    /// Returns ascending row indices within granule `g` (`sift_point_cands_rows`).
    pub fn rows_in_granule(&self, g: u32) -> Vec<u16> {
        let lo = self.first_at(g);
        let mask = (1u32 << SIFT_POINT_ROW_BITS) - 1;
        let mut out = Vec::new();
        for &r in &self.refs[lo..] {
            if (r >> SIFT_POINT_ROW_BITS) != g {
                break;
            }
            out.push((r & mask) as u16);
        }
        out
    }

    /// Returns the first granule `>= g` with a candidate, or `None`.
    pub fn next_granule(&self, g: u32) -> Option<u32> {
        let lo = self.first_at(g);
        self.refs.get(lo).map(|&r| r >> SIFT_POINT_ROW_BITS)
    }
}

/// Opened `SEC_POINT` (`0x0209`) directory header and column descriptors.
#[derive(Clone, Debug)]
pub struct PointDir {
    pub sec: SiftSecDirEntry,
    pub hdr: PointHdr,
    pub cols: Vec<PointCol>,
}

impl PointDir {
    /// Opens and validates the `SEC_POINT` header and descriptors from `part`.
    /// Returns `Ok(None)` if absent or of an unknown version (matching C).
    pub fn open<H: PartHost>(
        host: &H,
        rel: RelHandle,
        part: &Part,
    ) -> Result<Option<Self>, SiftError> {
        let Some(&sec) = part.section_tag(SiftSectionTag::SecPoint) else {
            return Ok(None);
        };
        if (sec.len as usize) < PointHdr::WIRE_SIZE {
            return Err(corrupt_data("SEC_POINT is shorter than its header"));
        }
        let head_max = PointHdr::WIRE_SIZE + SIFT_POINT_MAX_COLS * PointCol::WIRE_SIZE;
        let head_len = (sec.len as usize).min(head_max);
        let mut head = vec![0u8; head_len];
        part.read_section_bytes(host, rel, &sec, 0, &mut head)?;
        let hdr = PointHdr::decode(&head)?;
        if hdr.magic != SIFT_POINT_MAGIC {
            return Err(corrupt_data("SEC_POINT has wrong magic"));
        }
        if hdr.version != SIFT_POINT_VERSION {
            return Ok(None);
        }
        let ncols = usize::from(hdr.ncols);
        if ncols == 0
            || ncols > SIFT_POINT_MAX_COLS
            || (sec.len as usize) < PointHdr::WIRE_SIZE + ncols * PointCol::WIRE_SIZE
        {
            return Err(corrupt_data("SEC_POINT has invalid ncols"));
        }
        let mut cols = Vec::with_capacity(ncols);
        for k in 0..ncols {
            let off = PointHdr::WIRE_SIZE + k * PointCol::WIRE_SIZE;
            let c = PointCol::decode(&head[off..off + PointCol::WIRE_SIZE])?;
            validate_point_col(&c, sec.len)?;
            cols.push(c);
        }
        Ok(Some(Self { sec, hdr, cols }))
    }

    /// Finds the key descriptor matching `leaves` in exact order.
    pub fn find_key(&self, leaves: &[u16]) -> Option<(usize, &PointCol)> {
        self.cols
            .iter()
            .enumerate()
            .find(|(_, c)| c.active_leaves() == leaves)
    }

    /// Looks up one or more key values on key index `col_idx`, reading ONLY
    /// the needed buckets and entry slices from `part`.
    pub fn lookup<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        part: &Part,
        col_idx: usize,
        keys: &[PointLookupKey<'_>],
    ) -> Result<PointCands, SiftError> {
        let col = self
            .cols
            .get(col_idx)
            .ok_or_else(|| invalid("SEC_POINT col_idx out of range"))?;
        if keys.is_empty() {
            return Ok(PointCands::default());
        }
        let mut buckets: Vec<u32> = keys
            .iter()
            .map(|k| point_bucket(k.hash(), col.log2_buckets))
            .collect();
        buckets.sort_unstable();
        buckets.dedup();

        let mut refs = Vec::new();
        for b in buckets {
            let mut rbuf = [0u8; 8];
            let boff = u64::from(col.off_buckets) + u64::from(b) * 4;
            part.read_section_bytes(host, rel, &self.sec, boff, &mut rbuf)?;
            let lo = le::u32_at(&rbuf, 0);
            let hi = le::u32_at(&rbuf, 4);
            if lo > hi || hi > col.nentries {
                return Err(corrupt_data("SEC_POINT bucket is past its entries"));
            }
            let cnt = (hi - lo) as usize;
            if cnt > 0 {
                let mut ebuf = vec![0u8; cnt * 4];
                let eoff = u64::from(col.off_entries) + u64::from(lo) * 4;
                part.read_section_bytes(host, rel, &self.sec, eoff, &mut ebuf)?;
                for i in 0..cnt {
                    refs.push(le::u32_at(&ebuf, i * 4));
                }
            }
        }
        refs.sort_unstable();
        refs.dedup();
        Ok(PointCands { refs })
    }
}

fn validate_point_col(c: &PointCol, sec_len: u64) -> Result<(), SiftError> {
    if c.nleaves == 0
        || usize::from(c.nleaves) > SIFT_POINT_MAX_COMP
        || PointKeyKind::from_u8(c.key_kind).is_none()
        || c.log2_buckets < 1
        || c.log2_buckets > 31
    {
        return Err(corrupt_data("SEC_POINT column descriptor is invalid"));
    }
    let nb_bytes = ((1u64 << c.log2_buckets) + 1) * 4;
    let ent_bytes = u64::from(c.nentries) * 4;
    if u64::from(c.off_buckets) + nb_bytes > sec_len
        || u64::from(c.off_entries) + ent_bytes > sec_len
    {
        return Err(corrupt_data("SEC_POINT column lies past end of section"));
    }
    Ok(())
}

/// Full structural verification of every bucket table and entry in `SEC_POINT`.
pub fn verify_point_dir<H: PartHost>(
    host: &H,
    rel: RelHandle,
    part: &Part,
) -> Result<(), SiftError> {
    let Some(pd) = PointDir::open(host, rel, part)? else {
        return Ok(());
    };
    for col in &pd.cols {
        let nb = 1usize << col.log2_buckets;
        let mut bbuf = vec![0u8; (nb + 1) * 4];
        part.read_section_bytes(host, rel, &pd.sec, u64::from(col.off_buckets), &mut bbuf)?;
        let mut prev = 0u32;
        for i in 0..=nb {
            let cur = le::u32_at(&bbuf, i * 4);
            if cur < prev || cur > col.nentries || (i == 0 && cur != 0) {
                return Err(corrupt_data("SEC_POINT bucket offsets are non-monotonic"));
            }
            prev = cur;
        }
        if prev != col.nentries {
            return Err(corrupt_data("SEC_POINT final bucket offset != nentries"));
        }
        let mut ebuf = vec![0u8; (col.nentries as usize) * 4];
        part.read_section_bytes(host, rel, &pd.sec, u64::from(col.off_entries), &mut ebuf)?;
        for i in 0..(col.nentries as usize) {
            let r = le::u32_at(&ebuf, i * 4);
            let g = r >> SIFT_POINT_ROW_BITS;
            if g >= part.hdr.ngranules {
                return Err(corrupt_data("SEC_POINT entry names granule past part end"));
            }
        }
    }
    Ok(())
}

/// Scatters `(hashes, refs)` into `1 << log2_buckets` buckets and determines whether
/// all buckets contain unique hashes (`<= 64` per bucket with no duplicates).
pub fn scatter_point_buckets(
    hashes: &[u64],
    refs: &[u32],
    log2_buckets: u32,
) -> (Vec<u32>, Vec<u32>, Vec<u64>, bool) {
    let n = hashes.len();
    let nb = 1usize << log2_buckets;
    let mut starts = vec![0u32; nb + 1];
    for &h in hashes {
        let b = point_bucket(h, log2_buckets) as usize;
        starts[b + 1] += 1;
    }
    for b in 0..nb {
        starts[b + 1] += starts[b];
    }
    let mut at = starts[..nb].to_vec();
    let mut b_refs = vec![0u32; n];
    let mut b_hashes = vec![0u64; n];
    for (&h, &r) in hashes.iter().zip(refs.iter()) {
        let b = point_bucket(h, log2_buckets) as usize;
        let pos = at[b] as usize;
        at[b] += 1;
        b_refs[pos] = r;
        b_hashes[pos] = h;
    }
    let mut unique = true;
    for b in 0..nb {
        let lo = starts[b] as usize;
        let hi = starts[b + 1] as usize;
        let cnt = hi - lo;
        if cnt > 64 {
            unique = false;
            break;
        }
        if cnt >= 2 {
            let slice = &mut b_hashes[lo..hi];
            slice.sort_unstable();
            if slice.windows(2).any(|w| w[0] == w[1]) {
                unique = false;
                break;
            }
        }
    }
    (starts, b_refs, b_hashes, unique)
}
