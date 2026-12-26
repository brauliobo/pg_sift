//! Group-commit shard apply engine replacing `sift_r3_l0s_shard_apply_try`,
//! `r3_place_pages`, `r3_slab_fmt`, `r3_pd_fmt`, `r3_pd_add`, `r3_note_flush_dir`
//! in `src/col/f2/l0/href_pg_ext.c`, backed by safe `sift_f2_l0::l0_wire`.

use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::{SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_l0::l0_wire::{
    SIFT_L0_FLUSH_RUNNING, SIFT_L0_HEAPREF_CAP, SIFT_L0_SLAB_FLUSH_ROWS, raw_page_free,
    shard_dir_flush_want, shard_pd_add_raw, shard_pd_format_raw, shard_slab_add_batch_raw,
    shard_slab_format_raw,
};
use sift_host::SiftError;

use crate::c_host::sift_host_limit_get;
use crate::guard::opt_slice;
use crate::r3_f2_gp_ffi::l0_ffi::href::{
    SIFT_L0_GC_SHARD_HEAPREF, sift_l0_href_add, sift_l0_href_fxid, sift_r3_l0h_next_fxid,
    sift_r3_l0h_xid_fxid_at,
};
use crate::r3_f2_gp_ffi::l0_ffi::{SIFT_L0_GC_APPLIED, SIFT_L0_GC_NO_PAGES, SIFT_L0_GC_STALE};

use super::*;

const SIFT_L0_GC_SHARD_MASK: u16 = 0x00FF;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_COMB_APPLIED;
use crate::f2::storage::abi::consts::SIFT_L0_FRESH_MAX;

#[repr(C)]
struct CL0ShardCtx {
    io: *const CL0PageIO,
    shm: *mut CL0ShardShm,
    committed: *mut bool,
    leader_procno: i32,
    flush_now_pages: u32,
}

use crate::r3_f2_gp_ffi::l0_ffi::pg_l0::{
    sift_r3_l0s_io_alloc_pooled_try, sift_r3_l0s_io_rec_abort_try, sift_r3_l0s_test_rotate_fail_try,
};

#[derive(Copy, Clone, Default)]
struct LaneState {
    done: usize,
    slab_full: bool,
    pd_full: bool,
    href: bool,
}

#[inline]
unsafe fn slot_slab_bytes(slot: *const u8) -> u32 {
    // SAFETY: `SiftL0GcSlotHdr::slab_bytes` sits at byte offset 24.
    unsafe { *slot.add(24).cast::<u32>() }
}

#[inline]
unsafe fn slot_ndels(slot: *const u8) -> u16 {
    // SAFETY: `SiftL0GcSlotHdr::ndels` sits at byte offset 28.
    unsafe { *slot.add(28).cast::<u16>() }
}

#[inline]
unsafe fn slot_shard_id(slot: *const u8) -> u16 {
    // SAFETY: `SiftL0GcSlotHdr::shard_id` sits at byte offset 30.
    unsafe { *slot.add(30).cast::<u16>() }
}

#[inline]
unsafe fn slot_expect_slab_blk(slot: *const u8) -> u32 {
    // SAFETY: `SiftL0GcSlotHdr::expect_slab_blk` sits at byte offset 56.
    unsafe { *slot.add(56).cast::<u32>() }
}

#[inline]
unsafe fn slot_procno(slot: *const u8) -> i32 {
    // SAFETY: `SiftCombHdr::procno` sits at byte offset 8.
    unsafe { *slot.add(8).cast::<i32>() }
}

#[inline]
unsafe fn slot_set_result(slot: *mut u8, res: u32) {
    // SAFETY: `SiftCombHdr::result` sits at byte offset 12.
    unsafe { *slot.add(12).cast::<u32>() = res };
}

#[inline]
unsafe fn slot_publish_applied(slot: *mut u8) {
    // SAFETY: `SiftCombHdr::state` is `AtomicU32` at byte offset 0.
    unsafe { (*slot.cast::<AtomicU32>()).store(SIFT_COMB_APPLIED, Ordering::Release) };
}

#[inline]
fn href_page_room(pg: &[u8; SIFT_RS_BLCKSZ]) -> u32 {
    let prows = u16::from_le_bytes([pg[24 + 16], pg[24 + 17]]) as usize;
    SIFT_L0_HEAPREF_CAP.saturating_sub(prows) as u32
}

unsafe fn place_pages(
    slab: &mut [u8; SIFT_RS_BLCKSZ],
    mut pd: Option<&mut [u8; SIFT_RS_BLCKSZ]>,
    items: &[*mut c_void],
    ln: &mut LaneState,
) -> bool {
    let mut changed = false;
    ln.slab_full = false;
    ln.pd_full = false;
    while ln.done < items.len() {
        let slot = items[ln.done].cast::<u8>();
        // SAFETY: `slot` is a valid 4 KiB `SiftL0GcSlot`.
        let (bytes, ndels) = unsafe { (slot_slab_bytes(slot), u32::from(slot_ndels(slot))) };
        let nrefs = bytes / 12;
        ln.slab_full = if ln.href {
            href_page_room(slab) < nrefs
        } else {
            raw_page_free(slab) < bytes
        };
        ln.pd_full = ndels > 0
            && match pd.as_deref() {
                None => true,
                Some(p) => raw_page_free(p) < ndels * 16,
            };
        if ln.slab_full || ln.pd_full {
            break;
        }
        // SAFETY: `payload` begins at byte offset 128 of `SiftL0GcSlot`.
        let pay = unsafe { slot.add(128) };
        if bytes > 0 {
            if ln.href {
                // SAFETY: `pay` holds `nrefs` `CL0HeapRef`s; `slab` is a valid 8 KiB href page.
                unsafe { sift_l0_href_add(slab.as_mut_ptr().cast(), pay.cast(), nrefs) };
            } else {
                // SAFETY: `pay` holds a pre-encoded `SiftL0BatchHeader` of `bytes` bytes (`xmin` at offset 8).
                let (rec_slice, xmin) =
                    unsafe { (opt_slice(pay, bytes as usize), *pay.add(8).cast::<u32>()) };
                // SAFETY: converts `xmin` to full XID via non-throwing helper.
                let fxid = unsafe { sift_l0_href_fxid(xmin) };
                shard_slab_add_batch_raw(slab, rec_slice, fxid);
            }
        }
        if ndels > 0
            && let Some(pd_pg) = pd.as_deref_mut()
        {
            // SAFETY: `dels` follow `bytes` bytes of slab payload at `slot + 128 + bytes`.
            let dels_raw = unsafe { opt_slice(pay.add(bytes as usize), (ndels as usize) * 16) };
            // SAFETY: reads `ReadNextFullTransactionId` once for widening `min_xid`/`max_xid`.
            let next_fxid = unsafe { sift_r3_l0h_next_fxid() };
            shard_pd_add_raw(pd_pg, dels_raw, ndels, |xid| {
                // SAFETY: `sift_r3_l0h_xid_fxid_at` is pure non-throwing.
                unsafe { sift_r3_l0h_xid_fxid_at(next_fxid, xid) }
            });
        }
        changed |= bytes > 0 || ndels > 0;
        ln.done += 1;
    }
    changed
}

#[repr(C)]
struct ShardDirFull {
    dir_magic: u32,
    nshards: u16,
    dir_flags: u16,
    dir_gen: u64,
    draining_slab_blk: u32,
    pad: u32,
    slab_tail: [u32; 8],
    slab_pages: [u16; 8],
    slab_rows: [u32; 8],
    pd_tail: [u32; 8],
    pd_pages: [u16; 8],
}

const _: () = assert!(core::mem::size_of::<ShardDirFull>() == 152);

/// Updates `shm->flush_wanted` from `dir` totals (`sift_r3_l0s_note_flush`).
pub(crate) fn note_flush_dir_impl(dir: &CL0ShardDirData, shm: &CL0ShardShm, limit: u32) {
    // SAFETY: `CL0ShardDirData` and `ShardDirFull` are both 152-byte mirrors of `SiftL0ShardDirData`.
    let full = unsafe { &*(&raw const *dir).cast::<ShardDirFull>() };
    // SAFETY: reads `l0_slab_flush_rows` limit via `sift_host_limit_get`.
    let lim = unsafe {
        sift_host_limit_get(
            c"l0_slab_flush_rows".as_ptr(),
            i64::from(SIFT_L0_SLAB_FLUSH_ROWS),
        )
    } as u32;
    let want = shard_dir_flush_want(
        full.nshards as usize,
        &full.slab_rows,
        &full.slab_pages,
        &full.pd_pages,
        limit,
        lim,
    );
    let mut cur = shm.flush_wanted.load(Ordering::Relaxed);
    while cur < SIFT_L0_FLUSH_RUNNING && want > cur {
        match shm
            .flush_wanted
            .compare_exchange_weak(cur, want, Ordering::AcqRel, Ordering::Relaxed)
        {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

/// Full implementation of `sift_r3_l0_shard_apply`.
pub(crate) unsafe fn shard_apply_impl(
    ctx: *mut c_void,
    items_ptr: *const *mut c_void,
    n: u32,
) -> Result<(), SiftError> {
    // SAFETY: `ctx` is `&CL0ShardCtx` and `items_ptr` holds `n` non-null `SiftL0GcSlot *`.
    let (c, items) = unsafe {
        (
            &*ctx.cast::<CL0ShardCtx>(),
            opt_slice(items_ptr, n as usize),
        )
    };
    if items.is_empty() {
        return Ok(());
    }
    // SAFETY: `c.shm` is a valid `CL0ShardShm *`.
    let shm = unsafe { &*c.shm };
    let first = items[0].cast::<u8>();
    // SAFETY: reads `shard_id` and `expect_slab_blk` from first slot.
    let (raw_sid, expect_blk) = unsafe { (slot_shard_id(first), slot_expect_slab_blk(first)) };
    let s = (raw_sid & SIFT_L0_GC_SHARD_MASK) as usize;
    let mut ln = LaneState {
        done: 0,
        slab_full: false,
        pd_full: false,
        href: (raw_sid & SIFT_L0_GC_SHARD_HEAPREF) != 0,
    };

    if expect_blk != shm.dir_blk.load(Ordering::Relaxed) {
        for &it in items {
            // SAFETY: marks each slot stale.
            unsafe { slot_set_result(it.cast(), SIFT_L0_GC_STALE) };
        }
        return Ok(());
    }

    let mut eb = SiftErrBuf::zeroed();
    let mut nsucc: usize = 0;
    {
        let tail = shm.tail[s].load(Ordering::Relaxed);
        let pdb = shm.pd_tail[s].load(Ordering::Relaxed);
        let (mut tb, mut td) = (0u32, 0u32);
        for &it in items {
            // SAFETY: sums required bytes and deletes across batch slots.
            unsafe {
                tb += slot_slab_bytes(it.cast());
                td += u32::from(slot_ndels(it.cast()));
            }
        }
        let mut pg_ptr: *const c_char = ptr::null();
        // SAFETY: read-locks slab tail page via `CL0PageIO`.
        let rc =
            unsafe { sift_r3_l0h_io_rdlock_try(c.io, tail, SIFT_PT_L0_SLAB, &mut pg_ptr, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: `pg_ptr` is a valid 8 KiB page; unlocks immediately after check.
        let mut fits = unsafe { raw_page_free(&*pg_ptr.cast::<[u8; SIFT_RS_BLCKSZ]>()) >= tb };
        // SAFETY: releases read lock on `tail`.
        unsafe { sift_r3_l0h_io_rdunlock(c.io, tail) };

        if fits && td > 0 {
            if pdb == INVALID_BLOCK_NUMBER {
                fits = false;
            } else {
                let mut pd_ptr: *const c_char = ptr::null();
                // SAFETY: read-locks pending-delete tail page.
                let rc2 = unsafe {
                    sift_r3_l0h_io_rdlock_try(c.io, pdb, SIFT_PT_PEND_DEL, &mut pd_ptr, &mut eb)
                };
                if rc2 != SiftStatus::Ok {
                    return Err(err_from_buf(rc2, &eb));
                }
                // SAFETY: checks free space on `pd_ptr` and releases lock.
                fits = unsafe { raw_page_free(&*pd_ptr.cast::<[u8; SIFT_RS_BLCKSZ]>()) >= td * 16 };
                // SAFETY: releases read lock on `pdb`.
                unsafe { sift_r3_l0h_io_rdunlock(c.io, pdb) };
            }
        }

        if !fits {
            let mut slab_cp = [0u8; SIFT_RS_BLCKSZ];
            let mut pd_cp = [0u8; SIFT_RS_BLCKSZ];
            let mut has_pd = pdb != INVALID_BLOCK_NUMBER;
            let mut sp: *const c_char = ptr::null();
            // SAFETY: copies tail slab page for dry-run rotation count.
            let rc_s =
                unsafe { sift_r3_l0h_io_rdlock_try(c.io, tail, SIFT_PT_L0_SLAB, &mut sp, &mut eb) };
            if rc_s != SiftStatus::Ok {
                return Err(err_from_buf(rc_s, &eb));
            }
            // SAFETY: copies 8 KiB page and unlocks.
            unsafe {
                slab_cp.copy_from_slice(opt_slice(sp.cast::<u8>(), SIFT_RS_BLCKSZ));
                sift_r3_l0h_io_rdunlock(c.io, tail);
            }
            if has_pd {
                let mut pp: *const c_char = ptr::null();
                // SAFETY: copies pending-delete tail page.
                let rc_p = unsafe {
                    sift_r3_l0h_io_rdlock_try(c.io, pdb, SIFT_PT_PEND_DEL, &mut pp, &mut eb)
                };
                if rc_p != SiftStatus::Ok {
                    return Err(err_from_buf(rc_p, &eb));
                }
                // SAFETY: copies 8 KiB page and unlocks.
                unsafe {
                    pd_cp.copy_from_slice(opt_slice(pp.cast::<u8>(), SIFT_RS_BLCKSZ));
                    sift_r3_l0h_io_rdunlock(c.io, pdb);
                }
            }
            let mut sim = ln;
            loop {
                // SAFETY: dry-run placement on local stack copies.
                unsafe {
                    place_pages(
                        &mut slab_cp,
                        if has_pd { Some(&mut pd_cp) } else { None },
                        items,
                        &mut sim,
                    );
                }
                if !sim.slab_full && !sim.pd_full {
                    break;
                }
                if sim.slab_full {
                    if sim.href {
                        // SAFETY: formats stack copy as empty href page.
                        unsafe {
                            sift_l0_href_format(
                                slab_cp.as_mut_ptr().cast(),
                                INVALID_BLOCK_NUMBER,
                                1,
                                0,
                            );
                        }
                    } else {
                        shard_slab_format_raw(&mut slab_cp, INVALID_BLOCK_NUMBER, 1, 0);
                    }
                    nsucc += 1;
                }
                if sim.pd_full {
                    if !has_pd {
                        pd_cp.copy_from_slice(&slab_cp);
                        has_pd = true;
                    }
                    shard_pd_format_raw(&mut pd_cp, INVALID_BLOCK_NUMBER, 1);
                    nsucc += 1;
                }
            }
        }
    }

    let mut succ = [0u32; SIFT_L0_FRESH_MAX];
    if nsucc > 0 {
        let mut got = false;
        // SAFETY: allocates `nsucc` pooled successor blocks via `CL0PageIO`.
        let rc = unsafe {
            sift_r3_l0s_io_alloc_pooled_try(
                c.io,
                succ.as_mut_ptr(),
                nsucc as c_int,
                &mut got,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if !got {
            for &it in items {
                // SAFETY: marks each slot needing pages.
                unsafe { slot_set_result(it.cast(), SIFT_L0_GC_NO_PAGES) };
            }
            return Ok(());
        }
    }

    let mut used_succ = 0usize;
    shm.write_epoch.fetch_add(1, Ordering::AcqRel);
    loop {
        let pdb = shm.pd_tail[s].load(Ordering::Relaxed);
        let from = ln.done;
        // SAFETY: begins generic WAL record via `CL0PageIO`.
        let rc_b = unsafe { sift_r3_l0h_io_rec_begin_try(c.io, &mut eb) };
        if rc_b != SiftStatus::Ok {
            return Err(err_from_buf(rc_b, &eb));
        }
        let mut slab_pg: *mut c_char = ptr::null_mut();
        // SAFETY: registers slab tail page into WAL record.
        let rc_s = unsafe {
            sift_r3_l0h_io_rec_page_try(
                c.io,
                shm.tail[s].load(Ordering::Relaxed),
                SIFT_PT_L0_SLAB,
                false,
                &mut slab_pg,
                &mut eb,
            )
        };
        if rc_s != SiftStatus::Ok {
            return Err(err_from_buf(rc_s, &eb));
        }
        let mut pd_pg: *mut c_char = ptr::null_mut();
        if pdb != INVALID_BLOCK_NUMBER {
            // SAFETY: registers pending-delete tail page into WAL record.
            let rc_p = unsafe {
                sift_r3_l0h_io_rec_page_try(c.io, pdb, SIFT_PT_PEND_DEL, false, &mut pd_pg, &mut eb)
            };
            if rc_p != SiftStatus::Ok {
                return Err(err_from_buf(rc_p, &eb));
            }
        }
        // SAFETY: `slab_pg` and optional `pd_pg` are valid mutable 8 KiB WAL-registered pages.
        let changed = unsafe {
            let slab_ref = &mut *slab_pg.cast::<[u8; SIFT_RS_BLCKSZ]>();
            let pd_opt = if pd_pg.is_null() {
                None
            } else {
                Some(&mut *pd_pg.cast::<[u8; SIFT_RS_BLCKSZ]>())
            };
            place_pages(slab_ref, pd_opt, items, &mut ln)
        };
        let rc_end = if changed {
            // SAFETY: commits WAL record.
            unsafe { sift_r3_l0h_io_rec_done_try(c.io, &mut eb) }
        } else {
            // SAFETY: aborts empty WAL record.
            unsafe { sift_r3_l0s_io_rec_abort_try(c.io, &mut eb) }
        };
        if rc_end != SiftStatus::Ok {
            return Err(err_from_buf(rc_end, &eb));
        }
        for &it in &items[from..ln.done] {
            // SAFETY: marks applied slots and notifies leader commit flag.
            unsafe {
                slot_set_result(it.cast(), SIFT_L0_GC_APPLIED);
                slot_publish_applied(it.cast());
                if !c.committed.is_null() && slot_procno(it.cast()) == c.leader_procno {
                    *c.committed = true;
                }
            }
        }
        if !ln.slab_full && !ln.pd_full {
            break;
        }
        if ln.slab_full {
            let nb = succ[used_succ];
            used_succ += 1;
            let old_blk = shm.tail[s].load(Ordering::Relaxed);
            // SAFETY: checks optional test-only `l0_shard_rotate` failpoint.
            let rc_f = unsafe { sift_r3_l0s_test_rotate_fail_try(&mut eb) };
            if rc_f != SiftStatus::Ok {
                return Err(err_from_buf(rc_f, &eb));
            }
            // SAFETY: begins rotation WAL record.
            let rc_rb = unsafe { sift_r3_l0h_io_rec_begin_try(c.io, &mut eb) };
            if rc_rb != SiftStatus::Ok {
                return Err(err_from_buf(rc_rb, &eb));
            }
            let rec_pg = |blk: u32, ptype: u16, full: bool| -> Result<*mut c_char, SiftError> {
                let mut pg: *mut c_char = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    // SAFETY: registers `blk` in the open WAL record.
                    unsafe { sift_r3_l0h_io_rec_page_try(c.io, blk, ptype, full, &mut pg, eb) }
                })?;
                Ok(pg)
            };
            let commit_dir = |dp: *mut c_char,
                              update: &mut dyn FnMut(&mut ShardDirFull)|
             -> Result<(), SiftError> {
                // SAFETY: `dp` is a registered shard directory page.
                unsafe {
                    let dir = &mut *sift_r3_pf_page_data(dp)
                        .cast::<u8>()
                        .add(SIZEOF_L0_SLAB_HDR as usize)
                        .cast::<ShardDirFull>();
                    update(dir);
                    note_flush_dir_impl(
                        &*(&raw const *dir).cast::<CL0ShardDirData>(),
                        shm,
                        c.flush_now_pages,
                    );
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: commits rotation WAL record.
                    unsafe { sift_r3_l0h_io_rec_done_try(c.io, eb) }
                })
            };
            let np = rec_pg(nb, SIFT_PT_L0_SLAB, true)?;
            let op = rec_pg(old_blk, SIFT_PT_L0_SLAB, false)?;
            let dp = rec_pg(shm.dir_blk.load(Ordering::Relaxed), SIFT_PT_L0_SLAB, false)?;
            let (old_cp, old_cr) = unsafe {
                // SAFETY: seals old page and formats new slab page.
                let osl = sift_r3_pf_page_data(op).cast::<u8>();
                let cp = *osl.add(18).cast::<u16>();
                let cr = *osl.add(20).cast::<u32>();
                if ln.href {
                    sift_l0_href_seal(op);
                    sift_l0_href_format(np, old_blk, cp + 1, cr);
                } else {
                    let fp = osl.add(4).cast::<u16>();
                    *fp = (*fp | SIFT_L0_SLAB_SEALED) & !SIFT_L0_SLAB_NOCRC_OPEN;
                    sift_r3_pf_page_seal(op);
                    shard_slab_format_raw(
                        &mut *np.cast::<[u8; SIFT_RS_BLCKSZ]>(),
                        old_blk,
                        cp + 1,
                        cr,
                    );
                }
                (cp, cr)
            };
            commit_dir(dp, &mut |dir| {
                dir.slab_tail[s] = nb;
                dir.slab_pages[s] = old_cp + 1;
                dir.slab_rows[s] = old_cr;
            })?;
            shm.tail[s].store(nb, Ordering::Release);
        }
        if ln.pd_full {
            let nb = succ[used_succ];
            used_succ += 1;
            let old_blk = shm.pd_tail[s].load(Ordering::Relaxed);
            crate::guard::host_try(|eb| {
                // SAFETY: begins pending-delete rotation WAL record.
                unsafe { sift_r3_l0h_io_rec_begin_try(c.io, eb) }
            })?;
            let rec_pg = |blk: u32, ptype: u16, full: bool| -> Result<*mut c_char, SiftError> {
                let mut pg: *mut c_char = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    // SAFETY: registers `blk` in the open WAL record.
                    unsafe { sift_r3_l0h_io_rec_page_try(c.io, blk, ptype, full, &mut pg, eb) }
                })?;
                Ok(pg)
            };
            let np = rec_pg(nb, SIFT_PT_PEND_DEL, true)?;
            if old_blk != INVALID_BLOCK_NUMBER {
                let op = rec_pg(old_blk, SIFT_PT_PEND_DEL, false)?;
                // SAFETY: sets `SIFT_PEND_DEL_SEALED` in `SiftPendDelPageData.flags` (offset 4).
                unsafe {
                    *sift_r3_pf_page_data(op).cast::<u8>().add(4).cast::<u16>() |=
                        SIFT_PEND_DEL_SEALED
                };
            }
            let dp = rec_pg(shm.dir_blk.load(Ordering::Relaxed), SIFT_PT_L0_SLAB, false)?;
            // SAFETY: updates directory, formats pending-delete page, and commits WAL record.
            unsafe {
                let dir = &mut *sift_r3_pf_page_data(dp)
                    .cast::<u8>()
                    .add(SIZEOF_L0_SLAB_HDR as usize)
                    .cast::<ShardDirFull>();
                dir.pd_pages[s] = dir.pd_pages[s].saturating_add(1);
                shard_pd_format_raw(
                    &mut *np.cast::<[u8; SIFT_RS_BLCKSZ]>(),
                    old_blk,
                    dir.pd_pages[s],
                );
                dir.pd_tail[s] = nb;
                note_flush_dir_impl(
                    &*(&raw const *dir).cast::<CL0ShardDirData>(),
                    shm,
                    c.flush_now_pages,
                );
            }
            crate::guard::host_try(|eb| {
                // SAFETY: commits pending-delete rotation WAL record.
                unsafe { sift_r3_l0h_io_rec_done_try(c.io, eb) }
            })?;
            shm.pd_tail[s].store(nb, Ordering::Release);
        }
    }
    Ok(())
}
