//! Direct Rust-to-Rust and `SIFT_HOST_TRY`-guarded PG-exported implementations
//! of `leaf_q` / `leaf_op` under `#[cfg(feature = "host-pg")]`.
//!
//! Eliminates ~1,200 C LOC of Rust->C->Rust bounce dispatchers previously in
//! `agg_exec_leaf_{ops,pg,two}.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::group::abi::{CAggSet, CSiftAggGroup};
use crate::agg::exec::leaf::SiftAggLeafArgs;
use crate::agg::exec::spill::group_abi::SIFT_TSLOT_INLINE;
use crate::bm25::pg_a::host_ranges::BufFileCreateTemp;
use crate::bm25::pg_b::pg_syms::{
    tuplesort_end, tuplesort_performsort, tuplestore_begin_heap, tuplestore_puttupleslot,
};
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::abi::pg_sys::{
        ExecDropSingleTupleTableSlot, FunctionCall2Coll, MemoryContextAllocZero,
        cstring_to_text_with_len, datumCopy, datumGetSize, get_typlenbyval, int64_to_numeric,
        sift_pwt_try_call, varstr_cmp,
    },
    pg::externs::{CurrentMemoryContext, MemoryContextReset, pfree},
};

unsafe extern "C" {
    fn BufFileReadMaybeEOF(file: *mut c_void, ptr: *mut c_void, size: usize, eof_ok: bool)
    -> usize;
    fn PrefetchBuffer(reln: *mut c_void, forknum: c_int, blocknum: u32);
    fn sift_spill_put(s: *mut c_void, part: u32, tag: u64, bytes: *const c_void, len: u32);
}

#[inline]
unsafe fn try_pg_err<F: FnOnce()>(err: *mut SiftErrBuf, f: F) -> SiftStatus {
    struct LeafTryCtx<F> {
        f: *mut Option<F>,
    }
    unsafe extern "C" fn tramp<F: FnOnce()>(p: *mut c_void) {
        // SAFETY: `p` points to stack `LeafTryCtx<F>` with zero Drop locals across the C call.
        unsafe {
            let ctx = &mut *p.cast::<LeafTryCtx<F>>();
            if let Some(func) = (*ctx.f).take() {
                func();
            }
        }
    }
    let saved = unsafe { CurrentMemoryContext };
    let mut slot = Some(f);
    let mut ctx = LeafTryCtx { f: &raw mut slot };
    let st = unsafe { sift_pwt_try_call(tramp::<F>, (&raw mut ctx).cast(), err) };
    unsafe {
        if CurrentMemoryContext != saved {
            CurrentMemoryContext = saved;
        }
    }
    st
}

#[inline]
unsafe fn run_leaf_dist_op(op: u32, a: &mut SiftAggLeafArgs) {
    use crate::agg::exec::{pipe::pg_exec, vexpr::host as shells};
    let (p0, p1, p2, p3) = (a.p[0], a.p[1], a.p[2], a.p[3]);
    let (u0, u1) = (a.u[0], a.u[1]);
    // SAFETY: caller runs inside `try_pg_err` (`SIFT_HOST_TRY`).
    unsafe {
        match (op, u0) {
            (18, 0) => a.p[1] = pg_exec::sift_du64_create(p0, u1).cast(),
            (18, 1) => a.u[2] = u64::from(pg_exec::sift_du64_add(p0.cast(), p1.cast(), u1 as u32)),
            (18, 2) => pg_exec::sift_du64_each(p0.cast(), p1.cast(), p2),
            (18, 3) => pg_exec::sift_du64_free(p0.cast()),
            (19, 0) => a.p[1] = pg_exec::sift_du64g_create(p0, u1).cast(),
            (19, 1) => {
                a.u[2] = u64::from(pg_exec::sift_du64g_add_batch(
                    p0.cast(),
                    p1.cast(),
                    p2.cast(),
                    u1 as u32,
                ));
            }
            (19, 2) => pg_exec::sift_du64g_pairs(p0.cast(), p1.cast(), p2),
            (19, 3) => {
                pg_exec::sift_du64g_set_budget(p0.cast(), u1);
                pg_exec::sift_du64g_groups(p0.cast(), p1.cast(), p2);
            }
            (19, 4) => pg_exec::sift_du64g_free(p0.cast()),
            (19, 5) => {
                let b = pg_exec::sift_du64g_bytes(p0.cast());
                pg_exec::sift_du64g_set_budget(p0.cast(), b);
                pg_exec::sift_du64g_pairs(p0.cast(), p1.cast(), p2);
            }
            (20, 0) => a.p[1] = shells::sift_dictseen_create(p0, u1).cast(),
            (20, 1) => {
                a.u[2] = u64::from(shells::sift_dictseen_batch(
                    p0.cast(),
                    p1.cast(),
                    p2.cast(),
                    p3.cast(),
                    a.p[4].cast(),
                    u1 as u16,
                    a.p[5].cast(),
                    a.p[6],
                ));
            }
            (20, 2) => shells::sift_dictseen_part(p0.cast(), p1.cast(), p2.cast(), p3),
            (20, 3) => {
                let mut n = 0u64;
                a.u[1] = u64::from(shells::sift_dictseen_exact(
                    p0.cast(),
                    p1.cast(),
                    p2,
                    &raw mut n,
                ));
                a.u[2] = n;
            }
            (20, 4) => shells::sift_dictseen_drain(p0.cast(), p1.cast(), p2),
            (21, 0) => {
                a.u[4] = u64::from(pg_exec::sift_tiered_add_slow(
                    p0,
                    u1,
                    p1.cast(),
                    p2.cast(),
                    p3.cast(),
                    a.u[2] as u32,
                    a.u[3],
                ));
            }
            (21, 1) => pg_exec::sift_tiered_drain_acc(p0.cast(), p1.cast(), p2.cast(), p3),
            (21, 2) => pg_exec::sift_tiered_free(p0.cast()),
            _ => {}
        }
    }
}

#[inline]
unsafe fn run_leaf_op_direct(op: u32, a: &mut SiftAggLeafArgs) {
    // SAFETY: invoked inside `try_pg_err` (`SIFT_HOST_TRY`) with `saved_cx` restored on exit.
    unsafe {
        match op {
            2 => {
                let mut tl = 0i16;
                let mut bv = false;
                get_typlenbyval(a.u[0] as u32, &raw mut tl, &raw mut bv);
                a.i[0] = i64::from(tl);
                a.u[1] = u64::from(bv);
            }
            3 => {
                if !a.p[0].is_null() {
                    CurrentMemoryContext = a.p[0].cast();
                }
                a.u[2] = datumCopy(a.u[0], a.u[1] != 0, a.i[0] as i16 as c_int);
            }
            4 => a.u[2] = datumGetSize(a.u[0], a.u[1] != 0, a.i[0] as i16 as c_int) as u64,
            5 => {
                if !a.p[0].is_null() {
                    CurrentMemoryContext = a.p[0].cast();
                }
                a.u[1] = cstring_to_text_with_len(a.p[1].cast(), a.u[0] as c_int) as usize as u64;
            }
            6 => a.u[2] = BufFileReadMaybeEOF(a.p[0], a.p[1], a.u[0] as usize, a.u[1] != 0) as u64,
            8 => {
                a.p[2] = crate::agg::exec::abi::handles::sift_tarena_resize(
                    a.p[0].cast(),
                    a.p[1],
                    a.u[0] as usize,
                    a.u[1] as usize,
                );
            }
            13 => tuplesort_performsort(a.p[0]),
            14 => tuplesort_end(a.p[0]),
            16 => match a.u[0] {
                0 => {
                    a.u[1] = u64::from(crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_equal(
                        a.p[0].cast(),
                        a.i[0] as c_int,
                        a.p[1].cast(),
                        a.p[2].cast(),
                    ));
                }
                1 => crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_put(
                    a.p[0].cast(),
                    a.i[0] as c_int,
                    a.i[1],
                    a.p[1].cast(),
                ),
                2 => {
                    a.i[1] = crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_get(
                        a.p[0].cast(),
                        a.i[0] as c_int,
                        a.p[1].cast(),
                    );
                }
                4 => crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_resolve(
                    a.p[0].cast(),
                    a.p[1].cast(),
                    a.p[2].cast(),
                    a.u[1] as u32,
                ),
                _ => {}
            },
            17 => match a.u[0] {
                0 => crate::agg::exec::generic::exports::agg_gen_state_put(
                    a.p[0],
                    a.i[0] as c_int,
                    a.p[1],
                    a.p[2],
                ),
                1 => {
                    a.p[4] = crate::agg::exec::generic::exports::agg_gen_state_take(
                        a.p[0],
                        a.i[0] as c_int,
                        a.p[1],
                        a.p[2],
                        a.p[3].cast(),
                    )
                    .cast_mut()
                    .cast();
                }
                2 => crate::agg::exec::generic::exports::agg_gen_restart(a.p[0]),
                3 => crate::agg::exec::generic::exports::agg_gen_release(a.p[0]),
                4 => crate::agg::exec::generic::exports::agg_gen_fold(
                    a.p[0],
                    a.i[0] as c_int,
                    a.p[1],
                    a.p[2].cast(),
                    a.u[1] as u16,
                ),
                _ => {}
            },
            18..=21 => run_leaf_dist_op(op, a),
            24 => crate::agg::exec::vexpr::dkey::sift_dkey_vec(
                a.p[0].cast(),
                a.p[1].cast(),
                a.u[0] as u32,
                ptr::null(),
            ),
            26 => match a.u[0] {
                0 => {
                    let g = &*a.p[0].cast::<CSiftAggGroup>();
                    let set = &mut *a.p[1].cast::<CAggSet>();
                    CurrentMemoryContext = g.cx.cast();
                    let tlht = MemoryContextAllocZero(
                        g.cx.cast(),
                        size_of::<crate::agg::exec::abi::vec::CSiftTwoLevelHT>(),
                    );
                    set.tlht = tlht;
                    crate::agg::exec::vexpr::host::sift_tlht_init_from_ht(
                        tlht.cast(),
                        (&raw const set.shape).cast(),
                        (&raw mut set.ht).cast(),
                    );
                }
                1 => {
                    let g = &*a.p[0].cast::<CSiftAggGroup>();
                    let set = &mut *a.p[1].cast::<CAggSet>();
                    CurrentMemoryContext = g.cx.cast();
                    set.spill = crate::r3_apv_ffi::core_a::ht_pg::sift_gspill_new(
                        (&raw const set.shape).cast(),
                        a.u[1],
                    );
                }
                2 => {
                    let set = &*a.p[0].cast::<CAggSet>();
                    let _ = crate::agg::exec::vexpr::host::sift_tlht_evict_coldest(
                        set.tlht.cast(),
                        set.spill,
                        a.u[1],
                    );
                }
                3 => {
                    let set = &*a.p[0].cast::<CAggSet>();
                    crate::agg::exec::vexpr::host::sift_tlht_flush_to_spill(
                        set.tlht.cast(),
                        set.spill,
                        false,
                    );
                }
                4 => {
                    let set = &mut *a.p[0].cast::<CAggSet>();
                    crate::agg::exec::hash::twolevel::sift_tlht_destroy(set.tlht.cast());
                    pfree(set.tlht);
                    set.tlht = ptr::null_mut();
                }
                5 => crate::r3_apv_ffi::core_a::ht_pg::sift_gspill_put_ht(a.p[0], a.p[1].cast()),
                6 => {
                    a.p[1] = crate::r3_apv_ffi::core_a::ht_pg::sift_gspill_iter_begin(
                        a.p[0],
                        a.u[1],
                        a.u[2] != 0,
                    )
                }
                7 => {
                    a.p[1] = crate::r3_apv_ffi::core_a::ht_pg::sift_gspill_iter_next(a.p[0])
                        .cast_mut()
                        .cast()
                }
                8 => crate::r3_apv_ffi::core_a::ht_pg::sift_gspill_iter_end(a.p[0]),
                9 => crate::r3_apv_ffi::core_a::ht_pg::sift_gspill_flush(a.p[0]),
                _ => {}
            },
            28 => {
                let _ = crate::r3_apv_ffi::core_a::group_node::group_grouped_slots(
                    a.p[0].cast(),
                    a.p[1].cast(),
                    a.u[0] as u16,
                    a.p[2].cast(),
                );
            }
            29 => crate::r3_apv_ffi::core_a::group_node::group_presize_set(
                a.p[0].cast(),
                a.p[1].cast(),
            ),
            31 => {
                let g = &*a.p[0].cast::<CSiftAggGroup>();
                let cx = crate::agg::exec::abi::pg_sys::AllocSetContextCreateInternal(
                    g.cx.cast(),
                    c"sift agg group rows".as_ptr(),
                    0,
                    1024,
                    8192,
                );
                CurrentMemoryContext = cx.cast();
                a.p[2] = cx.cast();
                a.p[1] = MemoryContextAllocZero(cx.cast(), a.u[0] as usize);
                a.p[3] = MemoryContextAllocZero(cx.cast(), (a.i[0] as usize) * (a.u[1] as usize));
                a.p[4] = crate::agg::exec::abi::pg_sys::MemoryContextAlloc(
                    cx.cast(),
                    (a.i[0] as usize) * (a.u[2] as usize),
                );
                a.p[5] = MemoryContextAllocZero(
                    cx.cast(),
                    (a.i[1].max(1) as usize) * size_of::<*mut c_void>(),
                );
                a.p[6] = MemoryContextAllocZero(
                    cx.cast(),
                    (a.i[2].max(1) as usize) * size_of::<*mut c_void>(),
                );
            }
            36 => {
                if a.u[0] == 0 {
                    crate::r3_apv_ffi::core_a::group_node::sift_agg_group_finish(a.p[0].cast());
                } else {
                    a.u[1] = u64::from(crate::r3_apv_ffi::core_a::group_node::sift_agg_group_next(
                        a.p[0].cast(),
                        a.p[1].cast(),
                        a.p[2].cast(),
                    ));
                }
            }
            47 => {
                let part_io = a.p[1].cast::<*mut c_void>();
                CurrentMemoryContext = a.p[0].cast();
                if (*part_io).is_null() {
                    *part_io = tuplestore_begin_heap(false, false, a.i[0] as c_int);
                }
                tuplestore_puttupleslot(*part_io, a.p[2]);
            }
            53 => {
                a.i[2] = i64::from(varstr_cmp(
                    a.p[0].cast(),
                    a.i[0] as c_int,
                    a.p[1].cast(),
                    a.i[1] as c_int,
                    a.u[0] as u32,
                ));
            }
            54 => {
                a.i[0] = i64::from(FunctionCall2Coll(a.p[0], a.u[0] as u32, a.u[1], a.u[2]) as i32);
            }
            56 => {
                let next_fn: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool =
                    *a.p[0].cast::<unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool>();
                a.u[0] = u64::from(next_fn(a.p[0], a.p[1]));
            }
            57 => match a.u[0] {
                0 => {
                    a.p[2] = crate::agg::exec::win::spill_run::sift_win_spill_begin(
                        a.p[0].cast(),
                        a.p[1].cast(),
                        a.u[1],
                    )
                    .cast()
                }
                1 => crate::agg::exec::win::spill_run::sift_win_spill_put(
                    a.p[0].cast(),
                    a.u[1],
                    a.p[1].cast(),
                    a.p[2].cast(),
                ),
                2 => crate::agg::exec::win::spill_run::sift_win_spill_sort(a.p[0].cast()),
                _ => {
                    a.u[2] = u64::from(crate::agg::exec::win::spill_run::sift_win_spill_read(
                        a.p[0].cast(),
                        a.u[1] as u16,
                        a.p[1].cast(),
                    ));
                }
            },
            75 => match a.u[0] {
                0 => {
                    a.p[1] = crate::agg::exec::abi::handles::sift_spill_create(
                        a.p[0].cast(),
                        a.u[1] as u32,
                    )
                    .cast();
                }
                1 => {
                    crate::agg::exec::abi::handles::sift_spill_rewind(a.p[0].cast(), a.u[1] as u32)
                }
                2 => {
                    let mut h = 0u64;
                    let mut len = 0u32;
                    a.u[4] = u64::from(crate::agg::exec::abi::handles::sift_spill_get_in(
                        a.p[0].cast(),
                        a.u[1] as u32,
                        &raw mut h,
                        a.p[1].cast(),
                        a.p[2].cast(),
                        &raw mut len,
                    ));
                    a.u[2] = h;
                    a.u[3] = u64::from(len);
                }
                _ => sift_spill_put(a.p[0], a.u[1] as u32, a.u[2], a.p[1], a.u[3] as u32),
            },
            80 => {
                let spec = &*a.p[0].cast::<crate::agg::exec::abi::spec::CSiftAggSpec>();
                let os = crate::agg::exec::abi::pg_sys::MemoryContextAlloc(
                    a.p[1].cast(),
                    size_of::<crate::agg::exec::abi::spec::CSiftAggSpec>(),
                )
                .cast::<crate::agg::exec::abi::spec::CSiftAggSpec>();
                let naggs = spec.naggs.max(1) as usize;
                let oa = crate::agg::exec::abi::pg_sys::MemoryContextAlloc(
                    a.p[1].cast(),
                    naggs * size_of::<crate::agg::exec::abi::spec::CSiftAggCall>(),
                )
                .cast::<crate::agg::exec::abi::spec::CSiftAggCall>();
                ptr::copy_nonoverlapping(spec, os, 1);
                ptr::copy_nonoverlapping(spec.agg, oa, naggs);
                a.p[2] = os.cast();
                a.p[3] = oa.cast();
            }
            7 => {
                let hb = a.p[1].cast::<crate::agg::exec::abi::agg::CSiftHugeBytes>();
                let mut len = 0u32;
                if BufFileReadMaybeEOF(a.p[0], (&raw mut len).cast(), 4, true) == 0 {
                    a.u[0] = 0;
                    a.u[1] = 0;
                } else {
                    (*hb).len = 0;
                    crate::agg::exec::abi::inline::sift_hbytes_room(hb, len as usize);
                    ptr::copy_nonoverlapping((&raw const len).cast::<u8>(), (*hb).buf, 4);
                    crate::agg::exec::abi::pg_sys::BufFileReadExact(
                        a.p[0],
                        (*hb).buf.add(4).cast(),
                        (len as usize) - 4,
                    );
                    (*hb).len = len as usize;
                    a.u[0] = 1;
                    a.u[1] = u64::from(len);
                }
            }
            9 => {
                use crate::agg::exec::abi::pg_sys::{
                    AllocSetContextCreateInternal, MemoryContextAlloc,
                };
                use sift_abi::agg::{SAGG_MAX, SAGG_MIN};
                use sift_abi::pg::{BPCHAROID, TEXTOID, VARCHAROID};
                const SAGG_MIN_DISTINCT: u32 = 19;
                const SAGG_MAX_DISTINCT: u32 = 20;
                let g = &mut *a.p[0].cast::<CSiftAggGroup>();
                let sp = &*g.spec;
                let tmp = AllocSetContextCreateInternal(
                    g.cx,
                    c"sift agg text winners".as_ptr(),
                    0,
                    1024,
                    8192,
                );
                let nkeep = (g.nsets * sp.naggs).max(1) as usize;
                let keep =
                    MemoryContextAllocZero(tmp, nkeep * size_of::<*mut u8>()).cast::<*mut u8>();
                for s in 0..(g.nsets as usize) {
                    let set = &*g.set.add(s);
                    if set.nk != 0 {
                        continue;
                    }
                    for j in 0..(sp.naggs as usize) {
                        let ag = &*sp.agg.add(j);
                        let is_mm = matches!(
                            ag.kind,
                            SAGG_MIN | SAGG_MAX | SAGG_MIN_DISTINCT | SAGG_MAX_DISTINCT
                        );
                        let is_txt = matches!(ag.arg.typid, TEXTOID | VARCHAROID | BPCHAROID);
                        if !is_mm || !is_txt {
                            continue;
                        }
                        let acc = &*set.plain.add(j);
                        let pad = acc.aux;
                        if acc.n > 0 && (pad & SIFT_TSLOT_INLINE as i64) == 0 {
                            let len = acc.v1 as u32 as usize;
                            let dst = MemoryContextAlloc(tmp, len).cast::<u8>();
                            ptr::copy_nonoverlapping(acc.v0 as usize as *const u8, dst, len);
                            *keep.add(s * (sp.naggs as usize) + j) = dst;
                        }
                    }
                }
                crate::agg::exec::abi::handles::sift_tarena_reset(&raw mut g.tx);
                for s in 0..(g.nsets as usize) {
                    let set = &*g.set.add(s);
                    if set.nk != 0 {
                        continue;
                    }
                    for j in 0..(sp.naggs as usize) {
                        let p = *keep.add(s * (sp.naggs as usize) + j);
                        if !p.is_null() {
                            let acc = &mut *set.plain.add(j);
                            let len = acc.v1 as u32;
                            if len <= 8 {
                                acc.v0 = 0;
                                ptr::copy_nonoverlapping(
                                    p,
                                    (&raw mut acc.v0).cast::<u8>(),
                                    len as usize,
                                );
                                acc.aux = SIFT_TSLOT_INLINE as i64;
                            } else {
                                let dst = crate::agg::exec::abi::handles::sift_tarena_resize(
                                    &raw mut g.tx,
                                    ptr::null_mut(),
                                    0,
                                    len as usize,
                                );
                                ptr::copy_nonoverlapping(p, dst.cast::<u8>(), len as usize);
                                acc.v0 = dst as usize as u64;
                                acc.aux = i64::from(len) << 8;
                            }
                            acc.v1 = i64::from(len);
                        }
                    }
                }
                MemoryContextDelete(tmp.cast());
            }
            10 => {
                let sp = a.p[1].cast::<*mut c_void>();
                let off = a.p[2].cast::<i64>();
                let is_s = a.u[0] != 0;
                if (*sp).is_null() {
                    let old = CurrentMemoryContext;
                    CurrentMemoryContext = a.p[0].cast();
                    *sp = BufFileCreateTemp(false);
                    CurrentMemoryContext = old;
                }
                let (buf, sz) = if is_s {
                    let p = a.u[2] as usize as *mut c_void;
                    let sz = datumGetSize(a.u[2], false, -1);
                    (p, sz)
                } else {
                    let tl = i32::from(a.i[0] as i16);
                    let bv = a.u[1] != 0;
                    let est =
                        crate::agg::exec::abi::pg_sys::datumEstimateSpace(a.u[2], false, bv, tl);
                    let b = crate::agg::exec::abi::pg_sys::MemoryContextAlloc(
                        CurrentMemoryContext.cast(),
                        est,
                    );
                    let mut at = b.cast::<core::ffi::c_char>();
                    crate::agg::exec::abi::pg_sys::datumSerialize(
                        a.u[2],
                        false,
                        bv,
                        tl,
                        &raw mut at,
                    );
                    let real_sz = (at as usize) - (b as usize);
                    (b, real_sz)
                };
                if a.u[3] != 0 {
                    crate::agg::exec::abi::pg_sys::BufFileSeek(*sp, 0, *off, 0);
                }
                crate::agg::exec::abi::pg_sys::BufFileWrite(*sp, buf, sz);
                if !is_s {
                    pfree(buf);
                }
                a.i[1] = *off;
                a.u[4] = sz as u64;
                *off += sz as i64;
            }
            11 => {
                let rc = crate::agg::exec::abi::pg_sys::BufFileSeek(a.p[0], 0, a.i[0], 0);
                if rc != 0 {
                    let _ = crate::agg::exec::abi::pg_leaves::invariant_check(
                        false,
                        "window: could not seek frame varlena spill",
                    );
                }
                CurrentMemoryContext = a.p[1].cast();
                let buf = crate::agg::exec::abi::pg_sys::MemoryContextAlloc(
                    CurrentMemoryContext.cast(),
                    a.u[1] as usize,
                );
                crate::agg::exec::abi::pg_sys::BufFileReadExact(a.p[0], buf, a.u[1] as usize);
                if a.u[0] != 0 {
                    a.u[2] = buf as usize as u64;
                } else {
                    let mut p = buf.cast::<core::ffi::c_char>();
                    let mut nl = false;
                    a.u[2] = crate::agg::exec::abi::pg_sys::datumRestore(&raw mut p, &raw mut nl);
                    pfree(buf);
                }
            }
            77 => {
                let bs = &mut *a.p[1].cast::<crate::agg::exec::abi::vec::CSiftBatchSel>();
                let n = a.u[0] as u16;
                bs.mask = [0u64; sift_vec::VEC_WORDS];
                let full = (n / 64) as usize;
                for w in 0..full {
                    bs.mask[w] = u64::MAX;
                }
                if (n % 64) != 0 {
                    bs.mask[full] = (1u64 << (n % 64)) - 1;
                }
                bs.n_raw = n;
                bs.n_active = n;
                bs.all_active = true;
                bs.has_sel = false;
                crate::r3_apv_ffi::core_a::group_node::sift_agg_group_update(
                    a.p[0].cast(),
                    bs,
                    a.p[2].cast(),
                    a.p[3].cast(),
                );
                MemoryContextReset(a.p[4].cast());
                let _ = crate::agg::exec::abi::pg_leaves::plan_op(
                    11,
                    &[0, crate::agg::exec::abi::pg_leaves::p_u64(a.p[5])],
                );
            }
            81 => {
                let ist = crate::agg::exec::abi::state::agg_state_tail(a.p[0]);
                let src = &*a.p[1].cast::<crate::agg::exec::abi::win_topn::CSiftAggScanSrc>();
                let cx = crate::sys::crt::host::runtime_ext::sift_mem_allocset_create(
                    CurrentMemoryContext.cast(),
                    c"sift agg two raw pass".as_ptr(),
                );
                let saved = CurrentMemoryContext;
                CurrentMemoryContext = cx.cast();
                if !ist.star.is_null() {
                    crate::agg_core::plan::star_run_exports::sift_agg_star_open_raw(
                        ist.star.cast(),
                    );
                }
                let f: unsafe extern "C" fn(
                    *const crate::agg::exec::abi::spec::CSiftAggSpec,
                    *mut CSiftAggGroup,
                    *mut c_void,
                    *mut c_void,
                    *mut c_void,
                    c_int,
                    *mut c_void,
                    *const c_void,
                    *mut crate::agg::exec::abi::spec::CSiftAggScanStats,
                    *mut c_void,
                ) = crate::agg::exec::abi::pg_leaves::fn_ptr((*(*src.ops).jsonb).unnest_run);
                loop {
                    f(
                        src.spec,
                        a.p[2].cast(),
                        src.heap,
                        src.index,
                        a.p[3],
                        a.i[0] as c_int,
                        a.p[4],
                        src.router,
                        &raw mut ist.stats,
                        ist.star,
                    );
                    MemoryContextReset(cx.cast());
                    if ist.star.is_null()
                        || !crate::agg_core::plan::star_run_exports::sift_agg_star_next_raw(
                            ist.star.cast(),
                        )
                    {
                        break;
                    }
                }
                CurrentMemoryContext = saved;
                MemoryContextDelete(cx.cast());
            }
            84 if a.u[0] == 1 => {
                let f: unsafe extern "C" fn(*mut c_void) -> bool =
                    crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                a.u[1] = u64::from(f(a.p[1]));
            }
            84 if a.u[0] == 2 => PrefetchBuffer(a.p[0], 0, a.u[1] as u32),
            85 if a.u[0] != 0 => {
                let f: unsafe extern "C" fn(u32, *mut c_void, u32, u64, *mut c_void) =
                    crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                f(a.u[1] as u32, a.p[1], a.u[2] as u32, a.u[3], a.p[2]);
            }
            86 if a.u[0] == 6 => a.u[1] = int64_to_numeric(a.i[0]) as usize as u64,
            88 => match a.u[0] {
                0 => {
                    let f: unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, u32) =
                        crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                    f(a.p[1], a.u[1] as u32, a.u[2] as u32, a.p[2], a.u[3] as u32);
                }
                1 => {
                    let f: unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, u64, u64) =
                        crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                    f(a.p[1], a.u[1] as u32, a.u[2] as u32, a.p[2], a.u[3], a.u[4]);
                }
                2 => {
                    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) =
                        crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                    f(a.p[1], a.p[2]);
                }
                _ => {
                    let f: unsafe extern "C" fn(*mut c_void, u32, *mut c_void) -> bool =
                        crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                    a.u[2] = u64::from(f(a.p[1], a.u[1] as u32, a.p[2]));
                }
            },
            30 => {
                let f: unsafe extern "C" fn(*mut c_void, u64, *const c_void, u32) =
                    crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                f(a.p[1], a.u[0], a.p[2], a.u[1] as u32);
            }
            34 if a.u[0] >= 2 => {
                if !a.p[0].is_null() {
                    ExecDropSingleTupleTableSlot(a.p[0]);
                }
                crate::r3_apv_ffi::core_a::misc::sift_agg_fifo_close(a.p[1].cast());
                MemoryContextDelete(a.p[2].cast());
            }
            35 => {
                let f: unsafe extern "C" fn(*mut c_void) =
                    crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                f(a.p[1]);
            }
            74 => {
                let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
                    crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                f(a.p[1], a.p[2], a.p[3]);
            }
            82 if a.u[0] <= 2 => match a.u[0] {
                0 => {
                    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool =
                        crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                    a.u[1] = u64::from(f(a.p[1], a.p[2]));
                }
                1 => {
                    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
                        crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                    f(a.p[1], a.p[2], a.p[3]);
                }
                _ => {
                    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) =
                        crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                    f(a.p[1], a.p[2]);
                }
            },
            83 => match a.u[0] {
                0 => {
                    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool =
                        crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                    a.u[1] = u64::from(f(a.p[1], a.p[2]));
                }
                _ => {
                    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) =
                        crate::agg::exec::abi::pg_leaves::fn_ptr(a.p[0]);
                    f(a.p[1], a.p[2]);
                }
            },
            92 => {
                let mut taken = 0u16;
                a.p[3] = crate::agg::exec::group::filter_derive::group_filter_take(
                    a.p[0],
                    a.p[1],
                    a.p[2].cast(),
                    &raw mut taken,
                )
                .cast_mut()
                .cast();
                a.u[0] = u64::from(taken);
            }
            _ => {}
        }
    }
}

#[inline]
pub(crate) unsafe fn try_direct_op(
    op: u32,
    a: &mut SiftAggLeafArgs,
    err: *mut SiftErrBuf,
) -> Option<SiftStatus> {
    if op == 95 {
        let mut found = false;
        let fn_ptr: *mut c_void =
            crate::agg::exec::group::out::group_acc_may_overflow as *const () as *mut c_void;
        let st = unsafe {
            crate::agg::exec::leaf::grp_rec_out::sift_rs_group_ht_any(
                a.p[0].cast(),
                a.u[0] as u32,
                a.p[1].cast(),
                fn_ptr,
                &raw mut found,
                err,
            )
        };
        if st.is_ok() {
            a.u[1] = u64::from(found);
        }
        return Some(st);
    }
    if op == 46 {
        let old = unsafe { CurrentMemoryContext };
        unsafe { CurrentMemoryContext = a.p[0].cast() };
        let res = crate::agg::exec::abi::pg_leaves::pg_op(
            6,
            &[1, crate::agg::exec::abi::pg_leaves::p_u64(a.p[1])],
        );
        unsafe { CurrentMemoryContext = old };
        return Some(match res {
            Ok(r) => {
                a.p[2] = crate::agg::exec::abi::pg_leaves::u64_p(r[0]);
                SiftStatus::Ok
            }
            Err(e) => unsafe { crate::guard::run_ffi(err, || Err(e)) },
        });
    }
    let handled = matches!(
        op,
        2 | 3
            | 4
            | 5
            | 6
            | 7
            | 8
            | 9
            | 10
            | 11
            | 13
            | 14
            | 16
            | 17
            | 18
            | 19
            | 20
            | 21
            | 24
            | 26
            | 28
            | 29
            | 30
            | 31
            | 35
            | 36
            | 47
            | 53
            | 54
            | 56
            | 57
            | 74
            | 75
            | 77
            | 80
            | 81
            | 83
            | 88
            | 92
    ) || (op == 34 && a.u[0] >= 2)
        || (op == 82 && a.u[0] <= 2)
        || (op == 84 && (a.u[0] == 1 || a.u[0] == 2))
        || (op == 85 && a.u[0] != 0)
        || (op == 86 && a.u[0] == 6);
    if !handled {
        return None;
    }
    let a_ptr = a as *mut SiftAggLeafArgs;
    Some(unsafe { try_pg_err(err, || run_leaf_op_direct(op, &mut *a_ptr)) })
}
