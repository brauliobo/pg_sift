//! `SIFT_HOST_TRY`-guarded Format 1 unnest batch processing, heap fallback and fused arms.

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use super::PathBound;
use crate::abi::pg_req::{SiftF1APgReq, f1a2_try};
use crate::abi::src::{SiftAggInputC, SiftVecC};
use crate::abi::ws::SiftF1ElemSpecC;
use crate::abi::ws::{SiftAggBatchC, SiftF1ElemBatchC, SiftF1ScanC};
use crate::amscan::pg_ops::{call1, call1_infallible};
use crate::engine::pg_unnest::{
    F1UnnestArmMap, FLOAT8OID, INT2OID, INT4OID, SIFT_AGG_XCMPS, SIFT_AGG_XELEM_COLS,
    SIFT_AGG_XSTREAMS, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_F64, SVEC_I64, SVEC_STRVIEW,
    UNNEST_EXISTS, UNNEST_GROUPS, UNNEST_JOIN, UnRun, un_scan,
};
use crate::engine::preagg_orch::SiftStrViewC;
use crate::engine::unnest_exec::{UnBatchInfoC, UnTestMetaC};
use crate::engine::{sift_agg_ext_stream, sift_agg_stream_joined};
use crate::flip5_agg_exec::gather::sift_gather_width;
use crate::host::sift_agg_elem_col_vec;
use crate::host::sift_agg_unnest_path_recheck_rows;
use crate::host::sift_un_month_column;
use crate::host::sift_unnest_count_bits;
use crate::r3_aex_ffi::unnest_leaf_ffi::sift_agg_unnest_cardinality;
use crate::r3_aex_ffi::unnest_plan_ffi::sift_un_fn_late;
use crate::r3_aex_ffi::unnest_test::CSiftAggStreamIn;
use crate::root::pg_callbacks::{
    call3, cur_mcxt, list_len, list_nth_ptr, mcxt_reset, mcxt_switch, palloc_cur,
};
use crate::store_ops::elem::sift_f1_source_units;
use crate::store_ops::zone::sift_f1_spec_scan;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::{
    host::{sift_unnest_done, sift_unnest_expand},
    shared::plan_unnest_cursor::CSiftUnnestIn,
};

use super::NO_GATHER;
use super::unnest_exec::UNNEST_BATCH_ROWS;

#[inline]
fn to_sift_vec(v: CSiftVec) -> SiftVecC {
    // SAFETY: `CSiftVec` and `SiftVecC` are identical `#[repr(C)]` mirrors of C `SiftVec`.
    const _: () = assert!(size_of::<CSiftVec>() == size_of::<SiftVecC>());
    unsafe { ptr::read(ptr::from_ref(&v).cast::<SiftVecC>()) }
}

unsafe fn un_heap_load(u: &mut UnRun, tag: u64) -> Result<bool, SiftError> {
    let n = u.heap_atts.len();
    let mut rft = SiftF1APgReq::sub(0)
        .i(1, 1)
        .i(2, 5)
        .p(0, u.src)
        .u64v(0, tag)
        .p(1, u.heap_atts.as_ptr().cast_mut().cast())
        .i(3, n as i32)
        .p(2, u.hval.as_mut_ptr().cast())
        .p(3, u.hnull.as_mut_ptr().cast());
    unsafe { f1a2_try(3, &mut rft)? };
    if !rft.b[3] {
        return Err(SiftError::Invariant {
            msg: "a row the aggregate scan keeps is there when it is read from the heap".into(),
        });
    }
    let st = unsafe { &mut *u.stats };
    st.heap_reread_rows += 1;
    let units = unsafe { sift_f1_source_units(u.src) };
    if units != u.reread_unit {
        st.grans_reread += 1;
        u.reread_unit = units;
    }
    let mut rsl = SiftF1APgReq::sub(0).i(1, 5).p(0, u.heap_slot);
    unsafe { f1a2_try(2, &mut rsl)? };
    let vals = rsl.p[1].cast::<usize>();
    let nulls = rsl.p[2].cast::<bool>();
    let natts = rsl.i32s[2] as usize;
    unsafe {
        ptr::write_bytes(nulls, 1, natts);
        for i in 0..n {
            let idx = (u.heap_atts[i] - 1) as usize;
            *vals.add(idx) = u.hval[i];
            *nulls.add(idx) = u.hnull[i];
        }
    }
    let mut rsv = SiftF1APgReq::sub(0)
        .i(1, 5)
        .p(0, u.heap_slot)
        .u(0, (tag >> 16) as u32)
        .u(1, (tag & 0xFFFF) as u32)
        .b(2, true)
        .b(3, true);
    unsafe { f1a2_try(2, &mut rsv)? };
    if u.hqual.is_null() {
        let mut rrst = SiftF1APgReq::sub(1).i(1, 1).i(2, 1).p(0, u.econtext);
        unsafe { call1_infallible(3, &mut rrst) };
        return Ok(true);
    }
    let mut rq = SiftF1APgReq::sub(0)
        .i(1, 2)
        .i(2, 1)
        .p(0, u.hqual)
        .p(1, u.econtext)
        .p(2, u.heap_slot);
    unsafe { f1a2_try(2, &mut rq)? };
    Ok(rq.b[0])
}

unsafe fn un_heap_elems(
    u: &mut UnRun,
    s: usize,
    ev: *mut SiftVecC,
    err: *mut *mut c_void,
) -> Result<u32, SiftError> {
    let st = &u.st[s];
    let (d, isnull) = if !st.arr.is_null() {
        let mut rev = SiftF1APgReq::sub(0)
            .i(1, 2)
            .i(2, 4)
            .p(0, st.arr)
            .p(1, u.econtext)
            .p(2, u.heap_slot);
        unsafe { f1a2_try(2, &mut rev)? };
        (rev.u64s[0], rev.b[0])
    } else {
        let mut rg = SiftF1APgReq::sub(10)
            .p(0, u.heap_slot)
            .i(2, i32::from(st.heap_att));
        unsafe { call3(20, &mut rg)? };
        (rg.u64s[0], rg.b[0])
    };
    if isnull {
        return Ok(0);
    }
    if !st.rec.is_null() {
        let mut rrc = SiftF1APgReq::sub(1)
            .i(1, 2)
            .i(2, 2)
            .p(0, st.rec)
            .u64v(0, d)
            .p(1, u.bcx.cast())
            .p(2, ev.cast())
            .p(3, err.cast());
        unsafe { f1a2_try(3, &mut rrc)? };
        return Ok(rrc.u32s[0]);
    }
    let mut rd = SiftF1APgReq::sub(2).i(1, 0).u64v(0, d).b(0, true);
    unsafe { call1(1, &mut rd)? };
    let nel = rd.i32s[3].max(0) as usize;
    let elems = rd.p[2].cast::<u64>();
    let nulls = rd.p[3].cast::<bool>();
    let et0 = st.etype[0];
    let el_type = unsafe { (*st.el).r#type };
    let old = unsafe { mcxt_switch(u.bcx) };
    let alloc_res = (|| -> Result<(*mut u8, *mut u64), SiftError> {
        let data = unsafe { palloc_cur(nel.max(1) * sift_gather_width(et0) + 64, true)? };
        let valid = unsafe { palloc_cur((nel / 64 + 2) * size_of::<u64>(), true)? }.cast::<u64>();
        Ok((data, valid))
    })();
    unsafe { mcxt_switch(old) };
    let (data, valid) = alloc_res?;
    unsafe {
        let v0 = &mut *ev;
        v0.r#type = et0 as c_int;
        v0.all_valid = false;
        v0.data = data.cast();
        v0.valid = valid;
        for k in 0..nel {
            if *nulls.add(k) {
                continue;
            }
            *valid.add(k >> 6) |= 1u64 << (k & 63);
            if et0 == SVEC_STRVIEW {
                let mut rt = SiftF1APgReq::sub(2).i(1, 1).u64v(0, *elems.add(k));
                call1(1, &mut rt)?;
                *data.cast::<SiftStrViewC>().add(k) =
                    SiftStrViewC::make(rt.p[1].cast(), rt.u32s[0]);
            } else {
                let raw = *elems.add(k);
                let iv = match el_type {
                    INT2OID => (raw as i16) as i64,
                    INT4OID => (raw as i32) as i64,
                    _ => raw as i64,
                };
                *data.cast::<i64>().add(k) = iv;
            }
        }
    }
    Ok(nel as u32)
}

unsafe fn un_emit_loaded_row(u: &mut UnRun, row: u32) -> Result<(), SiftError> {
    let old = unsafe { mcxt_switch(u.bcx) };
    let res = (|| -> Result<(), SiftError> {
        let mut ev: [SiftVecC; SIFT_AGG_XELEM_COLS] =
            unsafe { MaybeUninit::zeroed().assume_init() };
        for c in 0..u.nel as usize {
            ev[c].r#type = u.st[0].etype[c] as c_int;
        }
        let mut err_p: *mut c_void = ptr::null_mut();
        let err_out = if unsafe { sift_un_fn_late(u.x) } {
            ptr::from_mut(&mut err_p)
        } else {
            ptr::null_mut()
        };
        let nel = unsafe { un_heap_elems(u, 0, ev.as_mut_ptr(), err_out)? };
        if !err_p.is_null() {
            let at = if unsafe { (*u.x).elem.semi } {
                UNNEST_EXISTS
            } else {
                UNNEST_JOIN
            };
            let mut rl = SiftF1APgReq::sub(1)
                .i(1, 2)
                .i(2, 5)
                .p(0, ptr::addr_of_mut!(u.em).cast())
                .p(1, u.fv.as_mut_ptr().cast())
                .p(2, ev.as_mut_ptr().cast())
                .u(0, row)
                .p(3, err_p)
                .i(3, at as i32)
                .b(0, true);
            unsafe { f1a2_try(3, &mut rl)? };
        } else {
            let mut late: *mut *mut c_void = ptr::null_mut();
            let mut rlk = SiftF1APgReq::sub(1)
                .i(1, 2)
                .i(2, 4)
                .p(0, u.probe)
                .p(1, u.eev)
                .p(2, u.st[0].rec)
                .p(3, u.econtext)
                .p(4, u.bcx.cast())
                .p(5, ev.as_mut_ptr().cast())
                .u(0, nel)
                .p(6, ptr::from_mut(&mut late).cast());
            unsafe { f1a2_try(3, &mut rlk)? };
            let keep = rlk.p[5].cast::<u64>();
            if unsafe { (*u.x).elem.left } && unsafe { sift_unnest_count_bits(keep, 0, nel) } == 0 {
                unsafe { emit_unmatched(u, row, ev.as_mut_ptr().cast())? };
            } else {
                let mut rc = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .i(2, 5)
                    .p(0, ptr::addr_of_mut!(u.em).cast())
                    .p(1, u.fv.as_mut_ptr().cast())
                    .p(2, ev.as_mut_ptr().cast())
                    .p(3, keep.cast())
                    .u(0, nel)
                    .u(1, row)
                    .p(4, late.cast())
                    .b(2, true);
                unsafe { f1a2_try(3, &mut rc)? };
            }
        }
        Ok(())
    })();
    unsafe { mcxt_switch(old) };
    res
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

pub(super) unsafe fn prepare_batch(
    u: &mut UnRun,
    b: &SiftAggBatchC,
    eb_arr: *mut *const SiftF1ElemBatchC,
    bi: &mut UnBatchInfoC,
) -> Result<(), SiftError> {
    unsafe { (*u.stats).batches += 1 };
    if u.row_slot >= 0 {
        let mut r = SiftF1APgReq::sub(1).i(1, 2).i(2, 9).p(0, u.pipe).b(2, true);
        unsafe { f1a2_try(3, &mut r)? };
    }
    u.bs.mask.fill(0);
    u.bs.n_raw = b.n;
    *bi = UnBatchInfoC {
        n: c_int::from(b.n),
        words: (u32::from(b.n) + 63) / 64,
        ntests: u.ntests,
        nst: u.nst,
        nbq: u.nbq,
        has_where: u.has_where,
        where_flags: u.where_flags,
        has_bq: !u.bq.is_null(),
        row_tests: unsafe { (*u.x).row_tests },
        b_mask: b.mask,
        bs_mask: u.bs.mask.as_mut_ptr(),
        poison: u.poison.as_mut_ptr(),
        held: u.held.as_mut_ptr(),
        raises: b.pad_40 as usize as *const *const u64,
        bqcol: u.bqcol.as_ptr(),
        pidx: u.pidx,
        eidx: u.eidx,
        b_tags: b.tag,
        sp: [ptr::null(); SIFT_AGG_XSTREAMS],
    };
    if !eb_arr.is_null() {
        for s in 0..u.nst as usize {
            bi.sp[s] = unsafe { (*(*eb_arr.add(s))).poison };
        }
    }
    Ok(())
}

pub(super) unsafe fn evaluate_tests(
    u: &mut UnRun,
    b: &SiftAggBatchC,
    eb_arr: *mut *const SiftF1ElemBatchC,
    meta: &mut UnTestMetaC,
) -> Result<(), SiftError> {
    let words = ((b.n + 63) / 64) as usize;
    unsafe { mcxt_reset(u.bcx) };
    u.held.fill(0);
    if !eb_arr.is_null() {
        let mut ev: [[SiftVecC; SIFT_AGG_XELEM_COLS]; SIFT_AGG_XSTREAMS] =
            unsafe { MaybeUninit::zeroed().assume_init() };
        let mut sin: [CSiftAggStreamIn; SIFT_AGG_XSTREAMS] =
            unsafe { MaybeUninit::zeroed().assume_init() };
        for s in 0..u.nst as usize {
            let el = unsafe { sift_agg_ext_stream(u.x, s as c_int) };
            let ebs = unsafe { &*(*eb_arr.add(s)) };
            for k in 0..unsafe { (*el).ncols } as usize {
                ev[s][k] = to_sift_vec(unsafe {
                    sift_agg_elem_col_vec(
                        el,
                        k as c_int,
                        u.st[s].etype[k],
                        ebs.child_data[k],
                        ebs.child_valid[k],
                        ebs.layout.n_elems,
                        u.bcx.cast(),
                    )
                });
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
        let npb = unsafe { list_len(u.path_bounds) };
        for bi in 0..npb {
            let bound = unsafe { &*list_nth_ptr(u.path_bounds, bi).cast::<PathBound>() };
            let sidx = bound.stream as usize;
            let slot = bound.slot as usize;
            if bound.slot >= 0
                && slot < u.espec[sidx].nchild as usize
                && u.espec[sidx].child_type[slot] == SVEC_F64 as c_int
            {
                let stream = unsafe { &*(*eb_arr.add(sidx)) };
                unsafe {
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
        }
        for w in 0..words {
            u.poison[w] |= u.bs.mask[w] & !u.held[w];
        }
        let mut rrt = SiftF1APgReq::sub(1)
            .i(1, 2)
            .i(2, 7)
            .p(0, u.tests)
            .p(1, sin.as_ptr().cast_mut().cast())
            .p(2, b.col.cast_mut().cast())
            .p(3, u.outer_slot.as_ptr().cast_mut().cast())
            .p(4, u.held.as_ptr().cast_mut().cast())
            .p(5, u.yes.as_mut_ptr().cast())
            .p(6, u.known.as_mut_ptr().cast())
            .b(0, true);
        unsafe { f1a2_try(3, &mut rrt)? };
    }
    un_fill_test_meta(u, meta);
    Ok(())
}

pub(super) unsafe fn set_flags(
    u: &mut UnRun,
    m: &UnTestMetaC,
    len: c_int,
) -> Result<(), SiftError> {
    for k in 0..u.ntests as usize {
        if m.fneed[k] {
            u.flagv[k] = SiftVecC {
                data: u.flag_data[k].cast(),
                valid: u.flag_valid[k],
                sel: ptr::null_mut(),
                len: len as u16,
                all_valid: false,
                dense: true,
                r#type: SVEC_I64 as c_int,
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

pub(super) unsafe fn filter_batch(
    u: &mut UnRun,
    b: &SiftAggBatchC,
    eb_arr: *mut *const SiftF1ElemBatchC,
    heap: *mut u64,
    active: u32,
) -> Result<(), SiftError> {
    let words = ((b.n + 63) / 64) as usize;
    let bcol = b.col.cast::<SiftVecC>();
    if u.has_where {
        let mut keep = [0u64; SIFT_VEC_WORDS];
        let nf = unsafe { (*u.spec).nfcols } as usize;
        for i in 0..nf {
            if u.wcol[i] >= 0 {
                u.wvecs[i] = unsafe { bcol.add(u.wcol[i] as usize).cast_mut() };
            }
        }
        let mut rce = SiftF1APgReq::sub(1)
            .i(1, 2)
            .i(2, 6)
            .p(0, u.where_clause.as_mut_ptr().cast())
            .p(1, u.wvecs.as_mut_ptr().cast())
            .i(3, i32::from(b.n))
            .p(2, keep.as_mut_ptr().cast());
        unsafe { f1a2_try(3, &mut rce)? };
        for w in 0..words {
            u.bs.mask[w] &= keep[w] | if u.where_flags { !u.held[w] } else { 0 };
        }
    }
    for i in 0..u.ncols as usize {
        u.fv[i] = if u.cols[i].month {
            to_sift_vec(unsafe {
                sift_un_month_column(
                    ptr::addr_of_mut!(u.em),
                    i as c_int,
                    bcol.add(i).cast(),
                    c_int::from(b.n),
                    u.bs.mask.as_ptr(),
                    u.bcx.cast(),
                )
            })
        } else {
            unsafe { *bcol.add(i) }
        };
    }
    if !u.bq.is_null() && !eb_arr.is_null() {
        let mut card = [0i64; SIFT_VEC_LEN + 8];
        u.bs.n_raw = b.n;
        u.bs.n_active = active as u16;
        u.bs.all_active = u.bs.n_active == u.bs.n_raw;
        u.bs.has_sel = false;
        let eb0 = unsafe { &*(*eb_arr) };
        for i in 0..u.nbq as usize {
            u.bqv[i] = if u.bqcol[i] < 0 {
                to_sift_vec(unsafe {
                    sift_agg_unnest_cardinality(
                        ptr::addr_of!(eb0.layout).cast(),
                        eb0.doc_valid,
                        card.as_mut_ptr(),
                    )
                })
            } else {
                u.fv[u.bqcol[i] as usize]
            };
        }
        let mut rbq = SiftF1APgReq::sub(1)
            .i(1, 2)
            .i(2, 6)
            .p(0, u.bq)
            .p(1, ptr::addr_of_mut!(u.bs).cast())
            .b(2, true);
        unsafe { f1a2_try(3, &mut rbq)? };
        for w in 0..words {
            u.bs.mask[w] |= unsafe { *heap.add(w) };
        }
    }
    for w in 0..words {
        unsafe { (*u.stats).rows += u64::from(u.bs.mask[w].count_ones()) };
    }
    Ok(())
}

pub(super) unsafe fn emit_elements(
    u: &mut UnRun,
    eb0: &SiftF1ElemBatchC,
    fallback: *mut u64,
) -> Result<(), SiftError> {
    unsafe { mcxt_reset(u.bcx) };
    let mut ev: [SiftVecC; SIFT_AGG_XELEM_COLS] = unsafe { MaybeUninit::zeroed().assume_init() };
    for k in 0..u.nel as usize {
        ev[k] = to_sift_vec(unsafe {
            sift_agg_elem_col_vec(
                ptr::addr_of!((*u.x).elem),
                k as c_int,
                u.st[0].etype[k],
                eb0.child_data[k],
                eb0.child_valid[k],
                eb0.layout.n_elems,
                u.bcx.cast(),
            )
        });
    }
    let mut uin = CSiftUnnestIn {
        lay: ptr::addr_of!(eb0.layout).cast(),
        parent_mask: u.bs.mask.as_ptr(),
        poison: u.poison.as_ptr(),
        doc_valid: eb0.doc_valid,
        elem_mask: ptr::null(),
        left: unsafe { (*u.x).elem.left },
    };
    if !u.eev.is_null() {
        let old = unsafe { mcxt_switch(u.bcx) };
        let kp_res = unsafe {
            palloc_cur(
                (eb0.layout.n_elems as usize / 64 + 2) * size_of::<u64>(),
                true,
            )
        };
        unsafe { mcxt_switch(old) };
        let keep = kp_res?.cast::<u64>();
        let mut ree = SiftF1APgReq::sub(1)
            .i(1, 2)
            .i(2, 6)
            .p(0, u.eev)
            .p(1, ev.as_mut_ptr().cast())
            .u(0, eb0.layout.n_elems)
            .p(2, ptr::from_ref(&uin).cast_mut().cast())
            .p(3, keep.cast())
            .b(1, true);
        unsafe { f1a2_try(3, &mut ree)? };
        uin.elem_mask = keep;
    }
    let mut cur = Default::default();
    while !unsafe { sift_unnest_done(&uin, &cur) } {
        let m = unsafe {
            sift_unnest_expand(&uin, &mut cur, u.pidx, u.eidx, UNNEST_BATCH_ROWS, fallback)
        };
        if m > 0 {
            let mut rp = SiftF1APgReq::sub(1)
                .i(1, 2)
                .i(2, 5)
                .p(0, ptr::addr_of_mut!(u.em).cast())
                .p(1, u.fv.as_mut_ptr().cast())
                .p(2, ev.as_mut_ptr().cast())
                .u(0, m)
                .b(1, true);
            unsafe { f1a2_try(3, &mut rp)? };
        }
    }
    Ok(())
}

pub(super) unsafe fn emit_pairs(u: &mut UnRun, count: u32) -> Result<(), SiftError> {
    let mut rp = element_request(u, count).b(1, true);
    unsafe { f1a2_try(3, &mut rp)? };
    Ok(())
}

pub(super) unsafe fn emit_heap_row(
    u: &mut UnRun,
    b: &SiftAggBatchC,
    row: usize,
) -> Result<(), SiftError> {
    unsafe { mcxt_reset(u.bcx) };

    if unsafe { un_heap_load(u, *b.tag.add(row))? } {
        unsafe { un_emit_loaded_row(u, row as u32)? };
    }
    Ok(())
}

pub(super) unsafe fn load_heap(
    u: &mut UnRun,
    tag: u64,
    meta: &mut UnTestMetaC,
) -> Result<(*mut HostMemCtx, bool), SiftError> {
    let old = unsafe { mcxt_switch(u.bcx) };
    let kept = unsafe { un_heap_load(u, tag)? };
    un_fill_test_meta(u, meta);
    Ok((old, kept))
}

pub(super) unsafe fn test_expr(u: &mut UnRun, k: usize) -> Result<(bool, bool), SiftError> {
    let mut rev = SiftF1APgReq::sub(0)
        .i(1, 2)
        .i(2, 4)
        .p(0, u.heap_test[k])
        .p(1, u.econtext);
    unsafe { f1a2_try(2, &mut rev)? };

    Ok((!rev.b[0], !rev.b[0] && rev.u64s[0] != 0))
}

pub(super) unsafe fn evaluate_stream(
    u: &mut UnRun,
    elems: &[bool],
    yes: &mut [bool],
    err_p: *mut *mut c_void,
    s: usize,
    row: u32,
    where_pass: bool,
) -> Result<bool, SiftError> {
    let joined = unsafe { sift_agg_stream_joined(u.x, s as c_int) };
    let held = !where_pass || joined;
    let mut ev: [SiftVecC; SIFT_AGG_XELEM_COLS] = unsafe { MaybeUninit::zeroed().assume_init() };
    let rec = u.st[s].rec;
    let nel = unsafe {
        un_heap_elems(
            u,
            s,
            ev.as_mut_ptr(),
            if held { err_p } else { ptr::null_mut() },
        )?
    };

    if unsafe { (*err_p).is_null() } {
        let mut late: *mut *mut c_void = ptr::null_mut();
        if nel > 0 && !rec.is_null() {
            let old = unsafe { mcxt_switch(u.bcx) };
            let lp_res = unsafe { palloc_cur(nel as usize * size_of::<*mut c_void>(), true) };
            unsafe { mcxt_switch(old) };
            late = lp_res?.cast();
            let mut rv = SiftF1APgReq::sub(1)
                .i(1, 2)
                .i(2, 3)
                .p(0, rec)
                .p(1, u.bcx.cast())
                .p(2, ev.as_mut_ptr().cast())
                .u(0, nel)
                .p(3, late.cast());
            unsafe { f1a2_try(3, &mut rv)? };
        }
        let x = unsafe { &*u.x };
        for k in 0..u.ntests as usize {
            if !unsafe { (*err_p).is_null() } {
                break;
            }
            if !elems[k] || x.test[k].stream != s as c_int {
                continue;
            }
            let mut outer: [SiftVecC; SIFT_AGG_XCMPS] =
                unsafe { MaybeUninit::zeroed().assume_init() };
            let mut cell = [0u64; SIFT_AGG_XCMPS];
            let mut valid = [0u64; SIFT_AGG_XCMPS];
            for j in 0..x.test[k].ncmps as usize {
                let typ = x.test[k].cmp[j].outer_type;
                let mut rg = SiftF1APgReq::sub(10)
                    .p(0, u.heap_slot)
                    .i(2, i32::from(u.outer_att[k * SIFT_AGG_XCMPS + j]));
                unsafe { call3(20, &mut rg)? };
                valid[j] = u64::from(!rg.b[0]);
                if !rg.b[0] {
                    cell[j] = if typ == FLOAT8OID {
                        rg.u64s[0]
                    } else if typ == INT2OID {
                        ((rg.u64s[0] as i16) as i64) as u64
                    } else if typ == INT4OID {
                        ((rg.u64s[0] as i32) as i64) as u64
                    } else {
                        rg.u64s[0]
                    };
                }
                outer[j] = SiftVecC {
                    data: ptr::addr_of_mut!(cell[j]).cast(),
                    valid: ptr::addr_of_mut!(valid[j]),
                    sel: ptr::null_mut(),
                    len: 1,
                    all_valid: false,
                    dense: true,
                    r#type: (if typ == FLOAT8OID { SVEC_F64 } else { SVEC_I64 }) as c_int,
                    scale: 0,
                    dict: ptr::null(),
                    nan: ptr::null(),
                    typid: 0,
                    typlen: 0,
                    typbyval: false,
                };
            }
            let mut rto = SiftF1APgReq::sub(1)
                .i(1, 2)
                .i(2, 7)
                .p(0, u.tests)
                .i(3, k as i32)
                .p(1, ev.as_mut_ptr().cast())
                .u(0, nel)
                .p(2, outer.as_mut_ptr().cast())
                .p(3, u.fv.as_mut_ptr().cast())
                .u(1, row)
                .p(4, late.cast())
                .p(5, if held { err_p.cast() } else { ptr::null_mut() });
            if nel > 0 {
                unsafe { f1a2_try(3, &mut rto)? };
            }
            yes[k] = nel > 0 && rto.b[2];
        }
    }
    Ok(joined)
}

pub(super) unsafe fn emit_late(
    u: &mut UnRun,
    row: u32,
    error: *mut c_void,
    groups: bool,
) -> Result<(), SiftError> {
    let mut none: [SiftVecC; SIFT_AGG_XELEM_COLS] = unsafe { MaybeUninit::zeroed().assume_init() };
    for k in 0..u.nel as usize {
        none[k].r#type = u.st[0].etype[k] as c_int;
    }
    let mut rl = element_request(u, row)
        .p(2, none.as_mut_ptr().cast())
        .p(3, error)
        .i(
            3,
            if groups {
                UNNEST_GROUPS as i32
            } else {
                UNNEST_EXISTS as i32
            },
        )
        .b(0, true);
    unsafe { f1a2_try(3, &mut rl)? };
    Ok(())
}

pub(super) unsafe fn finish_tested(
    u: &mut UnRun,
    row: u32,
    row_tests: bool,
) -> Result<(), SiftError> {
    if row_tests {
        unsafe { emit_unmatched(u, row, ptr::null_mut())? };
    } else {
        unsafe { un_emit_loaded_row(u, row)? };
    }
    Ok(())
}

pub(super) unsafe fn open_shared(
    runs: *mut UnRun,
    alone: *const bool,
    n: usize,
    snap: *mut c_void,
    input: *mut SiftAggInputC,
    elem: *mut SiftF1ElemSpecC,
    elems: bool,
) -> Result<*mut c_void, SiftError> {
    let mut scan: SiftF1ScanC = unsafe { MaybeUninit::zeroed().assume_init() };
    if elems {
        scan.elem = elem.cast();
        scan.nelem = 1;
    }
    let mut rso = SiftF1APgReq::sub(0)
        .i(1, 1)
        .i(2, 4)
        .p(0, unsafe { cur_mcxt() }.cast())
        .p(1, snap)
        .p(2, input.cast())
        .p(4, ptr::from_mut(&mut scan).cast());
    unsafe { f1a2_try(3, &mut rso)? };
    let src = rso.p[2];
    for i in 0..n {
        if !unsafe { *alone.add(i) } {
            unsafe { (*runs.add(i)).src = src };
        }
    }

    Ok(src)
}

pub(super) unsafe fn project_arm(
    u: &UnRun,
    m: &mut F1UnnestArmMap,
    src: *mut c_void,
    b: &SiftAggBatchC,
    view: &mut SiftAggBatchC,
) -> Result<*mut *const SiftF1ElemBatchC, SiftError> {
    *view = *b;
    let bcol = b.col.cast::<SiftVecC>();
    for k in 0..u.r#in.ncols as usize {
        m.vcol[k] = unsafe { *bcol.add(m.col[k] as usize) };
    }
    view.col = m.vcol.as_mut_ptr().cast();
    let braises = b.pad_40 as usize as *const *const u64;
    if !braises.is_null() {
        for k in 0..u.r#in.ncols as usize {
            m.vraises[k] = unsafe { *braises.add(m.col[k] as usize) };
        }
        view.pad_40 = m.vraises.as_ptr() as usize as u64;
    }
    let elements = if u.has_elems {
        let mut rel = SiftF1APgReq::sub(0).i(1, 1).i(2, 6).p(0, src);
        unsafe { f1a2_try(3, &mut rel)? };
        let eb0 = unsafe { &*(*rel.p[2].cast::<*const SiftF1ElemBatchC>()) };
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

pub(super) unsafe fn open_alone(
    u: &mut UnRun,
    snap: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let base = un_scan(u, ptr::null());
    let sc = unsafe { sift_f1_spec_scan(&base, u.spec.cast()) };
    let mut rso = SiftF1APgReq::sub(0)
        .i(1, 1)
        .i(2, 4)
        .p(0, unsafe { cur_mcxt() }.cast())
        .p(1, snap)
        .p(2, ptr::addr_of_mut!(u.r#in).cast())
        .p(4, ptr::from_ref(&sc).cast_mut().cast());
    unsafe { f1a2_try(3, &mut rso)? };
    u.src = rso.p[2];

    Ok(u.src)
}

fn element_request(u: &mut UnRun, row: u32) -> SiftF1APgReq {
    SiftF1APgReq::sub(1)
        .i(1, 2)
        .i(2, 5)
        .p(0, ptr::addr_of_mut!(u.em).cast())
        .p(1, u.fv.as_mut_ptr().cast())
        .u(0, row)
}

unsafe fn emit_unmatched(u: &mut UnRun, row: u32, values: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        *u.pidx = row;
        *u.eidx = NO_GATHER;
    }
    let mut request = element_request(u, 1).p(2, values).b(1, true);
    unsafe { f1a2_try(3, &mut request) }
}
