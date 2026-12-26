//! Format 1 xstamp, dirpart, key-cut order bounds, table/col net refresh,
//! source vet/bridge, and misc engine wrappers, replacing `f1_pg.c` and
//! `f1_pg_eng.c`.

pub(crate) mod prelude {
    #![allow(unused_imports)]
    pub(crate) use core::ffi::{c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;

    pub(crate) use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
    pub(crate) use sift_abi::col::SIFT_COLS_STR;
    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::dir_substrate::wire::{SIFT_FORMAT_MAJOR, SiftSegKind};

    pub(crate) use crate::c_host::sift_host_alloc;
    pub(crate) use crate::f1::abi::src::SiftF1SrcC;
    pub(crate) use crate::f1::abi::ws::{SiftAggBatchC, SiftColUnitC, SiftF1RelC};
    pub(crate) use crate::f1::consts::SIFT_BLCKSZ;
    pub(crate) use crate::f1::core::batch::sift_cbatch_create;
    pub(crate) use crate::f1::core::ctest::{SiftCTestC, sift_ctest_make};
    pub(crate) use crate::f1::core::dirpart::sift_rs_dirpart_arrange;
    pub(crate) use crate::f1::core::misc_state::{
        sift_rs_f1_key_range_build, sift_rs_f1_maint_tick_due, sift_rs_f1_track_made_before,
        sift_rs_f1_track_made_push, sift_rs_f1_wbuf_xst_cached, sift_rs_f1_wbuf_xst_store,
    };
    pub(crate) use crate::f1::core::order_bound::{
        BoundKeyC, OrderCtxC, sift_colk_batch_bound, sift_colk_bound_order,
    };
    pub(crate) use crate::f1::core::store_card::sift_rs_f1_card_view;
    pub(crate) use crate::f1::core::tbl_cost::{
        sift_rs_f1_tbl_add_col_price, sift_rs_f1_tbl_bitmap_price, sift_rs_f1_tbl_index_price,
        sift_rs_f1_tbl_seq_cost_add, sift_rs_f1_tbl_window_distinct,
    };
    pub(crate) use crate::f1::core::xstamp::{SiftXStampC, sift_xstamp_pack, sift_xstamp_union};
    pub(crate) use crate::f1::lane::ops::lane_read_locked_rs;
    pub(crate) use crate::f1::pagg::reader_preagg::sift_src_preagg_spec;
    pub(crate) use crate::f1::store::dirchain::{sift_dirchain_leaf_cap, sift_rs_f1_dirchain_read};
    pub(crate) use crate::f1::store::host::{
        GetCurrentCommandId, GetCurrentTimestamp, MemoryContextDelete, MemoryContextReset,
        PG_ACCESS_SHARE_LOCK, PG_BUF_EXCL, PG_BUF_SHARE, PG_ELEVEL_ERROR,
        PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED, PG_NO_LOCK, RecoveryInProgress, SIFT_PT_WBUFDATA,
        SiftF1PgArgs, UnlockReleaseBuffer, check_page_rs, current_mcxt, pg_op, pg_query,
        raise_ereport, rel_info, rel_name_string, relid_is_sift_table_op, sift_cseg_close,
        sift_stat_add, sift_wt_abort, switch_mcxt,
    };
    pub(crate) use crate::f1::store::space_ops_ext::{insp_cb_dispatch, space_step_cb_dispatch};
    pub(crate) use crate::f1::store::store_entry::sift_dirchain_parts;
    pub(crate) use crate::f1::store::store_ops::{CSiftDirSnapshot, sift_dir_copy, sift_dir_free};
    pub(crate) use crate::f1::store::types::CSiftDirChain;
    pub(crate) use crate::f1::store::types::CSiftDirPart;
    pub(crate) use crate::f1::store::types::CSiftSegEntry;
    pub(crate) use crate::f1::tomb::entry::sift_xid_state;
    pub(crate) use crate::flip7_core_root::range::{SiftBound, sift_bound_cmp};
    pub(crate) use crate::flip7_core_root::tidbridge_probe::sift_tidbridge_probe_vec;
    pub(crate) use crate::r3_core_ffi::ops_inspect::sift_log_maint;
    pub(crate) use crate::r3_core_ffi::pg_rs_call;
    pub(crate) use crate::r3_core_ffi::reads::{sift_col_marks_take, sift_reads_pending};
}
#[allow(unused_imports)]
use self::prelude::*;

#[allow(unused_imports)]
pub(crate) use crate::f1::store::eng_tbl::pred_keys_cb;
#[allow(unused_imports)]
pub(crate) use crate::f1::store::eng_tbl::{
    sift_col_key_range, sift_col_key_range_by, sift_col_maint_tick, sift_col_track_made,
    sift_col_track_made_before, sift_f1_card_leaf, sift_f1_card_view, sift_f1_idx_key_leaf,
    sift_f1_idx_preagg, sift_f1_src_bridge_begin, sift_f1_src_bridge_narrow,
    sift_f1_src_bridge_unit, sift_f1_src_vet, sift_rs_f1_pg_cb, sift_rs_f1_tbl_cost_cb,
    sift_tbl_load_vblock_in, sift_tbl_lock_page, sift_tbl_net_refresh, sift_tbl_seg_load,
    tbl_seg_load_rs, wbuf_xst_of,
};

pub(crate) const F1_SLICE_POINTS: usize = 8;
pub(crate) const SIFT_XSTAMP_OPEN_MAX: usize = 64;
pub(crate) const SIFT_XID_COMMITTED: u32 = 1;
pub(crate) const SIFT_XID_OPEN: u32 = 2;
pub(crate) const SIFT_XID_ABORTED: u32 = 3;
pub(crate) use crate::bm25::consts::SIFT_SEG_DIRTY;
pub(crate) use crate::f1::consts::SIFT_COLZ_INLINE;
pub(crate) use crate::f1::consts::SIFT_COLZ_NAN;
pub(crate) use crate::f1::consts::SIFT_COLZ_OVERFLOW;
pub(crate) use crate::f1::consts::SIFT_SEG_XPENDING;
pub(crate) use crate::f1::consts::SIFT_SEG_XSTAMP;
pub(crate) use crate::f1::consts::XST_ABORTED;
pub(crate) use crate::f1::consts::XST_COMMITTED;
pub(crate) use crate::f1::consts::XST_NONE;
pub(crate) use crate::f1::consts::XST_OPEN;
pub(crate) use sift_abi::format::SIFT_BOUND_COMPS;
pub(crate) const SIFT_STAT_ROWS_DIRTY: u32 = 6;
pub(crate) const SIFT_STAT_MAINT_ASKS: u32 = 7;
pub(crate) use crate::f1::consts::SIFT_CT_ISNULL;
pub(crate) use crate::f1::consts::SIFT_CT_RANGE;
pub(crate) use crate::f1::consts::SIFT_CT_SET;
pub(crate) const SIFT_WRITE_SHARED: u32 = 1;

/// C-ABI `SiftXWait` (264 bytes, `src/col/f1/xstamp.h`).
#[repr(C)]
pub struct CSiftXWait {
    pub top: u32,
    pub n: c_int,
    pub xid: [u32; SIFT_XSTAMP_OPEN_MAX],
}
pub(crate) const _: () = assert!(size_of::<CSiftXWait>() == 264);

/// C-ABI `SiftCZone` (80 bytes, `src/col/f1/enc/enc.h`).
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CSiftCZone {
    pub(crate) min: i64,
    pub(crate) max: i64,
    pub(crate) sum_i: i64,
    pub(crate) sum_f: f64,
    pub(crate) nnull: u32,
    pub(crate) nvals: u32,
    pub(crate) flags: u32,
    pub(crate) pad: u32,
    pub(crate) set: [u64; 4],
}
pub(crate) const _: () = assert!(size_of::<CSiftCZone>() == 80);

/// C-ABI `SiftTblSeg` (4128 bytes, `src/table/f1/table.h`).
#[repr(C)]
pub struct CSiftTblSeg {
    pub generation: u64,
    pub hdr: u32,
    pub _p0: u32,
    pub vbase: u32,
    pub _p1: u32,
    pub vcap: u32,
    pub npages: u32,
    pub page: [u32; 1024],
}
pub(crate) const _: () = assert!(size_of::<CSiftTblSeg>() == 4128);

impl Default for CSiftTblSeg {
    fn default() -> Self {
        Self {
            generation: 0,
            hdr: INVALID_BLOCK_NUMBER,
            _p0: 0,
            vbase: 0,
            _p1: 0,
            vcap: 0,
            npages: 0,
            page: [0; 1024],
        }
    }
}

#[repr(C)]
pub(crate) struct PredKeys {
    pub(crate) index: *mut c_void,
    pub(crate) preds: *const u8,
    pub(crate) npreds: c_int,
}

#[inline]
pub(crate) fn xid_is_normal(x: u32) -> bool {
    x >= 3
}

#[inline]
pub(crate) fn xid_retreat(x: &mut u32) {
    *x = x.wrapping_sub(1);
    while *x < 3 {
        *x = x.wrapping_sub(1);
    }
}

#[inline]
pub(crate) fn seg_xstamp_from_fields(
    flags: u16,
    reserved: u32,
    pad: u32,
    sum_dl: u64,
) -> SiftXStampC {
    if (flags & SIFT_SEG_XSTAMP) != 0 {
        SiftXStampC {
            next: reserved,
            base: 0,
            open: 0,
        }
    } else if (flags & SIFT_SEG_XPENDING) != 0 {
        SiftXStampC {
            next: reserved,
            base: pad,
            open: sum_dl,
        }
    } else {
        SiftXStampC {
            next: 0,
            base: 0,
            open: 0,
        }
    }
}

#[inline]
pub(crate) fn seg_xstamp_of(e: &CSiftSegEntry) -> SiftXStampC {
    seg_xstamp_from_fields(e.flags, e.reserved, e.pad, e.sum_dl)
}

/* ---- 1. XStamp (`col/f1/xstamp.h`) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xstamp_make(w_ptr: *mut CSiftXWait) -> SiftXStampC {
    let w = unsafe { &mut *w_ptr };
    let mut kept = 0usize;
    for i in 0..w.n.max(0) as usize {
        let x = w.xid[i];
        match unsafe { sift_xid_state(x) } {
            SIFT_XID_COMMITTED => {}
            SIFT_XID_OPEN => {
                w.xid[kept] = x;
                kept += 1;
            }
            _ => return unsafe { sift_xstamp_pack(0, ptr::null(), 0) },
        }
    }
    w.n = kept as c_int;
    unsafe { sift_xstamp_pack(w.top, w.xid.as_ptr(), kept as c_int) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xstamp_settle(s_ptr: *mut SiftXStampC) -> bool {
    let s = unsafe { &mut *s_ptr };
    if !xid_is_normal(s.next) {
        return false;
    }
    let mut x = s.base;
    let mut i = 0usize;
    while i < SIFT_XSTAMP_OPEN_MAX && (s.open >> i) != 0 {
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
        i += 1;
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xstamp_inputs(
    in_segs: *const CSiftSegEntry,
    n: c_int,
) -> SiftXStampC {
    let mut all = SiftXStampC {
        next: 0,
        base: 0,
        open: 0,
    };
    for i in 0..n.max(0) as usize {
        let mut s = seg_xstamp_of(unsafe { &*in_segs.add(i) });
        if !unsafe { sift_xstamp_settle(&mut s) }
            || (i > 0 && !unsafe { sift_xstamp_union(&mut all, &s) })
        {
            return SiftXStampC {
                next: 0,
                base: 0,
                open: 0,
            };
        }
        if i == 0 {
            all = s;
        }
    }
    all
}

/* ---- 2. Dirpart arrange & parts read (`core/f1/dirpart.h`) ---- */

pub(crate) unsafe fn dirpart_arrange_rs(
    index: *mut c_void,
    e: *const c_void,
    segs: *mut CSiftSegEntry,
    n: c_int,
    parts: *mut *mut CSiftDirPart,
    ng_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cap = sift_dirchain_leaf_cap();
    let ng = unsafe { sift_rs_dirpart_arrange(e.cast(), segs.cast(), n, cap, parts.cast()) };
    if ng < 0 {
        let rname = rel_name_string(index);
        let msg = format!(
            "sift index \"{rname}\" has a partition of {} entries, a leaf of its directory holds {cap}",
            -ng
        );
        return raise_ereport(
            PG_ELEVEL_ERROR,
            PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED,
            &msg,
            None,
            Some("Merge the segments of the partition first (sift.merge())."),
            err,
        );
    }
    *ng_out = ng;
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dirpart_arrange(
    index: *mut c_void,
    e: *const c_void,
    segs: *mut CSiftSegEntry,
    n: c_int,
    parts: *mut *mut CSiftDirPart,
) -> c_int {
    let mut ng = 0;
    unsafe {
        pg_rs_call(index, |eb| {
            dirpart_arrange_rs(index, e, segs, n, parts, &mut ng, eb)
        })
    };
    ng
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_parts_read(
    index: *mut c_void,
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
        let mut chain: CSiftDirChain = core::mem::zeroed();
        let mut n = 0;
        pg_rs_call(index, |eb| {
            sift_rs_f1_dirchain_read(
                index,
                *s.chain,
                u64::from(s.version),
                0,
                ptr::null(),
                segs,
                &mut chain,
                &mut n,
                eb,
            )
        });
        sift_dirchain_parts(&chain, parts)
    }
}

/* ---- 3. Key-cut order bounds & unit aim (`col/f1/order/bound.h`) ---- */

pub(crate) fn cseg_meta_query(seg: *mut c_void) -> (*mut c_void, *mut c_int, u32, i32, usize) {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 15;
    a.p[0] = seg;
    pg_query(7, &mut a);
    (
        a.p[1],
        a.p[2].cast(),
        a.n[1],
        a.n[2] as i32,
        a.n[3] as usize,
    )
}

pub(crate) fn cseg_zone_rs(
    seg: *mut c_void,
    col: i32,
    u: u32,
    z: &mut CSiftCZone,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 3;
    a.p[0] = seg;
    a.p[1] = ptr::from_mut(z).cast();
    a.i[0] = i64::from(col);
    a.n[1] = u;
    pg_op(18, &mut a, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colk_segment_bound(
    seg: *mut c_void,
    last: bool,
    out: *mut SiftBound,
) -> bool {
    let (schema, cut, nsb, ncut, ncols) = cseg_meta_query(seg);
    let mut found = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut ca = SiftF1PgArgs::default();
            ca.n[0] = 1;
            ca.p[0] = current_mcxt();
            ca.p[1] = c"sift_col segment bound".as_ptr().cast_mut().cast();
            crate::r3_core_ffi::st_try!(pg_op(18, &mut ca, eb));
            let cx = ca.p[2];
            let mut ctx = OrderCtxC {
                schema: schema.cast(),
                leaf: cut,
                nleaf: ncut,
            };
            let mut want = vec![false; ncols];
            for t in 0..ncut.max(0) as usize {
                want[*cut.add(t) as usize] = true;
            }
            let b = sift_cbatch_create(cx.cast(), schema.cast());
            for i in 0..nsb {
                if found || ncut <= 0 {
                    break;
                }
                let u = if last { nsb - 1 - i } else { i };
                let mut da = SiftF1PgArgs::default();
                da.n[0] = 2;
                da.p[0] = seg;
                da.p[1] = want.as_ptr().cast_mut().cast();
                da.p[2] = b.cast();
                da.n[1] = u;
                let st = pg_op(18, &mut da, eb);
                if !st.is_ok() {
                    MemoryContextDelete(cx);
                    return st;
                }
                found = sift_colk_batch_bound(&mut ctx, b.cast(), last, out.cast());
            }
            MemoryContextDelete(cx);
            SiftStatus::Ok
        });
    }
    found
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colk_rows_within(
    seg: *mut c_void,
    lo: *const SiftBound,
    hi: *const SiftBound,
) -> bool {
    let (_, _, _, ncut, _) = cseg_meta_query(seg);
    let mut first: SiftBound = unsafe { core::mem::zeroed() };
    let mut last: SiftBound = unsafe { core::mem::zeroed() };
    if !unsafe { sift_colk_segment_bound(seg, false, &mut first) }
        || !unsafe { sift_colk_segment_bound(seg, true, &mut last) }
    {
        return true;
    }
    let c = if hi.is_null() {
        -1
    } else {
        unsafe { sift_bound_cmp(&last, hi) }
    };
    (lo.is_null() || unsafe { sift_bound_cmp(&first, lo) } >= 0)
        && if ncut <= SIFT_BOUND_COMPS as c_int {
            c < 0
        } else {
            c <= 0
        }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colk_first_unit(
    ctx: *const OrderCtxC,
    seg: *mut c_void,
    lo: *const BoundKeyC,
) -> u32 {
    let (_, _, nsb, _, _) = cseg_meta_query(seg);
    let (leaf0, lo_nul0, lo_k0) = unsafe { (*(*ctx).leaf, (*lo).nul[0], (*lo).k[0]) };
    let mut a = 0u32;
    let mut b = nsb;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            while a < b {
                let mid = a + (b - a) / 2;
                let mut z = CSiftCZone::default();
                crate::r3_core_ffi::st_try!(cseg_zone_rs(seg, leaf0, mid, &mut z, eb));
                if z.nnull == 0 && (lo_nul0 || z.max < lo_k0) {
                    a = mid + 1;
                } else {
                    b = mid;
                }
            }
            SiftStatus::Ok
        });
    }
    a
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colk_slice_bounds(
    ctx: *const OrderCtxC,
    segs: *const *mut c_void,
    nseg: c_int,
    n_out: *mut u64,
) -> *mut BoundKeyC {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let ns = nseg.max(0) as usize;
            let mut units = 0u64;
            for i in 0..ns {
                units += u64::from(cseg_meta_query(*segs.add(i)).2);
            }
            let cap = units.max(1) as usize * F1_SLICE_POINTS;
            let bk = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                cap * size_of::<BoundKeyC>(),
                8,
                false,
                eb,
            )
            .cast::<BoundKeyC>();
            if bk.is_null() {
                return SiftStatus::ErrOom;
            }
            let zl = ((*ctx).nleaf.max(0) as usize).min(2);
            let mut cnt = 0usize;
            for i in 0..ns {
                let seg = *segs.add(i);
                let (schema, _, nsb, _, _) = cseg_meta_query(seg);
                for u in 0..nsb {
                    let mut ra = SiftF1PgArgs::default();
                    ra.n[0] = 16;
                    ra.p[0] = seg;
                    ra.n[2] = u;
                    pg_query(7, &mut ra);
                    let rows = ra.n[1];
                    let b = &mut *bk.add(cnt);
                    cnt += 1;
                    *b = BoundKeyC {
                        k: [i64::MIN; 3],
                        nul: [false; 3],
                        has_tid: false,
                        tid: 0,
                        rows: (rows / F1_SLICE_POINTS as u32).max(1),
                    };
                    let mut hi = [0i64; 2];
                    for t in 0..zl {
                        let col_idx = *(*ctx).leaf.add(t);
                        let mut z = CSiftCZone::default();
                        crate::r3_core_ffi::st_try!(cseg_zone_rs(seg, col_idx, u, &mut z, eb));
                        b.nul[t] = z.nnull >= z.nvals;
                        if !b.nul[t] {
                            let mut ka = SiftF1PgArgs::default();
                            ka.n[0] = 17;
                            ka.p[0] = schema;
                            ka.n[1] = col_idx as u32;
                            ka.i[1] = z.min;
                            pg_query(7, &mut ka);
                            b.k[t] = ka.i[0];
                            ka.i[1] = z.max;
                            pg_query(7, &mut ka);
                            hi[t] = ka.i[0];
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
                        continue;
                    }
                    let b_k0 = b.k[0];
                    for q in 1..F1_SLICE_POINTS {
                        let t = usize::from(zl > 1 && !nul1 && b_k0 == hi[0]);
                        let from = if t == 1 { lo1 } else { b_k0 };
                        let p = &mut *bk.add(cnt);
                        cnt += 1;
                        *p = BoundKeyC {
                            k: [i64::MIN; 3],
                            nul: [false; 3],
                            has_tid: false,
                            tid: 0,
                            rows: (rows / F1_SLICE_POINTS as u32).max(1),
                        };
                        p.k[0] = b_k0;
                        p.k[t] = from
                            + (((i128::from(hi[t]) - i128::from(from)) * q as i128)
                                / F1_SLICE_POINTS as i128) as i64;
                    }
                }
            }
            if cnt > 1 {
                core::slice::from_raw_parts_mut(bk, cnt).sort_by(|a, b| {
                    sift_colk_bound_order(ptr::from_ref(a).cast(), ptr::from_ref(b).cast()).cmp(&0)
                });
            }
            *n_out = cnt as u64;
            out = bk;
            SiftStatus::Ok
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colk_unit_head(
    ctx: *const OrderCtxC,
    seg: *mut c_void,
    u: u32,
    bk: *mut BoundKeyC,
) {
    let (schema, _, _, _, _) = cseg_meta_query(seg);
    let zl = unsafe { (*ctx).nleaf.max(0) as usize }.min(2);
    unsafe {
        *bk = BoundKeyC {
            k: [i64::MIN; 3],
            nul: [false; 3],
            has_tid: false,
            tid: 0,
            rows: 0,
        };
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut bounded = true;
            for t in 0..zl {
                if !bounded {
                    break;
                }
                let col_idx = *(*ctx).leaf.add(t);
                let mut z = CSiftCZone::default();
                crate::r3_core_ffi::st_try!(cseg_zone_rs(seg, col_idx, u, &mut z, eb));
                let mut ka = SiftF1PgArgs::default();
                ka.n[0] = 17;
                ka.p[0] = schema;
                ka.n[1] = col_idx as u32;
                ka.i[1] = z.min;
                pg_query(7, &mut ka);
                bounded = ka.n[2] as u8 != SIFT_COLS_STR
                    && (z.flags & (SIFT_COLZ_OVERFLOW | SIFT_COLZ_INLINE | SIFT_COLZ_NAN)) == 0;
                if bounded {
                    let is_nul = z.nnull >= z.nvals;
                    (*bk).nul[t] = is_nul;
                    (*bk).k[t] = if is_nul { 0 } else { ka.i[0] };
                }
            }
            SiftStatus::Ok
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colk_aim_rows(index: *mut c_void) -> u32 {
    let mut qa = SiftF1PgArgs::default();
    pg_query(3, &mut qa);
    let mut n = qa.i[2] as u32;
    let max_unit = qa.i[3] as f64;
    let sb_pages = qa.n[2] as f64;
    if n == 0 {
        let indrelid = rel_info(index).indrelid;
        unsafe {
            pg_rs_call(index, |eb| {
                let mut sa = SiftF1PgArgs::default();
                sa.n[0] = 0;
                sa.n[1] = indrelid;
                let st = pg_op(18, &mut sa, eb);
                if st.is_ok() && sa.b[0] {
                    let relpages = sa.i[0] as i32;
                    let reltuples = f32::from_bits(sa.i[1] as u32);
                    if relpages > 0 && reltuples > 0.0 {
                        n = max_unit.min(sb_pages * f64::from(reltuples) / f64::from(relpages))
                            as u32;
                    }
                }
                st
            });
        }
    }
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colk_heap_sbs(index: *mut c_void) -> u64 {
    let mut qa = SiftF1PgArgs::default();
    pg_query(3, &mut qa);
    let sb_pages = u64::from(qa.n[2]).max(1);
    let indrelid = rel_info(index).indrelid;
    let mut sbs = 0u64;
    unsafe {
        pg_rs_call(index, |eb| {
            let mut sa = SiftF1PgArgs::default();
            sa.n[0] = 0;
            sa.n[1] = indrelid;
            let st = pg_op(18, &mut sa, eb);
            if st.is_ok() && sa.b[0] {
                sbs = (sa.i[0] as i32).max(0) as u64 / sb_pages;
            }
            st
        });
    }
    sbs
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colk_run_rows(
    index: *mut c_void,
    in_batches: *const *mut c_void,
    n: c_int,
) -> u32 {
    let aim = unsafe { sift_colk_aim_rows(index) };
    if aim > 0 || n <= 0 {
        return aim;
    }
    let mut qa = SiftF1PgArgs::default();
    pg_query(3, &mut qa);
    let max_unit = qa.i[3] as u64;
    let mut rows = 0u64;
    for i in 0..n as usize {
        // `SiftColBatch.nrows` is `uint32` at offset 20 (`src/col/f1/enc/enc.h`).
        rows += u64::from(unsafe {
            ptr::read_unaligned((*in_batches.add(i)).cast::<u8>().add(20).cast::<u32>())
        });
    }
    (rows / n as u64).min(max_unit) as u32
}

/* ---- 4. Scope paid, col unit net, F1 rel open/close, table vblock/net (`f1_pg.c` section 6) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_paid(_index: *mut c_void, meta: *const u8, ord: c_int) -> u64 {
    // `SiftMetaPageData.scope_paid` starts at offset 592 (check: 672 - 48 - 32 = 592).
    unsafe { ptr::read_unaligned(meta.add(592 + ord as usize * 8).cast::<u64>()) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_paid_pending(_index: u32) -> bool {
    false
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_paid_flush(_index: *mut c_void) {}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_net_rows(unit: *const SiftColUnitC) -> c_int {
    let mut res = -1;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 11;
            a.p[0] = unit.cast_mut().cast();
            a.b[2] = false;
            let st = pg_op(19, &mut a, eb);
            if !st.is_ok() || a.b[0] {
                return st;
            }
            let nrows = a.n[3];
            let mut nd = a.n[2];
            if !a.b[1] {
                a.b[2] = true;
                crate::r3_core_ffi::st_try!(pg_op(19, &mut a, eb));
                nd = a.n[2];
            }
            if nd != 0 {
                res = (nrows - nd) as c_int;
            }
            SiftStatus::Ok
        });
    }
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_net_dead(unit: *const SiftColUnitC) -> u32 {
    let mut nd = 0u32;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut a = SiftF1PgArgs::default();
            a.n[0] = 11;
            a.p[0] = unit.cast_mut().cast();
            let st = pg_op(19, &mut a, eb);
            if st.is_ok() {
                nd = a.n[2];
            }
            st
        });
    }
    nd
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_tbl_owns(relid: u32) -> bool {
    let mut owns = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let is_tbl = match relid_is_sift_table_op(relid, eb) {
                Ok(v) => v,
                Err(st) => return st,
            };
            if !is_tbl {
                return SiftStatus::Ok;
            }
            let mut oa = SiftF1PgArgs::default();
            oa.n[0] = 20;
            oa.n[1] = relid;
            oa.i[0] = PG_ACCESS_SHARE_LOCK;
            crate::r3_core_ffi::st_try!(pg_op(18, &mut oa, eb));
            let mut ma = SiftF1PgArgs::default();
            ma.n[0] = 22;
            ma.p[0] = oa.p[1];
            let st = pg_op(18, &mut ma, eb);
            let mut ca = SiftF1PgArgs::default();
            ca.n[0] = 21;
            ca.p[0] = oa.p[1];
            ca.i[0] = PG_NO_LOCK;
            let _ = pg_op(18, &mut ca, eb);
            if st.is_ok() {
                owns = ma.n[1] == u32::from(SIFT_FORMAT_MAJOR);
            }
            st
        });
    }
    owns
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_rel_open(relid: u32, is_table: bool) -> SiftF1RelC {
    let mut r = SiftF1RelC {
        rel: ptr::null_mut(),
        heap: ptr::null_mut(),
    };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut oa = SiftF1PgArgs::default();
            oa.n[0] = if is_table { 20 } else { 12 };
            oa.n[1] = relid;
            oa.n[2] = relid;
            oa.i[0] = PG_ACCESS_SHARE_LOCK;
            crate::r3_core_ffi::st_try!(pg_op(18, &mut oa, eb));
            r.rel = oa.p[1];
            if is_table {
                r.heap = r.rel;
            } else {
                let mut ha = SiftF1PgArgs::default();
                ha.n[0] = 20;
                ha.n[1] = rel_info(r.rel).indrelid;
                ha.i[0] = PG_ACCESS_SHARE_LOCK;
                crate::r3_core_ffi::st_try!(pg_op(18, &mut ha, eb));
                r.heap = ha.p[1];
            }
            SiftStatus::Ok
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_rel_close(r: *const SiftF1RelC) {
    let rr = unsafe { *r };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            if rr.heap != rr.rel {
                let mut ca = SiftF1PgArgs::default();
                ca.n[0] = 21;
                ca.p[0] = rr.heap;
                ca.i[0] = PG_NO_LOCK;
                let _ = pg_op(18, &mut ca, eb);
            }
            let mut ca = SiftF1PgArgs::default();
            ca.n[0] = 21;
            ca.p[0] = rr.rel;
            ca.i[0] = PG_NO_LOCK;
            pg_op(18, &mut ca, eb)
        });
    }
}
