use crate::storage::l0::ops::href::*;
use sift_f2_l0::l0_wire::L0SlabPageHeader;
pub(super) unsafe extern "C" fn dir_refs_cb(ctx: *mut c_void, refs: *const CL0HeapRef, n: u32) {
    let (r, sl) = unsafe {
        (
            &mut *ctx.cast::<DirReadCtx>(),
            core::slice::from_raw_parts(refs, n as usize),
        )
    };
    r.refs.extend_from_slice(sl);
}
pub(crate) fn href_chain_read_impl(
    io: *const CL0PageIO,
    tail: u32,
    n_out: &mut u32,
    pages_out: *mut *mut u32,
    npages_out: *mut u32,
    why_out: &mut *const c_char,
    bad_blk_out: &mut u32,
) -> Result<*mut CL0HeapRef, SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut apg = ptr::null();
        let rc = sift_r3_l0h_io_rdlock_try(io, tail, SIFT_PT_L0_SLAB, &mut apg, &mut eb);
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        let is_dir = sift_l0_page_is_dir(apg);
        sift_r3_l0h_io_rdunlock(io, tail);
        if is_dir {
            let mut dr = DirReadCtx {
                why: ptr::null(),
                bad: INVALID_BLOCK_NUMBER,
                refs: Vec::with_capacity(SIFT_L0_HEAPREF_CAP),
                pages: Vec::with_capacity(24),
            };
            let v = CL0ScanVisitor {
                page: Some(dir_page_cb),
                refs: Some(dir_refs_cb),
                ctx: (&raw mut dr).cast(),
                ..CL0ScanVisitor::default()
            };
            l0_scan_impl(io, tail, &v, true)?;
            *why_out = dr.why;
            *bad_blk_out = dr.bad;
            *n_out = dr.refs.len() as u32;
            if !npages_out.is_null() {
                *npages_out = dr.pages.len() as u32;
            }
            if !pages_out.is_null() {
                let pbuf = scope_alloc(dr.pages.len().max(1) * 4, false)?.cast::<u32>();
                if !dr.pages.is_empty() {
                    ptr::copy_nonoverlapping(dr.pages.as_ptr(), pbuf, dr.pages.len());
                }
                *pages_out = pbuf;
            }
            if !dr.why.is_null() {
                return Ok(ptr::null_mut());
            }
            let rbuf = scope_alloc(
                dr.refs.len().max(1) * core::mem::size_of::<CL0HeapRef>(),
                false,
            )?
            .cast::<CL0HeapRef>();
            if !dr.refs.is_empty() {
                ptr::copy_nonoverlapping(dr.refs.as_ptr(), rbuf, dr.refs.len());
            }
            return Ok(rbuf);
        }
        let seg_max = (2 * SIFT_L0_SLAB_ADAPT_MAX_PAGES) as usize;
        let mut segs: Vec<(u32, Vec<CL0HeapRef>)> = Vec::with_capacity(16);
        let mut total = 0usize;
        let mut why: *const c_char = ptr::null();
        let mut blk = tail;
        while blk != INVALID_BLOCK_NUMBER && why.is_null() {
            let (cur, mut pg) = (blk, ptr::null());
            let rc = sift_r3_l0h_io_rdlock_try(io, cur, SIFT_PT_L0_SLAB, &mut pg, &mut eb);
            sift_pg_base::pg::error::check_status(rc, &eb)?;
            if segs.len() == seg_max {
                why = c"the chain is longer than a chain can be".as_ptr();
            } else if let Some(w) = href_verify(pg) {
                why = w.as_ptr();
            }
            if why.is_null() {
                let sl = sift_r3_pf_page_data(pg.cast_mut()).cast::<L0SlabPageHeader>();
                let prows = ((*sl).page_rows) as usize;
                let (prev, rptr) = ((*sl).link_blk, sl.add(1).cast::<CL0HeapRef>());
                let slice = core::slice::from_raw_parts(rptr, prows);
                segs.push((cur, slice.to_vec()));
                total += prows;
                blk = prev;
            } else {
                *bad_blk_out = cur;
            }
            sift_r3_l0h_io_rdunlock(io, cur);
        }
        *why_out = why;
        if !npages_out.is_null() {
            *npages_out = segs.len() as u32;
        }
        if !pages_out.is_null() {
            let pbuf = scope_alloc(segs.len().max(1) * 4, false)?.cast::<u32>();
            for (idx, (b, _)) in segs.iter().rev().enumerate() {
                *pbuf.add(idx) = *b;
            }
            *pages_out = pbuf;
        }
        if !why.is_null() {
            *n_out = 0;
            return Ok(ptr::null_mut());
        }
        let out = scope_alloc(total.max(1) * core::mem::size_of::<CL0HeapRef>(), false)?
            .cast::<CL0HeapRef>();
        let mut pos = 0usize;
        for (_, v) in segs.iter().rev() {
            if !v.is_empty() {
                sift_pg_base::guard::write_slice(out.add(pos), v.as_ref());
                pos += v.len();
            }
        }
        *n_out = pos as u32;
        Ok(out)
    }
}
#[derive(Debug)]
pub struct SiftR3L0HrefSubmitArgs<'a0, 'a1> {
    pub gc: *mut c_void,
    pub ctx: *const c_void,
    pub loc: *const CRelFileLocator,
    pub part_id: u64,
    pub shard: u32,
    pub anchor: u32,
    pub refs: *const CL0HeapRef,
    pub n: u32,
    pub applied: &'a0 mut u32,
    pub out: &'a1 mut u32,
}
pub unsafe fn sift_r3_l0_href_submit(
    SiftR3L0HrefSubmitArgs {
        gc,
        ctx,
        loc,
        part_id,
        shard,
        anchor,
        refs,
        n,
        applied,
        out,
    }: SiftR3L0HrefSubmitArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    let max_refs = (SIFT_L0_GC_MAX_BYTES / core::mem::size_of::<CL0HeapRef>()) as u32;
    *applied = 0;
    let mut done = 0u32;
    let mut eb = SiftErrBuf::default();
    while done < n {
        let take = (n - done).min(max_refs);
        let mut result = 0u32;
        let rc = unsafe {
            sift_r3_l0h_gc_submit_href_try(SiftR3L0hGcSubmitHrefTryArgs {
                gc,
                ctx,
                loc,
                part_id,
                shard_id: (shard as u16) | SIFT_L0_GC_SHARD_HEAPREF,
                anchor,
                refs: refs.add(done as usize),
                bytes: take * 12,
                out: &mut result,
                err: &mut eb,
            })
        };
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        if result != SIFT_L0_GC_APPLIED {
            *out = result;
            return Ok(());
        }
        done += take;
        *applied = done;
    }
    *out = SIFT_L0_GC_APPLIED;
    Ok(())
}
#[derive(Debug)]
pub struct SiftR3L0HrefAppendArgs<'a0, 'a1> {
    pub rel: *mut sift_abi::HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub key_hi: *const u8,
    pub refs: *const CL0HeapRef,
    pub n: u32,
    pub spec: *const sift_pg_base::abi::CSiftPartSpec,
    pub bounds: &'a0 CL0Bounds,
    pub flush_cold: bool,
    pub out: &'a1 mut c_int,
}
pub unsafe fn sift_r3_l0_href_append(
    SiftR3L0HrefAppendArgs {
        rel,
        part_id,
        key_lo,
        key_hi,
        refs,
        n,
        spec,
        bounds,
        flush_cold,
        out,
    }: SiftR3L0HrefAppendArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if n > SIFT_L0_HEAPREF_MAX_PAGES * SIFT_L0_HEAPREF_CAP as u32 {
            *out = SIFT_L0_NO_ROOM;
            return Ok(());
        }
        let hot_ok = n <= SIFT_L0_HOT_MAX_REFS;
        let mut entry = [0u64; 24];
        let mut tv = [0u64; 36];
        let mut head = INVALID_BLOCK_NUMBER;
        let mut eb = SiftErrBuf::default();
        loop {
            let rc = sift_host_check_interrupts(&mut eb);
            sift_pg_base::pg::error::check_status(rc, &eb)?;
            let mut applied = 0u32;
            let mut hot = SIFT_L0_NOT_HOT;
            if hot_ok {
                sift_r3_l0_hot_refs(SiftR3L0HotRefsArgs {
                    rel,
                    part_id,
                    key_lo,
                    key_hi,
                    refs,
                    n,
                    bounds,
                    applied: &mut applied,
                    out: &mut hot,
                })?;
            }
            let mut res = 0;
            if sift_r3_l0h_hot_result(hot, &mut res) {
                *out = res;
                return Ok(());
            }
            let mut busy = false;
            sift_r3_l0_lock_busy(rel, part_id, &mut busy)?;
            if !lock_range_impl(rel, part_id, key_lo, key_hi, entry.as_mut_ptr().cast())? {
                *out = SIFT_L0_MOVED;
                return Ok(());
            }
            let mut cur_b = CL0Bounds::default();
            if let Err(e) = crate::storage::l0::ops::slab_flush::read_part_tail(
                rel,
                entry.as_ptr().cast(),
                &mut head,
                &mut cur_b,
                tv.as_mut_ptr().cast(),
            ) {
                sift_r3_l0_part_lock_release(rel, part_id, 0);
                return Err(e);
            }
            if hot_ok {
                let mut route = SIFT_L0_COLD;
                let rc = sift_r3_l0_settle(SiftR3L0SettleArgs {
                    rel,
                    part_id,
                    key_lo,
                    e: entry.as_ptr().cast(),
                    href: true,
                    busy,
                    out: &mut route,
                    err: &mut eb,
                });
                if rc != SiftStatus::Ok {
                    sift_r3_l0_part_lock_release(rel, part_id, 0);
                    return Err(err_from_buf(rc, &eb));
                }
                if route == SIFT_L0_HOT {
                    sift_r3_l0_part_lock_release(rel, part_id, 0);
                    continue;
                }
                if route == SIFT_L0_REFUSED {
                    sift_r3_l0_part_lock_release(rel, part_id, 0);
                    *out = SIFT_L0_NO_ROOM;
                    return Ok(());
                }
            }
            let mut takes = head == INVALID_BLOCK_NUMBER;
            if !takes {
                let rc = sift_r3_l0h_chain_takes_try(rel, part_id, head, n, &mut takes, &mut eb);
                if rc != SiftStatus::Ok {
                    sift_r3_l0_part_lock_release(rel, part_id, 0);
                    return Err(err_from_buf(rc, &eb));
                }
            }
            if takes {
                break;
            }
            if flush_cold && n < SIFT_L0_MICRO_MIN as u32 {
                let mut is_dir = false;
                let mut is_href = false;
                let rc1 = crate::guard::run_ffi(&mut eb, || {
                    sift_r3_l0_hot_is_dir_try(rel, head, &mut is_dir)
                });
                let rc2 = if rc1 == SiftStatus::Ok && !is_dir {
                    sift_r3_l0h_slab_is_href_try(rel, head, &mut is_href, &mut eb)
                } else {
                    rc1
                };
                if rc2 != SiftStatus::Ok {
                    sift_r3_l0_part_lock_release(rel, part_id, 0);
                    return Err(err_from_buf(rc2, &eb));
                }
                if !is_dir && is_href {
                    sift_r3_l0_part_lock_release(rel, part_id, 0);
                    sift_r3_l0h_note_cold_href_flush();
                    let mut fl = false;
                    sift_r3_l0_slab_flush_at(rel, part_id, key_lo, spec, head, &mut fl)?;
                    continue;
                }
            }
            sift_r3_l0_part_lock_release(rel, part_id, 0);
            *out = SIFT_L0_NO_ROOM;
            return Ok(());
        }
        let first = head == INVALID_BLOCK_NUMBER;
        let mut tail = INVALID_BLOCK_NUMBER;
        let rc = sift_r3_l0h_append_chain_try(SiftR3L0hAppendChainTryArgs {
            rel,
            entry_raw: entry.as_ptr().cast(),
            tv_raw: tv.as_mut_ptr().cast(),
            key_lo,
            head,
            refs,
            n,
            bounds,
            tail_out: &mut tail,
            err: &mut eb,
        });
        if rc != SiftStatus::Ok {
            sift_r3_l0_part_lock_release(rel, part_id, 0);
            return Err(err_from_buf(rc, &eb));
        }
        let mut watchdog = false;
        let rc = sift_r3_l0h_seal_if_full_try(rel, part_id, tail, &mut watchdog, &mut eb);
        sift_r3_l0_part_lock_release(rel, part_id, 0);
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        if first || watchdog {
            let rc = sift_r3_l0h_request_flush_try(rel, part_id, key_lo, watchdog, &mut eb);
            sift_pg_base::pg::error::check_status(rc, &eb)?;
        }
        *out = SIFT_L0_APPENDED;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftR3L0HrefAppendDeletingArgs {
    pub rel: *mut sift_abi::HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub key_hi: *const u8,
    pub refs: *const CL0HeapRef,
    pub n: u32,
    pub bounds: *const CL0Bounds,
    pub dels: *const c_void,
    pub ndel: c_int,
    pub out: *mut c_int,
}
pub unsafe fn sift_r3_l0_href_append_deleting(
    SiftR3L0HrefAppendDeletingArgs {
        rel,
        part_id,
        key_lo,
        key_hi,
        refs,
        n,
        bounds,
        dels,
        ndel,
        out,
    }: SiftR3L0HrefAppendDeletingArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_l0h_append_deleting_try(SiftR3L0hAppendDeletingTryArgs {
            rel,
            part_id,
            key_lo,
            key_hi,
            refs,
            n,
            bounds,
            dels,
            ndel,
            out,
        })
    }
}
