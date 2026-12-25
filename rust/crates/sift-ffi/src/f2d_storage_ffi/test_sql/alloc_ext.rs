//! SQL test harnesses for `alloc` (FSM allocator, reclaim, sweep, tail shrink/relocate,
//! dump, encodings, leaf zones, L0 stage/slab, deletes, deletion vectors, visibility,
//! packing, pin scale/codec, and lease eviction).

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_FLAG_INLINE_STREAM};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

use crate::agg_plan_ffi::cost::{
    SiftCardEst, SiftCardPred, SiftCardQuery, SiftCardStatsView, sift_rs_card_estimate,
};
use crate::f2d_storage_ffi::abi::{
    CColPred, CColValue, CPartDesc, CPendDelRec, CVisStats, pg_free,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftF2Store};
use crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_ints;
use crate::f2d_storage_ffi::part_vis_ffi::sift_rs_part_count_visible;
use crate::f2d_storage_ffi::pg_prims::mf_read_range;
use crate::f2d_storage_ffi::test_sql::common::{
    CPlanSnap, col_meta_read, dir_rows_vec, dv_read_stream_rs, encode_key, find_gen_rs,
    find_parts_rs, gen_row, make_test_spec, make_tid, open_idx_share_nolock, part_dict_load_rs,
    part_dicts_rs, part_l0_head_rs, part_open_desc_rs, part_open_rs, part_pd_head_rs,
    pend_del_read_chain_rs, plan_cache_get_rs, xmin_of_rs,
};
use crate::f2d_storage_ffi::test_sql::host::{
    F2tCall, LOCK_ACCESS_EXCL, LOCK_ACCESS_SHARE, LOCK_NO, LOCK_ROW_EXCL, RelGuard, SqlRet,
    arg_i32, arg_i64, check_st, d_bool, d_i32, d_i64, datum_record, datum_text, err_msg, host_call,
    pg_xact_ctx, rel_info, srf_begin, srf_put,
};
use crate::r3_f2_gp_ffi::del_ops_ffi::route_slab::sift_r3_del_route;
use crate::r3_f2_gp_ffi::delvec_ffi::CDvMark;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_r3_dv_image_read;
use crate::r3_f2_gp_ffi::delvec_ffi::v2_append::{
    sift_r3_dv_prepare_delta, sift_r3_dv_write_delta,
};
use crate::r3_f2_gp_ffi::gbuf_ffi::{CGbufPtr, sift_f2_pin_tidx};
use crate::r3_f2_gp_ffi::l0_ffi::CStageBy;
use crate::r3_f2_gp_ffi::l0_ffi::slab::sift_r3_l0_slab_read_full;
use crate::r3_f2_gp_ffi::l0_ffi::stage_exports::{
    sift_r3_stage_add, sift_r3_stage_flush, sift_r3_stage_get, sift_stage_rows,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::CCell;
use crate::r3_f2_gp_ffi::rowbuf_ffi::api::sift_rowbuf_new;
use crate::tbc_rest_ffi::shm_lease::sift_lease_test_evict;

const F2T_DV_ARRAY_MAX: u16 = 512;
const F2T_COLOP_GE: i32 = 6;
const F2T_SCP_EQ: c_int = 0;
const F2T_SCP_RANGE: c_int = 2;
const F2T_CSTAT_HAS_RANGE: u16 = 1 << 0;
const F2T_CSTAT_HAS_HIST: u16 = 1 << 1;
const F2T_PIN_ACTIVE_WORDS: usize = 128;

#[repr(C)]
struct CTidIndexEntry {
    tid_min: u64,
    tid_max: u64,
}

use super::alloc::*;

pub fn sql_f2_stage(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let spec = make_test_spec(false);
    let mut stage_ptr = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_stage_get` returns `SiftStatus`.
    check_st(
        unsafe { sift_r3_stage_get(rel.raw(), (&raw const spec).cast(), &mut stage_ptr, &mut eb) },
        &eb,
    )?;
    // SAFETY: `SiftTxnStage.row_source` is at offset 600 (`SIFT_STAGE_VALUES = 0`).
    unsafe { *stage_ptr.cast::<u8>().add(600).cast::<c_int>() = 0 };
    let sub_xid = pg_xact_ctx(0)?.sub_xid;
    let n = arg_i32(fcinfo, 1)?;
    let base = arg_i64(fcinfo, 2)?;
    let tid_base = arg_i64(fcinfo, 3)?;
    let xmin = xmin_of_rs(arg_i64(fcinfo, 4)?)?;
    let step = arg_i64(fcinfo, 5)?;
    let mut i = n - 1;
    while i >= 0 {
        let k = base + i64::from(i) * step;
        let (mv, _mn, dv, _dn, sv, _sn) = gen_row(0, k);
        // SAFETY: `CCell` is POD.
        let mut cells: [CCell; 4] = unsafe { zeroed() };
        cells[0].i = k;
        cells[1].s = sv.as_ptr().cast();
        cells[1].slen = sv.len() as u32;
        cells[2].i = mv;
        cells[3].i = dv;
        let key = encode_key(k);
        let by = CStageBy {
            xid: xmin,
            sub: sub_xid,
            ..CStageBy::default()
        };
        // SAFETY: `sift_r3_stage_add` returns `SiftStatus`.
        check_st(
            unsafe {
                sift_r3_stage_add(
                    rel.raw(),
                    stage_ptr,
                    key.as_ptr(),
                    make_tid(tid_base, i),
                    by,
                    cells.as_ptr().cast(),
                    ptr::null(),
                    &mut eb,
                )
            },
            &eb,
        )?;
        i -= 1;
    }
    Ok(SqlRet::Void)
}

pub fn sql_f2_stage_flush(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_stage_flush` returns `SiftStatus`.
    check_st(unsafe { sift_r3_stage_flush(rel.raw(), &mut eb) }, &eb)?;
    Ok(SqlRet::Void)
}

pub fn sql_f2_stage_rows(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    // SAFETY: `sift_stage_rows` is non-throwing Rust.
    Ok(SqlRet::i64(unsafe { sift_stage_rows(rel.raw()) as i64 }))
}

pub fn sql_f2_slab(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let part_id = arg_i64(fcinfo, 1)? as u64;
    let lo = crate::f2d_storage_ffi::test_sql::common::arg_bound_rs(fcinfo, 2)?;
    // SAFETY: `rel` is open.
    let mr = unsafe { mf_read_range(rel.raw(), lo.as_ptr(), ptr::null()) }?;
    let entry = (mr.n > 0 && !mr.entries.is_null()).then(|| unsafe { *mr.entries });
    if !mr.entries.is_null() {
        // SAFETY: free manifest buffer.
        unsafe { pg_free(mr.entries.cast()) };
    }
    let Some(e) = entry.filter(|e| e.part_id == part_id) else {
        return SqlRet::text("none");
    };
    let l0_head = part_l0_head_rs(rel.raw(), &e)?;
    if l0_head == INVALID_BLOCK_NUMBER {
        return SqlRet::text("none");
    }
    let spec = slab_spec(rel.raw())?;
    // SAFETY: `sift_rowbuf_new` allocates a `CRowBuf`.
    let rb = unsafe { sift_rowbuf_new((&raw const spec).cast()) };
    let snap = pg_xact_ctx(8)?.snap;
    let mut pages = ptr::null_mut();
    let mut np: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    let mut found_slab = false;
    // SAFETY: `sift_r3_l0_slab_read_full` returns `SiftStatus`.
    check_st(
        unsafe {
            sift_r3_l0_slab_read_full(
                rel.raw(),
                e.part_id,
                l0_head,
                rb.cast(),
                (&raw const spec).cast(),
                snap,
                0,
                ptr::null(),
                &mut pages,
                &mut np,
                &mut found_slab,
                &mut eb,
            )
        },
        &eb,
    )?;
    // SAFETY: `rb` is a valid `CRowBuf`.
    let nrows = unsafe { (*rb).n };
    SqlRet::text(&format!("pages={np} rows={nrows}"))
}

pub fn sql_f2_slab_flush(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let part_id = arg_i64(fcinfo, 1)? as u64;
    let lo = crate::f2d_storage_ffi::test_sql::common::arg_bound_rs(fcinfo, 2)?;
    let spec = slab_spec(rel.raw())?;
    let mut c = F2tCall::default();
    c.p[0] = rel.raw();
    c.u[0] = part_id;
    c.p[1] = lo.as_ptr().cast_mut().cast();
    c.p[2] = (&raw const spec).cast_mut().cast();
    host_call(96, &mut c)?;
    Ok(SqlRet::bool(c.b[0]))
}

pub fn sql_f2_delete(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let part_id = arg_i64(fcinfo, 1)? as u64;
    let lo = crate::f2d_storage_ffi::test_sql::common::arg_bound_rs(fcinfo, 2)?;
    let tid_base = arg_i64(fcinfo, 3)?;
    let first = arg_i32(fcinfo, 4)?;
    let count = arg_i32(fcinfo, 5)?;
    let step = arg_i32(fcinfo, 6)?;
    let xm = arg_i64(fcinfo, 7)?;
    let xmax = if xm == 0 { 0 } else { xmin_of_rs(xm)? };
    let recs: Vec<CPendDelRec> = (0..count)
        .map(|i| CPendDelRec {
            tid: make_tid(tid_base, first + i * step),
            xmax,
            cmax: 0,
        })
        .collect();
    let spec = make_test_spec(false);
    let mut out_blk = INVALID_BLOCK_NUMBER;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_del_route` returns `SiftStatus`.
    check_st(
        unsafe {
            sift_r3_del_route(
                rel.raw(),
                part_id,
                lo.as_ptr(),
                recs.as_ptr(),
                count,
                (&raw const spec).cast(),
                &mut out_blk,
                &mut eb,
            )
        },
        &eb,
    )?;
    Ok(SqlRet::Void)
}

pub fn sql_f2_pending(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let part_id = arg_i64(fcinfo, 1)? as u64;
    let lo = crate::f2d_storage_ffi::test_sql::common::arg_bound_rs(fcinfo, 2)?;
    // SAFETY: `rel` is open.
    let mr = unsafe { mf_read_range(rel.raw(), lo.as_ptr(), ptr::null()) }?;
    let entry = (mr.n > 0 && !mr.entries.is_null()).then(|| unsafe { *mr.entries });
    if !mr.entries.is_null() {
        // SAFETY: free manifest buffer.
        unsafe { pg_free(mr.entries.cast()) };
    }
    let mut nrecs: c_int = 0;
    let mut npages: c_int = 0;
    if let Some(e) = entry.filter(|e| e.part_id == part_id) {
        let pd_head = part_pd_head_rs(rel.raw(), &e)?;
        if pd_head != INVALID_BLOCK_NUMBER {
            let (_, nr, np) = pend_del_read_chain_rs(rel.raw(), e.part_id, pd_head)?;
            nrecs = nr;
            npages = np;
        }
    }
    SqlRet::text(&format!("recs={nrecs} pages={npages}"))
}

pub fn sql_f2_dv_append(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ACCESS_EXCL, LOCK_NO)?;
    let (entry, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    let d = find_gen_rs(&parts, arg_i64(fcinfo, 3)? as u64)?;
    let granule = arg_i32(fcinfo, 4)? as u32;
    let row = arg_i32(fcinfo, 5)? as u32;
    let part = part_open_desc_rs(rel.raw(), &d, entry.part_id as u32)?;
    let rows = dir_rows_vec(rel.raw(), part)?;
    // SAFETY: `part` is valid.
    let ng = unsafe { (*part).hdr.ngranules };
    if d.dv_blk == INVALID_BLOCK_NUMBER || granule >= ng || row >= u32::from(rows[granule as usize])
    {
        return Err(err_msg(
            "a deletion vector and valid row ordinal are required",
        ));
    }
    let mut unaborted = false;
    let mut image = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_dv_image_read` returns `SiftStatus`.
    check_st(
        unsafe {
            sift_r3_dv_image_read(
                rel.raw(),
                (&raw const d).cast::<CPartDesc>(),
                rows.as_ptr(),
                &mut unaborted,
                &mut image,
                &mut eb,
            )
        },
        &eb,
    )?;
    let mut append = ptr::null_mut();
    if !unaborted {
        let mark = CDvMark {
            granule,
            row: row as u16,
            _pad: 0,
            xmax: 0,
            cmax: 0,
        };
        let cx = pg_xact_ctx(0)?.cur_cx;
        // SAFETY: `sift_r3_dv_prepare_delta` returns `SiftStatus`.
        check_st(
            unsafe {
                sift_r3_dv_prepare_delta(
                    (&raw const d).cast::<CPartDesc>(),
                    image.cast(),
                    &mark,
                    1,
                    cx,
                    &mut append,
                    &mut eb,
                )
            },
            &eb,
        )?;
        if !append.is_null() {
            // SAFETY: `sift_r3_dv_write_delta` returns `SiftStatus`.
            check_st(
                unsafe {
                    sift_r3_dv_write_delta(
                        rel.raw(),
                        (&raw const d).cast::<CPartDesc>(),
                        append,
                        &mut eb,
                    )
                },
                &eb,
            )?;
        }
    }
    Ok(SqlRet::bool(!append.is_null()))
}

pub fn sql_f2_dv(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let rsi = srf_begin(fcinfo)?;
    let (entry, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    let d = find_gen_rs(&parts, arg_i64(fcinfo, 3)? as u64)?;
    if d.dv_blk != INVALID_BLOCK_NUMBER {
        let p = part_open_rs(rel.raw(), d.header_blk, d.part_gen, entry.part_id as u32)?;
        let rows = dir_rows_vec(rel.raw(), p)?;
        let dv = dv_read_stream_rs(rel.raw(), &d, &rows)?;
        // SAFETY: `dv` has `ndirty` valid `CDvGran` entries.
        let grans = unsafe { slice::from_raw_parts((*dv).gran, (*dv).ndirty as usize) };
        for g in grans {
            // SAFETY: `g.xmax` has `g.ndead` entries when non-null.
            let unsettled = if !g.xmax.is_null() && g.ndead > 0 {
                let xs = unsafe { slice::from_raw_parts(g.xmax, g.ndead as usize) };
                xs.iter().any(|x| x.xmax != 0)
            } else {
                false
            };
            let kind = if g.ndead == i32::from(g.granule_rows) {
                "all_dead"
            } else if g.ndead > i32::from(F2T_DV_ARRAY_MAX) {
                "bitmap"
            } else {
                "array16"
            };
            let v = [
                d_i32(g.granule_id as i32),
                datum_text(kind)?,
                d_i32(g.ndead),
                d_bool(unsettled),
            ];
            srf_put(rsi, &v, &[false; 4])?;
        }
    }
    Ok(SqlRet::Void)
}

pub fn sql_f2_visible(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let (entry, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    let d = find_gen_rs(&parts, arg_i64(fcinfo, 3)? as u64)?;
    let pd_head = part_pd_head_rs(rel.raw(), &entry)?;
    let (pend, npend) = if pd_head != INVALID_BLOCK_NUMBER {
        let (p, n, _) = pend_del_read_chain_rs(rel.raw(), entry.part_id, pd_head)?;
        (p, n)
    } else {
        (ptr::null_mut(), 0)
    };
    let mut eb = SiftErrBuf::zeroed();
    let snap = pg_xact_ctx(8)?.snap;
    let mut st_vis = CVisStats::default();
    let mut count = 0u64;
    // SAFETY: `sift_rs_part_count_visible` returns `SiftStatus`.
    check_st(
        unsafe {
            sift_rs_part_count_visible(
                rel.raw(),
                (&raw const d).cast::<CPartDesc>(),
                entry.part_id as u32,
                pend,
                npend,
                snap,
                &mut st_vis,
                &mut count,
                &mut eb,
            )
        },
        &eb,
    )?;
    let summary = format!(
        "clean={} settled_dv={} granule_settled={} per_row={} rows_checked={}",
        st_vis.parts_clean,
        st_vis.parts_settled_dv,
        st_vis.granules_settled,
        st_vis.granules_per_row,
        st_vis.rows_checked
    );
    let v = [d_i64(count as i64), datum_text(&summary)?];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &[false; 2])?))
}

pub fn sql_f2_pack_tails(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mut c = F2tCall::default();
    c.p[0] = rel.raw();
    host_call(118, &mut c)?;
    Ok(SqlRet::i32(c.i[0] as i32))
}

pub fn sql_f2_pack_info(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let rsi = srf_begin(fcinfo)?;
    let (entry, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    for pd in &parts {
        let p = part_open_desc_rs(rel.raw(), pd, entry.part_id as u32)?;
        // SAFETY: `p` is a valid opened `CSiftPart`.
        let (is_packed, pack_slot, flags) =
            unsafe { ((*p).is_packed, (*p).pack_slot, (*p).hdr.flags) };
        let v = [
            d_i64(pd.part_gen as i64),
            d_i64(i64::from(pd.header_blk)),
            d_bool(is_packed),
            d_i32(if is_packed { i32::from(pack_slot) } else { -1 }),
            d_bool((flags & SIFT_PART_FLAG_INLINE_STREAM) != 0),
        ];
        srf_put(rsi, &v, &[false; 5])?;
    }
    Ok(SqlRet::Void)
}

pub fn sql_f2_state_flags(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let m = col_meta_read(rel.raw())?;
    Ok(SqlRet::i32(m.state_flags as i32))
}

pub fn sql_f2_pin_scale(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let last_val = arg_i64(fcinfo, 1)?;
    let info = rel_info(rel.raw(), false)?;
    let xctx = pg_xact_ctx(8)?;

    let mut sc = F2tCall::default();
    sc.p[0] = rel.raw();
    sc.i[0] = 2;
    host_call(110, &mut sc)?;
    let store = sc.p[1].cast::<CSiftF2Store>();

    // SAFETY: `plan_cache_get_rs` returns a valid `SiftPlanSnapshot`.
    let plan = unsafe { &*plan_cache_get_rs(rel.raw())?.cast::<CPlanSnap>() };

    let mut cc = F2tCall::default();
    cc.u[0] = u64::from(info.relid);
    cc.b[0] = false;
    host_call(122, &mut cc)?;
    let card = cc.p[0].cast::<SiftCardStatsView>();
    // SAFETY: `card` is a valid `SiftCardStatsView`.
    let (card_ref, col0_flags) = unsafe {
        let cr = &*card;
        if let Some(ensure) = cr.ensure_col {
            ensure(card, 0);
        }
        (cr, (*cr.cols).flags)
    };
    let first_v = 0u64;
    // SAFETY: `SiftCardPred`, `SiftCardQuery`, `SiftCardEst` are POD.
    let mut cpred: SiftCardPred = unsafe { zeroed() };
    cpred.kind = F2T_SCP_EQ;
    cpred.vals = &first_v;
    cpred.nvals = 1;
    let mut cq: SiftCardQuery = unsafe { zeroed() };
    cq.preds = &cpred;
    cq.npreds = 1;
    let mut est: SiftCardEst = unsafe { zeroed() };
    // SAFETY: `sift_rs_card_estimate` is pure Rust.
    unsafe { sift_rs_card_estimate(card, &cq, &mut est) };
    if est.exact_zero
        || (col0_flags & (F2T_CSTAT_HAS_RANGE | F2T_CSTAT_HAS_HIST))
            != (F2T_CSTAT_HAS_RANGE | F2T_CSTAT_HAS_HIST)
    {
        return Err(err_msg(
            "the sampled range or histogram is missing or ruled out an unsampled value",
        ));
    }
    // SAFETY: `SiftCardPred` is POD.
    let mut cpred2: SiftCardPred = unsafe { zeroed() };
    cpred2.kind = F2T_SCP_RANGE;
    cpred2.has_hi = true;
    cpred2.hi = last_val / 2;
    cq.preds = &cpred2;
    // SAFETY: `sift_rs_card_estimate` is pure Rust.
    unsafe { sift_rs_card_estimate(card, &cq, &mut est) };
    if est.selectivity < 0.35 || est.selectivity > 0.65 {
        return Err(err_msg(format!(
            "the sampled range selectivity is {}",
            est.selectivity
        )));
    }

    // SAFETY: `CColValue` and `CColPred` are POD.
    let mut low: CColValue = unsafe { zeroed() };
    low.v_bits = i64::MIN as u64;
    let mut last: CColValue = unsafe { zeroed() };
    last.v_bits = last_val as u64;
    let mut preds: [CColPred; 33] = unsafe { zeroed() };
    for (k, p) in preds.iter_mut().enumerate() {
        p.op = F2T_COLOP_GE;
        p.nvals = 1;
        p.vals = if k == 32 { &last } else { &low };
    }
    // SAFETY: `store` is valid.
    let store_schema = unsafe { (*store).schema.cast::<c_void>() };
    let mut wc = F2tCall::default();
    wc.p[0] = rel.raw();
    wc.p[1] = xctx.snap;
    wc.p[3] = store_schema;
    wc.p[4] = preds.as_ptr().cast_mut().cast();
    wc.i[0] = preds.len() as i64;
    host_call(124, &mut wc)?;
    let win = wc.p[2];

    let mut ac = F2tCall::default();
    ac.p[0] = xctx.cur_cx;
    ac.u[0] = 64 * 1024;
    host_call(130, &mut ac)?;
    let arena = ac.p[1];

    let res = (|| -> Result<u32, SiftError> {
        let mut nparts = 0u32;
        let mut lazy = true;
        for i in 0..plan.npartitions as usize {
            // SAFETY: `plan.partitions` and `plan.partlists` have `npartitions` entries.
            let (pid, plist) =
                unsafe { ((*plan.partitions.add(i)).part_id, &*plan.partlists.add(i)) };
            for j in 0..plist.nparts as usize {
                // SAFETY: `plist.parts` has `plist.nparts` entries.
                let pd = unsafe { plist.parts.add(j) };
                let mut poc = F2tCall::default();
                poc.p[0] = rel.raw();
                poc.p[1] = store.cast();
                poc.p[2] = pd.cast_mut().cast();
                poc.u[0] = pid;
                host_call(132, &mut poc)?;
                let pin = poc.p[3].cast::<CSiftF2PartPin>();
                // SAFETY: `pin` is held and valid.
                let is_lazy = unsafe {
                    (*pin).tidx.is_null()
                        && (*pin).dv_cx.is_null()
                        && (*(*pin).part).dicts.is_null()
                };
                lazy &= is_lazy;
                let mut tc = F2tCall::default();
                tc.p[0] = win;
                tc.p[1] = rel.raw();
                tc.p[2] = store_schema;
                tc.p[3] = pin.cast();
                let tres = host_call(126, &mut tc);
                let mut uc = F2tCall::default();
                uc.p[0] = pin.cast();
                let _ = host_call(134, &mut uc);
                tres?;
                nparts += 1;
            }
        }
        let mut ic = F2tCall::default();
        ic.p[0] = win;
        host_call(127, &mut ic)?;
        let items = ic.u[0] as u32;
        let refused = (ic.u[0] >> 32) as u32;
        if !lazy || card_ref.total_granules != u64::from(nparts) || items != nparts || refused != 0
        {
            return Err(err_msg(format!(
                "expected lazy pins and {nparts} granules, got {items} listed with {refused} refused"
            )));
        }
        let mut matches = 0u32;
        for j in 0..nparts {
            let mut active = [0u64; F2T_PIN_ACTIVE_WORDS];
            let mut fc = F2tCall::default();
            fc.p[0] = win;
            fc.p[1] = arena;
            fc.p[2] = active.as_mut_ptr().cast();
            fc.u[0] = u64::from(j);
            host_call(128, &mut fc)?;
            if !fc.b[0] {
                return Err(err_msg(format!("could not filter window granule {j}")));
            }
            matches += fc.u[1] as u32;
        }
        Ok(matches)
    })();

    let mut ec = F2tCall::default();
    ec.p[0] = win;
    let _ = host_call(129, &mut ec);
    Ok(SqlRet::i32(res? as i32))
}

pub fn sql_f2_pin_codec(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let kind = arg_i32(fcinfo, 1)?;

    let mut sc = F2tCall::default();
    sc.p[0] = rel.raw();
    sc.i[0] = 2;
    host_call(110, &mut sc)?;
    let store = sc.p[1];

    // SAFETY: `plan_cache_get_rs` returns a valid `SiftPlanSnapshot`.
    let plan = unsafe { &*plan_cache_get_rs(rel.raw())?.cast::<CPlanSnap>() };

    let mut tested = false;
    let mut eb = SiftErrBuf::zeroed();
    for i in 0..plan.npartitions as usize {
        if tested {
            break;
        }
        // SAFETY: `plan.partitions` and `plan.partlists` have `npartitions` entries.
        let (pid, plist) = unsafe { ((*plan.partitions.add(i)).part_id, &*plan.partlists.add(i)) };
        for j in 0..plist.nparts as usize {
            if tested {
                break;
            }
            // SAFETY: `plist.parts` has `plist.nparts` entries.
            let pd = unsafe { plist.parts.add(j) };
            let mut poc = F2tCall::default();
            poc.p[0] = rel.raw();
            poc.p[1] = store;
            poc.p[2] = pd.cast_mut().cast();
            poc.u[0] = pid;
            host_call(132, &mut poc)?;
            let pin = poc.p[3].cast::<CSiftF2PartPin>();

            let inner = (|| -> Result<bool, SiftError> {
                let mut gc = F2tCall::default();
                gc.p[0] = rel.raw();
                gc.p[1] = store;
                gc.p[2] = pin.cast();
                gc.u[0] = 0;
                host_call(135, &mut gc)?;
                let gb = gc.p[3];

                let gb_res = (|| -> Result<bool, SiftError> {
                    let gptr = CGbufPtr(gb.cast::<u8>());
                    // SAFETY: `gptr` points to a held `SiftF2GranuleBuf`.
                    let (view, gdesc) = unsafe { (gptr.view(), *gptr.gdesc()) };
                    let mut vals = vec![0i64; SIFT_GRANULE_ROWS];
                    let mut nulls = vec![false; SIFT_GRANULE_ROWS];
                    // SAFETY: `sift_rs_granule_ints` returns `SiftStatus`.
                    check_st(
                        unsafe {
                            sift_rs_granule_ints(
                                view,
                                0,
                                vals.as_mut_ptr(),
                                nulls.as_mut_ptr(),
                                &mut eb,
                            )
                        },
                        &eb,
                    )?;
                    // SAFETY: `pin` is held and valid.
                    let (part_ptr, has_loaded) = unsafe {
                        let pp = (*pin).part;
                        (pp, !(*pp).dicts.is_null() || !(*pin).tidx.is_null())
                    };
                    if has_loaded {
                        return Err(err_msg(
                            "a numeric granule read loaded dictionary or TID metadata",
                        ));
                    }
                    let dicts = part_dicts_rs(rel.raw(), part_ptr)?;
                    if !dicts.is_null() {
                        // SAFETY: `dicts` has `n` entries.
                        let ds = unsafe { slice::from_raw_parts((*dicts).d, (*dicts).n as usize) };
                        for dc in ds {
                            if c_int::from(dc.kind) == kind {
                                let d = part_dict_load_rs(
                                    rel.raw(),
                                    part_ptr,
                                    i32::from(dc.col),
                                    kind as u16,
                                )?;
                                // SAFETY: `sift_f2_pin_tidx` loads/returns TID index entries.
                                let tidx = unsafe { sift_f2_pin_tidx(rel.raw(), pin.cast()) }
                                    .cast::<CTidIndexEntry>();
                                let loaded = ds.iter().filter(|x| x.n != 0).count();
                                // SAFETY: `d` and `tidx` are non-null on success.
                                let ok = unsafe {
                                    (*d).n > 0
                                        && loaded == 1
                                        && (*tidx).tid_min == gdesc.tid_min
                                        && (*tidx).tid_max == gdesc.tid_max
                                };
                                return Ok(ok);
                            }
                        }
                    }
                    Ok(false)
                })();

                let mut ugc = F2tCall::default();
                ugc.p[0] = gb;
                ugc.b[0] = true;
                let _ = host_call(134, &mut ugc);
                gb_res
            })();

            let mut upc = F2tCall::default();
            upc.p[0] = pin.cast();
            let _ = host_call(134, &mut upc);
            tested = inner?;
        }
    }
    Ok(SqlRet::bool(tested))
}

pub fn sql_f2_lease_evict(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let info = rel_info(rel.raw(), false)?;
    // SAFETY: `info.locator_ptr` points to `rel->rd_locator`; `sift_lease_test_evict` is pure Rust.
    let evicted = unsafe { sift_lease_test_evict(info.locator_ptr.cast()) };
    Ok(SqlRet::i32(evicted))
}
