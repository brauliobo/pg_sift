use crate::core::dirpart::{SiftDirPartsC, sift_dirpart_leave, sift_dirpart_open};
use crate::seg::segment::Segment;
use sift_abi::handles::SiftColSegment;
use sift_f1_store::dirchain::Chain;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice};
pub(crate) mod prelude {
    pub(crate) use crate::abi::src::SiftF1SrcC;
    pub(crate) use crate::abi::ws::SiftF1RelC;
    pub(crate) use crate::consts::SIFT_BLCKSZ;
    pub(crate) use crate::core::batch::sift_cbatch_create;
    pub(crate) use crate::core::ctest::{SiftCTestC, sift_ctest_make};
    pub(crate) use crate::core::dirpart::sift_rs_dirpart_arrange;
    pub(crate) use crate::core::misc_state::{
        sift_rs_f1_key_range_build, sift_rs_f1_maint_tick_due, sift_rs_f1_track_made_before,
        sift_rs_f1_track_made_push, sift_rs_f1_wbuf_xst_cached, sift_rs_f1_wbuf_xst_store,
    };
    pub(crate) use crate::core::order_bound::{BoundKeyC, OrderCtxC, sift_colk_batch_bound, sift_colk_bound_order};
    pub(crate) use crate::core::store_card::sift_rs_f1_card_view;
    pub(crate) use crate::core::tbl_cost::{
        sift_rs_f1_tbl_add_col_price, sift_rs_f1_tbl_bitmap_price, sift_rs_f1_tbl_index_price,
        sift_rs_f1_tbl_seq_cost_add, sift_rs_f1_tbl_window_distinct,
    };
    pub(crate) use crate::core::xstamp::{SiftXStampC, sift_xstamp_pack, sift_xstamp_union};
    pub(crate) use crate::host::sift_log_maint;
    pub(crate) use crate::host::{sift_col_marks_take, sift_reads_pending};

    pub(crate) use crate::pagg::reader_preagg::sift_src_preagg_spec;
    pub(crate) use crate::store::dirchain::{read_directory_chain, sift_dirchain_leaf_cap};

    pub(crate) use crate::store::host::{
        GetCurrentCommandId, GetCurrentTimestamp, MemoryContextDelete, MemoryContextReset, PG_ELEVEL_ERROR,
        PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED, RecoveryInProgress, STORE_ACCESS_SHARE_LOCK, rel_info, rel_name_string,
        relid_is_sift_table_op, sift_stat_add, sift_wt_abort, try_raise_ereport,
    };
    pub(crate) use crate::store::ops::CSiftDirSnapshot;
    pub(crate) use crate::store::ops::sift_dir_copy;
    pub(crate) use crate::store::ops::sift_dir_free;
    pub(crate) use crate::store::types::{CSiftDirPart, CSiftSegEntry};
    pub(crate) use crate::tomb::entry::sift_xid_state;
    pub(crate) use core::ffi::c_int;
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;

    pub(crate) use sift_abi::col::SIFT_COLS_STR;
    pub(crate) use sift_f1_store::dir_substrate::wire::{SIFT_FORMAT_MAJOR, SiftSegKind};
    pub(crate) use sift_pg_base::pg::frame::pg_rs_call;
    pub(crate) use sift_pg_core::sys::root::range::{SiftBound, sift_bound_cmp};
}
use self::prelude::*;
use crate::store::host::{InspectLimits, InspectRuntime, StoreCatalog};
pub(crate) use sift_f1_store::store_eng_records::{
    CSiftCZone, F1_SLICE_POINTS, SIFT_STAT_ROWS_DIRTY, SIFT_XID_ABORTED, SIFT_XID_COMMITTED, SIFT_XID_OPEN,
    STORE_MAINTENANCE_REQUESTS,
};
use sift_pg_base::pg_leaf;
pub(crate) const SIFT_XSTAMP_OPEN_MAX: usize = 64;
pub(crate) use crate::abi::consts::SIFT_WRITE_SHARED;
pub(crate) use crate::bm25::consts::SIFT_SEG_DIRTY;
pub(crate) use crate::consts::{COL_TEST_IS_NULL, COL_TEST_RANGE, COL_TEST_SET};
pub(crate) use crate::consts::{
    SIFT_COLZ_INLINE, SIFT_COLZ_NAN, SIFT_COLZ_OVERFLOW, SIFT_SEG_XPENDING, SIFT_SEG_XSTAMP, XST_ABORTED,
    XST_COMMITTED, XST_NONE, XST_OPEN,
};
pub(crate) use sift_abi::format::SIFT_BOUND_COMPS;
/// C-ABI `SiftXWait` (264 bytes, `src/col/f1/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftXWait {
    pub top: u32,
    pub n: c_int,
    pub xid: [u32; SIFT_XSTAMP_OPEN_MAX],
}
const _: () = assert!(size_of::<CSiftXWait>() == 264);
const _: () = assert!(size_of::<CSiftCZone>() == 80);
pub(crate) use crate::common::xid_is_normal;
pub use crate::dml::leaf::CSiftTblSeg;
#[inline]
pub(crate) fn xid_retreat(x: &mut u32) {
    *x = x.wrapping_sub(1);
    while *x < 3 {
        *x = x.wrapping_sub(1);
    }
}
#[inline]
pub(crate) fn seg_xstamp_from_fields(flags: u16, reserved: u32, pad: u32, sum_dl: u64) -> SiftXStampC {
    if (flags & SIFT_SEG_XSTAMP) != 0 {
        SiftXStampC { next: reserved, base: 0, open: 0 }
    } else if (flags & SIFT_SEG_XPENDING) != 0 {
        SiftXStampC { next: reserved, base: pad, open: sum_dl }
    } else {
        SiftXStampC { next: 0, base: 0, open: 0 }
    }
}
#[inline]
pub(crate) fn seg_xstamp_of(e: &CSiftSegEntry) -> SiftXStampC {
    seg_xstamp_from_fields(e.flags, e.reserved, e.pad, e.sum_dl)
}
/* ---- 1. XStamp (`col/f1/ffi.h`) ---- */
pub fn sift_xstamp_make(w: &mut CSiftXWait) -> SiftXStampC {
    unsafe {
        let mut kept = 0usize;
        for i in 0..w.n.max(0) as usize {
            let x = w.xid[i];
            match sift_xid_state(x) {
                SIFT_XID_COMMITTED => {}
                SIFT_XID_OPEN => {
                    w.xid[kept] = x;
                    kept += 1;
                }
                _ => return sift_xstamp_pack(0, ptr::null(), 0),
            }
        }
        w.n = kept as c_int;
        sift_xstamp_pack(w.top, w.xid.as_ptr(), kept as c_int)
    }
}
pub fn sift_xstamp_settle(s: &mut SiftXStampC) -> bool {
    if !xid_is_normal(s.next) {
        return false;
    }
    let mut x = s.base;
    for i in 0..SIFT_XSTAMP_OPEN_MAX {
        if (s.open >> i) == 0 {
            break;
        }
        if ((s.open >> i) & 1) != 0 {
            match unsafe { sift_xid_state(x) } {
                SIFT_XID_COMMITTED => s.open &= !(1u64 << i),
                SIFT_XID_OPEN => {}
                _ => {
                    s.next = 0;
                    return false;
                }
            }
        }
        xid_retreat(&mut x);
    }
    true
}
pub fn sift_xstamp_inputs(in_segs: &[CSiftSegEntry]) -> SiftXStampC {
    let mut all = SiftXStampC { next: 0, base: 0, open: 0 };
    for (i, ent) in in_segs.iter().enumerate() {
        let mut s = seg_xstamp_of(ent);
        if !(sift_xstamp_settle(&mut s)) || (i > 0 && !(unsafe { sift_xstamp_union(&mut all, &s) })) {
            return SiftXStampC { next: 0, base: 0, open: 0 };
        }
        if i == 0 {
            all = s;
        }
    }
    all
}
/* ---- 2. Dirpart arrange & parts read (`core/f1/dirpart.h`) ---- */
pub(crate) struct EditParts(pub(super) SiftDirPartsC);
impl EditParts {
    pub(super) fn open(old: Option<&Chain>) -> Self {
        let mut parts = Self(SiftDirPartsC::default());
        if let Some(chain) = old {
            // SAFETY: the host copies the partition keys from the full chain during this call.
            unsafe {
                sift_dirpart_open(&mut parts.0, &chain.leaves, opt_slice(chain.segs.as_ptr().cast(), chain.segs.len()))
            };
        }
        parts
    }
    pub(super) fn arrange(
        &self,
        index: &sift_abi::HostRel,
        segs: &mut [CSiftSegEntry],
    ) -> Result<Option<PgSlice<'_, CSiftDirPart>>, SiftError> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let cap = sift_dirchain_leaf_cap();
        let parts =
            unsafe { sift_rs_dirpart_arrange(&self.0, opt_slice_mut(segs.as_mut_ptr().cast(), segs.len()), cap) };
        let parts = match parts {
            Ok(parts) => parts,
            Err(ng) => {
                let rname = rel_name_string(index);
                let msg = format!(
                    "sift index \"{rname}\" has a partition of {} entries, a leaf of its directory holds {cap}",
                    ng
                );
                try_raise_ereport(
                    PG_ELEVEL_ERROR,
                    PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                    &msg,
                    None,
                    Some("Merge the segments of the partition first (sift.merge())."),
                )?;
                return Ok(None);
            }
        };
        unsafe { McxtRef::from_raw(ptr::null_mut()).copy_slice(&parts).map(Some) }
    }
}
impl Drop for EditParts {
    fn drop(&mut self) {
        // SAFETY: this edit owns the table initialized by open and extended by the host callback.
        unsafe { sift_dirpart_leave(&mut self.0) };
    }
}
pub unsafe extern "C" fn sift_dir_parts_read(
    index: *mut sift_abi::HostRel,
    snap: *const CSiftDirSnapshot,
    segs: *mut *mut CSiftSegEntry,
    parts: *mut *mut CSiftDirPart,
) -> c_int {
    unsafe {
        *parts = ptr::null_mut();
        let s = &*snap;
        if s.nchain == 0 {
            *segs = s.segs_ptr().cast_mut();
            return 0;
        }
        sift_pg_base::pg::frame::pg_result_out(index, 0, |n| {
            let read = read_directory_chain(&*index, *s.chain, u64::from(s.version), None)?;
            let memory = McxtRef::from_raw(ptr::null_mut());
            *segs = memory.alloc_slice(&read.segs)?.as_mut_ptr();
            let entries = crate::dml::store_ks::sift_rs_f1_dirchain_parts(&read.leaves);
            *parts = memory.alloc_slice(&entries)?.as_mut_ptr();
            *n = entries.len() as c_int;
            Ok(())
        })
    }
}
/* ---- 3. Key-cut order bounds & unit aim (`col/f1/order/bound.h`) ---- */
fn segment(seg: &SiftColSegment) -> crate::seg::segment::Segment<'_> {
    unsafe { crate::seg::segment::Segment::from_ref(&*ptr::from_ref(seg).cast()) }
}
fn cseg_zone_rs(seg: Segment<'_>, col: i32, u: u32) -> Result<CSiftCZone, sift_host::SiftError> {
    let mut z = CSiftCZone::default();
    let mut a = pg_leaf!(StoreCatalog; n0: 3, p0: ptr::from_ref(seg.record()).cast_mut(), p1: ptr::from_mut(&mut z), i0: i64::from(col), n1: u);
    unsafe { a.try_call()? };
    Ok(z)
}
pub unsafe extern "C" fn sift_colk_segment_bound(seg: *mut SiftColSegment, last: bool, out: *mut SiftBound) -> bool {
    let reader = segment(unsafe { &*seg });
    let (schema, nsb, ncut) = (reader.schema(), reader.nsb, reader.ncut);
    let cut = &reader.cut[..ncut as usize];
    unsafe {
        pg_global::result_out(false, |found| {
            let cx =
                pg_leaf!(StoreCatalog; n0: 1, p0: sift_pg_base::pg::mcxt_current(), p1: c"sift_col segment bound".as_ptr().cast_mut())
                    .try_run()?
                    .p2;
            let ctx = OrderCtxC { schema, leaf: cut.as_ptr(), nleaf: ncut };
            let mut want = vec![false; reader.columns().len()];
            for &c in cut {
                want[c as usize] = true;
            }
            let b = sift_cbatch_create(cx.cast(), ptr::from_ref(schema).cast());
            let mut res = Ok(());
            for i in 0..nsb {
                if *found || ncut <= 0 {
                    break;
                }
                let u = if last { nsb - 1 - i } else { i };
                if let Err(e) =
                    pg_leaf!(StoreCatalog; n0: 2, p0: seg, p1: want.as_ptr().cast_mut(), p2: b, n1: u).try_call()
                {
                    res = Err(e);
                    break;
                }
                *found = sift_colk_batch_bound(
                    &ctx,
                    b.as_ref(),
                    last,
                    out.cast::<crate::core::order_bound::SiftBoundC>().as_mut(),
                );
            }
            MemoryContextDelete(cx.cast());
            res
        })
    }
}
pub(crate) fn rows_within(seg: Segment<'_>, lo: &SiftBound, hi: Option<&SiftBound>) -> Result<(bool, bool), SiftError> {
    use crate::maint::maintenance_hooks::segment_bound;
    let Some(first) = segment_bound(seg, false)? else { return Ok((true, true)) };
    let Some(last) = segment_bound(seg, true)? else { return Ok((true, true)) };
    let below = hi.is_none_or(|upper| {
        let cmp = unsafe { sift_bound_cmp(&last, upper) };
        if seg.ncut <= SIFT_BOUND_COMPS as c_int { cmp < 0 } else { cmp <= 0 }
    });
    Ok((unsafe { sift_bound_cmp(&first, lo) } >= 0, below))
}
pub(crate) fn sift_colk_first_unit(leaf: i32, seg: Segment<'_>, lo: &BoundKeyC) -> Result<u32, SiftError> {
    let unit = sift_host::sort::try_partition_point_u64(0, u64::from(seg.nsb), |mid| {
        let z = cseg_zone_rs(seg, leaf, mid as u32)?;
        Ok(z.nnull == 0 && (lo.nul[0] || z.max < lo.k[0]))
    })?;
    Ok(unit as u32)
}
pub(crate) fn sift_colk_slice_bounds<'s>(
    ctx_leaves: &[i32],
    segs: impl Iterator<Item = crate::seg::segment::Segment<'s>> + Clone,
    bk_sl: &mut sift_pg_base::pg::PgVec<'_, BoundKeyC>,
) -> Result<(), SiftError> {
    unsafe {
        let units = segs.clone().map(|s| s.units().len()).sum::<usize>();
        bk_sl.reserve(units * F1_SLICE_POINTS)?;
        for handle in segs {
            let seg = ptr::from_ref(handle.record()).cast::<SiftColSegment>().cast_mut();
            let (schema, nsb) = (handle.schema(), handle.nsb);
            for u in 0..nsb {
                let mut ra = pg_leaf!(InspectRuntime; n0: 16, p0: seg, n2: u);
                ra.read();
                let rows = ra.n1;
                let base =
                    BoundKeyC { k: [i64::MIN; 3], rows: (rows / F1_SLICE_POINTS as u32).max(1), ..Default::default() };
                let mut b = base;
                let mut hi = [0i64; 2];
                for (t, &col_idx) in ctx_leaves.iter().take(2).enumerate() {
                    let z = cseg_zone_rs(handle, col_idx, u)?;
                    b.nul[t] = z.nnull >= z.nvals;
                    if !b.nul[t] {
                        let mut ka = pg_leaf!(InspectRuntime; n0: 17, p0: ptr::from_ref(schema).cast_mut(), n1: col_idx as u32, i1: z.min);
                        ka.read();
                        b.k[t] = ka.i0;
                        ka.i1 = z.max;
                        ka.read();
                        hi[t] = ka.i0;
                    } else {
                        b.k[t] = 0;
                        hi[t] = 0;
                    }
                }
                let (lo1, nul1) = (b.k[1], b.nul[1]);
                b.k[1] = i64::MIN;
                b.nul[1] = false;
                if b.nul[0] {
                    b.rows = rows;
                    bk_sl.push(b)?;
                    continue;
                }
                let b_k0 = b.k[0];
                bk_sl.push(b)?;
                for q in 1..F1_SLICE_POINTS {
                    let t = usize::from(ctx_leaves.len() > 1 && !nul1 && b_k0 == hi[0]);
                    let from = if t == 1 { lo1 } else { b_k0 };
                    let mut p = base;
                    p.k[0] = b_k0;
                    p.k[t] =
                        from + (((i128::from(hi[t]) - i128::from(from)) * q as i128) / F1_SLICE_POINTS as i128) as i64;
                    bk_sl.push(p)?;
                }
            }
        }
        if bk_sl.len() > 1 {
            sift_host::sort::sort_by(bk_sl, &mut |a, b| sift_colk_bound_order(a, b).cmp(&0));
        }
        Ok(())
    }
}
pub(crate) fn sift_colk_unit_head(ctx_leaves: &[i32], seg: Segment<'_>, u: u32) -> Result<BoundKeyC, SiftError> {
    let schema = seg.schema();
    let mut bk = BoundKeyC { k: [i64::MIN; 3], ..Default::default() };
    unsafe {
        for (t, &col_idx) in ctx_leaves.iter().take(2).enumerate() {
            let z = cseg_zone_rs(seg, col_idx, u)?;
            let mut ka =
                pg_leaf!(InspectRuntime; n0: 17, p0: ptr::from_ref(schema).cast_mut(), n1: col_idx as u32, i1: z.min);
            ka.read();
            let bounded = ka.n2 as u8 != SIFT_COLS_STR
                && (z.flags & (SIFT_COLZ_OVERFLOW | SIFT_COLZ_INLINE | SIFT_COLZ_NAN)) == 0;
            if !bounded {
                break;
            }
            let is_nul = z.nnull >= z.nvals;
            bk.nul[t] = is_nul;
            bk.k[t] = if is_nul { 0 } else { ka.i0 };
        }
    }
    Ok(bk)
}
pub fn sift_colk_aim_rows(index: &sift_abi::HostRel) -> u32 {
    unsafe {
        let mut qa = InspectLimits::default();
        qa.read();
        let (mut n, max_unit, sb_pages) = (qa.i2 as u32, qa.i3 as f64, qa.n2 as f64);
        if n == 0 {
            let rel = index.as_ptr();
            let indrelid = rel_info(index).indrelid;
            pg_rs_call(rel, |eb| {
                let mut sa = pg_leaf!(StoreCatalog; n0: 0, n1: indrelid);
                let st = sa.call(eb);
                if st.is_ok() && sa.b0 {
                    let relpages = sa.i0 as i32;
                    let reltuples = f32::from_bits(sa.i1 as u32);
                    if relpages > 0 && reltuples > 0.0 {
                        n = max_unit.min(sb_pages * f64::from(reltuples) / f64::from(relpages)) as u32;
                    }
                }
                st
            });
        }
        n
    }
}
pub fn sift_colk_heap_sbs(index: &sift_abi::HostRel) -> u64 {
    unsafe {
        let mut qa = InspectLimits::default();
        qa.read();
        let sb_pages = u64::from(qa.n2).max(1);
        let rel = index.as_ptr();
        let indrelid = rel_info(index).indrelid;
        let mut sbs = 0u64;
        pg_rs_call(rel, |eb| {
            let mut sa = pg_leaf!(StoreCatalog; n0: 0, n1: indrelid);
            let st = sa.call(eb);
            if st.is_ok() && sa.b0 {
                sbs = (sa.i0 as i32).max(0) as u64 / sb_pages;
            }
            st
        });
        sbs
    }
}
pub(crate) fn sift_colk_run_rows(index: &sift_abi::HostRel, rows: u64, batches: usize) -> u32 {
    let aim = sift_colk_aim_rows(index);
    if aim > 0 || batches == 0 {
        return aim;
    }
    let mut limits = InspectLimits::default();
    unsafe { limits.read() };
    (rows / batches as u64).min(limits.i3 as u64) as u32
}
/* ---- 4. Scope paid, col unit net, F1 rel open/close, table vblock/net (`f1_pg.c` section 6) ---- */
pub unsafe extern "C" fn sift_scope_paid(_index: *mut sift_abi::HostRel, meta: *const u8, ord: c_int) -> u64 {
    unsafe { ptr::read_unaligned(meta.add(592 + ord as usize * 8).cast::<u64>()) }
}
pub unsafe extern "C" fn sift_f1_tbl_owns(relid: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |owns| {
            if !relid_is_sift_table_op(relid)? {
                return Ok(());
            }
            let heap = OpenRel::<TableRel>::open(relid, LockMode::ACCESS_SHARE)?.locked_to_commit();
            *owns = pg_leaf!(StoreCatalog; n0: 22, p0: heap.as_ptr()).try_run()?.n1 == u32::from(SIFT_FORMAT_MAJOR);
            Ok(())
        })
    }
}
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel, TableRel};
pub(crate) struct ReaderRelations {
    pub(crate) heap: OpenRel<TableRel>,
    index: Option<OpenRel<IndexRel>>,
}
impl ReaderRelations {
    pub(crate) fn open(oid: u32, table: bool) -> Result<Self, SiftError> {
        let index =
            if table { None } else { Some(OpenRel::<IndexRel>::open(oid, LockMode::ACCESS_SHARE)?.locked_to_commit()) };
        let heap_oid = index.as_ref().map_or(oid, |i| rel_info(i).indrelid);
        let heap = OpenRel::<TableRel>::open(heap_oid, LockMode::ACCESS_SHARE)?.locked_to_commit();
        Ok(Self { heap, index })
    }
    pub(crate) fn relation(&self) -> &sift_abi::HostRel {
        match &self.index {
            Some(index) => index,
            None => &self.heap,
        }
    }
    pub(crate) fn into_raw(self) -> SiftF1RelC {
        let heap = self.heap.into_raw();
        SiftF1RelC { rel: self.index.map_or(heap, OpenRel::into_raw), heap }
    }
}
pub unsafe extern "C" fn sift_f1_rel_open(relid: u32, is_table: bool) -> SiftF1RelC {
    unsafe {
        pg_global::result_out(SiftF1RelC { rel: ptr::null_mut(), heap: ptr::null_mut() }, |r| {
            *r = ReaderRelations::open(relid, is_table)?.into_raw();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f1_rel_close(r: *const SiftF1RelC) {
    unsafe {
        let pair = *r;
        if pair.heap != pair.rel {
            drop(OpenRel::from_open(pair.heap));
        }
        drop(OpenRel::from_open(pair.rel));
    }
}
