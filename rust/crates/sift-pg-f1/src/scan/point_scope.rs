use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{SIFT_COL_CMP_EQ, SIFT_COL_CMP_IN, SiftColSelC, SiftColUnitC, col_nwords};
use crate::common::invariant_err;
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::core::ctest::SiftColPredC;
use crate::core::unit_read::sift_cunit_find_rows;
use crate::scan::unit::ScanUnit;
use crate::scan::{
    SIFT_COLO_NOWBUF, SIFT_CUNIT_UNKNOWN, SIFT_CWBUF_LOOKUP_MAX, bit_set, bit_test, scope_columns_try,
    scope_groups_try, scope_key_pairs_try, scope_members_try,
};
use crate::seg::SiftColSegmentC;
use crate::table::col::api::SiftColDef;
use crate::wbuf::lookup::sift_rs_cwbuf_lookup;
use crate::wbuf::{SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED, block_sb, def_has_kinds, key_block};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::col::{
    SIFT_COLD_ASTEXT, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLT_DATE, SIFT_COLT_INT2, SIFT_COLT_INT4,
    SIFT_COLT_INT8, SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_UUID,
};
use sift_abi::ffi::{CItemPointerData, CSiftScopePair};
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields;
pub unsafe fn scan_ptid_merge_runs(a: *mut u64, n: u32) {
    let len = n as usize;
    if len <= 1 {
        return;
    }
    let slice = unsafe { crate::guard::opt_slice_mut(a, len) };
    slice.sort();
}
pub unsafe fn sift_col_point_tids(sp: &SiftColSourceC, n: *mut u32) -> *const u64 {
    unsafe {
        *n = sp.nptid;
        sp.ptid
    }
}
pub unsafe fn sift_col_wbuf_lookup_ok(def: *const SiftColDef, p: *const SiftColPredC) -> bool {
    unsafe {
        let (d, pr) = (&*def, &*p);
        if ((pr.op as u32) != SIFT_COL_CMP_EQ && (pr.op as u32) != SIFT_COL_CMP_IN)
            || pr.nvals < 1
            || pr.nvals > SIFT_CWBUF_LOOKUP_MAX
        {
            return false;
        }
        if d.parent >= 0
            || d.kind != SIFT_COLK_SCALAR
            || d.lanes != 0
            || d.lane != 0
            || (d.flags & (SIFT_COLD_LOSSY | SIFT_COLD_ASTEXT)) != 0
            || def_has_kinds(&*def)
        {
            return false;
        }
        matches!(
            d.col_type,
            SIFT_COLT_INT2
                | SIFT_COLT_INT4
                | SIFT_COLT_INT8
                | SIFT_COLT_DATE
                | SIFT_COLT_TIMESTAMP
                | SIFT_COLT_TIMESTAMPTZ
                | SIFT_COLT_TEXT
                | SIFT_COLT_UUID
        )
    }
}
pub unsafe fn sift_rs_col_wbuf_lookup(
    src: &mut SiftColSourceC,
    p: *const SiftColPredC,
    mcxt: &HostMemCtx,
    n_out: &mut u32,
    out: &mut *mut CItemPointerData,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *n_out = 0;
        *out = ptr::null_mut();
        let (flags, index, schema, src_mcxt, dir) = (src.flags, src.storage(), src.schema, src.mcxt, src.dir);
        if (flags & SIFT_COLO_NOWBUF) == 0 {
            return Ok(());
        }
        let (nsegs, segs) = {
            let d = &*dir;
            (d.nsegs as usize, d.segs_ptr())
        };
        let mut all = Vec::<CItemPointerData>::new();
        let mut rows = 0u64;
        for seg in opt_slice(segs, nsegs) {
            if seg.kind != SIFT_SEG_WBUF_OPEN && seg.kind != SIFT_SEG_WBUF_SEALED {
                continue;
            }
            let (mut m, mut r, mut t) = (0u32, 0u64, ptr::null_mut());
            sift_rs_cwbuf_lookup(
                index.as_ptr().cast::<sift_abi::HostRel>().as_ref(),
                &*seg,
                schema,
                &*p,
                src_mcxt.cast::<sift_abi::HostMemCtx>().as_ref(),
                &mut m,
                &mut r,
                &mut t,
            )?;
            rows += r;
            if m > 0 {
                let sl = crate::guard::opt_slice(t, m as usize);
                all.extend_from_slice(sl);
            }
        }
        if (all.len() as u64) * 4 > rows {
            src.flags = flags & !SIFT_COLO_NOWBUF;
            return Ok(());
        }
        if !all.is_empty() {
            let nblocks = src.heap().blocks()?;
            all.retain(|tid| {
                let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
                blk < nblocks
            });
        }
        if !all.is_empty() {
            let dst =
                pg_alloc(mcxt.as_ptr(), all.len() * size_of::<CItemPointerData>(), 8, false)? as *mut CItemPointerData;
            sift_pg_base::guard::write_slice(dst, all.as_ref());
            *n_out = all.len() as u32;
            *out = dst;
        }
        Ok(())
    }
}
pub unsafe fn sift_col_point_lazy(src: &SiftColSourceC) -> bool {
    unsafe {
        for i in 0..(src.nseg.max(0) as usize) {
            if !(*src.seg.add(i)).ps.is_null() {
                return true;
            }
        }
        false
    }
}
pub(crate) unsafe fn sift_rs_col_point_next(
    sp: &mut SiftColSourceC,
    out_tids: *mut u64,
    max: u32,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (nseg, seg_arr, mut pstream) = (sp.nseg, sp.seg, sp.pstream);
        let mut n = 0u32;
        let mut buf = [0u64; 128];
        loop {
            if n >= max || pstream >= nseg {
                break;
            }
            let c = &mut *seg_arr.add(pstream as usize);
            if c.ps.is_null() {
                pstream += 1;
                continue;
            }
            let seg = crate::seg::segment::Segment::from_raw(c.seg);
            let nsb = seg.nsb;
            let want = (max - n).min(buf.len() as u32);
            let got = match (&mut *c.ps.cast::<crate::seg::points_stream::PointStream<'_>>())
                .next(&mut buf[..want as usize])
            {
                Ok(got) => got,
                Err(e) => {
                    (*sp).pstream = pstream;
                    return Err(e);
                }
            };
            let mut sb = u32::MAX;
            let mut mode = 0i32;
            for &key in buf.iter().take(got as usize) {
                let b = block_sb(key_block(key));
                if b != sb {
                    sb = b;
                    let u = crate::seg::core::unit_of_sb(seg, sb);
                    if u == SIFT_CUNIT_UNKNOWN {
                        sp.pstream = pstream;
                        return Err(invariant_err("sift_col: the addresses of a segment cut by key name no unit"));
                    }
                    let kept = u < nsb && bit_test(c.pkept, u);
                    if !kept {
                        mode = 0;
                    } else {
                        let dirty = match crate::seg::core::unit_dirty(seg, u) {
                            Ok(d) => d,
                            Err(e) => {
                                (*sp).pstream = pstream;
                                return Err(e);
                            }
                        };
                        if dirty {
                            mode = 2;
                            bit_set(c.ppend, u);
                        } else {
                            mode = 1;
                        }
                    }
                }
                if mode == 1 {
                    *out_tids.add(n as usize) = key;
                    n += 1;
                }
            }
            if got == 0 {
                let nw = col_nwords(nsb as usize);
                sift_pg_base::guard::copy_opt(c.ppend, c.keep, nw);
                c.ps = ptr::null_mut();
                pstream += 1;
            }
        }
        sp.pstream = pstream;
        *n_out = n;
        Ok(())
    }
}
impl ScanUnit<'_> {
    pub(crate) fn select_point_rows(&self, sel_bits: &mut [u64], sel_n: u32) -> Result<(), sift_host::SiftError> {
        let (src, cu) = (self.src(), self.cu());
        unsafe {
            let nw = sel_bits.len();
            let keep = sift_pg_base::pg::mem::alloc_typed_in::<u64>(src.arena, nw, true)?;
            let sbdir = (*cu.seg.cast::<SiftColSegmentC>()).sbdir;
            let base = (&*sbdir.add(cu.u as usize)).rank_base;
            for &row in opt_slice(cu.prow, cu.nprow as usize) {
                let r = u64::from(row).wrapping_sub(base) as u32;
                if r < sel_n && ((sel_bits[(r / 64) as usize] >> (r % 64)) & 1) != 0 {
                    bit_set(keep, r);
                }
            }
            sel_bits.copy_from_slice(opt_slice(keep, nw));
            Ok(())
        }
    }
    pub(crate) fn point_narrow(
        &mut self,
        sel_bits: &mut [u64],
        sel_n: u32,
    ) -> Result<Option<u32>, sift_host::SiftError> {
        if self.cu().prow.is_null() && self.cu().ptid.is_null() {
            return Ok(None);
        }
        if !self.cu().prow.is_null() {
            self.select_point_rows(sel_bits, sel_n)?;
        } else {
            let (src, cu) = (self.src(), self.cu());
            unsafe {
                let nw = sel_bits.len();
                let keep = sift_pg_base::pg::mem::alloc_typed_in::<u64>(src.arena, nw, true)?;
                let mut rows = vec![0u32; (cu.nptid as usize).max(1)];
                let n = sift_cunit_find_rows(
                    &cu.v,
                    cu.sb,
                    sift_pg_base::guard::opt_slice(cu.ptid, cu.nptid as usize),
                    cu.nptid,
                    &mut rows,
                );
                for &row in rows.iter().take(n as usize) {
                    if row < sel_n && ((sel_bits[(row / 64) as usize] >> (row % 64)) & 1) != 0 {
                        bit_set(keep, row);
                    }
                }
                sel_bits.copy_from_slice(opt_slice(keep, nw));
            }
        }
        let cnt: u32 = sel_bits.iter().map(|w| w.count_ones()).sum();
        self.src_mut().cnt.point_units += 1;
        self.src_mut().cnt.point_rows += u64::from(cnt);
        Ok(Some(cnt))
    }
}
pub(crate) unsafe fn sift_rs_col_point_narrow(
    unit: &SiftColUnitC,
    sel: &mut SiftColSelC,
) -> Result<(), sift_host::SiftError> {
    let mut r = unsafe { ScanUnit::from_unit(unit) };
    let bits = unsafe { sift_pg_base::guard::opt_slice_mut(sel.bits, sel.nwords as usize) };
    if let Some(cnt) = r.point_narrow(bits, sel.n)? {
        sel.count = cnt;
    }
    Ok(())
}
pub fn sift_scope_pairs_distinct(p: &mut [CSiftScopePair], n: u64) -> u64 {
    let len = n as usize;
    if len == 0 {
        return 0;
    }
    let sl = p;
    sift_host::sort::sort_unstable(sl);
    let mut k = 0usize;
    for i in 0..len {
        if k == 0 || sl[k - 1] != sl[i] {
            sl[k] = sl[i];
            k += 1;
        }
    }
    k as u64
}
pub unsafe fn sift_rs_scope_columns(
    index: &HostRel,
    key_name: *const c_char,
    kept: *mut c_int,
    all: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|eb| unsafe { scope_columns_try(index, key_name, kept, all, eb) })?;
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_scope_groups(
    heap: &HostRel,
    index: &HostRel,
    ord: c_int,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: &sift_abi::HostSnap,
    keys: *const i64,
    nkeys: u32,
    n: *mut u32,
    out: *mut *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|__err| {
            scope_groups_try(heap, index, ord, km, Some(snap), keys, nkeys, n, out, __err)
        })
    }?;
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_scope_members(
    heap: &HostRel,
    index: &HostRel,
    key_name: *const c_char,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: &sift_abi::HostSnap,
    keys: *const i64,
    nkeys: c_int,
    n: *mut u32,
    out: *mut *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|__err| {
            scope_members_try(heap, index, key_name, km, snap, keys, nkeys, n, out, __err)
        })
    }?;
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_scope_key_pairs(
    heap: &HostRel,
    index: &HostRel,
    key_name: *const c_char,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: Option<&sift_abi::HostSnap>,
    keys: *const i64,
    nkeys: c_int,
    n: &mut u32,
    out: *mut *mut CSiftScopePair,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|__err| {
            scope_key_pairs_try(heap, index, key_name, km, snap, keys, nkeys, n, out, __err)
        })
    }?;
    Ok(())
}
