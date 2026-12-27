use crate::c::sift_host_free;
use crate::consts::SIFT_PAG_WIRE_SOA;
use crate::f2::consts::{SIFT_PREAGG_DEAD_MAX, SIFT_PREAGG_DEAD_PCT};
use crate::f2::preagg::common::{SIFT_DERIVED_LIST_REFS, SIFT_DERIVED_LOOKUP_REFS};
use crate::f2::preagg::pdl::preagg::sift_f2c_current_mem_ctx;
pub(crate) use crate::f2::preagg::pdl::preagg::{
    sift_host_f25_write_allowed, sift_host_stat_add, sift_r3_memctx_switch,
};
use crate::host::{cd_att_bit, col_kind, patch_next, sift_col_delta_find_row, wire_layout_buf};
pub(crate) use crate::host::{sift_f2d_f24_ext_write_allowed, sift_r3_rb_granule_rows};
use crate::preagg::api::abi::{CColDeltaPatch, CF2Store, CPart};
use crate::preagg::delta::SiftStrCellC;
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::ops::SiftExtentC;
use crate::preagg::derived_ledger_api::record_granule_span;
use crate::shared::{
    CDerivedListHdr, CPreaggPart, CSiftU64Set, SIFT_PAG_WIRE_COMPACT, SIFT_PAG_WIRE_LEGACY_V2,
    SiftPartBuf, SiftPreaggCubeDesc,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SIFT_CELL_INT;
use sift_f2_preagg::wire::{PreaggCubeDesc, WireLayout, detect_wire_layout};
use sift_pg_agg_exec::abi::pg_sys::repalloc_huge;
use sift_pg_base::abi::consts::SIFT_CDCOL_IS_NULL;
unsafe extern "C" {
    pub(crate) fn sift_r3_trk_index_ready(index: *mut sift_abi::HostRel) -> bool;
}
use crate::f2::preagg::common::{MemoryContextAllocHuge, bms_next_member};
#[inline]
pub unsafe fn pg_memctx_switch(cx: *mut sift_abi::HostMemCtx) -> *mut sift_abi::HostMemCtx {
    unsafe { sift_r3_memctx_switch(cx) }
}
#[inline]
pub(crate) unsafe fn part_gen_of(part: *const sift_pg_col::host::types::CSiftPart) -> u64 {
    unsafe { (*part.cast::<CPart>()).hdr.part_gen }
}
#[inline]
pub(crate) unsafe fn derived_part_share(rec: *const SiftDerivedRecord) -> f64 {
    unsafe {
        let r = &*rec;
        f64::from(record_granule_span(r)) / f64::from(r.part.ngranules.max(1))
    }
}
#[inline]
pub(crate) unsafe fn derived_list_link_flags(section: *const CDerivedListHdr) -> u32 {
    if section.is_null() {
        return 0;
    }
    let hdr = unsafe { &*section };
    if (hdr.flags & SIFT_DERIVED_LIST_REFS) != 0 {
        SIFT_DERIVED_LOOKUP_REFS
    } else {
        0
    }
}
#[inline]
pub(crate) const fn preagg_part_delta_ok(nrows: u64, ndead: u64) -> bool {
    let (cap, pct) = (
        SIFT_PREAGG_DEAD_MAX as u64 * 8,
        nrows * SIFT_PREAGG_DEAD_PCT / 100,
    );
    ndead <= if cap < pct { cap } else { pct }
}
#[inline]
pub(crate) unsafe fn preagg_cost_synopsis_may_carry(
    ledger: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
) -> bool {
    if previous.is_null() {
        return false;
    }
    unsafe {
        let (l, p) = (&*ledger, &*previous);
        if l.n <= 64
            || p.header.total_derived_bytes == 0
            || p.header.base_relnumber != l.header.base_relnumber
            || p.header.spec_hash != l.header.spec_hash
        {
            return false;
        }
        let (prev_b, cur_b) = (p.header.total_derived_bytes, l.header.total_derived_bytes);
        let diff_b = cur_b.abs_diff(prev_b);
        diff_b.saturating_mul(10) <= prev_b
    }
}
pub(crate) unsafe fn part_buf_reserve(b: *mut SiftPartBuf, extra: u64) {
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
pub(crate) unsafe fn part_buf_append(b: *mut SiftPartBuf, src: *const c_void, n: usize) {
    if n == 0 {
        return;
    }
    unsafe {
        part_buf_reserve(b, n as u64);
        let buf = &mut *b;
        ptr::copy_nonoverlapping(src.cast::<u8>(), buf.data.add(buf.len as usize), n);
        buf.len += n as u64;
    }
}
#[inline]
pub(crate) unsafe fn preagg_budget_add_granule(
    b: *mut c_void,
    bytes: u64,
    nrows: c_int,
    ncols: c_int,
) {
    unsafe {
        let p = b.cast::<u64>();
        let nr = nrows.max(0) as u64;
        let nc = ncols.max(1) as u64;
        *p = (*p).saturating_add(bytes.max(nr * 8));
        *p.add(1) = (*p.add(1)).saturating_add(bytes.max(nr * nc * 4));
    }
}
#[inline]
pub(crate) unsafe fn preagg_wire_layout_buf(raw: *const c_void, len: u64) -> u32 {
    if raw.is_null() {
        return 0;
    }
    let slice = unsafe { core::slice::from_raw_parts(raw.cast::<u8>(), len as usize) };
    wire_layout_buf(slice)
}
pub(crate) unsafe fn preagg_cube_desc_unpack(
    ver: u16,
    src: *const c_void,
    dst: *mut SiftPreaggCubeDesc,
) {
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
pub(crate) unsafe fn preagg_part_cube_stats(pp: *const CPreaggPart, k: c_int) -> (u64, f64) {
    unsafe {
        let (p, ku) = (&*pp, k as usize);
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
pub(crate) unsafe fn preagg_inputs_att_bloom(
    inputs: *const sift_abi::PgBitmapset,
    store: *const CF2Store,
) -> u64 {
    unsafe {
        let (st, mut bloom) = (&*store, 0u64);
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
                let sptr = *p.byte_add(8).cast::<*const core::ffi::c_char>();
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
#[inline]
pub(crate) unsafe fn col_delta_patch_next(it: *mut c_void) -> *const CColDeltaPatch {
    unsafe { patch_next(&mut *it.cast()) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn excl_union_u16(
    a: *const u16,
    na: c_int,
    b: *const u16,
    nb: c_int,
    out: *mut u16,
    cap: u16,
) -> u16 {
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
pub(crate) unsafe fn tail_blocks_from(ext: *const SiftExtentC, n: u32, cut: u32) -> u64 {
    let mut blocks = 0u64;
    unsafe {
        for e in sift_pg_base::guard::opt_slice(ext, n as usize) {
            let end = u64::from(e.start) + u64::from(e.nblocks);
            if end > u64::from(cut) {
                blocks += end - u64::from(e.start.max(cut));
            }
        }
    }
    blocks
}
pub(crate) unsafe fn tail_stream_hi(stream: *const SiftExtentC, nstream: u32) -> u32 {
    let mut hi = 0u32;
    unsafe {
        for e in sift_pg_base::guard::opt_slice(stream, nstream as usize) {
            hi = hi.max(e.start + e.nblocks);
        }
    }
    hi
}
#[inline]
const fn u64_slot(mask: u64, k: u64) -> u64 {
    let h = k.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h ^ (h >> 32)) & mask
}
#[inline]
unsafe fn bit_get(used: *const u64, p: u64) -> bool {
    unsafe { ((*used.add((p >> 6) as usize) >> (p & 63)) & 1) != 0 }
}
#[inline]
unsafe fn bit_set(used: *mut u64, p: u64) {
    unsafe { *used.add((p >> 6) as usize) |= 1u64 << (p & 63) };
}
fn u64set_alloc(s: &mut CSiftU64Set, cap: u64) {
    unsafe {
        let words = cap as usize / 64;
        s.mask = cap - 1;
        if cap as usize == s.stack_key.len() {
            s.key = s.stack_key.as_mut_ptr();
            s.used = s.stack_used.as_mut_ptr();
        } else {
            s.key = MemoryContextAllocHuge(s.cxt.cast(), cap as usize * size_of::<u64>()).cast();
            s.used = MemoryContextAllocHuge(s.cxt.cast(), words * size_of::<u64>()).cast();
        }
        ptr::write_bytes(s.used, 0, words);
    }
}
unsafe fn u64set_free_table(s: &mut CSiftU64Set, key: *mut u64, used: *mut u64) {
    if key != s.stack_key.as_mut_ptr() {
        unsafe {
            sift_host_free(key);
            sift_host_free(used);
        }
    }
}
pub(crate) unsafe fn u64set_init(set: *mut CSiftU64Set, n: u64) {
    unsafe {
        let s = &mut *set;
        let mut cap = s.stack_key.len() as u64;
        while cap < (1u64 << 28) && cap / 2 < n {
            cap *= 2;
        }
        s.n = 0;
        s.cxt = sift_f2c_current_mem_ctx().cast();
        u64set_alloc(s, cap);
    }
}
pub(crate) unsafe fn u64set_has(set: *const CSiftU64Set, k: u64) -> bool {
    unsafe {
        let s = &*set;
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
pub(crate) unsafe fn u64set_add(set: *mut CSiftU64Set, k: u64) -> bool {
    unsafe {
        let s = &mut *set;
        let cap = s.mask + 1;
        if s.n * 2 >= cap {
            let (old_cap, old_key, old_used) = (cap, s.key, s.used);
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
            u64set_free_table(s, old_key, old_used);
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
pub(crate) unsafe fn u64set_free(set: *mut CSiftU64Set) {
    unsafe {
        let s = &mut *set;
        let (key, used) = (s.key, s.used);
        u64set_free_table(s, key, used);
    }
}
