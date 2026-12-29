use crate::abi::par::{
    CSiftParCoord, CSiftRadixPart, PG_O_RDONLY, PG_O_RDWR, PG_SEEK_END, PG_SHM_MQ_DETACHED,
    PG_SHM_MQ_SUCCESS, PG_WL_EXIT_ON_PM_DEATH, PG_WL_LATCH_SET, SIFT_MAX_RADIX_PARTS,
    SIFT_PAR_LOCAL_DIST_MAX, SIFT_RADIX_MAX_WORKERS, SIFT_RADIX_NO_CHUNK, SIFT_RADIX_PAYLOAD,
    SiftRadixBlockFn, SiftRadixConsumeFn,
};
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    BufFileCreateFileSet, BufFileOpenFileSet, BufFileRead, BufFileReadExact, BufFileSeek,
    BufFileWrite, MyLatch, ResetLatch, WaitLatch, c_try, check_interrupts, ereport_err,
    fast_barrier, fast_lock_acquire, fast_lock_release, invariant_check, mcxt_alloc,
    mcxt_alloc_huge, mcxt_create_small, mcxt_cur, mcxt_switch, palloc0, par_worker_num,
    pwt_pg_entry, repalloc_huge, shm_mq_receive, shm_mq_send, sift_ht_ext, sift_rec_table_init,
    sift_rs_own,
};
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::abi::win_topn::CSiftRecBuf;
use crate::group::abi::CSiftRadixShape;
use crate::group::fast::CSiftInlineKey16;
use crate::hash::table::{sift_ht_clear, sift_ht_destroy};
use crate::host::{sift_rs_radix_reserve_fast, sift_rs_radix_take_chunk};
use crate::par::radix::*;
use crate::pg::externs::{BufFileClose, pfree, sift_rs_owned_drop};
use crate::vexpr::host::{
    sift_dist_add, sift_dist_new, sift_ht_upsert, sift_ht_upsert_wide, sift_rec_flush_ht,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::sync::atomic::Ordering;
use core::{ptr, slice};
use sift_agg_exec::par::radix_buf::{RadixSinkBuf, RadixStageBuf, unpack_framed_chunk};
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
/* ---- SiftRadixLocal ---- */
#[repr(C)]
#[derive(Debug)]
pub struct CSiftRadixLocal {
    coord: *mut CSiftParCoord,
    shape: *const CSiftRadixShape,
    ht: CSiftSaltedHT,
    dist_elems: u32,
    pool_next: u32,
    pool_end: u32,
    spill_part: u32,
    stage: *mut RadixStageBuf,
    stage_own: *mut c_void,
    spill_file: *mut sift_abi::HostBufFile,
    spill_cx: *mut sift_abi::HostMemCtx,
    spill_created: [bool; SIFT_MAX_RADIX_PARTS],
    has_ht: bool,
    rec: CSiftRecBuf,
}
unsafe extern "C" fn drop_radix_stage(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<RadixStageBuf>()) });
    }
}
unsafe fn local_alloc(
    c: *mut CSiftParCoord,
    sh: *const CSiftRadixShape,
    has_ht: bool,
) -> Result<*mut CSiftRadixLocal, SiftError> {
    let l = palloc0(size_of::<CSiftRadixLocal>())?.cast::<CSiftRadixLocal>();
    unsafe {
        (*l).coord = c;
        (*l).shape = sh;
        (*l).has_ht = has_ht;
        if has_ht {
            let lcap = (*c).local_cap;
            c_try(|| sift_rec_table_init(&raw mut (*l).ht, lcap, &*sh))?;
        }
        let stage = Box::into_raw(Box::new(RadixStageBuf::new(
            (*c).n_parts,
            (*c).radix_bits,
            (*c).stage_cap,
        )));
        (*l).stage = stage;
        let cx = mcxt_cur();
        (*l).stage_own = c_try(|| sift_rs_own(cx, stage.cast(), drop_radix_stage))?;
    }
    Ok(l)
}
pub unsafe fn sift_radix_local_new(
    c: *mut CSiftParCoord,
    sh: *const CSiftRadixShape,
) -> *mut CSiftRadixLocal {
    unsafe { pwt_pg_entry(|| local_alloc(c, sh, true)) }
}
pub unsafe fn sift_radix_local_new_raw(c: *mut CSiftParCoord) -> *mut CSiftRadixLocal {
    unsafe { pwt_pg_entry(|| local_alloc(c, ptr::null(), false)) }
}
unsafe fn reserve_chunk(
    l: *mut CSiftRadixLocal,
    part: *mut CSiftRadixPart,
    len: u32,
    chunk_out: *mut u32,
    at_out: *mut u32,
) -> bool {
    unsafe {
        let c = (*l).coord;
        loop {
            let mut cur = 0u32;
            if sift_rs_radix_reserve_fast(
                (&raw const (*part).head),
                len,
                SIFT_RADIX_PAYLOAD,
                chunk_out,
                at_out,
                &raw mut cur,
            ) {
                return true;
            }
            fast_lock_acquire(opaque(&raw mut (*part).rollover));
            if (((*part).head.load(Ordering::Acquire) >> 32) as u32) != cur {
                fast_lock_release(opaque(&raw mut (*part).rollover));
                continue;
            }
            let idx = sift_rs_radix_take_chunk(
                (&raw const (*c).next_free_chunk),
                (*c).max_chunks,
                (*c).n_participants,
                &raw mut (*l).pool_next,
                &raw mut (*l).pool_end,
            );
            if idx == SIFT_RADIX_NO_CHUNK {
                fast_lock_release(opaque(&raw mut (*part).rollover));
                return false;
            }
            let ch = chunk_at(c, idx);
            (*ch).committed.store(0, Ordering::Relaxed);
            (*ch).next_chunk = cur;
            let new_head = (u64::from(idx) << 32) | u64::from(len);
            let _ = (*part).head.swap(new_head, Ordering::AcqRel);
            fast_lock_release(opaque(&raw mut (*part).rollover));
            *chunk_out = idx;
            *at_out = 0;
            return true;
        }
    }
}
fn spill_close(l: &mut CSiftRadixLocal) -> Result<(), SiftError> {
    unsafe {
        if !l.spill_file.is_null() {
            let f = l.spill_file;
            l.spill_file = ptr::null_mut();
            c_try(|| BufFileClose(f))?;
        }
        if !l.spill_cx.is_null() {
            let cx = l.spill_cx;
            l.spill_cx = ptr::null_mut();
            c_try(|| MemoryContextDelete(cx))?;
        }
    }
    Ok(())
}
unsafe fn append_block(l: *mut CSiftRadixLocal, p: u32, blk: &[u8]) -> Result<(), SiftError> {
    let len = blk.len() as u32;
    unsafe {
        let c = (*l).coord;
        let part = &raw mut (*c).parts[p as usize];
        let (mut idx, mut at) = (0u32, 0u32);
        if len <= SIFT_RADIX_PAYLOAD && reserve_chunk(l, part, len, &raw mut idx, &raw mut at) {
            let ch = chunk_at(c, idx);
            let dst = ch.add(1).cast::<u8>().add(at as usize);
            ptr::copy_nonoverlapping(blk.as_ptr(), dst, len as usize);
            (*ch).committed.fetch_add(len, Ordering::AcqRel);
            return Ok(());
        }
        if !(*l).spill_file.is_null() && (*l).spill_part != p {
            spill_close(&mut *(l))?;
        }
        if (*l).spill_file.is_null() {
            let w = par_worker_num() + 1;
            invariant_check(
                w >= 0 && (w as u32) < (*c).n_participants,
                "parallel radix participant index fits the coordinator",
            )?;
            let name = std::ffi::CString::new(format!("g{}_w{}_p{}", (*c).rescan_gen, w as u32, p))
                .unwrap_or_default();
            let scx = mcxt_create_small(mcxt_cur(), c"sift radix spill")?;
            (*l).spill_cx = scx;
            let old = mcxt_switch(scx);
            let fs = (*c)
                .spill_files
                .as_mut_ptr()
                .cast::<sift_abi::handles::FileSet>();
            let bf_res = if !(*l).spill_created[p as usize] {
                let r = c_try(|| BufFileCreateFileSet(fs, name.as_ptr()));
                if r.is_ok() {
                    (*l).spill_created[p as usize] = true;
                }
                r
            } else {
                c_try(|| {
                    let f = BufFileOpenFileSet(fs, name.as_ptr(), PG_O_RDWR, false);
                    let _ = BufFileSeek(f, 0, 0, PG_SEEK_END);
                    f
                })
            };
            mcxt_switch(old);
            (*l).spill_file = bf_res?;
            (*l).spill_part = p;
        }
        let sf = (*l).spill_file;
        c_try(|| {
            BufFileWrite(sf, (&raw const len).cast(), size_of::<u32>());
            BufFileWrite(sf, blk.as_ptr().cast(), len as usize);
        })?;
        if (*part).spilled.load(Ordering::Relaxed) == 0 {
            (*part).spilled.store(1, Ordering::Release);
        }
    }
    Ok(())
}
pub unsafe fn radix_put_inner(
    l: *mut CSiftRadixLocal,
    hash: u64,
    rec: &[u8],
) -> Result<(), SiftError> {
    unsafe {
        let stage = &mut *(*l).stage;
        stage.put_rec(hash, rec, |part, blk, _n_items| append_block(l, part, blk))
    }
}
pub unsafe fn radix_stage_slot_inner(
    l: *mut CSiftRadixLocal,
    hash: u64,
    len: u32,
) -> Result<*mut u8, SiftError> {
    unsafe {
        let stage = &mut *(*l).stage;
        match stage.reserve_slot(hash, len as usize, |part, blk, _n_items| {
            append_block(l, part, blk)
        })? {
            Some((off, n)) => Ok(stage.slot_mut(off, n).as_mut_ptr()),
            None => Ok(ptr::null_mut()),
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_radix_put(
    l: *mut CSiftRadixLocal,
    hash: u64,
    rec: *const c_void,
    len: u32,
) {
    unsafe {
        pwt_pg_entry(|| {
            let bytes = crate::guard::opt_slice(rec.cast::<u8>(), len as usize);
            radix_put_inner(l, hash, bytes)
        });
    }
}
unsafe extern "C" fn local_put_cb(arg: *mut c_void, hash: u64, rec: *const u8, len: u32) {
    unsafe { sift_radix_put(arg.cast(), hash, rec.cast(), len) };
}
unsafe fn local_flush(l: *mut CSiftRadixLocal) -> Result<(), SiftError> {
    unsafe {
        let ht = &raw mut (*l).ht;
        let sh = (*l).shape;
        let rb = &raw mut (*l).rec;
        c_try(|| sift_rec_flush_ht(ht, sh, rb, (local_put_cb as *const u8).cast(), l.cast()))?;
        sift_ht_clear(ht);
        (*l).dist_elems = 0;
    }
    Ok(())
}
unsafe fn local_room(l: *mut CSiftRadixLocal, kl: u32) -> Result<(), SiftError> {
    unsafe {
        let ht = &(*l).ht;
        if ht.count >= ht.grow_at
            || (*l).dist_elems >= SIFT_PAR_LOCAL_DIST_MAX
            || (ht.arena_used > 0
                && (ht.arena_used as usize) + (kl as usize)
                    > ((*(*l).coord).local_cap as usize) * size_of::<CSiftAggSlot64>())
        {
            local_flush(l)?;
        }
    }
    Ok(())
}
pub unsafe fn sift_radix_local_upsert(
    l: *mut CSiftRadixLocal,
    h: u64,
    k: *const CSiftInlineKey16,
    f: *mut bool,
) -> *mut CSiftAggSlot64 {
    unsafe {
        pwt_pg_entry(|| {
            local_room(l, 0)?;
            let ht = &raw mut (*l).ht;
            let s = c_try(|| sift_ht_upsert(ht, h, k.cast(), f))?;
            if !*f && !(*(*l).shape).init.is_null() {
                call_shape_init(l, s)?;
            }
            Ok(s)
        })
    }
}
pub unsafe fn sift_radix_local_upsert_wide(
    l: *mut CSiftRadixLocal,
    h: u64,
    k: *const u8,
    len: u32,
    nl: u64,
    f: *mut bool,
) -> *mut CSiftAggSlot64 {
    unsafe {
        pwt_pg_entry(|| {
            local_room(l, len)?;
            let ht = &raw mut (*l).ht;
            let s = c_try(|| sift_ht_upsert_wide(ht, h, k.cast(), len, nl, f))?;
            if !*f && !(*(*l).shape).init.is_null() {
                call_shape_init(l, s)?;
            }
            Ok(s)
        })
    }
}
#[repr(C)]
struct ShapeInitView {
    _pad: [u8; 24],
    init: Option<unsafe extern "C" fn(*const CSiftRadixShape, *mut CSiftAggSlot64, *mut u8)>,
}
unsafe fn call_shape_init(
    l: *mut CSiftRadixLocal,
    s: *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    unsafe {
        let view = &*(*l).shape.cast::<ShapeInitView>();
        if let Some(init_fn) = view.init {
            let ext = if (*l).ht.ext_stride != 0 {
                sift_ht_ext(&raw const (*l).ht, s)
            } else {
                ptr::null_mut()
            };
            let sh = (*l).shape;
            c_try(|| init_fn(sh, s, ext))?;
        }
    }
    Ok(())
}
pub unsafe fn sift_radix_local_ext(l: *mut CSiftRadixLocal, s: *mut CSiftAggSlot64) -> *mut u8 {
    unsafe { sift_ht_ext(&raw const (*l).ht, s) }
}
pub unsafe fn sift_radix_local_dist_add(l: *mut CSiftRadixLocal, s: *mut CSiftAggSlot64, v: u64) {
    unsafe {
        pwt_pg_entry(|| {
            let ext = sift_ht_ext(&raw const (*l).ht, s);
            let setp = ext
                .add((*(*l).shape).ext_dist_off as usize)
                .cast::<*mut u8>();
            if (*setp).is_null() {
                let old = mcxt_switch((*l).ht.cxt);
                let r = c_try(|| sift_dist_new());
                mcxt_switch(old);
                *setp = r?.cast();
            }
            let set = *setp;
            let added = c_try(|| sift_dist_add(set.cast(), v))?;
            (*l).dist_elems = (*l).dist_elems.wrapping_add(u32::from(added));
            Ok(())
        });
    }
}
unsafe fn local_free(l: *mut CSiftRadixLocal) -> Result<(), SiftError> {
    unsafe {
        spill_close(&mut *(l))?;
        if (*l).has_ht {
            sift_ht_destroy(&raw mut (*l).ht);
        }
        let own = (*l).stage_own;
        c_try(|| sift_rs_owned_drop(own.cast()))?;
        if !(*l).rec.p.is_null() {
            let rp: *mut u8 = (*l).rec.p.cast();
            c_try(|| pfree(rp.cast()))?;
        }
        c_try(|| pfree(l.cast()))?;
    }
    Ok(())
}
pub unsafe fn sift_radix_local_finish(l: *mut CSiftRadixLocal) {
    unsafe {
        pwt_pg_entry(|| {
            if (*l).has_ht {
                local_flush(l)?;
            }
            let stage = &mut *(*l).stage;
            stage.flush_all(|part, blk, _n_items| append_block(l, part, blk))?;
            let pi = stage.part_items();
            let c = (*l).coord;
            for (p, &cnt) in pi.iter().enumerate().take((*c).n_parts as usize) {
                if cnt != 0 {
                    (*c).parts[p].est_rows.fetch_add(cnt, Ordering::Relaxed);
                }
            }
            local_free(l)
        });
    }
}
pub unsafe fn sift_radix_local_abort(l: *mut CSiftRadixLocal) {
    unsafe { pwt_pg_entry(|| local_free(l)) };
}
/* ---- SiftRadixSpillReader & scan_part ---- */
#[repr(C)]
#[derive(Debug)]
pub struct CSiftRadixSpillReader {
    cx: *mut sift_abi::HostMemCtx,
    rescan_gen: u32,
    n_parts: u32,
    cap: u32,
    buf: *mut u8,
}
pub unsafe fn sift_radix_spill_reader_new() -> *mut CSiftRadixSpillReader {
    unsafe {
        pwt_pg_entry(|| {
            let sr = palloc0(size_of::<CSiftRadixSpillReader>())?.cast::<CSiftRadixSpillReader>();
            (*sr).cx = mcxt_cur();
            Ok(sr)
        })
    }
}
pub unsafe fn sift_radix_spill_reader_free(sr: *mut CSiftRadixSpillReader) {
    if sr.is_null() {
        return;
    }
    unsafe {
        pwt_pg_entry(|| {
            if !(*sr).buf.is_null() {
                let b: *mut u8 = (*sr).buf.cast();
                c_try(|| pfree(b.cast()))?;
            }
            c_try(|| pfree(sr.cast()))
        });
    }
}
pub unsafe fn radix_scan_part_inner(
    c: *mut CSiftParCoord,
    sr_in: *mut CSiftRadixSpillReader,
    part: u32,
    _keep: bool,
    fn_cb: SiftRadixBlockFn,
    arg: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        let pt = &(*c).parts[part as usize];
        let mut i = (pt.head.load(Ordering::Acquire) >> 32) as u32;
        while i != SIFT_RADIX_NO_CHUNK {
            let ch = chunk_at(c, i);
            check_interrupts()?;
            let comm = (*ch).committed.load(Ordering::Acquire);
            let data = ch.add(1).cast::<u8>();
            c_try(|| fn_cb(arg.cast(), data, comm))?;
            i = (*ch).next_chunk;
        }
        if pt.spilled.load(Ordering::Acquire) != 0 {
            let mut loc = CSiftRadixSpillReader {
                cx: mcxt_cur(),
                rescan_gen: 0,
                n_parts: 0,
                cap: 0,
                buf: ptr::null_mut(),
            };
            let pooled = !sr_in.is_null();
            let sr = if pooled { sr_in } else { &raw mut loc };
            if pooled && ((*sr).rescan_gen != (*c).rescan_gen || (*sr).n_parts != (*c).n_parts) {
                (*sr).rescan_gen = (*c).rescan_gen;
                (*sr).n_parts = (*c).n_parts;
            }
            if (*sr).buf.is_null() {
                (*sr).cap = SIFT_RADIX_PAYLOAD;
                (*sr).buf = mcxt_alloc((*sr).cx, (*sr).cap as usize)?.cast();
            }
            fast_barrier();
            let nw = (*c).n_participants.min(SIFT_RADIX_MAX_WORKERS as u32);
            let fs = (*c)
                .spill_files
                .as_mut_ptr()
                .cast::<sift_abi::handles::FileSet>();
            for w in 0..nw {
                let name = std::ffi::CString::new(format!("g{}_w{}_p{}", (*c).rescan_gen, w, part))
                    .unwrap_or_default();
                let f = c_try(|| BufFileOpenFileSet(fs, name.as_ptr(), PG_O_RDONLY, true))?;
                if f.is_null() {
                    continue;
                }
                loop {
                    check_interrupts()?;
                    let mut len = 0u32;
                    let n = c_try(|| BufFileRead(f, (&raw mut len).cast(), size_of::<u32>()))?;
                    if n == 0 {
                        break;
                    }
                    if n != size_of::<u32>() {
                        let _ = c_try(|| BufFileClose(f));
                        return Err(ereport_err(
                            1,
                            "could not read parallel spill block header",
                            None,
                            None,
                        ));
                    }
                    if len > (*sr).cap {
                        let old = mcxt_switch((*sr).cx);
                        let nb = if !(*sr).buf.is_null() {
                            let oldb = (*sr).buf.cast::<u8>();
                            c_try(|| repalloc_huge(oldb, len as usize))
                        } else {
                            mcxt_alloc_huge((*sr).cx, len as usize, false)
                        };
                        mcxt_switch(old);
                        (*sr).buf = nb?.cast();
                        (*sr).cap = len;
                    }
                    let bp = (*sr).buf;
                    c_try(|| BufFileReadExact(f, bp.cast(), len as usize))?;
                    c_try(|| fn_cb(arg.cast(), bp, len))?;
                }
                c_try(|| BufFileClose(f))?;
            }
            if !pooled && !(*sr).buf.is_null() {
                let bp: *mut u8 = (*sr).buf.cast();
                c_try(|| pfree(bp.cast()))?;
            }
        }
    }
    Ok(())
}
pub unsafe fn sift_radix_scan_part_with(
    c: *mut CSiftParCoord,
    sr: *mut CSiftRadixSpillReader,
    part: u32,
    keep: bool,
    fn_cb: SiftRadixBlockFn,
    arg: *mut u8,
) {
    unsafe { pwt_pg_entry(|| radix_scan_part_inner(c, sr, part, keep, fn_cb, arg)) };
}
pub unsafe fn sift_radix_scan_part(
    c: *mut CSiftParCoord,
    part: u32,
    keep: bool,
    fn_cb: SiftRadixBlockFn,
    arg: *mut u8,
) {
    unsafe { sift_radix_scan_part_with(c, ptr::null_mut(), part, keep, fn_cb, arg) };
}
/* ---- SiftRadixSink & sift_radix_drain ---- */
#[repr(C)]
#[derive(Debug)]
pub struct CSiftRadixSink {
    mqh: *mut sift_abi::handles::ShmMqHandle,
    consume: SiftRadixConsumeFn,
    arg: *mut c_void,
    rs: *mut RadixSinkBuf,
    own: *mut c_void,
}
unsafe extern "C" fn drop_radix_sink(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<RadixSinkBuf>()) });
    }
}
unsafe fn sink_send(mqh: *mut sift_abi::handles::ShmMqHandle, d: &[u8]) -> Result<(), SiftError> {
    let res = unsafe { c_try(|| shm_mq_send(mqh, d.len(), d.as_ptr().cast(), false, true)) }?;
    if res == PG_SHM_MQ_DETACHED {
        return Err(ereport_err(
            2,
            "lost connection to the parallel aggregate leader",
            None,
            None,
        ));
    }
    Ok(())
}
pub unsafe extern "C" fn sift_radix_sink_new(
    mqh: *mut sift_abi::handles::ShmMqHandle,
    consume: SiftRadixConsumeFn,
    arg: *mut c_void,
) -> *mut CSiftRadixSink {
    unsafe {
        pwt_pg_entry(|| {
            let s = palloc0(size_of::<CSiftRadixSink>())?.cast::<CSiftRadixSink>();
            (*s).mqh = mqh;
            (*s).consume = consume;
            (*s).arg = arg;
            if !mqh.is_null() {
                let rs = Box::into_raw(Box::new(RadixSinkBuf::new(SIFT_RADIX_PAYLOAD as usize)));
                (*s).rs = rs;
                let cx = mcxt_cur();
                (*s).own = c_try(|| sift_rs_own(cx, rs.cast(), drop_radix_sink))?;
            }
            Ok(s)
        })
    }
}
pub unsafe extern "C" fn sift_radix_sink_put(s: *mut CSiftRadixSink, rec: *const c_void, len: u32) {
    unsafe {
        pwt_pg_entry(|| {
            if (*s).mqh.is_null() {
                let (cb, a) = ((*s).consume, (*s).arg);
                c_try(|| cb(a, rec, len))
            } else {
                let bytes = slice::from_raw_parts(rec.cast::<u8>(), len as usize);
                let mqh = (*s).mqh;
                (&mut *(*s).rs).put(bytes, |chunk| sink_send(mqh, chunk))
            }
        });
    }
}
pub unsafe extern "C" fn sift_radix_sink_finish(s: *mut CSiftRadixSink) {
    unsafe {
        pwt_pg_entry(|| {
            if !(*s).mqh.is_null() {
                let mqh = (*s).mqh;
                (&mut *(*s).rs).finish(|chunk| sink_send(mqh, chunk))?;
                let own = (*s).own;
                c_try(|| sift_rs_owned_drop(own.cast()))?;
            }
            c_try(|| pfree(s.cast()))
        });
    }
}
pub unsafe extern "C" fn sift_radix_drain(
    mqh: *mut *mut sift_abi::handles::ShmMqHandle,
    n: c_int,
    consume: SiftRadixConsumeFn,
    arg: *mut c_void,
) {
    unsafe {
        pwt_pg_entry(|| {
            let n_usize = n.max(0) as usize;
            let mut done = vec![false; n_usize];
            let mut left = n;
            let ev = cached_wait_event(&RADIX_DRAIN_EV, c"SiftRadixDrain")?;
            while left > 0 {
                let mut prog = false;
                check_interrupts()?;
                for (w, is_done) in done.iter_mut().enumerate().take(n_usize) {
                    if *is_done {
                        continue;
                    }
                    let (mut nb, mut d) = (0usize, ptr::null_mut());
                    let h = *mqh.add(w);
                    let r = c_try(|| shm_mq_receive(h, &raw mut nb, &raw mut d, true))?;
                    if r == PG_SHM_MQ_DETACHED {
                        *is_done = true;
                        left -= 1;
                    } else if r == PG_SHM_MQ_SUCCESS {
                        let chunk = crate::guard::opt_slice(d.cast::<u8>(), nb);
                        unpack_framed_chunk(chunk, |rec| {
                            c_try(|| consume(arg, rec.as_ptr().cast(), rec.len() as u32))
                        })?;
                        prog = true;
                    }
                }
                if left > 0 && !prog {
                    c_try(|| {
                        let _ = WaitLatch(MyLatch, PG_WL_LATCH_SET | PG_WL_EXIT_ON_PM_DEATH, 0, ev);
                        ResetLatch(MyLatch);
                    })?;
                }
            }
            Ok(())
        });
    }
}
