//! Unified PG leaf wrappers for `group_spill*`, `group_rows*`, `stream_exec`, `vet`, and `gpu_slot`.

use crate::leaf::LeafOp;
use crate::leaf::leaf_take;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::abi::vec::CSiftBatchSel;
use crate::host::{sift_rs_group_merge_acc, sift_rs_group_update_set};
use crate::pipe::stream_step::{CSiftStreamBatch, CSiftStreamGroup, CSiftStreamRow};
use crate::scan::vet::CSiftAggVet;

use crate::leaf::{
    LQ_GPU_MODE, LQ_GPU_MY_PID, LQ_GPU_MY_PROCNO, LQ_GPU_NOW_US, LQ_GPU_PID_ALIVE, LQ_GPU_PID_GONE,
    LQ_GPU_SET_LATCH, LQ_GROUP_ACC_OP, LQ_INSTALL_OWN_CBS, LQ_SPEC_NVEC, LQ_SPILL_ARENA_LIMIT,
    LQ_TARENA_RESET, LQ_VET_IS_MVCC, LQ_VET_PREFETCH_DIST, SiftAggLeafArgs, leaf_op, leaf_q,
};

// ---- 3. `group_spill_abi` & `group_rows_abi` ----

pub unsafe fn sift_r3_sp_arena_limit() -> u64 {
    unsafe { leaf_q(LQ_SPILL_ARENA_LIMIT, ptr::null(), ptr::null(), 0) }
}

pub unsafe fn sift_r3_sp_hbytes_init_cur(hb: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaf_void(LeafOp::HbytesOp as u32, &[hb], &[0], &[], err) }
}

pub unsafe fn sift_r3_sp_hbytes_free(hb: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaf_void(LeafOp::HbytesOp as u32, &[hb], &[2], &[], err) }
}

pub(crate) unsafe fn append_bytes(
    hb: *mut crate::abi::agg::CSiftHugeBytes,
    bytes: &[u8],
) -> Result<(), sift_host::SiftError> {
    let args = super::SiftAggLeafArgs::new(
        &[hb.cast(), bytes.as_ptr().cast_mut().cast()],
        &[3, bytes.len() as u64],
        &[],
    );
    // SAFETY: The buffer and source slice are live and disjoint for this copy.
    unsafe { args.dispatch(LeafOp::HbytesOp as u32)? };
    Ok(())
}

pub unsafe fn sift_r3_sp_hbytes_put(
    hb: *mut c_void,
    src: *const c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: The source covers len bytes, or is null for an empty key.
    unsafe {
        crate::common::status(
            append_bytes(hb.cast(), crate::common::opt_slice(src.cast(), len)),
            err,
        )
    }
}

pub unsafe fn sift_r3_sp_hbytes_put1(hb: *mut c_void, b: u8, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaf_void(LeafOp::HbytesOp as u32, &[hb], &[4, u64::from(b)], &[], err) }
}

pub unsafe fn sift_r3_sp_hbytes_room_zero(
    hb: *mut c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaf_void(LeafOp::HbytesOp as u32, &[hb], &[5, len as u64], &[], err) }
}

pub(crate) unsafe fn append_text_key(
    buf: *mut crate::abi::agg::CSiftHugeBytes,
    p: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: The input contains len bytes and does not alias the destination.
    unsafe {
        append_bytes(buf, &len.to_ne_bytes())?;
        append_bytes(buf, crate::common::opt_slice(p, len as usize))
    }
}

pub unsafe fn sift_r3_sp_agg_gen_state_put(
    agen: *mut c_void,
    j: c_int,
    acc: *const c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            crate::generic::exports::agg_gen_state_put(agen, j, acc.cast_mut(), out);
        })
    }
}

pub unsafe fn sift_r3_sp_agg_gen_state_take(
    agen: *mut c_void,
    j: c_int,
    dst: *mut c_void,
    src: *const c_void,
    at: *const c_char,
    out_at: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || crate::generic::exports::agg_gen_state_take(agen, j, dst, src, at),
            |value| *out_at = value,
        )
    }
}

pub unsafe fn sift_r3_sp_own_put_cb(
    put_fn: *mut c_void,
    arg: *mut c_void,
    hash: u64,
    buf: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            let f: unsafe extern "C" fn(*mut c_void, u64, *const c_void, u32) =
                crate::abi::pg_leaves::fn_ptr(put_fn);
            f(arg, hash, buf.cast_mut().cast::<c_void>(), len);
        })
    }
}

pub unsafe fn sift_r3_sp_merge_acc(
    g: *mut c_void,
    call: *const c_void,
    dst: *mut c_void,
    src: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_group_merge_acc(g.cast(), call.cast(), dst.cast(), src.cast(), err) }
}

pub(crate) unsafe fn sift_r3_sp_tx_reset(
    g: *mut crate::group::abi::CSiftAggGroup,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            use crate::abi::pg_sys::{AllocSetContextCreateInternal, MemoryContextAlloc};
            use sift_abi::agg::{SAGG_MAX, SAGG_MIN};
            use sift_abi::pg::{BPCHAROID, TEXTOID, VARCHAROID};
            const SAGG_MIN_DISTINCT: u32 = 19;
            const SAGG_MAX_DISTINCT: u32 = 20;
            let g = &mut *g;
            let sp = &*g.spec;
            let tmp = AllocSetContextCreateInternal(
                g.cx,
                c"sift agg text winners".as_ptr(),
                0,
                1024,
                8192,
            );
            let nkeep = (g.nsets * sp.naggs).max(1) as usize;
            let keep = crate::abi::pg_sys::MemoryContextAllocZero(
                tmp,
                nkeep * core::mem::size_of::<*mut u8>(),
            )
            .cast::<*mut u8>();
            for (s, set) in sift_pg_base::guard::opt_slice(g.set, g.nsets as usize)
                .iter()
                .enumerate()
            {
                if set.nk != 0 {
                    continue;
                }
                for (j, ag) in sift_pg_base::guard::opt_slice(sp.agg, sp.naggs as usize)
                    .iter()
                    .enumerate()
                {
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
                    if acc.n > 0 && (pad & crate::spill::group_abi::SIFT_TSLOT_INLINE as i64) == 0 {
                        let len = acc.v1 as u32 as usize;
                        let dst = MemoryContextAlloc(tmp, len).cast::<u8>();
                        ptr::copy_nonoverlapping(acc.v0 as usize as *const u8, dst, len);
                        *keep.add(s * (sp.naggs as usize) + j) = dst;
                    }
                }
            }
            crate::abi::handles::sift_tarena_reset(&raw mut g.tx);
            for (s, set) in sift_pg_base::guard::opt_slice(g.set, g.nsets as usize)
                .iter()
                .enumerate()
            {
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
                            acc.aux = crate::spill::group_abi::SIFT_TSLOT_INLINE as i64;
                        } else {
                            let dst = crate::abi::handles::sift_tarena_resize(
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
            sift_pg_base::abi::externs::MemoryContextDelete(tmp);
        })
    }
}

pub(crate) unsafe fn sift_r3_sp_tarena_reset(tx: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe { leaf_q(LQ_TARENA_RESET, tx, ptr::null(), 0) };
    Ok(())
}

pub(crate) unsafe fn sift_r3_sp_tarena_resize(
    tx: *mut c_void,
    p: *mut c_void,
    old_cap: usize,
    new_cap: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe { crate::abi::handles::resize_text(&mut *tx.cast(), p, old_cap, new_cap).map(|_| ()) }
}

pub(crate) unsafe fn sift_r3_sp_agg_gen_restart(
    agen: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            crate::generic::exports::agg_gen_restart(agen);
        })
    }
}

pub(crate) unsafe fn sift_r3_sp_agg_gen_release(
    agen: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            crate::generic::exports::agg_gen_release(agen);
        })
    }
}

pub unsafe fn sift_r3_sp_mem_begin(
    g: *mut c_void,
    spills: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LeafOp::MemOp as u32,
            &[g],
            &[0, u64::from(spills)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_sp_mem_check(
    mt: *mut c_void,
    exact: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        SiftAggLeafArgs::new(&[mt], &[1, u64::from(exact)], &[])
            .dispatch(LeafOp::MemOp as u32)
            .map(|_| ())
    }
}

pub unsafe fn sift_r3_sp_install_own_cbs(set: *mut c_void) {
    unsafe { leaf_q(LQ_INSTALL_OWN_CBS, set, ptr::null(), 0) };
}

pub(crate) unsafe fn sift_r3_sp_tlht_promote(
    g: *mut crate::group::abi::CSiftAggGroup,
    set: *mut crate::group::abi::CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            let g = &*g;
            let set = &mut *set;
            crate::pg::externs::CurrentMemoryContext = g.cx;
            let tlht = crate::abi::pg_sys::MemoryContextAllocZero(
                g.cx,
                core::mem::size_of::<crate::abi::vec::CSiftTwoLevelHT>(),
            );
            set.tlht = tlht;
            crate::vexpr::host::sift_tlht_init_from_ht(
                tlht.cast(),
                &raw const set.shape,
                &raw mut set.ht,
            );
        })
    }
}

pub(crate) unsafe fn sift_r3_sp_gspill_ensure(
    g: *mut crate::group::abi::CSiftAggGroup,
    set: *mut crate::group::abi::CAggSet,
    io_budget: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            let g = &*g;
            let set = &mut *set;
            crate::pg::externs::CurrentMemoryContext = g.cx;
            set.spill = crate::host::sift_gspill_new(&raw const set.shape, io_budget);
        })
    }
}

pub(crate) unsafe fn sift_r3_sp_tlht_evict(
    set: *mut crate::group::abi::CAggSet,
    target: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            let set = &*set;
            let _ = crate::vexpr::host::sift_tlht_evict_coldest(set.tlht.cast(), set.spill, target);
        })
    }
}

pub(crate) unsafe fn sift_r3_sp_tlht_flush(
    set: *mut crate::group::abi::CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            let set = &*set;
            crate::vexpr::host::sift_tlht_flush_to_spill(set.tlht.cast(), set.spill, false);
        })
    }
}

pub unsafe fn sift_r3_sp_tlht_free(set: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            let set = &mut *set.cast::<crate::group::abi::CAggSet>();
            crate::hash::twolevel::sift_tlht_destroy(set.tlht.cast());
            crate::pg::externs::pfree(set.tlht);
            set.tlht = ptr::null_mut();
        })
    }
}

pub(crate) unsafe fn sift_r3_sp_ht_any_overflow(
    g: *const crate::group::abi::CSiftAggGroup,
    mask: u32,
    ht: *const crate::abi::vec::CSiftSaltedHT,
    out_any: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::grp_rec_out::native_group_ht_any(
            g,
            mask,
            ht,
            crate::group::out::group_acc_may_overflow as *const () as *mut c_void,
            out_any,
        )
    }
}

pub(crate) unsafe fn sift_r3_sp_gspill_put_ht(
    spill: *mut c_void,
    ht: *const crate::abi::vec::CSiftSaltedHT,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            crate::host::sift_gspill_put_ht(spill, ht.cast_mut());
        })
    }
}

pub unsafe fn sift_r3_sp_gspill_iter_begin(
    spill: *mut c_void,
    budget: u64,
    out_it: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || crate::host::sift_gspill_iter_begin(spill, budget, true),
            |it| *out_it = it,
        )
    }
}

pub unsafe fn sift_r3_sp_datum_size(
    d: usize,
    typlen: i16,
    out_sz: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || crate::abi::pg_sys::datumGetSize(d as u64, false, typlen as core::ffi::c_int) as u64,
            |sz| *out_sz = sz,
        )
    }
}

pub unsafe fn sift_r3_rw_gpu_mode() -> c_int {
    unsafe { leaf_q(LQ_GPU_MODE, ptr::null(), ptr::null(), 0) as c_int }
}

pub unsafe fn sift_r3_rw_spec_nvec(spec: *const c_void) -> c_int {
    unsafe { leaf_q(LQ_SPEC_NVEC, spec, ptr::null(), 0) as c_int }
}

pub unsafe fn sift_r3_rw_acc_op(call: *const c_void) -> c_int {
    unsafe { leaf_q(LQ_GROUP_ACC_OP, call, ptr::null(), 0) as c_int }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_rw_alloc_rows(
    g: *mut c_void,
    size: usize,
    nslots: i32,
    nkeys: i32,
    nvec: i32,
    slot_sz: usize,
    input_sz: usize,
    _vec_bytes: usize,
    out_rs: &mut *mut c_void,
    out_cx: &mut *mut sift_abi::HostMemCtx,
    out_slot: &mut *mut c_void,
    out_input: &mut *mut c_void,
    out_keyvec: &mut *mut c_void,
    out_argvec: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_out(
            || {
                let g = &*g.cast::<crate::group::abi::CSiftAggGroup>();
                let cx = crate::abi::pg_sys::AllocSetContextCreateInternal(
                    g.cx,
                    c"sift agg group rows".as_ptr(),
                    0,
                    1024,
                    8192,
                );
                crate::pg::externs::CurrentMemoryContext = cx;
                let zeroed = |bytes| crate::abi::pg_sys::MemoryContextAllocZero(cx, bytes);
                let vectors = |n: i32| zeroed(n.max(1) as usize * size_of::<*mut c_void>());
                (
                    zeroed(size),
                    cx,
                    zeroed(nslots as usize * slot_sz),
                    crate::abi::pg_sys::MemoryContextAlloc(cx, nslots as usize * input_sz),
                    vectors(nkeys),
                    vectors(nvec),
                )
            },
            |(result_rs, result_cx, result_slot, result_input, keyvec, argvec)| {
                *out_rs = result_rs;
                *out_cx = result_cx;
                *out_slot = result_slot;
                *out_input = result_input;
                *out_keyvec = keyvec;
                *out_argvec = argvec;
            },
        )
    }
}

pub(crate) unsafe fn sift_r3_rw_init_slot(
    cx: *mut c_void,
    vec_bytes: usize,
    hb: *mut c_void,
    out_data: &mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let [_, _, slot_data, ..] = SiftAggLeafArgs::new(&[cx, hb], &[vec_bytes as u64], &[])
            .dispatch(LeafOp::RwInitSlot as u32)?
            .p;
        *out_data = slot_data.cast();
        Ok(())
    }
}

pub(crate) unsafe fn sift_r3_rw_hbytes_init(
    cx: *mut c_void,
    hb: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        SiftAggLeafArgs::new(&[hb, cx], &[1], &[])
            .dispatch(LeafOp::HbytesOp as u32)
            .map(|_| ())
    }
}

pub unsafe fn sift_r3_rw_hbytes_align(hb: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaf_void(LeafOp::HbytesOp as u32, &[hb], &[6], &[], err) }
}

pub unsafe fn sift_r3_rw_put_datum_byref(
    hb: *mut c_void,
    d: usize,
    typlen: i16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LeafOp::PutDatumByref as u32,
            &[hb],
            &[d as u64],
            &[i64::from(typlen)],
            err,
        )
    }
}

pub unsafe fn sift_r3_rw_buffile_read_rec(
    file: *mut c_void,
    hb: *mut c_void,
    out_got: *mut bool,
    out_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                let got: u64;
                let result_len: u64;
                let hb = hb.cast::<crate::abi::agg::CSiftHugeBytes>();
                let mut len = 0u32;
                if super::direct::BufFileReadMaybeEOF(file, (&raw mut len).cast(), 4, true) == 0 {
                    got = 0;
                    result_len = 0;
                } else {
                    (*hb).len = 0;
                    crate::abi::inline::sift_hbytes_room(hb, len as usize);
                    ptr::copy_nonoverlapping((&raw const len).cast::<u8>(), (*hb).buf, 4);
                    crate::abi::pg_sys::BufFileReadExact(
                        file,
                        (*hb).buf.add(4).cast(),
                        (len as usize) - 4,
                    );
                    (*hb).len = len as usize;
                    got = 1;
                    result_len = u64::from(len);
                };
                (got, result_len)
            },
            |(got, result_len)| {
                *out_got = got != 0;
                *out_len = result_len as u32;
            },
        )
    }
}

pub unsafe fn sift_r3_rw_row_prepare(
    fn_ptr: *mut c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            let f: unsafe extern "C" fn(*mut c_void) = crate::abi::pg_leaves::fn_ptr(fn_ptr);
            f(arg);
        })
    }
}

pub unsafe fn sift_r3_rw_update_set(
    g: *mut c_void,
    set_idx: c_int,
    n: u16,
    keyvec: *const *mut c_void,
    argvec: *const *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: builds full active mask for `n` rows and calls `sift_rs_group_update_set` directly.
    unsafe {
        let mut bs: CSiftBatchSel = core::mem::zeroed();
        for w in 0..(n as usize / 64) {
            bs.mask[w] = u64::MAX;
        }
        if (n & 63) != 0 {
            bs.mask[n as usize / 64] = (1u64 << (n & 63)) - 1;
        }
        bs.n_raw = n;
        bs.n_active = n;
        bs.all_active = true;
        bs.has_sel = false;
        sift_rs_group_update_set(g.cast(), set_idx, &bs, keyvec.cast(), argvec.cast(), err)
    }
}

pub unsafe fn sift_r3_rw_sort_begin(
    cx: *mut c_void,
    work_kb: c_int,
    out_sort: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[cx], &[0], &[i64::from(work_kb)]);
    let st = unsafe { leaf_op(LeafOp::RwSortOp as u32, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [_, sort_state, ..] = a.p;
            *out_sort = sort_state
        };
    }
    st
}

pub unsafe fn sift_r3_rw_sort_put_bytea(
    sort: *mut c_void,
    buf: *mut u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LeafOp::RwSortOp as u32,
            &[sort, buf.cast()],
            &[1, u64::from(len)],
            &[],
            err,
        )
    }
}

pub unsafe fn sift_r3_rw_sort_perform(sort: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            crate::shared::externs::tuplesort_performsort(sort);
        })
    }
}

pub unsafe fn sift_r3_rw_sort_get_bytea(
    sort: *mut c_void,
    out_ptr: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[sort], &[2], &[]);
    let st = unsafe { leaf_op(LeafOp::RwSortOp as u32, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [_, payload, ..] = a.p;
            *out_ptr = payload.cast()
        };
    }
    st
}

pub unsafe fn sift_r3_rw_sort_end(sort: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            crate::shared::externs::tuplesort_end(sort);
        })
    }
}

pub unsafe fn sift_r3_rw_group_finish(g: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            crate::host::sift_agg_group_finish(g.cast());
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_rw_hold_groups(
    g: *mut c_void,
    cx: *mut c_void,
    held: *mut c_void,
    out_slot: *mut *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let a = SiftAggLeafArgs::new(&[g, cx, held, values.cast(), isnull.cast()], &[0], &[]);
    // SAFETY: the out-pointers are valid and are written only on success.
    unsafe {
        leaf_take(LeafOp::RwFifoOp as u32, a, err, |a| {
            let [_, _, _, _, _, tuple_slot, ..] = a.p;
            *out_slot = tuple_slot;
        })
    }
}

pub unsafe fn sift_r3_rw_held_next(
    held: *mut c_void,
    held_slot: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    out_got: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::leaf::leaf_output(
            LeafOp::RwFifoOp as u32,
            &[held, held_slot, values.cast(), isnull.cast()],
            &[1],
            &[],
            out_got,
            err,
            |args| {
                let [_, value, ..] = args.u;
                value != 0
            },
        )
    }
}

pub unsafe fn sift_r3_rw_free_resources(
    held_slot: *mut c_void,
    held: *mut c_void,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            if !held_slot.is_null() {
                crate::abi::pg_sys::ExecDropSingleTupleTableSlot(held_slot.cast());
            }
            crate::host::sift_agg_fifo_close(held);
            sift_pg_base::abi::externs::MemoryContextDelete(cx.cast());
        })
    }
}

// ---- 4. `stream_exec`, `vet`, `gpu_slot` ----

pub unsafe fn sift_r3_stream_call_next(
    next_fn: unsafe extern "C" fn(*mut c_void, *mut CSiftStreamBatch) -> bool,
    src: *mut c_void,
    out: *mut CSiftStreamBatch,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || u64::from(next_fn(src, out)),
            |value| *got_out = value != 0,
        )
    }
}

pub unsafe fn sift_r3_stream_call_emit_group(
    emit_fn: unsafe extern "C" fn(*mut c_void, *const CSiftStreamGroup),
    arg: *mut c_void,
    g: *const CSiftStreamGroup,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            emit_fn(arg, g);
        })
    }
}

pub unsafe fn sift_r3_stream_call_emit_row(
    emit_fn: unsafe extern "C" fn(*mut c_void, *const CSiftStreamRow),
    arg: *mut c_void,
    r: *const CSiftStreamRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            emit_fn(arg, r);
        })
    }
}

pub unsafe fn sift_r3_vet_is_mvcc(snap: *mut sift_abi::HostSnap) -> bool {
    unsafe { leaf_q(LQ_VET_IS_MVCC, snap.cast(), ptr::null(), 0) != 0 }
}

pub unsafe fn sift_r3_vet_vm_all_visible(
    v: *mut CSiftAggVet,
    blk: u32,
    vis_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[v.cast()], &[0, u64::from(blk)], &[]);
    let st = unsafe { leaf_op(LeafOp::VetOp as u32, &mut a, err) };
    if st.is_ok() {
        unsafe {
            let [_, _, visible, ..] = a.u;
            *vis_out = visible != 0
        };
    }
    st
}

pub unsafe fn sift_r3_vet_vm_trusted(
    fn_ptr: unsafe extern "C" fn(*mut c_void) -> bool,
    arg: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::direct::pg_out(err, || u64::from(fn_ptr(arg)), |ok| *ok_out = ok != 0) }
}

pub unsafe fn sift_r3_vet_prefetch_dist(heap: *mut HostRel, max_dist: i32) -> i32 {
    unsafe {
        leaf_q(
            LQ_VET_PREFETCH_DIST,
            heap.cast(),
            ptr::null(),
            i64::from(max_dist),
        ) as i32
    }
}

pub unsafe fn sift_r3_vet_prefetch_block(
    heap: *mut HostRel,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            super::direct::PrefetchBuffer(heap.cast(), 0, blk);
        })
    }
}

pub unsafe fn sift_r3_vet_fetch_blkoff(
    v: *mut CSiftAggVet,
    blk: u32,
    off: u16,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let a = SiftAggLeafArgs::new(&[v.cast()], &[3, u64::from(blk), u64::from(off)], &[]);
    // SAFETY: the out-pointers are valid and are written only on success.
    unsafe {
        leaf_take(LeafOp::VetOp as u32, a, err, |a| {
            let [_, _, _, fetched, ..] = a.u;
            *found_out = fetched != 0;
        })
    }
}

pub unsafe fn sift_r3_vet_fetch_ctid(
    v: *mut CSiftAggVet,
    addr: u64,
    found_out: &mut bool,
    ctid_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::new(&[v.cast()], &[4, addr], &[]);
    let st = unsafe { leaf_op(LeafOp::VetOp as u32, &mut a, err) };
    if st.is_ok() {
        let [_, _, fetched, tuple_id, ..] = a.u;
        *found_out = fetched != 0;
        *ctid_out = tuple_id;
    }
    st
}

pub unsafe fn sift_r3_gpu_pid_alive(pid: i32) -> bool {
    unsafe { leaf_q(LQ_GPU_PID_ALIVE, ptr::null(), ptr::null(), i64::from(pid)) != 0 }
}

pub unsafe fn sift_r3_gpu_pid_gone(pid: i32) -> bool {
    unsafe { leaf_q(LQ_GPU_PID_GONE, ptr::null(), ptr::null(), i64::from(pid)) != 0 }
}

pub unsafe fn sift_r3_gpu_now_us() -> u64 {
    unsafe { leaf_q(LQ_GPU_NOW_US, ptr::null(), ptr::null(), 0) }
}

pub unsafe fn sift_r3_gpu_my_proc(pid_out: &mut i32, procno_out: &mut i32) {
    unsafe {
        *pid_out = leaf_q(LQ_GPU_MY_PID, ptr::null(), ptr::null(), 0) as i32;
        *procno_out = leaf_q(LQ_GPU_MY_PROCNO, ptr::null(), ptr::null(), 0) as i32;
    }
}

pub unsafe fn sift_r3_gpu_set_latch(procno: i32) {
    unsafe {
        leaf_q(
            LQ_GPU_SET_LATCH,
            ptr::null(),
            ptr::null(),
            i64::from(procno),
        )
    };
}

pub unsafe fn sift_r3_gpu_wait_slice(
    ms: i32,
    reset_before: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_void(
            LeafOp::GpuOp as u32,
            &[],
            &[0, u64::from(reset_before)],
            &[i64::from(ms)],
            err,
        )
    }
}

pub unsafe fn sift_r3_gpu_call_sink(
    sink: unsafe extern "C" fn(u32, *const c_void, u32, u64, *mut c_void),
    part: u32,
    data: *const c_void,
    nrec: u32,
    rec_idx: u64,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            sink(part, data.cast_mut(), nrec, rec_idx, arg);
        })
    }
}
