use super::SIFT_MSTATS_JOINT_MAX;
#[cfg(feature = "host-pg")]
use super::part::CZone;
#[cfg(feature = "host-pg")]
use super::{CColIn, CColPromo, CDvXmaxEntry, CGranuleDesc, CGranuleView, CPartBuf};
#[cfg(feature = "host-pg")]
use crate::abi::consts::SIFT_MANIFEST_TIME_COLS;
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use core::ptr;
#[cfg(feature = "host-pg")]
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_KEY_ORDER_MAX};
#[cfg(feature = "host-pg")]
use sift_f2_preagg::wire::{SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS};
use sift_f2_wire::daymask::SiftDaymaskGran;
use sift_sketches::kll::Kll;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftLikeNeedle` (`src/col/like/simd.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLikeNeedle {
    pub bytes: *mut u8,
    pub len: u32,
    pub fold: bool,
    pub has_ik: bool,
    pub first: u8,
    pub last: u8,
    pub first_or: u8,
    pub last_or: u8,
    pub tw_periodic: bool,
    pub tw_ell: i32,
    pub tw_per: u32,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CSiftLikeNeedle);

#[cfg(feature = "host-pg")]
impl CSiftLikeNeedle {
    #[inline]
    pub const fn zero() -> Self {
        Self {
            bytes: ptr::null_mut(),
            len: 0,
            fold: false,
            has_ik: false,
            first: 0,
            last: 0,
            first_or: 0,
            last_or: 0,
            tw_periodic: false,
            tw_ell: 0,
            tw_per: 0,
        }
    }
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPreaggDecl` in `src/col/f2/preagg/v2.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggDecl {
    pub ndims: c_int,
    pub dim: [c_int; SIFT_PREAGG_MAX_DIMS],
    pub nmeas: c_int,
    pub meas: [c_int; SIFT_PREAGG_MAX_MEAS],
    pub ndist: c_int,
    pub dist: [c_int; SIFT_PREAGG_MAX_DIST],
    pub nrdims: c_int,
    pub rdim: [c_int; SIFT_PREAGG_MAX_RLEAVES],
    pub nrmeas: c_int,
    pub rmeas: [c_int; SIFT_PREAGG_MAX_RLEAVES],
    pub nbuckets: c_int,
    pub bleaf: [c_int; SIFT_PREAGG_MAX_RLEAVES],
    pub bcut: [[f64; 2]; SIFT_PREAGG_MAX_RLEAVES],
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(SiftPreaggDecl);

#[cfg(feature = "host-pg")]
/// Candidate descriptor for `pair_index` (`col/scope/decl.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPairBtreeCand {
    pub oid: u32,
    pub ok: bool,
    pub named: bool,
    pub has_pred: bool,
    pub is_unique: bool,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftDynConfig` in `src/col/shred/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDynConfig {
    pub max_subcols: u32,
    pub min_rows_promote: u32,
    pub granule_rows: u32,
    pub blob_threshold: u32,
    pub jsonb_att: i16,
    pub granule_ends: *const u32,
    pub ngranule_ends: u32,
}

/// C-ABI mirror of `SiftShredColDef` in `src/col/hll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredColDef {
    pub name: *const c_char,
    pub ty: c_int,
    pub group: c_int,
    pub maxlen: u32,
    pub explicit_len: bool,
}

/// C-ABI mirror of `Member` in `src/col/shred/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredMember {
    pub key: *mut c_char,
    pub len: c_int,
    pub node: *mut CSiftShredNode,
}

/// C-ABI mirror of `SiftShredNode` in `src/col/shred/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredNode {
    pub kind: c_int,
    pub col: c_int,
    pub ty: c_int,
    pub maxlen: u32,
    pub group: c_int,
    pub pgroup: c_int,
    pub elem: *mut CSiftShredNode,
    pub nmembers: c_int,
    pub capmembers: c_int,
    pub members: *mut CSiftShredMember,
}

/// C-ABI mirror of `SiftShredSpec` in `src/col/hll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredSpec {
    pub ncols: c_int,
    pub ngroups: c_int,
    pub cols: *mut CSiftShredColDef,
    pub groups: *mut CSiftShredGroupDef,
    pub canonical: *mut c_char,
    pub fingerprint: u64,
    pub root: *mut CSiftShredNode,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftAuxBudget` (48 bytes opaque).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CAuxBudget {
    pub raw: [u64; 6],
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftCcPolicy` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CCcPolicy {
    pub mode: u8,
    pub alg: u8,
    pub level: u8,
    pub explicit_encs: u8,
    pub encs: u16,
    pub fast_decode: u8,
    pub _pad: u8,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPartColIdentity {
    pub attnum: i16,
    pub phys_kind: u8,
    pub phys_hint: u8,
    pub phys_scale: u8,
    pub flags: u8,
    pub path_hash16: u16,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftSecInput` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSecInput {
    pub tag: u16,
    pub flags: u16,
    pub _pad0: u32,
    pub data: *const u8,
    pub len: u64,
    pub inline_in_header: bool,
    pub _pad1: [u8; 7],
    pub fill: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)>,
    pub fill_arg: *mut c_void,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CSecInput);

#[cfg(feature = "host-pg")]
impl CSecInput {
    #[inline]
    pub fn from_bytes(tag: u16, data: *const u8, len: u64) -> Self {
        Self {
            tag,
            flags: 1,
            _pad0: 0,
            data,
            len,
            inline_in_header: false,
            _pad1: [0; 7],
            fill: None,
            fill_arg: ptr::null_mut(),
        }
    }

    #[inline]
    pub fn from_fill(
        tag: u16,
        flags: u16,
        len: u64,
        fill: unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char),
        fill_arg: *mut c_void,
    ) -> Self {
        Self {
            tag,
            flags,
            _pad0: 0,
            data: ptr::null(),
            len,
            inline_in_header: false,
            _pad1: [0; 7],
            fill: Some(fill),
            fill_arg,
        }
    }
}

#[cfg(feature = "host-pg")]
impl Default for CSecInput {
    fn default() -> Self {
        Self {
            tag: 0,
            flags: 0,
            _pad0: 0,
            data: core::ptr::null(),
            len: 0,
            inline_in_header: false,
            _pad1: [0; 7],
            fill: None,
            fill_arg: core::ptr::null_mut(),
        }
    }
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftTidHashBuild` (32 bytes).
#[repr(C)]
#[derive(Debug, Default)]
pub struct CTidHashBuild {
    pub hdr: *mut sift_f2_part::tid::TidHashHdr,
    pub bkt: *mut u32,
    pub fp: *mut u16,
    pub pos: u64,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CTidHashBuild);

#[cfg(feature = "host-pg")]
/// Private writer state allocated in `w.cx` (matches `struct SiftPartRowsWriter`).
#[repr(C)]
#[derive(Debug)]
pub struct CPartRowsWriter {
    pub rel: *mut sift_abi::HostRel,
    pub part_id: u32,
    pub part_gen: u64,
    pub level: u16,
    pub tier: c_int,
    pub cx: *mut sift_abi::HostMemCtx,
    pub granule_cx: *mut sift_abi::HostMemCtx,
    pub inited: bool,
    pub nc: c_int,
    pub nrows: c_int,
    pub ng: c_int,
    pub gcap: c_int,

    pub col_tmpl: *mut CColIn,
    pub sort_cols: [u16; SIFT_KEY_ORDER_MAX],
    pub sort_flags: [u8; SIFT_KEY_ORDER_MAX],
    pub nsort: c_int,
    pub time_cols: [c_int; SIFT_MANIFEST_TIME_COLS],
    pub time_col: c_int,
    pub part_flags: u32,
    pub bulk_tail: bool,
    pub compress_alg: u8,
    pub admission: CPartAdmission,
    pub has_admission: bool,
    pub range_types: *const u32,

    pub gdata: CPartBuf,
    pub granule: CPartBuf,
    pub range_zones: CPartBuf,
    pub tstride: CPartBuf,
    pub excs: CPartBuf,
    pub vers: CPartBuf,

    pub dir_buf: CPartBuf,
    pub tix_buf: CPartBuf,
    pub tid_end_buf: CPartBuf,
    pub tstride_off_buf: CPartBuf,
    pub zones_rm_buf: CPartBuf,
    pub gstart_buf: CPartBuf,

    pub dir: *mut CGranuleDesc,
    pub tix: *mut CTidIndexEntry,
    pub tid_end: *mut u32,
    pub tstride_off: *mut u32,
    pub zones_rm: *mut CZone,

    pub kmin: [u8; SIFT_BOUND_BYTES],
    pub kmax: [u8; SIFT_BOUND_BYTES],
    pub sum: CGranuleSummaryState,
    pub marks: *mut c_void,
    pub daymask: *mut c_void,

    pub single_rows: *const c_void,
    pub single_memory: *mut *mut c_void,
    pub gstart: *mut c_int,
    pub dicts: *mut *mut c_void,
    pub promos: *mut CColPromo,
    pub npromo: c_int,
    pub codecs: *mut CPartCodecs,
    pub dictsec: CPartBuf,
    pub pa: *mut c_void,
    pub dl: *mut c_void,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftDvGran` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvGran {
    pub granule_id: u32,
    pub granule_rows: u16,
    pub _pad0: u16,
    pub ndead: c_int,
    pub _pad1: c_int,
    pub rows: *mut u16,
    pub xmax: *mut CDvXmaxEntry,
    pub xid_max: u64,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CDvGran);

#[cfg(feature = "host-pg")]
pub type SiftColPred = sift_pg_core::sys::root::col::abi::SiftColPred<u32>;

/// Host-context-allocated builder backing opaque `SiftDaymaskBuilder`.
/// All internal buffers live in `CurrentMemoryContext` so a PostgreSQL
/// `MemoryContextReset` cleans them up without leaking.
#[repr(C)]
#[derive(Debug)]
pub struct SiftDaymaskBuilder {
    pub col: u16,
    pub is_usec: bool,
    pub ng: u32,
    pub gcap: u32,
    pub grans: *mut SiftDaymaskGran,
    pub payload: *mut u8,
    pub plen: u64,
    pub pcap: u64,
}

/// C-ABI mirror of `SiftSecInput` in `src/col/f2/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSecInputC {
    pub tag: u16,
    pub flags: u16,
    pub data: *const u8,
    pub len: u64,
    pub inline_in_header: bool,
    pub fill: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)>,
    pub fill_arg: *mut c_void,
}

/// Opaque builder backing `SiftMStatsBuilder`.
#[derive(Debug)]
pub struct SiftMStatsBuilder {
    pub ncols: u16,
    pub njoints: u16,
    pub col: Vec<MColAcc>,
    pub joints: [MJointAcc; SIFT_MSTATS_JOINT_MAX],
}

#[cfg(feature = "host-pg")]
impl SiftMStatsBuilder {
    #[inline]
    pub fn add_int_hashed(&mut self, c: usize, v: i64, h: u64, repeat: u64) {
        let Some(a) = self.col.get_mut(c) else {
            return;
        };
        a.is_int = true;
        a.nonnull += repeat;
        a.min_i64 = a.min_i64.min(v);
        a.max_i64 = a.max_i64.max(v);
        ndv_add_inline(&mut a.ndv, h);
        ss_add(a, v as u64, repeat);
        for _ in 0..repeat {
            a.hist.add_f64(v as f64);
        }
    }

    #[inline]
    pub fn add_str_hashed(&mut self, c: usize, h: u64, repeat: u64) {
        let Some(a) = self.col.get_mut(c) else {
            return;
        };
        a.is_str = true;
        a.nonnull += repeat;
        ndv_add_inline(&mut a.ndv, h);
        ss_add(a, h, repeat);
    }

    pub fn ensure_joint_slot(
        &mut self,
        mut col_a: usize,
        mut col_b: usize,
    ) -> Option<(usize, bool)> {
        if col_a == col_b || col_a >= usize::from(self.ncols) || col_b >= usize::from(self.ncols) {
            return None;
        }
        let swapped = col_a > col_b;
        if swapped {
            core::mem::swap(&mut col_a, &mut col_b);
        }
        let ca = col_a as u16;
        let cb = col_b as u16;
        for j in 0..usize::from(self.njoints) {
            if self.joints[j].col_a == ca && self.joints[j].col_b == cb {
                return Some((j, swapped));
            }
        }
        if usize::from(self.njoints) >= SIFT_MSTATS_JOINT_MAX {
            return None;
        }
        let idx = usize::from(self.njoints);
        self.njoints += 1;
        self.joints[idx].col_a = ca;
        self.joints[idx].col_b = cb;
        self.joints[idx].active = true;
        Some((idx, swapped))
    }

    #[inline]
    pub fn add_joint_slot_hash(&mut self, slot: usize, ha: u64, hb: u64) {
        let combined = mix64(ha ^ hb.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        ndv_add_inline(&mut self.joints[slot].ndv, combined);
    }
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftBlockReq` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CBlockReq {
    pub blkno: u32,
    pub logical_page: u32,
    pub slice_first: u32,
    pub slice_count: u32,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftCopySlice` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCopySlice {
    pub page_off: u16,
    pub len: u16,
    pub dst_off: u32,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJournalIdentity {
    pub status: c_int,
    pub attnum: i16,
    pub unique_oid: u32,
    pub bound_attnum: i16,
}

#[cfg(feature = "host-pg")]
#[cfg(feature = "testing")]
pub const SIFT_CFSTAT_COUNT: usize = 9;

#[cfg(feature = "host-pg")]
pub type CGranuleWideVisitFn = unsafe extern "C" fn(
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    pay: *const c_char,
    len: u32,
    arg: *mut c_void,
) -> bool;

#[cfg(feature = "host-pg")]
pub const SIFT_PREAGG_MAX_RLEAVES: usize = 16;

/// C-ABI mirror of `SiftShredGroupDef` in `src/col/hll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredGroupDef {
    pub name: *const c_char,
    pub kind: c_int,
    pub parent: c_int,
    pub ncols: c_int,
    pub cols: *mut c_int,
    pub nchildren: c_int,
    pub children: *mut c_int,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDictsEntry {
    pub col: u16,
    pub nchunks: u16,
    pub n: u32,
    pub off: u64,
    pub len: u64,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartCodecs {
    pub cx: *mut sift_abi::HostMemCtx,
    pub ncols: c_int,
    pub nentries: c_int,
    pub fsst: *mut *mut c_void,
    pub cdict: *mut *mut sift_abi::handles::ZstdCDict,
    pub raw: *mut *mut u8,
    pub rawlen: *mut u32,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftGranuleSummaryState` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleSummaryState {
    pub pmin: u64,
    pub pmax: u64,
    pub unfrozen: bool,
    pub _pad0: [u8; 7],
    pub range_zones: *mut CPartBuf,
    pub tstride: *mut CPartBuf,
    pub excs: *mut CPartBuf,
    pub vers: *mut CPartBuf,
    pub col_stats: *mut c_void,
    pub mstats: *mut c_void,
    pub agg_totals: *mut c_void,
    pub comp_bytes: u64,
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPartAdmission` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartAdmission {
    pub started: i64,
    pub before_write:
        Option<unsafe extern "C" fn(*mut sift_abi::HostRel, u64, *mut c_void) -> bool>,
    pub arg: *mut c_void,
}

#[cfg(feature = "host-pg")]
impl Default for CPartAdmission {
    fn default() -> Self {
        Self {
            started: 0,
            before_write: None,
            arg: core::ptr::null_mut(),
        }
    }
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CTidIndexEntry {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
}

#[derive(Debug)]
pub struct MColAcc {
    pub ndv: SiftMStatsNdv,
    pub ss: [SsSlot; SS_CAP],
    // Open-addressed index into `ss` (`0` = empty, `idx + 1` = `ss[idx]`).
    pub ss_ht: [u8; SS_HT_LEN],
    pub ss_min_val: u64,
    pub ss_min_cursor: usize,
    pub n_ss: usize,
    pub hist: Kll,
    pub min_i64: i64,
    pub max_i64: i64,
    pub nonnull: u64,
    pub exact_ndv: u32,
    pub is_int: bool,
    pub is_str: bool,
    pub exact: bool,
}

#[derive(Copy, Clone, Debug)]
pub struct MJointAcc {
    pub col_a: u16,
    pub col_b: u16,
    pub active: bool,
    pub ndv: SiftMStatsNdv,
}

impl Default for MJointAcc {
    fn default() -> Self {
        Self {
            col_a: 0,
            col_b: 0,
            active: false,
            ndv: SiftMStatsNdv::default(),
        }
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn ndv_add_inline(ndv: &mut SiftMStatsNdv, h: u64) {
    let idx = (h >> 56) as usize;
    let rank = (((h << 8) | (1u64 << 7)).leading_zeros() + 1) as u8;
    if rank > ndv.reg[idx] {
        ndv.reg[idx] = rank;
    }
}

pub fn ss_add(a: &mut MColAcc, val: u64, repeat: u64) {
    let mut pos = ss_bucket(val);
    loop {
        let e = a.ss_ht[pos];
        if e == 0 {
            break;
        }
        let idx = (e - 1) as usize;
        if a.ss[idx].val == val {
            a.ss[idx].count += repeat;
            return;
        }
        pos = (pos + 1) & SS_HT_MASK;
    }
    if a.n_ss < SS_CAP {
        let slot = a.n_ss;
        a.ss[slot] = SsSlot {
            val,
            count: repeat,
            err: 0,
        };
        a.ss_ht[pos] = (slot + 1) as u8;
        a.n_ss += 1;
        if a.n_ss == SS_CAP {
            let mut mn = a.ss[0].count;
            for i in 1..SS_CAP {
                if a.ss[i].count < mn {
                    mn = a.ss[i].count;
                }
            }
            a.ss_min_val = mn;
            a.ss_min_cursor = 0;
        }
    } else {
        let min_idx = ss_find_min(a);
        let old_val = a.ss[min_idx].val;
        ss_ht_remove(&mut a.ss_ht, &a.ss, old_val, min_idx);
        a.ss[min_idx].err = a.ss[min_idx].count;
        a.ss[min_idx].val = val;
        a.ss[min_idx].count += repeat;
        ss_ht_insert(&mut a.ss_ht, val, min_idx);
    }
}

#[inline]
pub const fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftDv` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDv {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub ngranules: u32,
    pub ndirty: c_int,
    pub stream_flags: u16,
    pub _pad: [u8; 6],
    pub stream_xid_max: u64,
    pub gran: *mut CDvGran,
}

pub const SS_HT_LEN: usize = 128;

pub const SS_CAP: usize = 64;

#[derive(Copy, Clone, Debug, Default)]
pub struct SsSlot {
    pub val: u64,
    pub count: u64,
    pub err: u64,
}

/// C-ABI mirror of `SiftMStatsNdv` (256 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMStatsNdv {
    pub reg: [u8; SIFT_MSTATS_NDV_REGS],
}
sift_pg_base::from_zeros!(SiftMStatsNdv);

impl Default for SiftMStatsNdv {
    fn default() -> Self {
        Self {
            reg: [0u8; SIFT_MSTATS_NDV_REGS],
        }
    }
}

pub const SS_HT_MASK: usize = SS_HT_LEN - 1;

#[inline]
pub fn ss_find_min(a: &mut MColAcc) -> usize {
    let cur_min = a.ss_min_val;
    let start = a.ss_min_cursor;
    for off in 0..SS_CAP {
        let i = (start + off) & (SS_CAP - 1);
        if a.ss[i].count <= cur_min {
            a.ss_min_cursor = (i + 1) & (SS_CAP - 1);
            return i;
        }
    }
    let mut min_idx = 0usize;
    let mut min_cnt = a.ss[0].count;
    for i in 1..SS_CAP {
        if a.ss[i].count < min_cnt {
            min_cnt = a.ss[i].count;
            min_idx = i;
        }
    }
    a.ss_min_val = min_cnt;
    a.ss_min_cursor = (min_idx + 1) & (SS_CAP - 1);
    min_idx
}

#[inline]
pub fn ss_ht_remove(ht: &mut [u8; SS_HT_LEN], ss: &[SsSlot; SS_CAP], old_val: u64, slot: usize) {
    let target = (slot + 1) as u8;
    let mut pos = ss_bucket(old_val);
    while ht[pos] != target {
        pos = (pos + 1) & SS_HT_MASK;
    }
    // Backward-shift deletion avoids tombstones in the 128-entry probe table.
    let mut hole = pos;
    let mut cur = (pos + 1) & SS_HT_MASK;
    while ht[cur] != 0 {
        let entry = ht[cur];
        let home = ss_bucket(ss[(entry - 1) as usize].val);
        let dist_cur = cur.wrapping_sub(home) & SS_HT_MASK;
        let dist_hole = hole.wrapping_sub(home) & SS_HT_MASK;
        if dist_hole < dist_cur {
            ht[hole] = entry;
            hole = cur;
        }
        cur = (cur + 1) & SS_HT_MASK;
    }
    ht[hole] = 0;
}

#[inline]
pub fn ss_ht_insert(ht: &mut [u8; SS_HT_LEN], val: u64, slot: usize) {
    let mut pos = ss_bucket(val);
    while ht[pos] != 0 {
        pos = (pos + 1) & SS_HT_MASK;
    }
    ht[pos] = (slot + 1) as u8;
}

#[inline]
pub const fn ss_bucket(val: u64) -> usize {
    (val.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 57) as usize
}

pub const SIFT_MSTATS_NDV_REGS: usize = 256;
