//! Small-chunk parallel batch packer (`sift_scope_pack_small_run`) replacing
//! `src/col/f2/scope/pack_par.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_PACK_LEVEL, SIFT_SCOPE_SUB_L1_DELTA, SIFT_SCOPE_SUB_PLANES,
};
use sift_f2_wire::page::crc32c;

use super::chunk_pack::sift_scope_chunk_planes;
use super::chunk_part_pack::{sift_f2b_hook_write_mark, sift_scope_l1_exact_delta};
use super::chunk_planes_io::{
    sift_f2b_hook_scope_write, sift_f2b_hook_write_meta, sift_rs_f2b_align_chunk_out,
    sift_rs_f2b_copy_reused_chunk,
};
use super::chunk_tree_types::{CScopeChunkReader, CScopeStreamChunkPlan, CScopeSubChunk};
use super::impact_members::CScopeKeyRangeChunk;
use super::pack_par::{
    SIFT_CC_ALG_ZSTD, SIFT_SCOPE_PACK_WINDOW_MAX, par_raw_read, queue_next,
    sift_f2b_hook_pack_budget, sift_f2b_hook_pack_threads, sift_f2b_hook_par_pool_run,
};
use super::{CScopePlaneSpan, CSiftScopeSection, SEC_SCOPE_COW_CHUNK};
use crate::c_host::{sift_host_check_interrupts, sift_host_colz_bound, sift_host_zstd_compress};
use crate::ffi_guard;

#[allow(unused_imports)]
use crate::f2::consts::L1_NODE_SIZE;

struct SmallPackJob {
    start: u64,
    rlen: u32,
    raw: *const u8,
    slot: *mut u8,
    scratch: *mut u8,
    l1_buf: *mut u8,
    crc: u32,
    clen: u32,
    have_crc: bool,
    cold: bool,
    planes: bool,
}

struct SmallPackWindow {
    jobs: *mut SmallPackJob,
    njobs: u32,
    cap: usize,
    spans: *const CScopePlaneSpan,
    nspans: u32,
    level: i32,
    next: AtomicU32,
    stop: AtomicBool,
}

unsafe extern "C" fn small_pack_stop_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to live `SmallPackWindow`.
    unsafe {
        (*(arg.cast::<SmallPackWindow>()))
            .stop
            .store(true, Ordering::Relaxed)
    };
}

unsafe extern "C" fn small_pack_loop_cb(thread: i32, arg: *mut c_void) {
    // SAFETY: `arg` points to live `SmallPackWindow`.
    let w = unsafe { &*(arg.cast::<SmallPackWindow>()) };
    while let Some(i) = queue_next(&w.next, &w.stop, w.njobs, thread) {
        // SAFETY: `i < w.njobs` claimed exclusively by this thread.
        let jb = unsafe { &mut *w.jobs.add(i as usize) };
        let zsrc = if !jb.l1_buf.is_null() {
            jb.l1_buf.cast_const()
        } else {
            jb.raw
        };
        let transposed = w.nspans > 0 && {
            // SAFETY: `jb.scratch`, `zsrc`, and `w.spans` are valid.
            unsafe {
                sift_scope_chunk_planes(
                    jb.scratch, zsrc, jb.start, jb.rlen, w.spans, w.nspans, true,
                )
            }
        };
        let eff_level = if jb.cold && transposed {
            SIFT_SCOPE_PACK_LEVEL
        } else {
            w.level
        };
        let mut clen = 0usize;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `jb.slot` has `w.cap` writable bytes.
        let zst = unsafe {
            sift_host_zstd_compress(
                if transposed {
                    jb.scratch.cast_const()
                } else {
                    zsrc
                },
                jb.rlen as usize,
                eff_level,
                jb.slot,
                w.cap,
                &mut clen,
                &mut eb,
            )
        };
        if !jb.have_crc {
            // SAFETY: `jb.raw` has `jb.rlen` readable bytes.
            jb.crc = crc32c(unsafe { slice::from_raw_parts(jb.raw, jb.rlen as usize) });
        }
        jb.clen = if zst == SiftStatus::Ok && clen > 0 && clen < jb.rlen as usize {
            clen as u32
        } else {
            0
        };
        jb.planes = transposed;
    }
}

/// Replaces `sift_scope_pack_small_run` (`src/col/f2/scope/pack_par.c`).
///
/// # Safety
/// All non-optional pointers must satisfy the C signature contract.
pub(crate) unsafe fn sift_rs_f2b_pack_small_run(
    raw_obj: *const CSiftScopeSection,
    out: *mut c_void,
    plan_ptr: *mut CScopeStreamChunkPlan,
    nplan: u16,
    cold_end: u64,
    spans_ptr: *const CScopePlaneSpan,
    nspans: u32,
    level: i32,
    is_hot: bool,
    old_ctree: *mut CScopeChunkReader,
    chunks_ptr: *mut CScopeKeyRangeChunk,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `plan_ptr` and `chunks_ptr` hold `nplan` entries.
        let (plan, chunks) = unsafe {
            (
                slice::from_raw_parts_mut(plan_ptr, usize::from(nplan)),
                slice::from_raw_parts_mut(chunks_ptr, usize::from(nplan)),
            )
        };
        let spans = if nspans == 0 || spans_ptr.is_null() {
            &[]
        } else {
            // SAFETY: `spans_ptr` holds `nspans` entries.
            unsafe { slice::from_raw_parts(spans_ptr, nspans as usize) }
        };
        let l1 = spans
            .iter()
            .find(|s| s.width == L1_NODE_SIZE && u64::from(s.off) < cold_end)
            .filter(|s| s.nrec > 0)
            .copied();
        let small_has_l1 = |p: &CScopeStreamChunkPlan| -> bool {
            l1.is_some_and(|s| {
                p.off <= u64::from(s.off)
                    && u64::from(s.off) + u64::from(s.nrec) * u64::from(L1_NODE_SIZE) + 16
                        <= p.off + u64::from(p.rlen)
            })
        };
        // SAFETY: reads `raw_obj->p`.
        let raw_mem = unsafe { (*raw_obj).p };
        let staged = raw_mem.is_null();
        let max_raw = plan
            .iter()
            .filter(|p| p.rlen > 0 && !p.borrowed)
            .map(|p| p.rlen)
            .max()
            .unwrap_or(0);
        // SAFETY: pure bound calculation.
        let cap = (unsafe { sift_host_colz_bound(SIFT_CC_ALG_ZSTD, max_raw as usize) }
            .max(max_raw as usize)
            + 7)
            & !7;
        let budget = sift_f2b_hook_pack_budget().min(SIFT_SCOPE_PACK_WINDOW_MAX);
        let mut c0 = 0usize;
        let np = usize::from(nplan);

        while c0 < np {
            let mut c1 = c0;
            let mut jobs: Vec<SmallPackJob> = Vec::new();
            let mut bufs: Vec<Vec<u8>> = Vec::new();
            let mut used = 0usize;
            while c1 < np {
                let p = &mut plan[c1];
                let rlen = p.rlen;
                if rlen == 0 {
                    p.action = 0;
                    c1 += 1;
                    continue;
                }
                if p.borrowed {
                    p.action = 1;
                    p.crc = p.old_crc;
                    c1 += 1;
                    continue;
                }
                let delta = small_has_l1(p);
                let stride = ((rlen as usize) + 7) & !7;
                let copies = usize::from(staged) + usize::from(nspans > 0) + usize::from(delta);
                let need = cap + stride * copies + size_of::<SmallPackJob>();
                if !jobs.is_empty() && used + need > budget {
                    break;
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: guarded interrupt check.
                    unsafe { sift_host_check_interrupts(eb) }
                })?;
                let mut slab = vec![0u8; cap + stride * copies];
                let slot_ptr = slab.as_mut_ptr();
                let mut off_b = cap;
                let raw_ptr = if staged {
                    par_raw_read(raw_obj, p.off, &mut slab[off_b..off_b + rlen as usize])?;
                    // SAFETY: `off_b` is within `slab`.
                    let rp = unsafe { slab.as_ptr().add(off_b) };
                    off_b += stride;
                    rp
                } else {
                    // SAFETY: `raw_mem` covers `p.off..p.off+rlen`.
                    unsafe { raw_mem.add(p.off as usize) }
                };
                let mut jcrc = 0u32;
                let mut have_crc = false;
                if p.can_reuse && !old_ctree.is_null() && p.old_len > 0 {
                    // SAFETY: `raw_ptr` covers `rlen` readable bytes.
                    jcrc = crc32c(unsafe { slice::from_raw_parts(raw_ptr, rlen as usize) });
                    if jcrc == p.old_crc {
                        p.action = 1;
                        p.crc = jcrc;
                        c1 += 1;
                        continue;
                    }
                    have_crc = true;
                }
                let scratch_ptr = if nspans > 0 {
                    // SAFETY: `off_b` is within `slab`.
                    let sp = unsafe { slab.as_mut_ptr().add(off_b) };
                    off_b += stride;
                    sp
                } else {
                    ptr::null_mut()
                };
                let l1_ptr = if delta {
                    // SAFETY: `off_b` is within `slab`.
                    let lp = unsafe { slab.as_mut_ptr().add(off_b) };
                    // SAFETY: `lp`, `raw_ptr`, and `spans_ptr` are valid.
                    if unsafe {
                        sift_scope_l1_exact_delta(
                            lp, raw_ptr, p.off, rlen, cold_end, spans_ptr, nspans, true,
                        )
                    } {
                        lp
                    } else {
                        ptr::null_mut()
                    }
                } else {
                    ptr::null_mut()
                };
                p.action = 2;
                p.job_idx = jobs.len() as u32;
                jobs.push(SmallPackJob {
                    start: p.off,
                    rlen,
                    raw: raw_ptr,
                    slot: slot_ptr,
                    scratch: scratch_ptr,
                    l1_buf: l1_ptr,
                    crc: jcrc,
                    clen: 0,
                    have_crc,
                    cold: !is_hot,
                    planes: false,
                });
                bufs.push(slab);
                used += need;
                c1 += 1;
            }
            if !jobs.is_empty() {
                // SAFETY: pure thread-count policy query.
                let nthreads = unsafe { sift_f2b_hook_pack_threads(jobs.len() as u32) };
                let mut w = SmallPackWindow {
                    jobs: jobs.as_mut_ptr(),
                    njobs: jobs.len() as u32,
                    cap,
                    spans: spans_ptr,
                    nspans,
                    level,
                    next: AtomicU32::new(0),
                    stop: AtomicBool::new(false),
                };
                if nthreads <= 1 {
                    // SAFETY: runs single-threaded on leader.
                    unsafe { small_pack_loop_cb(0, (&raw mut w).cast()) };
                } else {
                    crate::guard::host_try(|eb| {
                        // SAFETY: guarded `sift_par_pool_start` + drain.
                        unsafe {
                            sift_f2b_hook_par_pool_run(
                                nthreads,
                                small_pack_loop_cb,
                                small_pack_stop_cb,
                                (&raw mut w).cast(),
                                eb,
                            )
                        }
                    })?;
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: guarded interrupt check.
                    unsafe { sift_host_check_interrupts(eb) }
                })?;
            }
            for c in c0..c1 {
                let (mut chunk_off, mut has_mark, mut _hmr, mut _rr) = (0u64, false, false, false);
                // SAFETY: reads `out` metadata.
                unsafe {
                    sift_f2b_hook_write_meta(
                        out,
                        &mut chunk_off,
                        &mut has_mark,
                        &mut _hmr,
                        &mut _rr,
                    )
                };
                let mut chunk_len = 0u32;
                let mut chunk_crc = 0u32;
                if plan[c].action == 1 {
                    #[cfg(feature = "testing")]
                    // SAFETY: single-threaded PG backend testing stat counters.
                    unsafe {
                        let st = super::chunk_tree_types::sift_f2_scope_chunk_stats.as_ptr();
                        (*st).last_total_chunks += 1;
                        (*st).last_reused_chunks += 1;
                    }
                    crate::guard::host_try(|eb| {
                        // SAFETY: calls our own `sift_rs_f2b_copy_reused_chunk`.
                        unsafe {
                            sift_rs_f2b_copy_reused_chunk(
                                out,
                                old_ctree.cast(),
                                plan[c].old_off,
                                plan[c].old_len,
                                is_hot,
                                &mut chunk_off,
                                eb,
                            )
                        }
                    })?;
                    chunk_len = plan[c].old_len;
                    chunk_crc = plan[c].crc;
                } else if plan[c].action == 2 {
                    let jb = &jobs[plan[c].job_idx as usize];
                    let compressed = jb.clen != 0;
                    let take = if compressed { jb.clen } else { jb.rlen };
                    let nsub = 1u32;
                    let sub = CScopeSubChunk {
                        off: (4 + size_of::<CScopeSubChunk>()) as u64,
                        len: take
                            | if compressed && jb.planes {
                                SIFT_SCOPE_SUB_PLANES
                            } else {
                                0
                            }
                            | if compressed && !jb.l1_buf.is_null() {
                                SIFT_SCOPE_SUB_L1_DELTA
                            } else {
                                0
                            },
                        crc: jb.crc,
                    };
                    let blen = 4 + (size_of::<CScopeSubChunk>() as u32) + take;
                    #[cfg(feature = "testing")]
                    // SAFETY: single-threaded PG backend testing stat counters.
                    unsafe {
                        let st = super::chunk_tree_types::sift_f2_scope_chunk_stats.as_ptr();
                        (*st).last_total_chunks += 1;
                        (*st).scope_chunks_rewritten += 1;
                    }
                    if is_hot {
                        crate::guard::host_try(|eb| {
                            // SAFETY: calls our own align helper.
                            unsafe { sift_rs_f2b_align_chunk_out(out, blen, eb) }
                        })?;
                    }
                    // SAFETY: reads updated `out->len`.
                    unsafe {
                        sift_f2b_hook_write_meta(
                            out,
                            &mut chunk_off,
                            &mut has_mark,
                            &mut _hmr,
                            &mut _rr,
                        )
                    };
                    crate::guard::host_try(|eb| {
                        // SAFETY: guarded writes of `nsub`, `sub`, and payload.
                        unsafe { sift_f2b_hook_scope_write(out, (&raw const nsub).cast(), 4, eb) }
                    })?;
                    crate::guard::host_try(|eb| {
                        // SAFETY: guarded write of `sub`.
                        unsafe {
                            sift_f2b_hook_scope_write(
                                out,
                                (&raw const sub).cast(),
                                size_of::<CScopeSubChunk>() as u64,
                                eb,
                            )
                        }
                    })?;
                    let psrc = if compressed {
                        jb.slot.cast_const()
                    } else {
                        jb.raw
                    };
                    crate::guard::host_try(|eb| {
                        // SAFETY: guarded write of payload.
                        unsafe { sift_f2b_hook_scope_write(out, psrc.cast(), u64::from(take), eb) }
                    })?;
                    chunk_len = blen;
                    chunk_crc = jb.crc;
                    if has_mark {
                        crate::guard::host_try(|eb| {
                            // SAFETY: guarded `mark`.
                            unsafe {
                                sift_f2b_hook_write_mark(
                                    out,
                                    chunk_off,
                                    u64::from(chunk_len),
                                    SEC_SCOPE_COW_CHUNK,
                                    eb,
                                )
                            }
                        })?;
                    }
                }
                if is_hot {
                    chunks[c].hot_off = chunk_off;
                    chunks[c].hot_len = chunk_len;
                    chunks[c].hot_crc = chunk_crc;
                } else {
                    chunks[c].cold_off = chunk_off;
                    chunks[c].cold_len = chunk_len;
                    chunks[c].cold_crc = chunk_crc;
                }
            }
            drop(bufs);
            c0 = c1;
        }
        Ok(())
    })
}
