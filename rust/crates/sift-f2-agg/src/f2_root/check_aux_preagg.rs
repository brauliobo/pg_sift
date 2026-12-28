//! Pure safe-Rust `SEC_PREAGG` section validator (`src/col/f2/check_aux.c:check_preagg`).

use core::ffi::CStr;

use crate::f2_root::check_sections::AuxExternalHooks;
use crate::f2_root::check_sections::AuxPartView;
use crate::f2_root::check_sections::align8;
use crate::f2_root::check_sections::dict_strings;
use crate::f2_root::check_sections::range_within;
use crate::f2_root::check_sections::read_f64;
use crate::f2_root::check_sections::read_i64;
use crate::f2_root::check_sections::read_u16;
use crate::f2_root::check_sections::read_u32;
use crate::f2_root::check_sections::read_u64;
use crate::f2_root::check_sections::words_ascend;

const PREAGG_MAGIC: u32 = 0x3247_4150;
const PREAGG_V2_VERSION: u16 = 2;
const PREAGG_V2_SKETCH_VERSION: u16 = 3;
const PREAGG_V2_PACKED_VERSION: u16 = 4;
const PREAGG_SKETCH_VERSION: u16 = 6;
const PREAGG_SOA_VERSION: u16 = 8;
const PREAGG_SEEK_VERSION: u16 = 9;

const PREAGG_MAX_CUBES: u16 = 48;
const PREAGG_V2_MAX_DIMS: u8 = 4;
const PREAGG_V2_MAX_MEAS: u8 = 8;
const PREAGG_V2_MAX_DIST: u8 = 4;
const PREAGG_V2_MAX_SKETCHES: u8 = 8;
const PREAGG_MAX_DIMS: u8 = 16;
const PREAGG_MAX_MEAS: u8 = 16;
const PREAGG_MAX_DIST: u8 = 8;
const PREAGG_MAX_SKETCHES: u8 = 16;

pub(crate) const DERIVED_LEAF_BASE: u16 = 0xFF00;

const PDIM_INT64: u8 = 1;
const PDIM_DICT32: u8 = 2;
const PDIM_NULLFLAG: u8 = 3;
pub(crate) const PDIM_MONTH: u8 = 4;

const PMEAS_INT64: u8 = 1;
const PMEAS_F8: u8 = 4;

const PCUBE_ELEMENTS: u8 = 1 << 1;
const PCUBE_LIST: u8 = 1 << 2;
const PCUBE_PER_FACT: u8 = 1 << 3;
const PCUBE_ELEM_ENUM: u8 = 1 << 4;
const PCUBE_ELEM_ENUM_NN: u8 = 1 << 5;
const PCUBE_KIND: u8 = PCUBE_ELEMENTS | PCUBE_LIST;

const PAG_NBINS: u32 = 5;
pub(crate) const PAG_ENUM_SLOTS: usize = 4;
const PAG_DIST_LIST_MAX: u32 = 64;

const SIZE_PREAGG_HDR: usize = 32;
const SIZE_CUBE_V2: usize = 88;
const SIZE_CUBE_WIDE: usize = 152;
const SIZE_GRP_HDR_V2: usize = 48;
const SIZE_GRP_HDR_WIDE: usize = 144;
const SIZE_MEASURE: usize = 48;
const SIZE_BINS: usize = 24;
const SIZE_ELEM_ENUM: usize = 48;
const SIZE_DIST_REF: usize = 8;
const SIZE_SKETCH_SPEC: usize = 8;
const SIZE_SKETCH_REF: usize = 8;

const PDIST_EMPTY: u8 = 0;
pub(crate) const PDIST_DICT_BM: u8 = 1;
pub(crate) const PDIST_U32_LIST: u8 = 2;
pub(crate) const PDIST_I64_LIST: u8 = 3;
const PDIST_OVERFLOW: u8 = 4;
pub(crate) const PDIST_I64_DELTA: u8 = 5;
pub(crate) const PDIST_I64_FIXED: u8 = 6;
pub(crate) const PDIST_INLINE_I64: u8 = 7;
pub(crate) const PDIST_INLINE_U32: u8 = 8;
pub(crate) const PDIST_I64_DELTA_C: u8 = 9;
pub(crate) const PDIST_I64_COUNTED: u8 = 10;

const PSK_KLL: u16 = 4;

#[derive(Debug, Clone, Copy, Default)]
struct ParsedCubeDesc {
    ndims: u8,
    nmeasures: u8,
    ndistinct: u8,
    flags: u8,
    gran_dir_off: u32,
    cells_off: u64,
    dim_leaf: [u16; PREAGG_MAX_DIMS as usize],
    dim_kind: [u8; PREAGG_MAX_DIMS as usize],
    meas_kind: [u8; PREAGG_MAX_MEAS as usize],
    meas_leaf: [u16; PREAGG_MAX_MEAS as usize],
    dist_leaf: [u16; PREAGG_MAX_DIST as usize],
    max_groups_per_gran: u32,
    bin_meas: u8,
    nsketches: u8,
    enum_leaf: u16,
    bin_cut: [f64; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WireLayout {
    Invalid,
    LegacyV2,
    LegacyRc8,
    Compact,
    Soa,
}

#[inline]
fn version_ok(v: u16) -> bool {
    (PREAGG_V2_VERSION..=PREAGG_SEEK_VERSION).contains(&v)
}

#[inline]
fn version_is_legacy(v: u16) -> bool {
    (PREAGG_V2_VERSION..=PREAGG_V2_PACKED_VERSION).contains(&v)
}

#[inline]
fn version_is_soa(v: u16) -> bool {
    v == PREAGG_SOA_VERSION || v == PREAGG_SEEK_VERSION
}

#[inline]
fn version_has_sketches(v: u16) -> bool {
    (PREAGG_V2_SKETCH_VERSION..=PREAGG_V2_PACKED_VERSION).contains(&v) || v >= PREAGG_SKETCH_VERSION
}

impl ParsedCubeDesc {
    fn bins_size(&self) -> u32 {
        if self.bin_meas != 0 {
            SIZE_BINS as u32
        } else {
            0
        }
    }

    fn enum_size(&self) -> u32 {
        let mut s = 0u32;
        if (self.flags & PCUBE_ELEM_ENUM) != 0 {
            s += SIZE_ELEM_ENUM as u32;
        }
        if (self.flags & PCUBE_ELEM_ENUM_NN) != 0 {
            s += (PAG_ENUM_SLOTS * 4) as u32;
        }
        s
    }

    fn fact_size(&self) -> u32 {
        if (self.flags & PCUBE_PER_FACT) != 0 {
            8 + u32::from(self.nmeasures) * (SIZE_MEASURE as u32)
                + self.bins_size()
                + self.enum_size()
        } else {
            0
        }
    }

    fn cell_ndist(&self) -> u32 {
        let per = if self.bin_meas != 0 { PAG_NBINS + 1 } else { 1 };
        u32::from(self.ndistinct) * per
    }

    fn cell_size(&self) -> u32 {
        (SIZE_GRP_HDR_WIDE as u32)
            + u32::from(self.nmeasures) * (SIZE_MEASURE as u32)
            + self.bins_size()
            + self.fact_size()
            + self.cell_ndist() * (SIZE_DIST_REF as u32)
            + u32::from(self.nsketches) * (SIZE_SKETCH_REF as u32)
    }

    fn wire_cell_size(&self, layout: WireLayout) -> u32 {
        let hdr = if layout == WireLayout::LegacyV2 {
            SIZE_GRP_HDR_V2 as u32
        } else {
            SIZE_GRP_HDR_WIDE as u32
        };
        hdr + (self.cell_size() - (SIZE_GRP_HDR_WIDE as u32))
    }

    fn unpack_with(raw: &[u8], md: usize, mm: usize, mdist: usize, cut_off: usize) -> Self {
        let mut cd = Self {
            ndims: raw[0],
            nmeasures: raw[1],
            ndistinct: raw[2],
            flags: raw[3],
            gran_dir_off: read_u32(raw, 4),
            cells_off: read_u64(raw, 8),
            ..Self::default()
        };
        let dk_off = 16 + md * 2;
        let mk_off = dk_off + md;
        let ml_off = mk_off + mm;
        let dl_off = ml_off + mm * 2;
        let mg_off = dl_off + mdist * 2;
        for i in 0..md {
            cd.dim_leaf[i] = read_u16(raw, 16 + i * 2);
            cd.dim_kind[i] = raw[dk_off + i];
        }
        for i in 0..mm {
            cd.meas_kind[i] = raw[mk_off + i];
            cd.meas_leaf[i] = read_u16(raw, ml_off + i * 2);
        }
        for i in 0..mdist {
            cd.dist_leaf[i] = read_u16(raw, dl_off + i * 2);
        }
        cd.max_groups_per_gran = read_u32(raw, mg_off);
        cd.bin_meas = raw[mg_off + 4];
        cd.nsketches = raw[mg_off + 5];
        cd.enum_leaf = read_u16(raw, mg_off + 6);
        cd.bin_cut[0] = read_f64(raw, cut_off);
        cd.bin_cut[1] = read_f64(raw, cut_off + 8);
        cd
    }

    fn unpack_wide(raw: &[u8]) -> Self {
        Self::unpack_with(
            raw,
            PREAGG_MAX_DIMS as usize,
            PREAGG_MAX_MEAS as usize,
            PREAGG_MAX_DIST as usize,
            136,
        )
    }

    fn unpack(layout: WireLayout, raw: &[u8]) -> Self {
        if layout == WireLayout::LegacyV2 {
            Self::unpack_with(
                raw,
                PREAGG_V2_MAX_DIMS as usize,
                PREAGG_V2_MAX_MEAS as usize,
                PREAGG_V2_MAX_DIST as usize,
                72,
            )
        } else {
            Self::unpack_wide(raw)
        }
    }
}

fn detect_wire_layout(sec: &[u8]) -> WireLayout {
    let slen = sec.len() as u64;
    if slen < SIZE_PREAGG_HDR as u64 {
        return WireLayout::Invalid;
    }
    let magic = read_u32(sec, 0);
    let version = read_u16(sec, 4);
    let ncubes = read_u16(sec, 6);
    let ngranules = read_u32(sec, 8);
    let cubes_off = read_u64(sec, 16);
    let dist_off = read_u64(sec, 24);
    if magic != PREAGG_MAGIC || !version_ok(version) || !(1..=PREAGG_MAX_CUBES).contains(&ncubes) {
        return WireLayout::Invalid;
    }
    if version_is_soa(version) {
        return WireLayout::Soa;
    }
    if !version_is_legacy(version) {
        if cubes_off <= slen && u64::from(ncubes) * (SIZE_CUBE_WIDE as u64) <= slen - cubes_off {
            for k in 0..(ncubes as usize) {
                let off = (cubes_off as usize) + k * SIZE_CUBE_WIDE;
                let cd = ParsedCubeDesc::unpack_wide(&sec[off..off + SIZE_CUBE_WIDE]);
                let gdir = u64::from(cd.gran_dir_off);
                if gdir > slen || (u64::from(ngranules) + 1) * 4 > slen - gdir {
                    break;
                }
                let last_dir = read_u32(sec, (gdir as usize) + (ngranules as usize) * 4);
                if last_dir == 0 {
                    continue;
                }
                let next_off = if k + 1 < ncubes as usize {
                    let noff = (cubes_off as usize) + (k + 1) * SIZE_CUBE_WIDE;
                    u64::from(read_u32(sec, noff + 4))
                } else if dist_off != 0 {
                    dist_off
                } else {
                    slen
                };
                if cd.cells_off <= next_off && next_off <= slen {
                    let span = next_off - cd.cells_off;
                    let wsize = u64::from(cd.cell_size());
                    if align8(u64::from(last_dir)) == span {
                        return WireLayout::Compact;
                    }
                    if wsize > 0
                        && u64::from(last_dir) <= span / wsize
                        && align8(u64::from(last_dir) * wsize) == span
                    {
                        return WireLayout::LegacyRc8;
                    }
                    return WireLayout::Compact;
                }
                break;
            }
        }
        return WireLayout::Compact;
    }
    if cubes_off > slen || slen - cubes_off < 8 {
        return WireLayout::Invalid;
    }
    let first_gdir = u64::from(read_u32(sec, (cubes_off as usize) + 4));
    if first_gdir == cubes_off + u64::from(ncubes) * (SIZE_CUBE_V2 as u64) {
        return WireLayout::LegacyV2;
    }
    if first_gdir == cubes_off + u64::from(ncubes) * (SIZE_CUBE_WIDE as u64) {
        return WireLayout::LegacyRc8;
    }
    WireLayout::Invalid
}

fn check_dist_set(
    p: &AuxPartView<'_>,
    ref_bytes: [u8; 8],
    set: &[u8],
    leaf: u16,
    hooks: &mut impl AuxExternalHooks,
) -> Option<&'static CStr> {
    let off = read_u32(&ref_bytes, 0);
    let rlen = read_u16(&ref_bytes, 4);
    let mode = ref_bytes[6];
    let count = ref_bytes[7];
    let n = dict_strings(p, leaf);
    let mb = u32::from(count).div_ceil(4);
    match mode {
        PDIST_EMPTY | PDIST_OVERFLOW => {
            if rlen == 0 {
                None
            } else {
                Some(c"an empty or overflowed set of distinct values of the pre-aggregates holds bytes")
            }
        }
        PDIST_DICT_BM => {
            let max_bytes = n.div_ceil(8);
            if n == 0
                || rlen == 0
                || u32::from(rlen) > max_bytes
                || (u32::from(rlen) == max_bytes
                    && (n & 7) != 0
                    && (set[(rlen as usize) - 1] >> (n & 7)) != 0)
            {
                return Some(
                    c"a bitmap of distinct codes of the pre-aggregates holds a bit past the strings of the dictionary",
                );
            }
            None
        }
        PDIST_U32_LIST => {
            let rlen_u = u32::from(rlen);
            if n == 0 || rlen == 0 || !rlen_u.is_multiple_of(4) || rlen_u / 4 > PAG_DIST_LIST_MAX {
                return Some(
                    c"a list of distinct codes of the pre-aggregates has a length its codes cannot have",
                );
            }
            let mut prev = 0u32;
            for i in 0..((rlen_u / 4) as usize) {
                let code = read_u32(set, i * 4);
                if code >= n || (i > 0 && code <= prev) {
                    return Some(
                        c"a list of distinct codes of the pre-aggregates does not ascend inside the dictionary",
                    );
                }
                prev = code;
            }
            None
        }
        PDIST_INLINE_I64 => {
            if n == 0 && rlen == 0 && (1..=3).contains(&count) {
                None
            } else {
                Some(c"an inline integer distinct set of the pre-aggregates is invalid")
            }
        }
        PDIST_INLINE_U32 => {
            if n > 0 && rlen == 0 && off < n {
                None
            } else {
                Some(c"an inline dictionary distinct code of the pre-aggregates lies past the dictionary")
            }
        }
        PDIST_I64_DELTA | PDIST_I64_FIXED | PDIST_I64_DELTA_C | PDIST_I64_COUNTED => {
            if n == 0 && hooks.check_dist_packed(&ref_bytes, set) {
                None
            } else {
                Some(c"a packed set of distinct values is not a sorted integer set")
            }
        }
        PDIST_I64_LIST => {
            if count == 0
                || u32::from(count) > PAG_DIST_LIST_MAX
                || u64::from(rlen) != u64::from(count) * 8 + u64::from(mb)
            {
                return Some(
                    c"a list of distinct values of the pre-aggregates has a length its values cannot have",
                );
            }
            for i in 1..(count as usize) {
                let a = read_i64(set, (i - 1) * 8);
                let b = read_i64(set, i * 8);
                if a >= b {
                    return Some(
                        c"a list of distinct values of the pre-aggregates does not ascend",
                    );
                }
            }
            None
        }
        _ => Some(
            c"a set of distinct values of the pre-aggregates has a mode this build does not read",
        ),
    }
}

fn check_cells_dist(
    p: &AuxPartView<'_>,
    dist_off: u64,
    cd: &ParsedCubeDesc,
    sec: &[u8],
    cells: &[u8],
    csize: usize,
    ncells: u32,
    hooks: &mut impl AuxExternalHooks,
) -> Option<&'static CStr> {
    let len = sec.len() as u64;
    let nd = cd.cell_ndist() as usize;
    let per = if cd.bin_meas != 0 {
        (PAG_NBINS + 1) as usize
    } else {
        1
    };
    for i in 0..(ncells as usize) {
        let cell_end = (i + 1) * csize;
        for d in 0..nd {
            let at = cell_end - (nd - d) * SIZE_DIST_REF;
            let mut ref_bytes = [0u8; 8];
            ref_bytes.copy_from_slice(&cells[at..at + 8]);
            let roff = u64::from(read_u32(&ref_bytes, 0));
            let rlen = u64::from(read_u16(&ref_bytes, 4));
            if rlen > 0 && (dist_off == 0 || !range_within(roff, rlen, len - dist_off)) {
                return Some(c"a set of distinct values of the pre-aggregates lies past their end");
            }
            let set = if rlen > 0 {
                let s = (dist_off + roff) as usize;
                &sec[s..s + (rlen as usize)]
            } else {
                &[]
            };
            if let Some(err) = check_dist_set(p, ref_bytes, set, cd.dist_leaf[d / per], hooks) {
                return Some(err);
            }
        }
    }
    None
}

fn check_cube_leaves(p: &AuxPartView<'_>, cd: &ParsedCubeDesc) -> Option<&'static CStr> {
    let mut has_derived = false;
    for d in 0..(cd.ndims as usize) {
        let leaf = cd.dim_leaf[d];
        let kind = cd.dim_kind[d];
        let derived =
            leaf >= DERIVED_LEAF_BASE && leaf < DERIVED_LEAF_BASE.saturating_add(p.nderived);
        has_derived |= derived;
        let bad = if derived {
            kind != PDIM_DICT32
        } else {
            leaf >= p.ncols
                || !(PDIM_INT64..=PDIM_MONTH).contains(&kind)
                || (kind == PDIM_DICT32 && dict_strings(p, leaf) == 0)
        };
        if bad {
            return Some(
                c"a dimension of a cube of the pre-aggregates is no column of the part, or of a kind it cannot be",
            );
        }
    }
    if p.nderived != 0
        && (!has_derived
            || (cd.flags & (PCUBE_KIND | PCUBE_PER_FACT)) != (PCUBE_KIND | PCUBE_PER_FACT))
    {
        return Some(c"a derived list cube has no derived dimension or per-fact cells");
    }
    for m in 0..(cd.nmeasures as usize) {
        if cd.meas_leaf[m] >= p.ncols || !(PMEAS_INT64..=PMEAS_F8).contains(&cd.meas_kind[m]) {
            return Some(
                c"a measure of a cube of the pre-aggregates is no column of the part, or of a kind it cannot be",
            );
        }
    }
    for d in 0..(cd.ndistinct as usize) {
        if cd.dist_leaf[d] >= p.ncols {
            return Some(c"a set of distinct values of a cube of the pre-aggregates is of no column of the part");
        }
    }
    if (cd.flags & PCUBE_ELEM_ENUM_NN) != 0
        && ((cd.flags & PCUBE_ELEM_ENUM) == 0 || cd.bin_meas == 0)
    {
        return Some(c"non-null enum counts require a bucketed enum cube");
    }
    if (cd.flags & PCUBE_ELEM_ENUM) != 0
        && ((cd.flags & PCUBE_PER_FACT) == 0
            || cd.enum_leaf >= p.ncols
            || dict_strings(p, cd.enum_leaf) == 0
            || dict_strings(p, cd.enum_leaf) > PAG_ENUM_SLOTS as u32)
    {
        return Some(
            c"an enum column of a cube of the pre-aggregates is no valid low-cardinality string column of the part",
        );
    }
    None
}

fn check_cells_keys(
    p: &AuxPartView<'_>,
    version: u16,
    cd: &ParsedCubeDesc,
    cells: &[u8],
    wsize: usize,
    hdr_size: usize,
    legacy_hdr: bool,
    ncells: u32,
) -> Option<&'static CStr> {
    let unpack_v2 = legacy_hdr && version_is_legacy(version);
    for i in 0..(ncells as usize) {
        let raw = &cells[i * wsize..(i + 1) * wsize];
        let dim_null_mask: u16 = if unpack_v2 {
            u16::from(raw[8])
        } else {
            read_u16(raw, 8)
        };
        if (cd.flags & PCUBE_ELEM_ENUM_NN) != 0 {
            let body = &raw[hdr_size..];
            let meas_bytes = (cd.nmeasures as usize) * SIZE_MEASURE;
            let bins_bytes = cd.bins_size() as usize;
            let fact = &body[meas_bytes + bins_bytes..];
            let ep = &fact[8 + meas_bytes + bins_bytes..];
            let nonnull = read_u64(body, ((cd.bin_meas as usize) - 1) * SIZE_MEASURE);
            let mut total = 0u64;
            for slot in 0..PAG_ENUM_SLOTS {
                let cnt = read_u32(ep, 32 + slot * 4);
                let nn = read_u32(ep, SIZE_ELEM_ENUM + slot * 4);
                if nn > cnt {
                    return Some(c"a non-null enum count exceeds the count of its value");
                }
                total += u64::from(nn);
            }
            if total > nonnull {
                return Some(c"non-null enum counts exceed the count of the bucketed measure");
            }
        }
        if (u32::from(dim_null_mask) >> cd.ndims) != 0 {
            return Some(
                c"a cell of the pre-aggregates has a NULL of a dimension its cube does not have",
            );
        }
        for d in 0..(cd.ndims as usize) {
            if ((dim_null_mask >> d) & 1) != 0 {
                continue;
            }
            let k = if unpack_v2 && d >= PREAGG_V2_MAX_DIMS as usize {
                0
            } else {
                read_i64(raw, 16 + d * 8)
            };
            let dk = cd.dim_kind[d];
            if (dk == PDIM_DICT32 && (k < 0 || k >= i64::from(dict_strings(p, cd.dim_leaf[d]))))
                || (dk == PDIM_NULLFLAG && !(0..=1).contains(&k))
            {
                return Some(c"a cell of the pre-aggregates has a key its dimension cannot hold");
            }
        }
    }
    None
}

fn check_cells_sketches(
    p: &AuxPartView<'_>,
    ngranules: u32,
    dist_off: u64,
    cd: &ParsedCubeDesc,
    sec: &[u8],
    cells: &[u8],
    wsize: usize,
    ncells: u32,
    hooks: &mut impl AuxExternalHooks,
) -> Option<&'static CStr> {
    if cd.nsketches == 0 {
        return None;
    }
    let off = u64::from(cd.gran_dir_off) + align8((u64::from(ngranules) + 1) * 4);
    let nd = cd.cell_ndist() as usize;
    let ns = cd.nsketches as usize;
    if cd.cells_off != off + (ns as u64) * (SIZE_SKETCH_SPEC as u64) {
        return Some(c"the sketch specs do not precede the cells of their cube");
    }
    let len = sec.len() as u64;
    for s in 0..ns {
        let sp_off = (off as usize) + s * SIZE_SKETCH_SPEC;
        let mut spec_bytes = [0u8; 8];
        spec_bytes.copy_from_slice(&sec[sp_off..sp_off + 8]);
        let kind = read_u16(&spec_bytes, 2);
        if !hooks.check_sketch_spec(&spec_bytes, p.ncols) {
            return Some(c"a sketch spec is not of a base column or has an invalid parameter");
        }
        let is_hll = kind < PSK_KLL;
        for i in 0..(ncells as usize) {
            let ref_off = (i + 1) * wsize - nd * SIZE_DIST_REF - (ns - s) * SIZE_SKETCH_REF;
            let roff = u64::from(read_u32(cells, ref_off));
            let rlen = u64::from(read_u32(cells, ref_off + 4));
            if rlen == 0 {
                continue;
            }
            if dist_off == 0 || !range_within(roff, rlen, len - dist_off) {
                return Some(c"a sketch lies past the end of its section");
            }
            let b0 = (dist_off + roff) as usize;
            if !hooks.check_sketch_blob(is_hll, &sec[b0..b0 + (rlen as usize)]) {
                return Some(c"a sketch has invalid bytes");
            }
        }
    }
    None
}

pub fn check_preagg(
    p: &AuxPartView<'_>,
    sec: &[u8],
    hooks: &mut impl AuxExternalHooks,
) -> Option<&'static CStr> {
    let len = sec.len() as u64;
    if len < SIZE_PREAGG_HDR as u64 {
        return Some(c"the pre-aggregates are shorter than their header");
    }
    let magic = read_u32(sec, 0);
    let version = read_u16(sec, 4);
    let ncubes = read_u16(sec, 6);
    let ngranules = read_u32(sec, 8);
    let cubes_off = read_u64(sec, 16);
    let dist_off = read_u64(sec, 24);
    let layout = detect_wire_layout(sec);
    let cd_size = if layout == WireLayout::LegacyV2 {
        SIZE_CUBE_V2
    } else {
        SIZE_CUBE_WIDE
    };
    if magic != PREAGG_MAGIC
        || layout == WireLayout::Invalid
        || !(1..=PREAGG_MAX_CUBES).contains(&ncubes)
        || ngranules != p.ngranules
        || !range_within(cubes_off, u64::from(ncubes) * (cd_size as u64), len)
        || dist_off > len
    {
        return Some(c"the pre-aggregates have a header that is not of the part");
    }
    let narrow = layout == WireLayout::LegacyV2;
    let (max_dims, max_meas, max_dist, max_sketches) = if narrow {
        (
            PREAGG_V2_MAX_DIMS,
            PREAGG_V2_MAX_MEAS,
            PREAGG_V2_MAX_DIST,
            PREAGG_V2_MAX_SKETCHES,
        )
    } else {
        (
            PREAGG_MAX_DIMS,
            PREAGG_MAX_MEAS,
            PREAGG_MAX_DIST,
            PREAGG_MAX_SKETCHES,
        )
    };
    let is_byte_dir = matches!(layout, WireLayout::Compact | WireLayout::Soa);
    let mut unpacked = Vec::new();
    for k in 0..(ncubes as usize) {
        let c0 = (cubes_off as usize) + k * cd_size;
        let cd = ParsedCubeDesc::unpack(layout, &sec[c0..c0 + cd_size]);
        let bad_cuts = cd.bin_meas != 0
            && (!cd.bin_cut[0].is_finite()
                || !cd.bin_cut[1].is_finite()
                || cd.bin_cut[0] >= cd.bin_cut[1]);
        if cd.bin_meas > cd.nmeasures || bad_cuts {
            return Some(
                c"a cube of the pre-aggregates has bins of no measure or cuts that are not finite and ascending",
            );
        }
        if cd.ndims > max_dims
            || cd.nmeasures > max_meas
            || cd.ndistinct > max_dist
            || cd.nsketches > max_sketches
            || (cd.nsketches != 0 && !version_has_sketches(version))
            || !range_within(
                u64::from(cd.gran_dir_off),
                (u64::from(ngranules) + 1) * 4,
                len,
            )
        {
            return Some(c"a cube of the pre-aggregates lies past their end");
        }
        let gdir = u64::from(cd.gran_dir_off);
        let ncells = read_u32(sec, (gdir as usize) + (ngranules as usize) * 4);
        if !words_ascend(sec, gdir, u64::from(ngranules) + 1, ncells) {
            return Some(c"the first cells of the granules of a cube do not ascend from 0");
        }
        if !is_byte_dir {
            let wsize = cd.wire_cell_size(layout) as usize;
            let hdr_size = if narrow {
                SIZE_GRP_HDR_V2
            } else {
                SIZE_GRP_HDR_WIDE
            };
            if !range_within(cd.cells_off, u64::from(ncells) * (wsize as u64), len) {
                return Some(c"the cells of a cube of the pre-aggregates lie past their end");
            }
            if let Some(err) = check_cube_leaves(p, &cd) {
                return Some(err);
            }
            let cells_s = cd.cells_off as usize;
            let cells = &sec[cells_s..cells_s + (ncells as usize) * wsize];
            if let Some(err) =
                check_cells_keys(p, version, &cd, cells, wsize, hdr_size, narrow, ncells)
                    .or_else(|| {
                        check_cells_dist(p, dist_off, &cd, sec, cells, wsize, ncells, hooks)
                    })
                    .or_else(|| {
                        check_cells_sketches(
                            p, ngranules, dist_off, &cd, sec, cells, wsize, ncells, hooks,
                        )
                    })
            {
                return Some(err);
            }
        } else {
            let csize = cd.cell_size() as usize;
            if !range_within(cd.cells_off, u64::from(ncells), len) {
                return Some(c"the cells of a cube of the pre-aggregates lie past their end");
            }
            if let Some(err) = check_cube_leaves(p, &cd) {
                return Some(err);
            }
            let is_soa = layout == WireLayout::Soa;
            for g in 0..(ngranules as usize) {
                let g0 = read_u32(sec, (gdir as usize) + g * 4);
                let g1 = read_u32(sec, (gdir as usize) + (g + 1) * 4);
                if g0 == g1 {
                    continue;
                }
                unpacked.clear();
                let raw_s = (cd.cells_off as usize) + (g0 as usize);
                let raw_e = (cd.cells_off as usize) + (g1 as usize);
                let Some(gc) = hooks.unpack_byte_dir_gran(
                    is_soa,
                    &sec[c0..c0 + cd_size],
                    &sec[raw_s..raw_e],
                    &mut unpacked,
                ) else {
                    return Some(c"the cells of a cube of the pre-aggregates are corrupt");
                };
                if unpacked.len() < (gc as usize) * csize {
                    return Some(c"the cells of a cube of the pre-aggregates are corrupt");
                }
                let u = &unpacked[..(gc as usize) * csize];
                if let Some(err) =
                    check_cells_keys(p, version, &cd, u, csize, SIZE_GRP_HDR_WIDE, false, gc)
                        .or_else(|| check_cells_dist(p, dist_off, &cd, sec, u, csize, gc, hooks))
                        .or_else(|| {
                            check_cells_sketches(
                                p, ngranules, dist_off, &cd, sec, u, csize, gc, hooks,
                            )
                        })
                {
                    return Some(err);
                }
            }
        }
    }
    None
}
