//! Pure-Rust replacements for C `static inline` header helpers previously
//! declared as `extern "C"` in `f2c_preagg_derived_ffi`.

use crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx;
pub(crate) use crate::f2::preagg::pdl_pg::preagg_core::sift_host_f25_write_allowed;
pub(crate) use crate::f2::preagg::pdl_pg::preagg_core::sift_host_stat_add;
pub(crate) use crate::f2::preagg::pdl_pg::preagg_core::sift_r3_memctx_switch;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::SIFT_CELL_INT;
use sift_f2_preagg::wire::{PreaggCubeDesc, WireLayout, detect_wire_layout};

use crate::c_host::sift_host_free;
use crate::f2::manifest::col_delta_core::cd_att_bit;
use crate::f2::manifest::col_delta_idx::patch_next;
use crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_find_row;
use crate::f2::manifest::col_delta_types::{SIFT_CDCOL_IS_NULL, col_kind};
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::f2_derived_compact_ffi::{SiftPartBuf, host_alloc_bytes};
use crate::r3_f2_pc_ffi::lookup_raw_map::CDerivedListHdr;
use crate::r3_f2_pc_ffi::preagg_v2_wire::{
    CPreaggPart, SIFT_PAG_WIRE_COMPACT, SIFT_PAG_WIRE_LEGACY_V2, SIFT_PAG_WIRE_SOA, wire_layout_buf,
};

use super::api::abi::{CColDeltaPatch, CF2Store, CPart};
use super::delta::SiftStrCellC;
use super::derived_abi::{SiftDerivedLedger, SiftDerivedRecord};
use super::derived_ledger_api::record_granule_span;
use super::derived_ops::SiftExtentC;

use crate::f2::preagg::common::SIFT_DERIVED_LIST_REFS;
use crate::f2::preagg::common::SIFT_DERIVED_LOOKUP_REFS;
const SIFT_PREAGG_DEAD_MAX: u64 = 1228;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PREAGG_DEAD_PCT;

pub(crate) use crate::r3_f2_gp_ffi::f2d_rust_hooks_f::sift_f2d_f24_ext_write_allowed;
pub(crate) use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_granule_rows;

unsafe extern "C" {

    fn repalloc_huge(p: *mut c_void, size: usize) -> *mut c_void;

    pub(crate) fn sift_r3_trk_index_ready(index: *mut c_void) -> bool;

}

use crate::f2::preagg::common::MemoryContextAllocHuge;
use crate::f2::preagg::common::bms_next_member;

/// Replaces `MemoryContextSwitchTo` (`static inline` in PG `palloc.h`).
#[inline]
pub(crate) unsafe fn pg_memctx_switch(cx: *mut c_void) -> *mut c_void {
    // SAFETY: delegates to `sift_r3_memctx_switch` in `f2_preagg_pg_bridge.c`.
    unsafe { sift_r3_memctx_switch(cx) }
}

/// Replaces `sift_part_gen_of`.
#[inline]
pub(crate) unsafe fn part_gen_of(part: *const c_void) -> u64 {
    // SAFETY: `part` is a valid `CPart`.
    unsafe { (*part.cast::<CPart>()).hdr.part_gen }
}

/// Replaces `sift_derived_part_share`.
#[inline]
pub(crate) unsafe fn derived_part_share(rec: *const SiftDerivedRecord) -> f64 {
    // SAFETY: `rec` is valid.
    unsafe {
        let r = &*rec;
        f64::from(record_granule_span(r)) / f64::from(r.part.ngranules.max(1))
    }
}

/// Replaces `sift_derived_list_link_flags`.
#[inline]
pub(crate) unsafe fn derived_list_link_flags(section: *const c_void) -> u32 {
    if section.is_null() {
        return 0;
    }
    // SAFETY: `section` begins with `CDerivedListHdr`.
    let hdr = unsafe { &*section.cast::<CDerivedListHdr>() };
    if (hdr.flags & SIFT_DERIVED_LIST_REFS) != 0 {
        SIFT_DERIVED_LOOKUP_REFS
    } else {
        0
    }
}

/// Replaces `sift_preagg_part_delta_ok`.
#[inline]
pub(crate) const fn preagg_part_delta_ok(nrows: u64, ndead: u64) -> bool {
    let cap = SIFT_PREAGG_DEAD_MAX * 8;
    let pct = nrows * SIFT_PREAGG_DEAD_PCT / 100;
    ndead <= if cap < pct { cap } else { pct }
}

/// Replaces `sift_preagg_cost_synopsis_may_carry`.
#[inline]
pub(crate) unsafe fn preagg_cost_synopsis_may_carry(
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
) -> bool {
    if previous.is_null() {
        return false;
    }
    // SAFETY: `ledger` and `previous` are valid.
    unsafe {
        let l = &*ledger;
        let p = &*previous;
        if l.n <= 64
            || p.header.total_derived_bytes == 0
            || p.header.base_relnumber != l.header.base_relnumber
            || p.header.spec_hash != l.header.spec_hash
        {
            return false;
        }
        let prev_b = p.header.total_derived_bytes;
        let cur_b = l.header.total_derived_bytes;
        let diff_b = cur_b.abs_diff(prev_b);
        diff_b.saturating_mul(10) <= prev_b
    }
}

/// Replaces `sift_part_buf_reserve`.
pub(crate) unsafe fn part_buf_reserve(b: *mut SiftPartBuf, extra: u64) {
    // SAFETY: zero live `Drop` locals across PG allocations.
    unsafe {
        let buf = &mut *b;
        let need = buf.len.saturating_add(extra);
        if need > buf.cap {
            let grown = if buf.cap <= (1u64 << 20) {
                (buf.cap.saturating_mul(2)).max(1024)
            } else {
                buf.cap.saturating_add(buf.cap / 2)
            };
            buf.cap = grown.max(need);
            buf.data = if !buf.data.is_null() {
                repalloc_huge(buf.data.cast(), buf.cap as usize).cast()
            } else {
                MemoryContextAllocHuge(sift_f2c_current_mem_ctx(), buf.cap as usize).cast()
            };
        }
    }
}

/// Replaces `sift_part_buf_append`.
pub(crate) unsafe fn part_buf_append(b: *mut SiftPartBuf, src: *const c_void, n: usize) {
    if n == 0 {
        return;
    }
    // SAFETY: reserves space then copies bytes.
    unsafe {
        part_buf_reserve(b, n as u64);
        let buf = &mut *b;
        ptr::copy_nonoverlapping(src.cast::<u8>(), buf.data.add(buf.len as usize), n);
        buf.len += n as u64;
    }
}

/// Replaces `sift_preagg_budget_add_granule`.
#[inline]
pub(crate) unsafe fn preagg_budget_add_granule(
    b: *mut c_void,
    bytes: u64,
    nrows: c_int,
    ncols: c_int,
) {
    // SAFETY: `SiftPreaggBudget` has `data: u64` at 0, `elem_data: u64` at 8.
    unsafe {
        let p = b.cast::<u64>();
        let nr = nrows.max(0) as u64;
        let nc = ncols.max(1) as u64;
        *p = (*p).saturating_add(bytes.max(nr * 8));
        *p.add(1) = (*p.add(1)).saturating_add(bytes.max(nr * nc * 4));
    }
}

/// Replaces `sift_preagg_wire_layout_buf`.
#[inline]
pub(crate) unsafe fn preagg_wire_layout_buf(raw: *const c_void, len: u64) -> u32 {
    if raw.is_null() {
        return 0;
    }
    // SAFETY: `raw[..len]` is valid.
    let slice = unsafe { core::slice::from_raw_parts(raw.cast::<u8>(), len as usize) };
    wire_layout_buf(slice)
}

/// Replaces `sift_preagg_cube_desc_unpack`.
pub(crate) unsafe fn preagg_cube_desc_unpack(
    ver: u16,
    src: *const c_void,
    dst: *mut SiftPreaggCubeDesc,
) {
    // SAFETY: `src` holds either 88B legacy or 152B widened cube desc; `dst` is writable.
    unsafe {
        let is_legacy = ver <= 4;
        if !is_legacy {
            ptr::copy_nonoverlapping(
                src.cast::<u8>(),
                dst.cast::<u8>(),
                size_of::<SiftPreaggCubeDesc>(),
            );
            return;
        }
        let bytes = core::slice::from_raw_parts(src.cast::<u8>(), 88);
        if let Ok(cd) = PreaggCubeDesc::decode(WireLayout::LegacyV2, bytes) {
            *dst = SiftPreaggCubeDesc {
                ndims: cd.ndims,
                nmeasures: cd.nmeasures,
                ndistinct: cd.ndistinct,
                flags: cd.flags,
                gran_dir_off: cd.gran_dir_off,
                cells_off: cd.cells_off,
                dim_leaf: cd.dim_leaf,
                dim_kind: cd.dim_kind,
                meas_kind: cd.meas_kind,
                meas_leaf: cd.meas_leaf,
                dist_leaf: cd.dist_leaf,
                max_groups_per_gran: cd.max_groups_per_gran,
                bin_meas: cd.bin_meas,
                nsketches: cd.nsketches,
                enum_leaf: cd.enum_leaf,
                bin_cut: cd.bin_cut,
            };
        }
    }
}

/// Replaces `sift_preagg_part_cube_stats` (`bytes` and `est_cells`).
pub(crate) unsafe fn preagg_part_cube_stats(pp: *const CPreaggPart, k: c_int) -> (u64, f64) {
    // SAFETY: `pp` and `k` are valid.
    unsafe {
        let p = &*pp;
        let ku = k as usize;
        let cd = &p.cube[ku];
        let start = cd.cells_off;
        let end = if k + 1 < c_int::from(p.hdr.ncubes) {
            u64::from(p.cube[ku + 1].gran_dir_off)
        } else if p.hdr.dist_off > 0 {
            p.hdr.dist_off
        } else {
            p.sec_len
        };
        let bytes = end.saturating_sub(start);
        let mem_cell = cd.cell_size();
        let est_cells =
            if p.wire_layout == SIFT_PAG_WIRE_COMPACT || p.wire_layout == SIFT_PAG_WIRE_SOA {
                let wire_est = (f64::from(mem_cell) * 0.5).max(16.0);
                if bytes > 0 {
                    (bytes as f64 / wire_est).max(1.0)
                } else {
                    0.0
                }
            } else {
                let hdr_sz: u32 = if p.wire_layout == SIFT_PAG_WIRE_LEGACY_V2 {
                    48
                } else {
                    144
                };
                let wsize = hdr_sz + (mem_cell - 144);
                if wsize > 0 {
                    bytes as f64 / f64::from(wsize)
                } else {
                    0.0
                }
            };
        (bytes, est_cells)
    }
}

/// Replaces `sift_preagg_inputs_att_bloom`.
pub(crate) unsafe fn preagg_inputs_att_bloom(inputs: *const c_void, store: *const c_void) -> u64 {
    // SAFETY: `inputs` is a PG `Bitmapset`, `store` is `CF2Store`.
    unsafe {
        let st = &*store.cast::<CF2Store>();
        let mut bloom = 0u64;
        let mut leaf: c_int = -1;
        loop {
            leaf = bms_next_member(inputs, leaf);
            if leaf < 0 {
                break;
            }
            let att0 = (leaf + 1) as i16;
            bloom |= cd_att_bit(att0);
            let attno = *st.leaf_attno.add(leaf as usize);
            let first = *st.att_first.add(attno as usize);
            bloom |= cd_att_bit((first + 1) as i16);
        }
        let _ = detect_wire_layout;
        bloom
    }
}

/// Replaces `sift_preagg_patch_points`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn preagg_patch_points(
    gm: *const c_void,
    leaf: c_int,
    rows: *const u16,
    n: u16,
    want: u8,
    vals: *mut c_void,
    nulls: *mut bool,
    strs: *mut SiftStrCellC,
) -> bool {
    if gm.is_null() || n == 0 {
        return true;
    }
    // SAFETY: `gm`, `rows`, and output buffers are valid.
    unsafe {
        for i in 0..usize::from(n) {
            let p = sift_col_delta_find_row(gm.cast(), (leaf + 1) as i16, *rows.add(i));
            if p.is_null() {
                continue;
            }
            let pr = &*p;
            let isnull = (pr.flags & SIFT_CDCOL_IS_NULL) != 0;
            if !isnull && col_kind(pr.flags) != u32::from(want) {
                return false;
            }
            if !strs.is_null() {
                let sptr = *p.cast::<u8>().add(8).cast::<*const core::ffi::c_char>();
                *strs.add(i) = if isnull {
                    SiftStrCellC {
                        p: ptr::null(),
                        len: 0,
                        isnull: true,
                    }
                } else {
                    SiftStrCellC {
                        p: sptr,
                        len: u32::from(pr.vlen),
                        isnull: false,
                    }
                };
            } else {
                *nulls.add(i) = isnull;
                if u32::from(want) == SIFT_CELL_INT {
                    *vals.cast::<i64>().add(i) = if isnull { 0 } else { pr.val_bits as i64 };
                } else {
                    *vals.cast::<f64>().add(i) = if isnull {
                        0.0
                    } else {
                        f64::from_bits(pr.val_bits)
                    };
                }
            }
        }
        true
    }
}

/// Replaces `sift_col_delta_patch_next`.
#[inline]
pub(crate) unsafe fn col_delta_patch_next(it: *mut c_void) -> *const CColDeltaPatch {
    // SAFETY: delegates to `r3_f2_fm_ffi::col_delta_idx::patch_next`.
    unsafe { patch_next(&mut *it.cast()).cast() }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Replaces `sift_excl_union_u16`.
pub(crate) unsafe fn excl_union_u16(
    a: *const u16,
    na: c_int,
    b: *const u16,
    nb: c_int,
    out: *mut u16,
    cap: u16,
) -> u16 {
    // SAFETY: `a[..na]`, `b[..nb]`, `out[..cap]` are valid.
    unsafe {
        let (na, nb, cap) = (na.max(0) as usize, nb.max(0) as usize, usize::from(cap));
        let (mut i, mut j, mut n) = (0usize, 0usize, 0usize);
        while i < na || j < nb {
            let v = if j == nb || (i < na && *a.add(i) <= *b.add(j)) {
                *a.add(i)
            } else {
                *b.add(j)
            };
            if n == cap {
                return (cap + 1) as u16;
            }
            *out.add(n) = v;
            n += 1;
            if i < na && *a.add(i) == v {
                i += 1;
            }
            if j < nb && *b.add(j) == v {
                j += 1;
            }
        }
        n as u16
    }
}

/// Replaces `sift_tail_blocks_from`.
pub(crate) unsafe fn tail_blocks_from(ext: *const SiftExtentC, n: u32, cut: u32) -> u64 {
    let mut blocks = 0u64;
    // SAFETY: `ext[..n]` is valid.
    unsafe {
        for i in 0..(n as usize) {
            let e = &*ext.add(i);
            let end = u64::from(e.start) + u64::from(e.nblocks);
            if end > u64::from(cut) {
                blocks += end - u64::from(e.start.max(cut));
            }
        }
    }
    blocks
}

/// Replaces `sift_tail_stream_hi`.
pub(crate) unsafe fn tail_stream_hi(stream: *const SiftExtentC, nstream: u32) -> u32 {
    let mut hi = 0u32;
    // SAFETY: `stream[..nstream]` is valid.
    unsafe {
        for i in 0..(nstream as usize) {
            let e = &*stream.add(i);
            hi = hi.max(e.start + e.nblocks);
        }
    }
    hi
}

/// Exact C-ABI mirror of `SiftU64Set` prefix (`src/core/u64set.h`, matches `CU64SetPrefix`).
#[repr(C)]
struct RustU64Set {
    key: *mut u64,
    used: *mut u64,
    mask: u64,
    n: u64,
    cxt: *mut c_void,
}

#[inline]
const fn u64_slot(mask: u64, k: u64) -> u64 {
    let h = k.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h ^ (h >> 32)) & mask
}

#[inline]
unsafe fn bit_get(used: *const u64, p: u64) -> bool {
    // SAFETY: `p <= mask` and `used` has `(mask + 1) / 64` words.
    unsafe { ((*used.add((p >> 6) as usize) >> (p & 63)) & 1) != 0 }
}

#[inline]
unsafe fn bit_set(used: *mut u64, p: u64) {
    // SAFETY: `p <= mask` and `used` has `(mask + 1) / 64` words.
    unsafe { *used.add((p >> 6) as usize) |= 1u64 << (p & 63) };
}

unsafe fn u64set_alloc(s: &mut RustU64Set, cap: u64) {
    // SAFETY: allocates in `s.cxt` (or current PG context) with 64-bit bitmap.
    unsafe {
        let cap = cap.max(64);
        let old = pg_memctx_switch(s.cxt);
        s.mask = cap - 1;
        s.key = MemoryContextAllocHuge(s.cxt, (cap as usize) * size_of::<u64>()).cast();
        let nwords = ((cap as usize) + 63) / 64;
        s.used = host_alloc_bytes(nwords * size_of::<u64>(), true).cast();
        let _ = pg_memctx_switch(old);
    }
}

pub(crate) unsafe fn u64set_init(set: *mut c_void, n: u64) {
    // SAFETY: `set` points to at least 40 bytes (`SiftU64Set` is 560 bytes).
    unsafe {
        let s = &mut *set.cast::<RustU64Set>();
        let mut cap = 64u64;
        while cap < (1u64 << 28) && cap / 2 < n {
            cap *= 2;
        }
        s.n = 0;
        s.cxt = sift_f2c_current_mem_ctx();
        u64set_alloc(s, cap);
    }
}

pub(crate) unsafe fn u64set_has(set: *const c_void, k: u64) -> bool {
    // SAFETY: `set` was initialized with `u64set_init`.
    unsafe {
        let s = &*set.cast::<RustU64Set>();
        if s.used.is_null() {
            return false;
        }
        let mut p = u64_slot(s.mask, k);
        while bit_get(s.used, p) {
            if *s.key.add(p as usize) == k {
                return true;
            }
            p = (p + 1) & s.mask;
        }
        false
    }
}

pub(crate) unsafe fn u64set_add(set: *mut c_void, k: u64) -> bool {
    // SAFETY: `set` was initialized with `u64set_init`.
    unsafe {
        let s = &mut *set.cast::<RustU64Set>();
        let cap = s.mask + 1;
        if s.n * 2 >= cap {
            let old_cap = cap;
            let old_key = s.key;
            let old_used = s.used;
            u64set_alloc(s, old_cap * 2);
            for i in 0..old_cap {
                if bit_get(old_used, i) {
                    let ok = *old_key.add(i as usize);
                    let mut p = u64_slot(s.mask, ok);
                    while bit_get(s.used, p) {
                        p = (p + 1) & s.mask;
                    }
                    *s.key.add(p as usize) = ok;
                    bit_set(s.used, p);
                }
            }
            if !old_key.is_null() {
                sift_host_free(old_key.cast());
                sift_host_free(old_used.cast());
            }
        }
        let mut p = u64_slot(s.mask, k);
        while bit_get(s.used, p) {
            if *s.key.add(p as usize) == k {
                return false;
            }
            p = (p + 1) & s.mask;
        }
        *s.key.add(p as usize) = k;
        bit_set(s.used, p);
        s.n += 1;
        true
    }
}

pub(crate) unsafe fn u64set_free(set: *mut c_void) {
    // SAFETY: `set` was initialized with `u64set_init`.
    unsafe {
        let s = &mut *set.cast::<RustU64Set>();
        let (k, u) = (s.key, s.used);
        *s = RustU64Set {
            key: ptr::null_mut(),
            used: ptr::null_mut(),
            mask: 0,
            n: 0,
            cxt: s.cxt,
        };
        if !k.is_null() {
            sift_host_free(k.cast());
        }
        if !u.is_null() {
            sift_host_free(u.cast());
        }
    }
}
