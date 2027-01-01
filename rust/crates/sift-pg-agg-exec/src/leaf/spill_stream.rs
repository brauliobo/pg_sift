use crate::abi::agg::CSiftHugeBytes;
use crate::group::abi::{CAggSet, CSiftAggGroup, CSiftMemTracker};
use crate::host::sift_rs_group_update_set;

use crate::pipe::stream_step::{CSiftStreamBatch, CSiftStreamGroup, CSiftStreamRow};
use crate::scan::vet::CSiftAggVet;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
pub unsafe fn sift_r3_sp_arena_limit() -> u64 {
    unsafe { super::direct::sift_leaf_spill_limit() }
}
pub(crate) unsafe fn append_bytes(hb: &mut CSiftHugeBytes, bytes: &[u8]) -> Result<(), sift_host::SiftError> {
    super::direct::try_pg(|| unsafe { crate::abi::inline::sift_hbytes_put(hb, bytes) })
}
pub(crate) unsafe fn append_text_key(buf: &mut CSiftHugeBytes, text: &[u8]) -> Result<(), sift_host::SiftError> {
    unsafe {
        append_bytes(buf, &(text.len() as u32).to_ne_bytes())?;
        append_bytes(buf, text)
    }
}
pub unsafe fn sift_r3_sp_own_put_cb(
    put_fn: *mut u8,
    arg: *mut u8,
    hash: u64,
    buf: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            let f: unsafe extern "C" fn(*mut c_void, u64, *const c_void, u32) = crate::abi::pg_leaves::fn_ptr(put_fn);
            f(arg.cast(), hash, buf.cast(), len);
        })
    }
}
pub(crate) unsafe fn sift_r3_sp_tx_reset(g: &mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            use crate::abi::pg_sys::MemoryContextAlloc;
            use sift_abi::agg::{SAGG_MAX, SAGG_MIN};
            use sift_abi::pg::{BPCHAROID, TEXTOID, VARCHAROID};
            const SAGG_MIN_DISTINCT: u32 = 19;
            const SAGG_MAX_DISTINCT: u32 = 20;
            let sp = &*g.spec;
            let tmp: *mut sift_abi::HostMemCtx = sift_pg_sys::pg::AllocSetContextCreateInternal(
                g.cx.cast(),
                c"sift agg text winners".as_ptr(),
                0,
                1024,
                8192,
            )
            .cast();
            let nkeep = (g.nsets() * sp.calls.count()).max(1) as usize;
            let keep = crate::abi::pg_sys::MemoryContextAllocZero(tmp, nkeep * core::mem::size_of::<*mut u8>())
                .cast::<*mut u8>();
            for (s, set) in g.sets().iter().enumerate() {
                if set.nk != 0 {
                    continue;
                }
                for (j, ag) in sp.calls.iter().enumerate() {
                    let is_mm = matches!(ag.kind, SAGG_MIN | SAGG_MAX | SAGG_MIN_DISTINCT | SAGG_MAX_DISTINCT);
                    let is_txt = matches!(ag.arg.typid, TEXTOID | VARCHAROID | BPCHAROID);
                    if !is_mm || !is_txt {
                        continue;
                    }
                    let acc = &*set.plain.add(j);
                    let pad = acc.aux;
                    if acc.n > 0 && (pad & crate::spill::group_abi::SIFT_TSLOT_INLINE as i64) == 0 {
                        let len = acc.v1 as u32 as usize;
                        let dst = MemoryContextAlloc(tmp, len).cast::<u8>();
                        sift_pg_base::guard::copy_opt(
                            crate::abi::pg_leaves::u64_p::<u8>(acc.v0).cast_const(),
                            dst,
                            len,
                        );
                        *keep.add(s * sp.calls.len() + j) = dst;
                    }
                }
            }
            crate::abi::handles::sift_tarena_reset(&raw mut g.tx);
            for s in 0..g.nsets() as usize {
                let set = &*g.set_ptr(s);
                if set.nk != 0 {
                    continue;
                }
                for j in 0..sp.calls.len() {
                    let p = *keep.add(s * sp.calls.len() + j);
                    if !p.is_null() {
                        let acc = &mut *set.plain.add(j);
                        let len = acc.v1 as u32;
                        if len <= 8 {
                            acc.v0 = 0;
                            sift_pg_base::guard::copy_opt(p, (&raw mut acc.v0).cast::<u8>(), len as usize);
                            acc.aux = crate::spill::group_abi::SIFT_TSLOT_INLINE as i64;
                        } else {
                            let dst = crate::abi::handles::sift_tarena_resize(
                                &raw mut g.tx,
                                ptr::null_mut(),
                                0,
                                len as usize,
                            );
                            sift_pg_base::guard::copy_opt(p, dst.cast::<u8>(), len as usize);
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
pub unsafe fn sift_r3_sp_mem_begin(g: &mut CSiftAggGroup, spills: bool) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_mem(core::ptr::from_mut(g).cast(), 0, u64::from(spills), eb)
        })
    }
}
pub(crate) unsafe fn sift_r3_sp_mem_check(mt: &mut CSiftMemTracker, exact: bool) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| super::leaves::sift_pg_mem(ptr::from_mut(mt).cast(), 1, u64::from(exact), eb))
    }
}
pub unsafe fn sift_r3_sp_install_own_cbs(set: &mut CAggSet) {
    unsafe { super::direct::sift_leaf_install(ptr::from_mut(set).cast()) };
}
pub(crate) unsafe fn sift_r3_sp_tlht_promote(g: &CSiftAggGroup, set: &mut CAggSet) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            crate::pg::externs::CurrentMemoryContext = g.cx;
            let tlht = crate::abi::pg_sys::MemoryContextAllocZero(
                g.cx,
                core::mem::size_of::<crate::abi::vec::CSiftTwoLevelHT>(),
            );
            set.tlht = tlht.cast();
            crate::vexpr::host::sift_tlht_init_from_ht(tlht.cast(), &raw const set.shape, &mut set.ht);
        })
    }
}
pub(crate) unsafe fn sift_r3_sp_gspill_ensure(
    g: &CSiftAggGroup,
    set: &mut CAggSet,
    io_budget: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            crate::pg::externs::CurrentMemoryContext = g.cx;
            set.spill = crate::host::sift_gspill_new(&raw const set.shape, io_budget).cast();
        })
    }
}
pub(crate) unsafe fn sift_r3_sp_tlht_evict(set: &CAggSet, target: u64) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            let _ = crate::vexpr::host::sift_tlht_evict_coldest(set.tlht.cast(), set.spill.cast(), target);
        })
    }
}
pub(crate) unsafe fn sift_r3_sp_tlht_flush(set: &CAggSet) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_pg(|| {
            crate::vexpr::host::sift_tlht_flush_to_spill(set.tlht.cast(), set.spill.cast(), false);
        })
    }
}
pub unsafe fn sift_r3_sp_tlht_free(set: &mut CAggSet) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            crate::hash::twolevel::sift_tlht_destroy(set.tlht.cast());
            crate::pg::externs::pfree(set.tlht.cast());
            set.tlht = ptr::null_mut();
        })
    }
}
pub(crate) unsafe fn sift_r3_sp_ht_any_overflow(
    g: &CSiftAggGroup,
    mask: u32,
    ht: &crate::abi::vec::CSiftSaltedHT,
) -> Result<bool, sift_host::SiftError> {
    unsafe { crate::leaf::grp_rec_out::native_group_ht_any(g, mask, ht, crate::group::out::group_acc_may_overflow) }
}
pub(crate) unsafe fn sift_r3_sp_gspill_put_ht(set: &CAggSet) -> Result<(), sift_host::SiftError> {
    unsafe { super::direct::try_pg(|| crate::host::sift_gspill_put_ht(set.spill.cast(), &set.ht)) }
}
pub unsafe fn sift_r3_sp_gspill_iter_begin(set: &mut CAggSet, budget: u64) -> Result<(), sift_host::SiftError> {
    set.it = unsafe { super::direct::try_pg(|| crate::host::sift_gspill_iter_begin(set.spill.cast(), budget, true))? }
        .cast();
    Ok(())
}
pub unsafe fn sift_r3_sp_datum_size(d: usize, typlen: i16) -> Result<u64, sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| crate::abi::pg_sys::datumGetSize(d as u64, false, typlen as core::ffi::c_int) as u64)
    }
}
pub unsafe fn sift_r3_rw_gpu_mode() -> c_int {
    unsafe { crate::abi::pg_sys::sift_gpu_mode }
}
pub unsafe fn sift_r3_rw_spec_nvec(spec: *const sift_abi::handles::SiftAggSpec) -> c_int {
    unsafe { super::direct::sift_leaf_nvec(spec.cast()) }
}
pub unsafe fn sift_r3_rw_acc_op(call: *const u8) -> c_int {
    crate::abi::inline::group_acc_op(unsafe { &*call.cast() }) as c_int
}
pub unsafe fn sift_r3_rw_row_prepare(fn_ptr: *mut u8, arg: *mut u8) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            let f: unsafe extern "C" fn(*mut c_void) = crate::abi::pg_leaves::fn_ptr(fn_ptr);
            f(arg.cast());
        })
    }
}
pub unsafe fn sift_r3_rw_update_set(
    g: &mut CSiftAggGroup,
    set_idx: c_int,
    n: u16,
    keyvec: *const *mut u8,
    argvec: *const *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let bs = crate::common::batch_sel_all(n);
        crate::guard::call_host(|err| sift_rs_group_update_set(g, set_idx, &bs, keyvec.cast(), argvec.cast(), err))
    }
}
pub unsafe fn sift_r3_rw_group_finish(g: &mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            crate::host::sift_agg_group_finish(g);
        })
    }
}
pub unsafe fn sift_r3_rw_hold_groups(
    g: &mut CSiftAggGroup,
    cx: *mut sift_abi::HostMemCtx,
    held: *mut u8,
    values: *mut usize,
    isnull: *mut bool,
) -> Result<*mut u8, sift_host::SiftError> {
    let mut rw_fifo_ptr5 = core::ptr::null_mut();
    let mut rw_fifo_value1 = 0;
    unsafe {
        crate::guard::call_host(|err| {
            super::leaves::sift_pg_rw_fifo(
                core::ptr::from_mut(g).cast(),
                cx.cast(),
                held.cast(),
                values.cast(),
                isnull.cast(),
                &mut rw_fifo_ptr5,
                0,
                &mut rw_fifo_value1,
                err,
            )
        })?;
    }
    Ok(rw_fifo_ptr5.cast())
}
pub unsafe fn sift_r3_rw_held_next(
    held: *mut u8,
    held_slot: *mut u8,
    values: *mut usize,
    isnull: *mut bool,
) -> Result<bool, sift_host::SiftError> {
    let mut rw_fifo_ptr5 = core::ptr::null_mut();
    let mut rw_fifo_value1 = 0;
    unsafe {
        crate::guard::call_host(|err| {
            super::leaves::sift_pg_rw_fifo(
                held.cast(),
                held_slot.cast(),
                values.cast(),
                isnull.cast(),
                core::ptr::null_mut(),
                &mut rw_fifo_ptr5,
                1,
                &mut rw_fifo_value1,
                err,
            )
        })?;
    }
    Ok(rw_fifo_value1 != 0)
}
pub unsafe fn sift_r3_rw_free_held(
    held_slot: *mut sift_abi::HostSlot,
    held: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            crate::abi::pg_sys::ExecDropSingleTupleTableSlot(held_slot);
            crate::host::sift_agg_fifo_close(held.cast());
        })
    }
}
pub unsafe fn sift_r3_stream_call_next(
    next_fn: unsafe extern "C" fn(*mut c_void, *mut CSiftStreamBatch) -> bool,
    src: *mut u8,
    out: *mut CSiftStreamBatch,
) -> Result<bool, sift_host::SiftError> {
    super::direct::try_pg(|| unsafe { next_fn(src.cast(), out) })
}
pub unsafe fn sift_r3_stream_call_emit_group(
    emit_fn: unsafe extern "C" fn(*mut c_void, *const CSiftStreamGroup),
    arg: *mut u8,
    g: *const CSiftStreamGroup,
) -> Result<(), sift_host::SiftError> {
    super::direct::try_pg(|| unsafe {
        emit_fn(arg.cast(), g);
    })
}
pub unsafe fn sift_r3_stream_call_emit_row(
    emit_fn: unsafe extern "C" fn(*mut c_void, *const CSiftStreamRow),
    arg: *mut u8,
    r: *const CSiftStreamRow,
) -> Result<(), sift_host::SiftError> {
    super::direct::try_pg(|| unsafe {
        emit_fn(arg.cast(), r);
    })
}
pub unsafe fn sift_r3_vet_is_mvcc(v: &CSiftAggVet) -> bool {
    unsafe { super::direct::sift_leaf_mvcc(v.snap) }
}
pub unsafe fn sift_r3_vet_vm_all_visible(v: &mut CSiftAggVet, blk: u32) -> Result<bool, sift_host::SiftError> {
    let mut visible = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_vet(ptr::from_mut(v).cast(), u64::from(blk), &mut visible, eb)
        })?;
    }
    Ok(visible != 0)
}
pub unsafe fn sift_r3_vet_vm_trusted(v: &CSiftAggVet) -> Result<bool, sift_host::SiftError> {
    match v.vm_trusted {
        Some(trusted) => super::direct::try_pg(|| unsafe { trusted(v.vm_arg) }),
        None => Ok(true),
    }
}
pub unsafe fn sift_r3_vet_prefetch_dist(v: &CSiftAggVet, max_dist: i32) -> i32 {
    unsafe { super::direct::sift_leaf_prefetch(v.heap.cast(), max_dist) }
}
pub unsafe fn sift_r3_vet_prefetch_block(v: &CSiftAggVet, blk: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            super::direct::PrefetchBuffer(v.heap.cast(), 0, blk);
        })
    }
}
pub unsafe fn sift_r3_vet_fetch_blkoff(v: &mut CSiftAggVet, blk: u32, off: u16) -> Result<bool, sift_host::SiftError> {
    let mut offset = u64::from(off);
    let mut found = 0;
    unsafe {
        crate::guard::call_host(|err| {
            super::leaves::sift_pg_vet_fetch(ptr::from_mut(v).cast(), 3, u64::from(blk), &mut offset, &mut found, err)
        })?;
    }
    Ok(found != 0)
}
pub unsafe fn sift_r3_vet_fetch_ctid(v: &mut CSiftAggVet, addr: u64) -> Result<Option<u64>, sift_host::SiftError> {
    let mut found = 0;
    let mut ctid = 0;
    unsafe {
        crate::guard::call_host(|err| {
            super::leaves::sift_pg_vet_fetch(ptr::from_mut(v).cast(), 4, addr, &mut found, &mut ctid, err)
        })?;
    }
    Ok((found != 0).then_some(ctid))
}
pub unsafe fn sift_r3_gpu_pid_alive(pid: i32) -> bool {
    let rc = unsafe { crate::pg::externs::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error().unwrap_or(0) != crate::shared::f2::storage::ESRCH
}
pub unsafe fn sift_r3_gpu_pid_gone(pid: i32) -> bool {
    let rc = unsafe { crate::pg::externs::kill(pid, 0) };
    rc != 0 && std::io::Error::last_os_error().raw_os_error().unwrap_or(0) == crate::shared::f2::storage::ESRCH
}
pub unsafe fn sift_r3_gpu_now_us() -> u64 {
    crate::pg::externs::GetCurrentTimestamp() as u64
}
pub unsafe fn sift_r3_gpu_my_proc(pid_out: &mut i32, procno_out: &mut i32) {
    unsafe {
        *pid_out = crate::pg::externs::MyProcPid;
        *procno_out = sift_pg_sys::pg::MyProcNumber;
    }
}
pub unsafe fn sift_r3_gpu_set_latch(procno: i32) {
    unsafe { super::direct::sift_leaf_latch(procno) };
}
pub unsafe fn sift_r3_gpu_wait_slice(ms: i32, reset_before: bool) -> Result<(), sift_host::SiftError> {
    unsafe { crate::guard::call_host(|eb| super::leaves::sift_pg_gpu(i64::from(ms), u64::from(reset_before), eb)) }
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
            sink(part, data.cast(), nrec, rec_idx, arg.cast());
        })
    }
}
