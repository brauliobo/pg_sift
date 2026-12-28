use crate::abi::vec::CSiftBatchSel;
use crate::host::{sift_rs_group_merge_acc, sift_rs_group_update_set};

use crate::pipe::stream_step::{CSiftStreamBatch, CSiftStreamGroup, CSiftStreamRow};
use crate::scan::vet::CSiftAggVet;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
pub unsafe fn sift_r3_sp_arena_limit() -> u64 {
    unsafe { crate::leaf::spill_arena_limit() }
}
pub unsafe fn sift_r3_sp_hbytes_init_cur(hb: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaves::sift_pg_hbytes_init(hb.cast(), err) }
}
pub unsafe fn sift_r3_sp_hbytes_free(hb: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaves::sift_pg_hbytes_free(hb.cast(), err) }
}
pub(crate) unsafe fn append_bytes(
    hb: *mut crate::abi::agg::CSiftHugeBytes,
    bytes: &[u8],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_hbytes_put(
                hb.cast(),
                bytes.as_ptr().cast_mut().cast(),
                bytes.len() as u64,
                eb,
            )
        })?;
    }
    Ok(())
}
pub unsafe fn sift_r3_sp_hbytes_put(
    hb: *mut u8,
    src: *const u8,
    len: usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            append_bytes(hb.cast(), crate::common::opt_slice(src.cast(), len)),
            err,
        )
    }
}
pub unsafe fn sift_r3_sp_hbytes_put1(hb: *mut u8, b: u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaves::sift_pg_hbytes_byte(hb.cast(), u64::from(b), err) }
}
pub unsafe fn sift_r3_sp_hbytes_room_zero(
    hb: *mut u8,
    len: usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaves::sift_pg_hbytes_zero(hb.cast(), len as u64, err) }
}
pub(crate) unsafe fn append_text_key(
    buf: *mut crate::abi::agg::CSiftHugeBytes,
    p: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        append_bytes(buf, &len.to_ne_bytes())?;
        append_bytes(buf, crate::common::opt_slice(p, len as usize))
    }
}
pub unsafe fn sift_r3_sp_agg_gen_state_put(
    agen: *mut u8,
    j: c_int,
    acc: *const u8,
    out: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            crate::generic::exports::agg_gen_state_put(agen, j, acc.cast_mut(), out.cast());
        })
    }
}
pub unsafe fn sift_r3_sp_agg_gen_state_take(
    agen: *mut u8,
    j: c_int,
    dst: *mut u8,
    src: *const u8,
    at: *const c_char,
    out_at: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                crate::generic::exports::agg_gen_state_take(
                    agen.cast(),
                    j,
                    dst.cast(),
                    src.cast(),
                    at,
                )
            },
            |value| *out_at = value,
        )
    }
}
pub unsafe fn sift_r3_sp_own_put_cb(
    put_fn: *mut u8,
    arg: *mut u8,
    hash: u64,
    buf: *const u8,
    len: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            let f: unsafe extern "C" fn(*mut c_void, u64, *const c_void, u32) =
                crate::abi::pg_leaves::fn_ptr(put_fn);
            f(arg.cast(), hash, buf.cast_mut().cast(), len);
        })
    }
}
pub unsafe fn sift_r3_sp_merge_acc(
    g: *mut u8,
    call: *const u8,
    dst: *mut u8,
    src: *const u8,
    err: &mut SiftErrBuf,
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
pub(crate) unsafe fn sift_r3_sp_tarena_reset(tx: *mut u8) -> Result<(), sift_host::SiftError> {
    unsafe { crate::leaf::tarena_reset(tx) };
    Ok(())
}
pub(crate) unsafe fn sift_r3_sp_tarena_resize(
    tx: *mut u8,
    p: *mut u8,
    old_cap: usize,
    new_cap: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::abi::handles::resize_text(&mut *tx.cast(), p.cast(), old_cap, new_cap).map(|_| ())
    }
}
pub(crate) fn sift_r3_sp_agg_gen_restart(agen: *mut u8) -> Result<(), sift_host::SiftError> {
    crate::leaf::direct::try_pg(|| {
        crate::generic::exports::agg_gen_restart(agen);
    })
}
pub(crate) fn sift_r3_sp_agg_gen_release(agen: *mut u8) -> Result<(), sift_host::SiftError> {
    crate::leaf::direct::try_pg(|| {
        crate::generic::exports::agg_gen_release(agen);
    })
}
pub unsafe fn sift_r3_sp_mem_begin(g: *mut u8, spills: bool, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaves::sift_pg_mem(g.cast(), 0, u64::from(spills), err) }
}
pub(crate) unsafe fn sift_r3_sp_mem_check(
    mt: *mut u8,
    exact: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| super::leaves::sift_pg_mem(mt.cast(), 1, u64::from(exact), eb))
    }
}
pub unsafe fn sift_r3_sp_install_own_cbs(set: *mut u8) {
    unsafe { crate::leaf::install_own_cbs(set) };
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
            set.tlht = tlht.cast();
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
            set.spill = crate::host::sift_gspill_new(&raw const set.shape, io_budget).cast();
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
            let _ = crate::vexpr::host::sift_tlht_evict_coldest(
                set.tlht.cast(),
                set.spill.cast(),
                target,
            );
        })
    }
}
pub(crate) unsafe fn sift_r3_sp_tlht_flush(
    set: *mut crate::group::abi::CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            let set = &*set;
            crate::vexpr::host::sift_tlht_flush_to_spill(set.tlht.cast(), set.spill.cast(), false);
        })
    }
}
pub unsafe fn sift_r3_sp_tlht_free(set: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            let set = &mut *set.cast::<crate::group::abi::CAggSet>();
            crate::hash::twolevel::sift_tlht_destroy(set.tlht.cast());
            crate::pg::externs::pfree(set.tlht.cast());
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
            (crate::group::out::group_acc_may_overflow as *const ())
                .cast_mut()
                .cast(),
            out_any,
        )
    }
}
pub(crate) unsafe fn sift_r3_sp_gspill_put_ht(
    spill: *mut u8,
    ht: *const crate::abi::vec::CSiftSaltedHT,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            crate::host::sift_gspill_put_ht(spill.cast(), ht.cast_mut());
        })
    }
}
pub unsafe fn sift_r3_sp_gspill_iter_begin(
    spill: *mut u8,
    budget: u64,
    out_it: &mut *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || crate::host::sift_gspill_iter_begin(spill.cast(), budget, true),
            |it| *out_it = it.cast(),
        )
    }
}
pub unsafe fn sift_r3_sp_datum_size(
    d: usize,
    typlen: i16,
    out_sz: &mut u64,
    err: &mut SiftErrBuf,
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
    unsafe { crate::leaf::gpu_mode() as c_int }
}
pub unsafe fn sift_r3_rw_spec_nvec(spec: *const sift_abi::handles::SiftAggSpec) -> c_int {
    unsafe { crate::leaf::spec_nvec(spec.cast()) as c_int }
}
pub unsafe fn sift_r3_rw_acc_op(call: *const u8) -> c_int {
    unsafe { crate::leaf::group_acc_op(call) as c_int }
}
pub(crate) struct SiftR3RwAllocRowsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) g: *mut u8,
    pub(crate) size: usize,
    pub(crate) nslots: i32,
    pub(crate) nkeys: i32,
    pub(crate) nvec: i32,
    pub(crate) slot_sz: usize,
    pub(crate) input_sz: usize,
    pub(crate) _vec_bytes: usize,
    pub(crate) out_rs: &'a0 mut *mut u8,
    pub(crate) out_cx: &'a1 mut *mut sift_abi::HostMemCtx,
    pub(crate) out_slot: &'a2 mut *mut u8,
    pub(crate) out_input: &'a3 mut *mut u8,
    pub(crate) out_keyvec: &'a4 mut *mut u8,
    pub(crate) out_argvec: &'a5 mut *mut u8,
}
pub(crate) unsafe fn sift_r3_rw_alloc_rows(
    SiftR3RwAllocRowsArgs {
        g,
        size,
        nslots,
        nkeys,
        nvec,
        slot_sz,
        input_sz,
        _vec_bytes,
        out_rs,
        out_cx,
        out_slot,
        out_input,
        out_keyvec,
        out_argvec,
    }: SiftR3RwAllocRowsArgs<'_, '_, '_, '_, '_, '_>,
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
                let vectors = |n: i32| zeroed(n.max(1) as usize * size_of::<*mut u8>());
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
                *out_rs = result_rs.cast();
                *out_cx = result_cx;
                *out_slot = result_slot.cast();
                *out_input = result_input.cast();
                *out_keyvec = keyvec.cast();
                *out_argvec = argvec.cast();
            },
        )
    }
}
pub(crate) unsafe fn sift_r3_rw_init_slot(
    cx: *mut sift_abi::HostMemCtx,
    vec_bytes: usize,
    hb: *mut u8,
    out_data: &mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    let mut slot_data = core::ptr::null_mut();
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rw_init_slot(cx, hb.cast(), &mut slot_data, vec_bytes as u64, eb)
        })?;
        *out_data = slot_data.cast();
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_rw_hbytes_init(
    cx: *mut sift_abi::HostMemCtx,
    hb: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| super::leaves::sift_pg_hbytes_init_context(hb.cast(), cx, eb))
    }
}
pub unsafe fn sift_r3_rw_hbytes_align(hb: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { super::leaves::sift_pg_hbytes_align(hb.cast(), err) }
}
pub unsafe fn sift_r3_rw_put_datum_byref(
    hb: *mut u8,
    d: usize,
    typlen: i16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaves::sift_pg_put_datum_byref(i64::from(typlen), hb.cast(), d as u64, err) }
}
pub unsafe fn sift_r3_rw_buffile_read_rec(
    file: *mut u8,
    hb: *mut u8,
    out_got: &mut bool,
    out_len: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                let got: u64;
                let result_len: u64;
                let hb = hb.cast::<crate::abi::agg::CSiftHugeBytes>();
                let mut len = 0u32;
                if super::direct::BufFileReadMaybeEOF(file.cast(), (&raw mut len).cast(), 4, true)
                    == 0
                {
                    got = 0;
                    result_len = 0;
                } else {
                    (*hb).len = 0;
                    crate::abi::inline::sift_hbytes_room(hb, len as usize);
                    ptr::copy_nonoverlapping((&raw const len).cast::<u8>(), (*hb).buf, 4);
                    crate::abi::pg_sys::BufFileReadExact(
                        file.cast(),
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
    fn_ptr: *mut u8,
    arg: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            let f: unsafe extern "C" fn(*mut c_void) = crate::abi::pg_leaves::fn_ptr(fn_ptr);
            f(arg.cast());
        })
    }
}
pub unsafe fn sift_r3_rw_update_set(
    g: *mut u8,
    set_idx: c_int,
    n: u16,
    keyvec: *const *mut u8,
    argvec: *const *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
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
    cx: *mut sift_abi::HostMemCtx,
    work_kb: c_int,
    out_sort: &mut *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut sort_state = core::ptr::null_mut();
    let st = unsafe {
        super::leaves::sift_pg_rw_sort_begin(i64::from(work_kb), cx, &mut sort_state, err)
    };
    if st.is_ok() {
        *out_sort = sort_state.cast();
    }
    st
}
pub unsafe fn sift_r3_rw_sort_put_bytea(
    sort: *mut u8,
    buf: *mut u8,
    len: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaves::sift_pg_rw_sort_put(sort.cast(), buf.cast(), u64::from(len), err) }
}
pub unsafe fn sift_r3_rw_sort_perform(sort: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            crate::shared::externs::tuplesort_performsort(sort.cast());
        })
    }
}
pub unsafe fn sift_r3_rw_sort_get_bytea(
    sort: *mut u8,
    out_ptr: &mut *const u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut payload = core::ptr::null_mut();
    let st = unsafe { super::leaves::sift_pg_rw_sort_get(sort.cast(), &mut payload, err) };
    if st.is_ok() {
        *out_ptr = payload.cast();
    }
    st
}
pub unsafe fn sift_r3_rw_sort_end(sort: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            crate::shared::externs::tuplesort_end(sort.cast());
        })
    }
}
pub unsafe fn sift_r3_rw_group_finish(g: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            crate::host::sift_agg_group_finish(g.cast());
        })
    }
}
pub unsafe fn sift_r3_rw_hold_groups(
    g: *mut u8,
    cx: *mut sift_abi::HostMemCtx,
    held: *mut u8,
    out_slot: &mut *mut u8,
    values: *mut usize,
    isnull: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut rw_fifo_ptr5 = core::ptr::null_mut();
    let mut rw_fifo_value1 = 0;
    unsafe {
        let status = super::leaves::sift_pg_rw_fifo(
            g.cast(),
            cx.cast(),
            held.cast(),
            values.cast(),
            isnull.cast(),
            &mut rw_fifo_ptr5,
            0,
            &mut rw_fifo_value1,
            err,
        );
        if status.is_ok() {
            {
                let tuple_slot = rw_fifo_ptr5;
                *out_slot = tuple_slot.cast();
            }
        }
        status
    }
}
pub unsafe fn sift_r3_rw_held_next(
    held: *mut u8,
    held_slot: *mut u8,
    values: *mut usize,
    isnull: *mut bool,
    out_got: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut rw_fifo_ptr5 = core::ptr::null_mut();
    let mut rw_fifo_value1 = 0;
    unsafe {
        let status = super::leaves::sift_pg_rw_fifo(
            held.cast(),
            held_slot.cast(),
            values.cast(),
            isnull.cast(),
            core::ptr::null_mut(),
            &mut rw_fifo_ptr5,
            1,
            &mut rw_fifo_value1,
            err,
        );
        if status.is_ok() {
            *out_got = {
                let value = rw_fifo_value1;
                value != 0
            };
        }
        status
    }
}
pub unsafe fn sift_r3_rw_free_resources(
    held_slot: *mut u8,
    held: *mut u8,
    cx: *mut sift_abi::HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            if !held_slot.is_null() {
                crate::abi::pg_sys::ExecDropSingleTupleTableSlot(held_slot.cast());
            }
            crate::host::sift_agg_fifo_close(held.cast());
            sift_pg_base::abi::externs::MemoryContextDelete(cx.cast());
        })
    }
}
pub unsafe fn sift_r3_stream_call_next(
    next_fn: unsafe extern "C" fn(*mut c_void, *mut CSiftStreamBatch) -> bool,
    src: *mut u8,
    out: *mut CSiftStreamBatch,
    got_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || u64::from(next_fn(src.cast(), out)),
            |value| *got_out = value != 0,
        )
    }
}
pub unsafe fn sift_r3_stream_call_emit_group(
    emit_fn: unsafe extern "C" fn(*mut c_void, *const CSiftStreamGroup),
    arg: *mut u8,
    g: *const CSiftStreamGroup,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            emit_fn(arg.cast(), g);
        })
    }
}
pub unsafe fn sift_r3_stream_call_emit_row(
    emit_fn: unsafe extern "C" fn(*mut c_void, *const CSiftStreamRow),
    arg: *mut u8,
    r: *const CSiftStreamRow,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            emit_fn(arg.cast(), r);
        })
    }
}
pub unsafe fn sift_r3_vet_is_mvcc(snap: *mut sift_abi::HostSnap) -> bool {
    unsafe { crate::leaf::vet_is_mvcc(snap.cast()) != 0 }
}
pub unsafe fn sift_r3_vet_vm_all_visible(
    v: *mut CSiftAggVet,
    blk: u32,
    vis_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut visible = 0;
    let st = unsafe { super::leaves::sift_pg_vet(v.cast(), u64::from(blk), &mut visible, err) };
    if st.is_ok() {
        *vis_out = visible != 0;
    }
    st
}
pub unsafe fn sift_r3_vet_vm_trusted(
    fn_ptr: unsafe extern "C" fn(*mut c_void) -> bool,
    arg: *mut u8,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || u64::from(fn_ptr(arg.cast())),
            |ok| *ok_out = ok != 0,
        )
    }
}
pub unsafe fn sift_r3_vet_prefetch_dist(heap: *mut HostRel, max_dist: i32) -> i32 {
    unsafe { crate::leaf::vet_prefetch_dist(heap.cast(), i64::from(max_dist)) as i32 }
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
    found_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut vet_fetch_value2 = u64::from(off);
    let mut vet_fetch_value3 = 0;
    unsafe {
        let status = super::leaves::sift_pg_vet_fetch(
            v.cast(),
            3,
            u64::from(blk),
            &mut vet_fetch_value2,
            &mut vet_fetch_value3,
            err,
        );
        if status.is_ok() {
            {
                let fetched = vet_fetch_value3;
                *found_out = fetched != 0;
            }
        }
        status
    }
}
pub unsafe fn sift_r3_vet_fetch_ctid(
    v: *mut CSiftAggVet,
    addr: u64,
    found_out: &mut bool,
    ctid_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut vet_fetch_value2 = 0;
    let mut vet_fetch_value3 = 0;
    let st = unsafe {
        super::leaves::sift_pg_vet_fetch(
            v.cast(),
            4,
            addr,
            &mut vet_fetch_value2,
            &mut vet_fetch_value3,
            err,
        )
    };
    if st.is_ok() {
        let fetched = vet_fetch_value2;
        let tuple_id = vet_fetch_value3;
        *found_out = fetched != 0;
        *ctid_out = tuple_id;
    }
    st
}
pub unsafe fn sift_r3_gpu_pid_alive(pid: i32) -> bool {
    unsafe { crate::leaf::gpu_pid_alive(i64::from(pid)) != 0 }
}
pub unsafe fn sift_r3_gpu_pid_gone(pid: i32) -> bool {
    unsafe { crate::leaf::gpu_pid_gone(i64::from(pid)) != 0 }
}
pub unsafe fn sift_r3_gpu_now_us() -> u64 {
    unsafe { crate::leaf::gpu_now_us() }
}
pub unsafe fn sift_r3_gpu_my_proc(pid_out: &mut i32, procno_out: &mut i32) {
    unsafe {
        *pid_out = crate::leaf::gpu_my_pid() as i32;
        *procno_out = crate::leaf::gpu_my_procno() as i32;
    }
}
pub unsafe fn sift_r3_gpu_set_latch(procno: i32) {
    unsafe { crate::leaf::gpu_set_latch(i64::from(procno)) };
}
pub unsafe fn sift_r3_gpu_wait_slice(
    ms: i32,
    reset_before: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaves::sift_pg_gpu(i64::from(ms), u64::from(reset_before), err) }
}
pub unsafe fn sift_r3_gpu_call_sink(
    sink: unsafe extern "C" fn(u32, *const c_void, u32, u64, *mut c_void),
    part: u32,
    data: *const u8,
    nrec: u32,
    rec_idx: u64,
    arg: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            sink(part, data.cast_mut().cast(), nrec, rec_idx, arg.cast());
        })
    }
}
