use crate::abi::pg_req::{ParallelJson, ParallelPlanner, RootPage};
use crate::abi::src::{SiftAggInputC, SiftVecC};
use crate::abi::ws::SiftF1ElemSpecC;
use crate::abi::ws::{SiftAggBatchC, SiftF1ElemBatchC, SiftF1ScanC};
use crate::engine::NO_GATHER;
use crate::engine::PathBound;
use crate::engine::pg::unnest::{
    F1UnnestArmMap, FLOAT8OID, INT2OID, INT4OID, SIFT_AGG_XCMPS, SIFT_AGG_XELEM_COLS,
    SIFT_AGG_XSTREAMS, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_F64, SVEC_I64, SVEC_STRVIEW,
    UNNEST_EXISTS, UNNEST_GROUPS, UNNEST_JOIN, UnRun, un_scan,
};
use crate::engine::preagg_orch::SiftStrViewC;
use crate::engine::unnest_exec::UNNEST_BATCH_ROWS;
use crate::engine::unnest_exec::{UnBatchInfoC, UnTestMetaC};
use crate::engine::{sift_agg_ext_stream, sift_agg_stream_joined};
use crate::execution_kernels::unnest_leaf_ffi::sift_agg_unnest_cardinality;
use crate::execution_kernels::unnest_plan_ffi::sift_un_fn_late;
use crate::execution_kernels::unnest_test::CSiftAggStreamIn;
use crate::host::{
    sift_agg_elem_col_vec, sift_agg_unnest_path_recheck_rows, sift_un_month_column,
    sift_unnest_count_bits,
};
use crate::leaf::pg;
use crate::root::pg_callbacks::{cur_mcxt, mcxt_reset, palloc_cur};
use crate::store_run::elem::sift_f1_source_units;
use crate::store_run::zone::sift_f1_spec_scan;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostSnap;
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::gather::sift_gather_width;
use sift_pg_agg_exec::host::{sift_unnest_done, sift_unnest_expand};
use sift_pg_agg_exec::shared::plan::unnest_cursor::CSiftUnnestIn;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg_leaf;
use sift_pg_base::zero::FromZeros;
#[inline]
fn to_sift_vec(v: CSiftVec) -> SiftVecC {
    const _: () = assert!(size_of::<CSiftVec>() == size_of::<SiftVecC>());
    unsafe { ptr::read(ptr::from_ref(&v).cast::<SiftVecC>()) }
}
fn un_heap_load(u: &mut UnRun, tag: u64) -> Result<bool, SiftError> {
    unsafe {
        let n = u.heap_atts.len();
        let rft =
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: u.src, u64s_0: tag, p1: u.heap_atts.as_ptr().cast_mut(), i32s_3: n as i32, p2: u.hval.as_mut_ptr(), p3: u.hnull.as_mut_ptr()).try_run()?
    ;
        if !rft.b3 {
            return Err(SiftError::invariant(
                "a row the aggregate scan keeps is there when it is read from the heap",
            ));
        }
        let st = &mut *u.stats;
        st.heap_reread_rows += 1;
        let units = sift_f1_source_units(u.src.cast());
        if units != u.reread_unit {
            st.grans_reread += 1;
            u.reread_unit = units;
        }
        let rsl = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: u.heap_slot).try_run()?;
        let vals: *mut usize = rsl.p1.cast();
        let nulls: *mut bool = rsl.p2.cast();
        let natts = rsl.i32s_2 as usize;
        let vals_sl = opt_slice_mut(vals, natts);
        let nulls_sl = opt_slice_mut(nulls, natts);
        nulls_sl.fill(true);
        for i in 0..n {
            let idx = (u.heap_atts[i] - 1) as usize;
            vals_sl[idx] = u.hval[i];
            nulls_sl[idx] = u.hnull[i];
        }
        let _rsv =
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: u.heap_slot, u32s_0: (tag >> 16) as u32, u32s_1: (tag & 0xFFFF) as u32, b2: true, b3: true).try_run()?
    ;
        let rq =
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 1, p0: u.hqual, p1: u.econtext, p2: u.heap_slot).try_run()?
    ;
        Ok(rq.b0)
    }
}
unsafe fn un_heap_elems(
    u: &mut UnRun,
    s: usize,
    ev: *mut SiftVecC,
    err: *mut *mut c_void,
) -> Result<u32, SiftError> {
    unsafe {
        let st = &u.st[s];
        let (d, isnull) = if !st.arr.is_null() {
            let rev =
            pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 4, p0: st.arr, p1: u.econtext, p2: u.heap_slot).try_run()?
        ;
            (rev.u64s_0, rev.b0)
        } else {
            let mut rg =
                pg_leaf!(RootPage; i32s_0: 10, p0: u.heap_slot, i32s_2: i32::from(st.heap_att));
            rg.try_call()?;
            (rg.u64s_0, rg.b0)
        };
        if isnull {
            return Ok(0);
        }
        if !st.rec.is_null() {
            let rrc =
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 2, p0: st.rec, u64s_0: d, p1: u.bcx, p2: ev, p3: err).try_run()?
        ;
            return Ok(rrc.u32s_0);
        }
        let rd = pg::datum_get_array_type_p(d, true)?;
        let nel = rd.6.max(0) as usize;
        let elems: *const u64 = rd.4.cast();
        let nulls: *const bool = rd.5.cast();
        let et0 = st.etype[0];
        let el_type = (&*st.el).r#type;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(u.bcx);
        let alloc_res = (|| -> Result<(*mut u8, *mut u64), SiftError> {
            let data = palloc_cur(nel.max(1) * sift_gather_width(et0) + 64, true)?;
            let valid = (palloc_cur((nel / 64 + 2) * size_of::<u64>(), true)?).cast::<u64>();
            Ok((data, valid))
        })();
        drop(_old_mcxt);
        let (data, valid) = alloc_res?;
        {
            let v0 = &mut *ev;
            v0.r#type = et0 as i32;
            v0.all_valid = false;
            v0.data = data.cast();
            v0.valid = valid;
            let elems_sl = opt_slice(elems, nel);
            let nulls_sl = opt_slice(nulls, nel);
            let valid_sl = opt_slice_mut(valid, nel / 64 + 2);
            let sv_ptr: *mut SiftStrViewC = data.cast();
            let sv_sl = if et0 == SVEC_STRVIEW {
                opt_slice_mut(sv_ptr, nel)
            } else {
                &mut []
            };
            for k in 0..nel {
                if nulls_sl[k] {
                    continue;
                }
                valid_sl[k >> 6] |= 1u64 << (k & 63);
                if et0 == SVEC_STRVIEW {
                    let rt = pg::scan_datum_get_text_pp(elems_sl[k])?;
                    sv_sl[k] = SiftStrViewC::make(rt.0.cast(), rt.1);
                } else {
                    let raw = elems_sl[k];
                    let iv = match el_type {
                        INT2OID => (raw as i16) as i64,
                        INT4OID => (raw as i32) as i64,
                        _ => raw as i64,
                    };
                    ptr::write_unaligned(data.cast::<i64>().add(k), iv);
                }
            }
        }
        Ok(nel as u32)
    }
}
fn un_emit_loaded_row(u: &mut UnRun, row: u32) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(u.bcx);
        let res = (|| -> Result<(), SiftError> {
            let mut ev: [SiftVecC; SIFT_AGG_XELEM_COLS] = FromZeros::new_zeroed();
            for c in 0..u.nel as usize {
                ev[c].r#type = u.st[0].etype[c] as i32;
            }
            let mut err_p = ptr::null_mut();
            let err_out = if sift_un_fn_late(u.x) {
                ptr::from_mut(&mut err_p)
            } else {
                ptr::null_mut()
            };
            let nel = un_heap_elems(u, 0, ev.as_mut_ptr(), err_out)?;
            if !err_p.is_null() {
                let at = if (&*u.x).elem.semi {
                    UNNEST_EXISTS
                } else {
                    UNNEST_JOIN
                };
                let _rl =
                pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 5, p0: ptr::addr_of_mut!(u.em), p1: u.fv.as_mut_ptr(), p2: ev.as_mut_ptr(), u32s_0: row, p3: err_p, i32s_3: at as i32, b0: true).try_run()?
            ;
            } else {
                let mut late: *mut *mut c_void = ptr::null_mut();
                let rlk =
                pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 4, p0: u.probe, p1: u.eev, p2: u.st[0].rec, p3: u.econtext, p4: u.bcx, p5: ev.as_mut_ptr(), u32s_0: nel, p6: ptr::from_mut(&mut late)).try_run()?
            ;
                let keep = rlk.p5.cast::<u64>();
                if (&*u.x).elem.left && sift_unnest_count_bits(keep, 0, nel) == 0 {
                    emit_unmatched(u, row, ev.as_mut_ptr().cast())?;
                } else {
                    let _rc =
                    pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 5, p0: ptr::addr_of_mut!(u.em), p1: u.fv.as_mut_ptr(), p2: ev.as_mut_ptr(), p3: keep, u32s_0: nel, u32s_1: row, p4: late, b2: true).try_run()?
                ;
                }
            }
            Ok(())
        })();
        drop(_old_mcxt);
        res
    }
}
fn un_fill_test_meta(u: &UnRun, m: &mut UnTestMetaC) {
    let x = unsafe { &*u.x };
    for k in 0..u.ntests as usize {
        m.needs[k] = x.test[k].need;
        m.nullables[k] = x.test[k].nullable;
        m.fneed[k] = u.flag_where[k] || u.flag_used[k];
        m.flag_used[k] = u.flag_used[k];
        m.stream[k] = x.test[k].stream;
        m.has_heap_test[k] = !u.heap_test[k].is_null();
        m.yes_p[k] = u.yes[k].as_ptr();
        m.kn_p[k] = u.known[k].as_ptr();
        m.flag_data[k] = u.flag_data[k];
        m.flag_valid[k] = u.flag_valid[k];
    }
}
pub(crate) unsafe fn prepare_batch(
    u: &mut UnRun,
    b: &SiftAggBatchC,
    eb_arr: *mut *const SiftF1ElemBatchC,
    bi: &mut UnBatchInfoC,
) -> Result<(), SiftError> {
    unsafe { (&mut *u.stats).batches += 1 };
    if u.row_slot >= 0 {
        let _r = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 9, p0: u.pipe, b2: true)
                .try_run()?
        };
    }
    u.bs.mask.fill(0);
    u.bs.n_raw = b.n;
    *bi = UnBatchInfoC {
        n: c_int::from(b.n),
        ntests: u.ntests,
        nst: u.nst,
        nbq: u.nbq,
        row_tests: unsafe { (&*u.x).row_tests },
        b_mask: b.mask,
        bs_mask: u.bs.mask.as_mut_ptr(),
        poison: u.poison.as_mut_ptr(),
        held: u.held.as_mut_ptr(),
        raises: core::ptr::with_exposed_provenance::<*const u64>(b.pad_40 as usize),
        bqcol: u.bqcol.as_ptr(),
        pidx: u.pidx,
        eidx: u.eidx,
        b_tags: b.tag,
        sp: [ptr::null(); SIFT_AGG_XSTREAMS],
    };
    if !eb_arr.is_null() {
        for (slot, &eb) in bi
            .sp
            .iter_mut()
            .zip(unsafe { opt_slice(eb_arr, u.nst as usize) })
        {
            *slot = unsafe { (&*eb).poison };
        }
    }
    Ok(())
}
pub(crate) unsafe fn evaluate_tests(
    u: &mut UnRun,
    b: &SiftAggBatchC,
    eb_arr: *mut *const SiftF1ElemBatchC,
    meta: &mut UnTestMetaC,
) -> Result<(), SiftError> {
    unsafe {
        let words = ((b.n + 63) / 64) as usize;
        mcxt_reset(u.bcx);
        u.held.fill(0);
        if !eb_arr.is_null() {
            let eb_sl = opt_slice(eb_arr, u.nst as usize);
            let mut ev: [[SiftVecC; SIFT_AGG_XELEM_COLS]; SIFT_AGG_XSTREAMS] =
                FromZeros::new_zeroed();
            let mut sin: [CSiftAggStreamIn; SIFT_AGG_XSTREAMS] = FromZeros::new_zeroed();
            for (s, &eb_ptr) in eb_sl.iter().enumerate() {
                let el = sift_agg_ext_stream(&*u.x, s as i32);
                let ebs = &*eb_ptr;
                for k in 0..(&*el).ncols as usize {
                    ev[s][k] = to_sift_vec(sift_agg_elem_col_vec(
                        el,
                        k as i32,
                        u.st[s].etype[k],
                        ebs.child_data[k].cast(),
                        ebs.child_valid[k],
                        ebs.layout.n_elems,
                        u.bcx,
                    ));
                }
                sin[s] = CSiftAggStreamIn {
                    lay: ptr::addr_of!(ebs.layout).cast(),
                    doc_valid: ebs.doc_valid,
                    ev: ev[s].as_ptr().cast(),
                };
            }
            for w in 0..words {
                u.held[w] = u.bs.mask[w] & !u.poison[w];
            }
            for bp in sift_pg_base::pg::ast::list_iter_ptr::<PathBound>(u.path_bounds.cast()) {
                let bound = &*bp;
                let sidx = bound.stream as usize;
                let slot = bound.slot as usize;
                if bound.slot >= 0
                    && slot < u.espec[sidx].nchild as usize
                    && u.espec[sidx].child_type[slot] == SVEC_F64 as i32
                {
                    let stream = &*eb_sl[sidx];
                    sift_agg_unnest_path_recheck_rows(
                        u.held.as_mut_ptr(),
                        u32::from(b.n),
                        stream.child_data[slot].cast(),
                        stream.child_valid[slot],
                        stream.layout.offsets,
                        bound.value,
                    );
                }
            }
            for w in 0..words {
                u.poison[w] |= u.bs.mask[w] & !u.held[w];
            }
            let _rrt = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 7, p0: u.tests, p1: sin.as_ptr().cast_mut(), p2: b.col.cast_mut(), p3: u.outer_slot.as_ptr().cast_mut(), p4: u.held.as_ptr().cast_mut(), p5: u.yes.as_mut_ptr(), p6: u.known.as_mut_ptr(), b0: true).try_run()?;
        }
        un_fill_test_meta(u, meta);
        Ok(())
    }
}
pub(crate) fn set_flags(u: &mut UnRun, m: &UnTestMetaC, len: c_int) -> Result<(), SiftError> {
    for k in 0..u.ntests as usize {
        if m.fneed[k] {
            u.flagv[k] = SiftVecC {
                data: u.flag_data[k].cast(),
                valid: u.flag_valid[k],
                sel: ptr::null_mut(),
                len: len as u16,
                all_valid: false,
                dense: true,
                r#type: SVEC_I64 as i32,
                scale: 0,
                dict: ptr::null(),
                nan: ptr::null(),
                typid: 0,
                typlen: 0,
                typbyval: false,
            };
        }
    }
    Ok(())
}
pub(crate) unsafe fn filter_batch(
    u: &mut UnRun,
    b: &SiftAggBatchC,
    eb_arr: *mut *const SiftF1ElemBatchC,
) -> Result<(), SiftError> {
    unsafe {
        let words = ((b.n + 63) / 64) as usize;
        let bcol: *const SiftVecC = b.col.cast();
        if u.has_where {
            let mut keep = [0u64; SIFT_VEC_WORDS];
            let nf = (&*u.spec).nfcols as usize;
            for i in 0..nf {
                if u.wcol[i] >= 0 {
                    u.wvecs[i] = bcol.add(u.wcol[i] as usize).cast_mut();
                }
            }
            let _rce = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 6, p0: u.where_clause.as_mut_ptr(), p1: u.wvecs.as_mut_ptr(), i32s_3: i32::from(b.n), p2: keep.as_mut_ptr()).try_run()?;
            for w in 0..words {
                u.bs.mask[w] &= keep[w] | if u.where_flags { !u.held[w] } else { 0 };
            }
        }
        let bcol_sl = opt_slice(bcol, u.ncols as usize);
        for (i, &bv) in bcol_sl.iter().enumerate() {
            u.fv[i] = if u.cols[i].month {
                to_sift_vec(sift_un_month_column(
                    ptr::addr_of_mut!(u.em),
                    i as i32,
                    ptr::from_ref(&bcol_sl[i]).cast(),
                    c_int::from(b.n),
                    u.bs.mask.as_ptr(),
                    u.bcx,
                ))
            } else {
                bv
            };
        }
        if !u.bq.is_null() && !eb_arr.is_null() {
            let mut heap = [0u64; SIFT_VEC_WORDS];
            let active = crate::engine::unnest_orch::sift_rs_eng_unnest_bq_split(
                u32::from(b.n),
                u.bs.mask.as_mut_ptr(),
                u.poison.as_ptr(),
                heap.as_mut_ptr(),
            );
            let mut card = [0i64; SIFT_VEC_LEN + 8];
            u.bs.n_raw = b.n;
            u.bs.n_active = active as u16;
            u.bs.all_active = u.bs.n_active == u.bs.n_raw;
            u.bs.has_sel = false;
            let eb0 = &*(*eb_arr);
            for i in 0..u.nbq as usize {
                u.bqv[i] = if u.bqcol[i] < 0 {
                    to_sift_vec(sift_agg_unnest_cardinality(
                        ptr::addr_of!(eb0.layout).cast(),
                        eb0.doc_valid,
                        card.as_mut_ptr(),
                    ))
                } else {
                    u.fv[u.bqcol[i] as usize]
                };
            }
            let _rbq = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 6, p0: u.bq, p1: ptr::addr_of_mut!(u.bs), b2: true).try_run()?;
            for w in 0..words {
                u.bs.mask[w] |= heap[w];
            }
        }
        let stats_r = &mut *u.stats;
        for w in 0..words {
            stats_r.rows += u64::from(u.bs.mask[w].count_ones());
        }
        Ok(())
    }
}
pub(crate) unsafe fn emit_elements(
    u: &mut UnRun,
    eb0: &SiftF1ElemBatchC,
    fallback: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        mcxt_reset(u.bcx);
        let ux = &*u.x;
        let mut ev: [SiftVecC; SIFT_AGG_XELEM_COLS] = FromZeros::new_zeroed();
        for k in 0..u.nel as usize {
            ev[k] = to_sift_vec(sift_agg_elem_col_vec(
                ptr::addr_of!(ux.elem),
                k as i32,
                u.st[0].etype[k],
                eb0.child_data[k].cast(),
                eb0.child_valid[k],
                eb0.layout.n_elems,
                u.bcx,
            ));
        }
        let mut uin = CSiftUnnestIn {
            lay: ptr::addr_of!(eb0.layout).cast(),
            parent_mask: u.bs.mask.as_ptr(),
            poison: u.poison.as_ptr(),
            doc_valid: eb0.doc_valid,
            elem_mask: ptr::null(),
            left: ux.elem.left,
        };
        if !u.eev.is_null() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(u.bcx);
            let kp_res = palloc_cur(
                (eb0.layout.n_elems as usize / 64 + 2) * size_of::<u64>(),
                true,
            );
            drop(_old_mcxt);
            let keep = kp_res?.cast::<u64>();
            let _ree = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 6, p0: u.eev, p1: ev.as_mut_ptr(), u32s_0: eb0.layout.n_elems, p2: ptr::from_ref(&uin).cast_mut(), p3: keep, b1: true).try_run()?;
            uin.elem_mask = keep;
        }
        let mut cur = Default::default();
        while !sift_unnest_done(&uin, &cur) {
            let m = sift_unnest_expand(&uin, &mut cur, u.pidx, u.eidx, UNNEST_BATCH_ROWS, fallback);
            if m > 0 {
                let mut rp = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 5, p0: ptr::addr_of_mut!(u.em), p1: u.fv.as_mut_ptr(), p2: ev.as_mut_ptr(), u32s_0: m, b1: true);
                rp.try_call()?;
            }
        }
        Ok(())
    }
}
pub(crate) fn emit_pairs(u: &mut UnRun, count: u32) -> Result<(), SiftError> {
    let mut rp = ParallelJson {
        b1: true,
        ..element_request(u, count)
    };
    unsafe { rp.try_call()? };
    Ok(())
}
pub(crate) fn emit_heap_row(u: &mut UnRun, b: &SiftAggBatchC, row: usize) -> Result<(), SiftError> {
    unsafe { mcxt_reset(u.bcx) };
    let tag = unsafe { opt_slice(b.tag, row + 1)[row] };
    if un_heap_load(u, tag)? {
        un_emit_loaded_row(u, row as u32)?;
    }
    Ok(())
}
pub(crate) fn load_heap(
    u: &mut UnRun,
    tag: u64,
    meta: &mut UnTestMetaC,
) -> Result<(sift_pg_base::pg::PgMcxtGuard, bool), SiftError> {
    let guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(u.bcx) };
    let kept = un_heap_load(u, tag)?;
    un_fill_test_meta(u, meta);
    Ok((guard, kept))
}
pub(crate) fn test_expr(u: &mut UnRun, k: usize) -> Result<(bool, bool), SiftError> {
    let rev = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 4, p0: u.heap_test[k], p1: u.econtext, p2: u.heap_slot).try_run()?
    };
    Ok((!rev.b0, !rev.b0 && rev.u64s_0 != 0))
}
pub(crate) unsafe fn evaluate_stream(
    u: &mut UnRun,
    elems: &[bool],
    yes: &mut [bool],
    err_p: *mut *mut c_void,
    s: usize,
    row: u32,
    where_pass: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let joined = sift_agg_stream_joined(&*u.x, s as i32);
        let held = !where_pass || joined;
        let mut ev: [SiftVecC; SIFT_AGG_XELEM_COLS] = FromZeros::new_zeroed();
        let rec = u.st[s].rec;
        let nel = un_heap_elems(
            u,
            s,
            ev.as_mut_ptr(),
            if held { err_p } else { ptr::null_mut() },
        )?;
        if (*err_p).is_null() {
            let mut late: *mut *mut c_void = ptr::null_mut();
            if nel > 0 && !rec.is_null() {
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(u.bcx);
                let lp_res = palloc_cur(nel as usize * size_of::<*mut c_void>(), true);
                drop(_old_mcxt);
                late = lp_res?.cast();
                let _rv = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 3, p0: rec, p1: u.bcx, p2: ev.as_mut_ptr(), u32s_0: nel, p3: late).try_run()?;
            }
            let x = &*u.x;
            for k in 0..u.ntests as usize {
                if !(*err_p).is_null() {
                    break;
                }
                if !elems[k] || x.test[k].stream != s as i32 {
                    continue;
                }
                let mut outer: [SiftVecC; SIFT_AGG_XCMPS] = FromZeros::new_zeroed();
                let mut cell = [0u64; SIFT_AGG_XCMPS];
                let mut valid = [0u64; SIFT_AGG_XCMPS];
                for j in 0..x.test[k].ncmps as usize {
                    let typ = x.test[k].cmp[j].outer_type;
                    let rg = pg_leaf!(RootPage; i32s_0: 10, p0: u.heap_slot, i32s_2: i32::from(u.outer_att[k * SIFT_AGG_XCMPS + j])).try_run()?;
                    valid[j] = u64::from(!rg.b0);
                    if !rg.b0 {
                        cell[j] = if typ == FLOAT8OID {
                            rg.u64s_0
                        } else if typ == INT2OID {
                            ((rg.u64s_0 as i16) as i64) as u64
                        } else if typ == INT4OID {
                            ((rg.u64s_0 as i32) as i64) as u64
                        } else {
                            rg.u64s_0
                        };
                    }
                    outer[j] = SiftVecC {
                        data: ptr::addr_of_mut!(cell[j]).cast(),
                        valid: ptr::addr_of_mut!(valid[j]),
                        sel: ptr::null_mut(),
                        len: 1,
                        all_valid: false,
                        dense: true,
                        r#type: (if typ == FLOAT8OID { SVEC_F64 } else { SVEC_I64 }) as i32,
                        scale: 0,
                        dict: ptr::null(),
                        nan: ptr::null(),
                        typid: 0,
                        typlen: 0,
                        typbyval: false,
                    };
                }
                let mut rto = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 7, p0: u.tests, i32s_3: k as i32, p1: ev.as_mut_ptr(), u32s_0: nel, p2: outer.as_mut_ptr(), p3: u.fv.as_mut_ptr(), u32s_1: row, p4: late, p5: if held { err_p } else { ptr::null_mut() });
                if nel > 0 {
                    rto.try_call()?;
                }
                yes[k] = nel > 0 && rto.b2;
            }
        }
        Ok(joined)
    }
}
pub(crate) unsafe fn emit_late(
    u: &mut UnRun,
    row: u32,
    error: *mut c_void,
    groups: bool,
) -> Result<(), SiftError> {
    let mut none: [SiftVecC; SIFT_AGG_XELEM_COLS] = FromZeros::new_zeroed();
    for k in 0..u.nel as usize {
        none[k].r#type = u.st[0].etype[k] as i32;
    }
    let mut rl = ParallelJson {
        p2: none.as_mut_ptr().cast(),
        p3: error,
        i32s_3: if groups {
            UNNEST_GROUPS as i32
        } else {
            UNNEST_EXISTS as i32
        },
        b0: true,
        ..element_request(u, row)
    };
    unsafe { rl.try_call()? };
    Ok(())
}
pub(crate) fn finish_tested(u: &mut UnRun, row: u32, row_tests: bool) -> Result<(), SiftError> {
    if row_tests {
        unsafe { emit_unmatched(u, row, ptr::null_mut())? };
    } else {
        un_emit_loaded_row(u, row)?;
    }
    Ok(())
}
pub(crate) unsafe fn open_shared(
    runs: *mut UnRun,
    alone: *const bool,
    n: usize,
    snap: *mut HostSnap,
    input: *mut SiftAggInputC,
    elem: *mut SiftF1ElemSpecC,
    elems: bool,
) -> Result<*mut c_void, SiftError> {
    let mut scan: SiftF1ScanC = FromZeros::new_zeroed();
    if elems {
        scan.elem = elem;
        scan.nelem = 1;
    }
    let rso = unsafe {
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0:  cur_mcxt() , p1: snap, p2: input, p4: ptr::from_mut(&mut scan)).try_run()?
    };
    let src = rso.p2;
    for (run, &is_alone) in unsafe { opt_slice_mut(runs, n).iter_mut().zip(opt_slice(alone, n)) } {
        if !is_alone {
            run.src = src.cast();
        }
    }
    Ok(src)
}
pub(crate) unsafe fn project_arm(
    u: &UnRun,
    m: &mut F1UnnestArmMap,
    src: *mut u8,
    b: &SiftAggBatchC,
    view: &mut SiftAggBatchC,
) -> Result<*mut *const SiftF1ElemBatchC, SiftError> {
    *view = *b;
    let nc = u.r#in.ncols as usize;
    let max_col = m.col[..nc].iter().copied().max().unwrap_or(-1);
    let bcol_len = if max_col >= 0 {
        max_col as usize + 1
    } else {
        0
    };
    let bcol: *const SiftVecC = b.col.cast();
    let bcol_sl = unsafe { opt_slice(bcol, bcol_len) };
    for k in 0..nc {
        m.vcol[k] = bcol_sl[m.col[k] as usize];
    }
    view.col = m.vcol.as_mut_ptr().cast();
    let braises = core::ptr::with_exposed_provenance::<*const u64>(b.pad_40 as usize);
    if !braises.is_null() {
        let braises_sl = unsafe { opt_slice(braises, bcol_len) };
        for k in 0..nc {
            m.vraises[k] = braises_sl[m.col[k] as usize];
        }
        view.pad_40 = m.vraises.as_ptr() as usize as u64;
    }
    let elements = if u.has_elems {
        let rel =
            unsafe { pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 6, p0: src).try_run()? };
        let eb0 = unsafe { &*(*rel.p2.cast::<*const SiftF1ElemBatchC>()) };
        m.eb = *eb0;
        for k in 0..u.espec[0].nchild as usize {
            let ci = m.child[k] as usize;
            m.eb.child_data[k] = eb0.child_data[ci];
            m.eb.child_valid[k] = eb0.child_valid[ci];
        }
        m.eb_ptr = ptr::addr_of!(m.eb);
        ptr::addr_of_mut!(m.eb_ptr)
    } else {
        ptr::null_mut()
    };
    Ok(elements)
}
pub(crate) unsafe fn open_alone(
    u: &mut UnRun,
    snap: *mut HostSnap,
) -> Result<*mut c_void, SiftError> {
    let base = un_scan(u, ptr::null());
    let sc = unsafe { sift_f1_spec_scan(&base, u.spec.cast()) };
    let rso = unsafe {
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0:  cur_mcxt() , p1: snap, p2: ptr::addr_of_mut!(u.r#in), p4: ptr::from_ref(&sc).cast_mut()).try_run()?
    };
    u.src = rso.p2.cast();
    Ok(u.src.cast())
}
fn element_request(u: &mut UnRun, row: u32) -> ParallelJson {
    pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 5, p0: ptr::addr_of_mut!(u.em), p1: u.fv.as_mut_ptr(), u32s_0: row)
}
unsafe fn emit_unmatched(u: &mut UnRun, row: u32, values: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        *u.pidx = row;
        *u.eidx = NO_GATHER;
        let mut request = ParallelJson {
            p2: values,
            b1: true,
            ..element_request(u, 1)
        };
        request.try_call()
    }
}
