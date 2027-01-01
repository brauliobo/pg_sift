use crate::consts::SIFT_PAG_WIRE_SOA;
use crate::f2::consts::{SIFT_PREAGG_DEAD_MAX, SIFT_PREAGG_DEAD_PCT};
use crate::f2::preagg::common::{SIFT_DERIVED_LIST_REFS, SIFT_DERIVED_LOOKUP_REFS};
use crate::f2::preagg::pdl::preagg::sift_f2c_current_mem_ctx;
pub(crate) use crate::f2::preagg::pdl::preagg::{sift_host_f25_write_allowed, sift_host_stat_add};
use crate::host::{
    cd_att_bit, col_kind, patch_next, sift_col_delta_find_row, sift_host_alloc_huge, sift_host_realloc_huge,
    wire_layout_buf,
};
pub(crate) use crate::host::{sift_f2d_f24_ext_write_allowed, sift_r3_rb_granule_rows};
use crate::preagg::api::abi::{CColDeltaPatch, CF2Store, CPart};
use crate::preagg::delta::SiftStrCellC;
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::shared::{
    CDerivedListHdr, CPreaggPart, SIFT_PAG_WIRE_COMPACT, SIFT_PAG_WIRE_LEGACY_V2, SiftPartBuf, SiftPreaggCubeDesc,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::ffi::CSiftExtent;
use sift_f2_preagg::wire::{PreaggCubeDesc, WireLayout, detect_wire_layout};
use sift_pg_base::abi::consts::SIFT_CDCOL_IS_NULL;
pub use sift_pg_base::pg::mcxt_switch as pg_memctx_switch;
unsafe extern "C" {
    pub(crate) fn sift_r3_trk_index_ready(index: *mut sift_abi::HostRel) -> bool;
}
#[inline]
pub(crate) unsafe fn part_gen_of(part: *const sift_pg_col::host::types::CSiftPart) -> u64 {
    unsafe { (*part.cast::<CPart>()).hdr().part_gen }
}
#[inline]
pub(crate) fn derived_part_share(rec: &SiftDerivedRecord) -> f64 {
    let r = rec;
    f64::from(r.granule_span()) / f64::from(r.part.ngranules.max(1))
}
#[inline]
pub(crate) unsafe fn derived_list_link_flags(section: *const CDerivedListHdr) -> u32 {
    if section.is_null() {
        return 0;
    }
    let hdr = unsafe { &*section };
    if (hdr.flags & SIFT_DERIVED_LIST_REFS) != 0 { SIFT_DERIVED_LOOKUP_REFS } else { 0 }
}
#[inline]
pub(crate) const fn preagg_part_delta_ok(nrows: u64, ndead: u64) -> bool {
    let (cap, pct) = (SIFT_PREAGG_DEAD_MAX as u64 * 8, nrows * SIFT_PREAGG_DEAD_PCT / 100);
    ndead <= if cap < pct { cap } else { pct }
}
#[inline]
pub(crate) fn preagg_cost_synopsis_may_carry(ledger: &SiftDerivedLedger, previous: Option<&SiftDerivedLedger>) -> bool {
    let Some(p) = previous else {
        return false;
    };
    if ledger.n <= 64
        || p.header.total_derived_bytes == 0
        || p.header.base_relnumber != ledger.header.base_relnumber
        || p.header.spec_hash != ledger.header.spec_hash
    {
        return false;
    }
    let (prev_b, cur_b) = (p.header.total_derived_bytes, ledger.header.total_derived_bytes);
    let diff_b = cur_b.abs_diff(prev_b);
    diff_b.saturating_mul(10) <= prev_b
}
pub(crate) unsafe fn part_buf_reserve(b: &mut SiftPartBuf, extra: u64) {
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
            let mut eb = sift_abi::SiftErrBuf::uninit_header();
            buf.data = if !buf.data.is_null() {
                sift_host_realloc_huge(buf.data.cast(), buf.cap as usize, eb.as_mut_ptr()).cast()
            } else {
                sift_host_alloc_huge(sift_f2c_current_mem_ctx(), buf.cap as usize, 0, false, eb.as_mut_ptr()).cast()
            };
        }
    }
}
pub(crate) unsafe fn part_buf_append(b: &mut SiftPartBuf, src: *const u8, n: usize) {
    if n == 0 {
        return;
    }
    unsafe {
        part_buf_reserve(b, n as u64);
        let buf = &mut *b;
        sift_pg_base::guard::copy_opt(src.cast::<u8>(), buf.data.add(buf.len as usize), n);
        buf.len += n as u64;
    }
}
#[inline]
pub(crate) unsafe fn preagg_wire_layout_buf(raw: *const u8, len: u64) -> u32 {
    if raw.is_null() {
        return 0;
    }
    let slice = unsafe { sift_pg_base::guard::opt_slice(raw.cast::<u8>(), len as usize) };
    wire_layout_buf(slice)
}
pub(crate) unsafe fn preagg_cube_desc_unpack(ver: u16, src: *const u8, dst: *mut SiftPreaggCubeDesc) {
    unsafe {
        let is_legacy = ver <= 4;
        if !is_legacy {
            sift_pg_base::guard::copy_opt(src.cast::<u8>(), dst.cast::<u8>(), size_of::<SiftPreaggCubeDesc>());
            return;
        }
        let bytes = sift_pg_base::guard::opt_slice(src.cast::<u8>(), 88);
        if let Ok(cd) = PreaggCubeDesc::decode(WireLayout::LegacyV2, bytes) {
            *dst = cd;
        }
    }
}
pub(crate) unsafe fn preagg_part_cube_stats(pp: &CPreaggPart, k: c_int) -> (u64, f64) {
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
    let mem_cell = cd.cell_size() as u32;
    let est_cells = if p.wire_layout == SIFT_PAG_WIRE_COMPACT || p.wire_layout == SIFT_PAG_WIRE_SOA {
        let wire_est = (f64::from(mem_cell) * 0.5).max(16.0);
        if bytes > 0 { (bytes as f64 / wire_est).max(1.0) } else { 0.0 }
    } else {
        let hdr_sz: u32 = if p.wire_layout == SIFT_PAG_WIRE_LEGACY_V2 { 48 } else { 144 };
        let wsize = hdr_sz + (mem_cell - 144);
        if wsize > 0 { bytes as f64 / f64::from(wsize) } else { 0.0 }
    };
    (bytes, est_cells)
}
pub(crate) unsafe fn preagg_inputs_att_bloom(inputs: Option<&sift_abi::PgBitmapset>, store: &CF2Store) -> u64 {
    unsafe {
        let (st, mut bloom) = (&*store, 0u64);
        let is_table = !st.host.is_null() && (*st.host).host_kind == crate::f2::consts::SIFT_F2_HOST_TABLE;
        for leaf in
            sift_pg_base::pg::ast::bms_iter(inputs.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const()).cast())
        {
            let attno = *st.leaf_attno.add(leaf as usize);
            let att0 = if is_table { attno } else { (leaf + 1) as i16 };
            bloom |= cd_att_bit(att0);
            let first = *st.att_first.add(attno as usize);
            let att1 = if is_table { *st.leaf_attno.add(first as usize) } else { (first + 1) as i16 };
            bloom |= cd_att_bit(att1);
        }
        let _ = detect_wire_layout;
        bloom
    }
}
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
        let rows_s = sift_pg_base::guard::opt_slice(rows, usize::from(n));
        let nulls_s = sift_pg_base::guard::opt_slice_mut(nulls, usize::from(n));
        for i in 0..usize::from(n) {
            let Some(pr) = sift_col_delta_find_row(
                gm.cast::<sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaGranMap>().as_ref(),
                (leaf + 1) as i16,
                rows_s[i],
            ) else {
                continue;
            };
            let isnull = (pr.flags & SIFT_CDCOL_IS_NULL) != 0;
            if !isnull && col_kind(pr.flags) != u32::from(want) {
                return false;
            }
            if !strs.is_null() {
                let sptr = *(&raw const pr.val_bits).cast::<*const core::ffi::c_char>();
                *strs.add(i) = if isnull {
                    SiftStrCellC { p: ptr::null(), len: 0, isnull: true }
                } else {
                    SiftStrCellC { p: sptr, len: u32::from(pr.vlen), isnull: false }
                };
            } else {
                nulls_s[i] = isnull;
                if u32::from(want) == SIFT_CELL_INT {
                    core::ptr::write_unaligned(vals.cast::<i64>().add(i), if isnull { 0 } else { pr.val_bits as i64 });
                } else {
                    core::ptr::write_unaligned(
                        vals.cast::<f64>().add(i),
                        if isnull { 0.0 } else { f64::from_bits(pr.val_bits) },
                    );
                }
            }
        }
        true
    }
}
#[inline]
pub(crate) unsafe fn col_delta_patch_next(it: *mut c_void) -> *const CColDeltaPatch {
    unsafe { patch_next(&mut *it.cast()).map_or(core::ptr::null(), core::ptr::from_ref) }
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
        let mut a_rest = crate::guard::opt_slice(a, na);
        let mut b_rest = crate::guard::opt_slice(b, nb);
        let mut n = 0usize;
        while !a_rest.is_empty() || !b_rest.is_empty() {
            let v = match (a_rest.first(), b_rest.first()) {
                (Some(&av), Some(&bv)) => av.min(bv),
                (Some(&av), None) => av,
                (None, Some(&bv)) => bv,
                (None, None) => break,
            };
            if n == cap {
                return (cap + 1) as u16;
            }
            *out.add(n) = v;
            n += 1;
            if a_rest.first() == Some(&v) {
                a_rest = &a_rest[1..];
            }
            if b_rest.first() == Some(&v) {
                b_rest = &b_rest[1..];
            }
        }
        n as u16
    }
}
pub(crate) fn tail_blocks_from(ext: &[CSiftExtent], cut: u32) -> u64 {
    let mut blocks = 0u64;

    for e in ext {
        let end = u64::from(e.start) + u64::from(e.nblocks);
        if end > u64::from(cut) {
            blocks += end - u64::from(e.start.max(cut));
        }
    }

    blocks
}
pub(crate) fn tail_stream_hi(stream: &[CSiftExtent]) -> u32 {
    let mut hi = 0u32;

    for e in stream {
        hi = hi.max(e.start + e.nblocks);
    }

    hi
}
