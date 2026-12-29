use crate::f2::scope::common::check_interrupts;
use crate::f2::scope::unnest::dict_map::emit::dict_emit_pairs_inner;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::{json_raise_col, member_heap_col};
use crate::host::{
    sift_agg_gate_reads, sift_f2_pull_stats, sift_gather_width, sift_mem_used,
    sift_un_derive_clear, sift_un_emit_derive_ins, sift_un_fn_late,
};
use crate::shared::{CSiftVec, SIFT_AGG_MAX_DERIVE};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::agg::{SVEC_DICT32, SVEC_F64, SVEC_I64};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub(crate) unsafe fn emit_pairs_inner(
    u: &mut CUnRun,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    m: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !elems.is_null() && { (*elems).r#type } == SVEC_DICT32 {
            let mut handled = false;
            crate::try_status!(crate::status_of(
                err,
                dict_emit_pairs_inner(u, fact, elems, m, &mut handled)
            ));
            if handled {
                return SiftStatus::Ok;
            }
        }
        let pm_mask = u.parent_match_mask;
        if pm_mask != 0 {
            let m_u = m as usize;
            let (pidx, pipe) = (slice::from_raw_parts(u.pidx, m_u), &mut *u.pipe);
            pipe.pre_mask = pm_mask;
            let mut pm = pm_mask;
            while pm != 0 {
                let d = pm.trailing_zeros() as usize;
                pm &= pm - 1;
                let src = u.parent_match[d];
                let dst = slice::from_raw_parts_mut(u.parent_match_out[d], m_u);
                for (slot, &pi) in dst.iter_mut().zip(pidx.iter()) {
                    *slot = *src.add(pi as usize);
                }
                pipe.pre_match[d] = u.parent_match_out[d];
            }
            let st = crate::status_of(err, u_pg_un_emit_op(&mut u.em, 0, fact, elems, m, 0));
            pipe.pre_mask = 0;
            return st;
        }
        crate::status_of(err, u_pg_un_emit_op(&mut u.em, 0, fact, elems, m, 0))
    }
}
pub(crate) unsafe fn heap_flush_inner(
    u: &mut CUnRun,
    fact: *const CSiftVec,
) -> Result<(), sift_host::SiftError> {
    let mut dummy = 0u32;
    unsafe {
        u_pg_pair_buf_op(
            u.hb.as_mut_ptr().cast(),
            &u.em,
            fact,
            ptr::null(),
            ptr::null(),
            0,
            0,
            0,
            ptr::null(),
            0,
            &mut dummy,
        )
    }
}
unsafe fn heap_row_kept(
    u: &mut CUnRun,
    tid: u64,
    kept_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut found = false;
        crate::try_status!(sift_f2agg_unnest_qual(u, tid, &mut found, kept_out, err));
        {
            let gr = (*sift_f2_pull_stats(u.pull).cast::<CUnPullStats>()).granules_read;
            (*u.stats).heap_reread_rows += 1;
            (*u.stats).grans_reread += u64::from(gr != u.reread_gran);
            u.reread_gran = gr;
        }
        SiftStatus::Ok
    })
}
unsafe extern "C" fn heap_read_trampoline(
    u: *mut CUnRun,
    p: c_int,
    row: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ur = &mut *u;
        if p < ur.ncols {
            crate::status_of(err, member_heap_col(ur, p as usize, row))
        } else if ((ur.raised[(row >> 6) as usize] >> (row & 63)) & 1) != 0 {
            crate::status_of(err, json_raise_col(ur, (p - ur.ncols) as usize, row))
        } else {
            SiftStatus::Ok
        }
    }
}
unsafe fn held_row_reads(
    u: &mut CUnRun,
    row: u32,
    read_out: &mut Vec<*mut c_void>,
    any_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let nc = u.ncols as usize;
    read_out.clear();
    read_out.resize(nc + 1, ptr::null_mut());
    let mut any = false;
    for p in 0..(2 * nc) {
        if !read_out[p % nc].is_null() {
            continue;
        }
        let mut ed = ptr::null_mut();
        crate::call_host_ptr(|err| unsafe {
            crate::status_of(
                err,
                u_pg_try_col_read(u, p as i32, row, heap_read_trampoline, &mut ed),
            )
        })?;
        if !ed.is_null() {
            read_out[p % nc] = ed;
            any = true;
        }
    }
    *any_out = any;
    Ok(())
}
unsafe fn heap_next_chunk(
    u: &mut CUnRun,
    h: &mut CUHeapIter,
    ev: &mut [CSiftVec; UN_XELEM_COLS],
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        sift_mem_used(u.rmt.as_mut_ptr().cast());
        MemoryContextReset(u.ccx);
        if let Err(st) = check_interrupts(err) {
            return st;
        }
        if h.done {
            *n_out = 0;
            return SiftStatus::Ok;
        }
        let st = &*h.st;
        if st.rec.is_null() {
            let w = sift_gather_width(st.etype[0]);
            let dp = u_pg_alloc(
                u.ccx,
                ptr::null_mut(),
                0,
                VEC_LEN * w + UN_VEC_PAD,
                UN_VEC_ALIGN,
                true,
                err,
            );
            let vp = u_pg_alloc(
                u.ccx,
                ptr::null_mut(),
                0,
                (VEC_WORDS + 1) * size_of::<u64>(),
                0,
                true,
                err,
            );
            if dp.is_null() || vp.is_null() {
                return status_from_err(err);
            }
            ev[0] = FromZeros::new_zeroed();
            ev[0].r#type = st.etype[0];
            ev[0].data = dp.cast();
            ev[0].valid = vp.cast();
        }
        let mut n = 0u32;
        crate::try_status!(crate::status_of(
            err,
            u_pg_heap_next(u, h, ev.as_mut_ptr(), &mut n)
        ));
        h.done = (n as usize) < VEC_LEN;
        *n_out = n;
        SiftStatus::Ok
    })
}
unsafe fn heap_chunks(
    u: &mut CUnRun,
    fact: *const CSiftVec,
    row: u32,
    read: *const *mut c_void,
    count: bool,
    ev: &mut [CSiftVec; UN_XELEM_COLS],
    kept_out: &mut u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *kept_out = 0;
        for c in 0..(u.nel as usize) {
            ev[c].r#type = u.st[0].etype[c];
        }
        let catch_err = !u.stream_rejected.is_null() || { sift_un_fn_late(u.x) };
        let mut h = CUHeapIter {
            st: ptr::null(),
            it: ptr::null_mut(),
            done: true,
            _pad: [0; 7],
        };
        let mut ferr = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            u_pg_heap_open(u, 0, &mut h, catch_err, &mut ferr)
        ));
        if !ferr.is_null() {
            if !u.stream_rejected.is_null() {
                {
                    *u.stream_rejected = true;
                    FreeErrorData(ferr.cast());
                }
                *ok_out = false;
                return SiftStatus::Ok;
            }
            crate::try_status!(crate::status_of(err, heap_flush_inner(u, fact)));
            let kind = if (*u.x).elem.semi {
                UN_FN_EXISTS
            } else {
                UN_FN_JOIN
            };
            crate::try_status!(crate::status_of(
                err,
                u_pg_emit_late(u, fact, ev.as_ptr(), row, read, ferr, kind, -2)
            ));
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let old = u_pg_mcxt_ctx(u.ccx, 2);
        let mut st: SiftStatus;
        loop {
            let mut nel = 0u32;
            st = crate::status_of(err, heap_next_chunk(u, &mut h, ev, &mut nel));
            if st != SiftStatus::Ok || nel == 0 {
                break;
            }
            let mut keep = ptr::null();
            let mut late: *mut *mut c_void = ptr::null_mut();
            st = crate::status_of(
                err,
                u_pg_heap_late_keep(u, ev.as_mut_ptr(), nel, &mut keep, &mut late),
            );
            if st != SiftStatus::Ok {
                break;
            }
            if count {
                for k in 0..(nel as usize) {
                    let has_l = !late.is_null() && !(*late.add(k)).is_null();
                    let ok_k = keep.is_null() || ((*keep.add(k >> 6) >> (k & 63)) & 1) != 0;
                    *kept_out += u32::from(has_l || ok_k);
                }
            } else {
                let mut added = 0u32;
                st = crate::status_of(
                    err,
                    u_pg_pair_buf_op(
                        u.hb.as_mut_ptr().cast(),
                        &u.em,
                        fact,
                        ev.as_ptr(),
                        keep,
                        nel,
                        row,
                        0,
                        late,
                        2,
                        &mut added,
                    ),
                );
                if st != SiftStatus::Ok {
                    break;
                }
                *kept_out += added;
            }
        }
        u_pg_mcxt_ctx(old, 2);
        crate::try_status!(st);
        *ok_out = true;
        SiftStatus::Ok
    })
}
#[inline]
unsafe fn pair_buf_push_none(
    u: &mut CUnRun,
    fact: *const CSiftVec,
    row: u32,
) -> Result<(), sift_host::SiftError> {
    let mut dummy = 0u32;
    unsafe {
        u_pg_pair_buf_op(
            u.hb.as_mut_ptr().cast(),
            &u.em,
            fact,
            ptr::null(),
            ptr::null(),
            0,
            row,
            UN_GATHER_NONE,
            ptr::null(),
            1,
            &mut dummy,
        )
    }
}
unsafe fn heap_emit(
    u: &mut CUnRun,
    fact: *const CSiftVec,
    row: u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut ev: [CSiftVec; UN_XELEM_COLS] = FromZeros::new_zeroed();
        let (mut kept, mut ok) = (0u32, false);
        crate::try_status!(crate::status_of(
            err,
            heap_chunks(
                u,
                fact,
                row,
                ptr::null(),
                false,
                &mut ev,
                &mut kept,
                &mut ok
            )
        ));
        if ok && (*u.x).elem.left && kept == 0 {
            crate::try_status!(crate::status_of(err, pair_buf_push_none(u, fact, row)));
        }
        SiftStatus::Ok
    })
}
struct HeapRowCb {
    u: *mut CUnRun,
    fact: *const CSiftVec,
    row: u32,
    whole: bool,
    st: SiftStatus,
}
unsafe extern "C" fn heap_row_run_cb(arg: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let hr = &mut *arg.cast::<HeapRowCb>();
        let u = &mut *hr.u;
        hr.st = if !hr.whole {
            let s1 = crate::status_of(err, heap_emit(u, hr.fact, hr.row));
            if s1 != SiftStatus::Ok {
                s1
            } else {
                crate::status_of(err, heap_flush_inner(u, hr.fact))
            }
        } else {
            *u.pidx = hr.row;
            *u.eidx = UN_GATHER_NONE;
            emit_pairs_inner(u, hr.fact, ptr::null(), 1, err)
        };
        hr.st
    }
}
unsafe fn heap_pairs(
    u: &mut CUnRun,
    fact: *const CSiftVec,
    row: u32,
    read: *const *mut c_void,
    whole: bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if read.is_null() {
            if whole {
                return crate::status_of(err, pair_buf_push_none(u, fact, row));
            }
            return crate::status_of(err, heap_emit(u, fact, row));
        }
        crate::try_status!(crate::status_of(err, heap_flush_inner(u, fact)));
        let mut ev: [CSiftVec; UN_XELEM_COLS] = FromZeros::new_zeroed();
        let (mut kept, mut ok) = (0u32, whole);
        if !whole {
            crate::try_status!(crate::status_of(
                err,
                heap_chunks(u, fact, row, read, true, &mut ev, &mut kept, &mut ok)
            ));
        }
        let left = (*u.x).elem.left;
        if whole || (ok && (kept > 0 || left)) {
            let di = sift_un_emit_derive_ins(&u.em);
            let mut gon = [false; SIFT_AGG_MAX_DERIVE];
            let mut on = [true; SIFT_AGG_MAX_DERIVE];
            let mut lazy_vec: Vec<bool> = Vec::new();
            let (x, pipe_ext) = (&*u.x, &*(*(*u.pipe).spec).ext);
            let lazy_ptr = if x.row_tests && !pipe_ext.jexpr.is_null() {
                lazy_vec.resize(u.ncols.max(1) as usize, false);
                for (i, slot) in lazy_vec.iter_mut().enumerate().take(u.ncols as usize) {
                    let c = &*u.cols.add(i);
                    *slot = c.member && c.length;
                }
                lazy_vec.as_ptr()
            } else {
                ptr::null()
            };
            let mut lje = false;
            let mut g =
                sift_un_late_row_gate(u.pipe, &di, read, lazy_ptr, gon.as_mut_ptr(), &mut lje);
            let mut hr = HeapRowCb {
                u: u as *mut CUnRun,
                fact,
                row,
                whole,
                st: SiftStatus::Ok,
            };
            if lje || sift_agg_gate_reads(&g) {
                crate::try_status!(crate::status_of(
                    err,
                    u_pg_pipe_gated(u, &mut g, read, lje, heap_row_run_cb, (&raw mut hr).cast())
                ));
                crate::try_status!(hr.st);
            }
            sift_un_derive_clear(&di, read.cast(), on.as_mut_ptr());
            if !g.raise_groups {
                let mut g2: crate::shared::CSiftAggPipeGate = FromZeros::new_zeroed();
                g2.derive_on = on.as_ptr();
                crate::try_status!(crate::status_of(
                    err,
                    u_pg_pipe_gated(
                        u,
                        &mut g2,
                        ptr::null(),
                        false,
                        heap_row_run_cb,
                        (&raw mut hr).cast()
                    )
                ));
                crate::try_status!(hr.st);
            }
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn emit_heap_row_inner(
    u: &mut CUnRun,
    fact: *const CSiftVec,
    tid: u64,
    row: u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let rmt_root = un_rmt_root_cx(u);
        let old = u_pg_mcxt_ctx(rmt_root, 2);
        let mut kept = false;
        let mut st = crate::status_of(err, heap_row_kept(u, tid, &mut kept));
        if st == SiftStatus::Ok && kept {
            let rt = (*u.x).row_tests;
            if rt {
                for p in 0..(2 * u.ncols as usize) {
                    st = if p < u.ncols as usize {
                        crate::status_of(err, member_heap_col(u, p, row))
                    } else if ((u.raised[(row >> 6) as usize] >> (row & 63)) & 1) != 0 {
                        crate::status_of(err, json_raise_col(u, p - u.ncols as usize, row))
                    } else {
                        SiftStatus::Ok
                    };
                    if st != SiftStatus::Ok {
                        break;
                    }
                }
                if st == SiftStatus::Ok {
                    st = crate::status_of(err, heap_pairs(u, fact, row, ptr::null(), false));
                }
            } else {
                let mut reads: Vec<*mut c_void> = Vec::new();
                let mut any = false;
                st = crate::status_of(err, held_row_reads(u, row, &mut reads, &mut any));
                if st == SiftStatus::Ok {
                    let rp = if any { reads.as_ptr() } else { ptr::null() };
                    st = crate::status_of(err, heap_pairs(u, fact, row, rp, false));
                }
            }
        }
        u_pg_mcxt_ctx(old, 2);
        MemoryContextResetOnly(rmt_root);
        st
    })
}
#[inline]
fn need_met(xt: &crate::shared::CSiftAggXTest, yes: bool, known: bool) -> bool {
    xt.need == 0
        || if xt.need == 1 {
            yes
        } else if xt.nullable {
            known && !yes
        } else {
            !yes
        }
}
unsafe fn heap_flags(
    u: &mut CUnRun,
    row: u32,
    is_where: bool,
    yes: &mut [bool; UN_XTESTS],
    known: &mut [bool; UN_XTESTS],
    ferr: &mut *mut c_void,
    err_stage: &mut c_int,
    groups_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *groups_out = false;
        let x = &*u.x;
        let nt = u.ntests.max(0) as usize;
        let mut outer: [[CSiftVec; UN_XCMPS]; UN_XTESTS] = FromZeros::new_zeroed();
        let mut cell_i = [[0i64; UN_XCMPS]; UN_XTESTS];
        let mut cell_f = [[0.0f64; UN_XCMPS]; UN_XTESTS];
        let mut valid = [[0u64; UN_XCMPS]; UN_XTESTS];
        let mut elems = [false; UN_XTESTS];
        let mut streams = [false; UN_XSTREAMS];
        let vet_slot = u.vet.slot;
        for k in 0..nt {
            let xt = &x.test[k];
            if (xt.need != 0) != is_where {
                continue;
            }
            known[k] = true;
            yes[k] = false;
            if !u.heap_test[k].is_null() {
                let (mut ok_v, mut iv, mut fv) = (false, 0i64, 0.0f64);
                crate::try_status!(crate::status_of(
                    err,
                    u_pg_heap_val(
                        u.heap_test[k].cast(),
                        u.econtext.cast(),
                        ptr::null_mut(),
                        0,
                        0,
                        &mut ok_v,
                        &mut iv,
                        &mut fv
                    )
                ));
                known[k] = ok_v;
                yes[k] = ok_v && iv != 0;
                if is_where && !need_met(xt, yes[k], known[k]) {
                    return SiftStatus::Ok;
                }
                continue;
            }
            elems[k] = true;
            streams[xt.stream as usize] = true;
            for c in 0..(xt.ncmps.max(0) as usize) {
                let t = xt.cmp[c].outer_type;
                let mut ok_v = false;
                crate::try_status!(crate::status_of(
                    err,
                    u_pg_heap_val(
                        ptr::null_mut(),
                        ptr::null_mut(),
                        vet_slot.cast(),
                        u.outer_att[k * UN_XCMPS + c],
                        t,
                        &mut ok_v,
                        &mut cell_i[k][c],
                        &mut cell_f[k][c]
                    )
                ));
                valid[k][c] = u64::from(ok_v);
                let mut ov = CSiftVec::default();
                ov.data = if t == UN_OID_FLOAT8 {
                    (&raw mut cell_f[k][c]).cast()
                } else {
                    (&raw mut cell_i[k][c]).cast()
                };
                ov.valid = &raw mut valid[k][c];
                ov.len = 1;
                ov.dense = true;
                ov.r#type = if t == UN_OID_FLOAT8 {
                    SVEC_F64
                } else {
                    SVEC_I64
                };
                outer[k][c] = ov;
            }
        }
        for s in 0..(u.nst.max(0) as usize) {
            if !streams[s] {
                continue;
            }
            let mut joined = false;
            for k in 0..nt {
                if x.test[k].stream == s as i32 && x.test[k].joined {
                    joined = true;
                }
            }
            let mut ev: [CSiftVec; UN_XELEM_COLS] = FromZeros::new_zeroed();
            let mut h = CUHeapIter {
                st: ptr::null(),
                it: ptr::null_mut(),
                done: true,
                _pad: [0; 7],
            };
            let catch = !is_where || joined;
            crate::try_status!(crate::status_of(
                err,
                u_pg_heap_open(u, s as i32, &mut h, catch, ferr)
            ));
            while ferr.is_null() {
                let mut nel = 0u32;
                crate::try_status!(crate::status_of(
                    err,
                    heap_next_chunk(u, &mut h, &mut ev, &mut nel)
                ));
                if nel == 0 {
                    break;
                }
                let late = if !u.st[s].rec.is_null() {
                    let lp = u_pg_alloc(
                        u.ccx,
                        ptr::null_mut(),
                        0,
                        (nel as usize) * size_of::<*mut c_void>(),
                        0,
                        true,
                        err,
                    )
                    .cast::<*mut c_void>();
                    if lp.is_null() {
                        return status_from_err(err);
                    }
                    crate::try_status!(crate::status_of(
                        err,
                        u_pg_recfn_values(u.st[s].rec, u.ccx, ev.as_mut_ptr(), nel, lp)
                    ));
                    lp
                } else {
                    ptr::null_mut()
                };
                for k in 0..nt {
                    if !ferr.is_null() {
                        break;
                    }
                    if elems[k] && x.test[k].stream == s as i32 && !yes[k] {
                        crate::try_status!(crate::status_of(
                            err,
                            u_pg_row_test_one(
                                u.tests,
                                k as i32,
                                ev.as_ptr(),
                                nel,
                                outer[k].as_ptr(),
                                u.fv,
                                row,
                                late,
                                catch,
                                ferr,
                                &mut yes[k]
                            )
                        ));
                    }
                }
            }
            if !ferr.is_null() {
                let mut stg = -1i32;
                for k in 0..nt {
                    if elems[k] && x.test[k].stream == s as i32 {
                        let sv = if x.test[k].stage >= 0 {
                            x.test[k].stage
                        } else {
                            x.td_after
                        };
                        if stg < 0 || sv < stg {
                            stg = sv;
                        }
                    }
                }
                *err_stage = stg;
                *groups_out = !joined;
                return SiftStatus::Ok;
            }
            if is_where {
                for k in 0..nt {
                    if x.test[k].need != 0
                        && x.test[k].stream == s as i32
                        && !need_met(&x.test[k], yes[k], known[k])
                    {
                        return SiftStatus::Ok;
                    }
                }
            }
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn emit_test_heap_row_inner(
    u: &mut CUnRun,
    tid: u64,
    row: u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let rmt_root = un_rmt_root_cx(u);
        let old = u_pg_mcxt_ctx(rmt_root, 2);
        let mut yes = [false; UN_XTESTS];
        let mut known = [false; UN_XTESTS];
        let (mut kept, mut groups, mut ferr, mut estg) = (false, false, ptr::null_mut(), -1i32);
        let mut reads: Vec<*mut c_void> = Vec::new();
        let mut any_read = false;
        let mut st = crate::status_of(err, heap_row_kept(u, tid, &mut kept));
        let nt = u.ntests.max(0) as usize;
        let x = &*u.x;
        if st == SiftStatus::Ok && kept {
            let mut ig = false;
            st = heap_flags(
                u, row, true, &mut yes, &mut known, &mut ferr, &mut estg, &mut ig, err,
            );
        }
        if st == SiftStatus::Ok && kept && ferr.is_null() {
            for k in 0..nt {
                if !need_met(&x.test[k], yes[k], known[k]) {
                    kept = false;
                    break;
                }
            }
        }
        if st == SiftStatus::Ok && kept && ferr.is_null() {
            st = heap_flags(
                u,
                row,
                false,
                &mut yes,
                &mut known,
                &mut ferr,
                &mut estg,
                &mut groups,
                err,
            );
        }
        if st == SiftStatus::Ok && kept {
            st = crate::status_of(err, held_row_reads(u, row, &mut reads, &mut any_read));
        }
        let read_p = if any_read {
            reads.as_ptr()
        } else {
            ptr::null()
        };
        if st == SiftStatus::Ok && kept && !ferr.is_null() {
            let mut none: [CSiftVec; UN_XELEM_COLS] = FromZeros::new_zeroed();
            let el0 = &*u.st[0].el;
            for c in 0..(u.nel.max(0) as usize) {
                none[c].r#type = u.st[0].etype[c];
                if none[c].r#type == SVEC_DATUM {
                    none[c].typid = el0.col_type[c];
                    let mut al: core::ffi::c_char = 0;
                    st = crate::status_of(
                        err,
                        u_pg_type_meta(
                            none[c].typid,
                            &mut none[c].typlen,
                            &mut none[c].typbyval,
                            &mut al,
                        ),
                    );
                    if st != SiftStatus::Ok {
                        break;
                    }
                }
            }
            if st == SiftStatus::Ok {
                let kind = if groups { UN_FN_GROUPS } else { UN_FN_EXISTS };
                st = crate::status_of(
                    err,
                    u_pg_emit_late(u, u.fv, none.as_ptr(), row, read_p, ferr, kind, estg),
                );
            }
            kept = false;
        }
        if st == SiftStatus::Ok && kept {
            for k in 0..nt {
                *u.flag_data[k].add(row as usize) = i64::from(yes[k]);
                let kv = u64::from(!x.test[k].nullable || known[k]);
                *u.flag_valid[k].add((row >> 6) as usize) |= kv << (row & 63);
            }
            st = crate::status_of(err, heap_pairs(u, u.fv, row, read_p, x.row_tests));
        }
        u_pg_mcxt_ctx(old, 2);
        MemoryContextResetOnly(rmt_root);
        st
    })
}
