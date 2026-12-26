//! Live Rust FFI entrypoints replacing `src/col/f2/scope/chunk_part.c`.

use core::ffi::c_void;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_CHUNK_MAX_RAW, SIFT_SCOPE_CTREE_MAX_CHUNKS,
};
use sift_host::SiftError;

use super::chunk_part_plan::{
    CScopeKeyLayout, CScopeStreamSeg, CSiftScopeSecEntry, KeyBin, L2_ROOT_SIZE, PlanItem, SecPlan,
    SlotTarget, ceil_div_u64, emit_byte_split, emit_footer_split, emit_key_bin, footer_rec_size,
    le_i64, le_u32, le_u64, plan_stream_items, raw_read, read_footer_meta_inner,
    sift_f2b_hook_preserve_check,
};
use super::{
    CSiftScopeSection, SEC_SCOPE_DAYBLOCKS, SEC_SCOPE_EXCL, SEC_SCOPE_L1, SEC_SCOPE_L2,
    SEC_SCOPE_L2_YEAR, SEC_SCOPE_MONTHMAP, SEC_SCOPE_TOPK, SIFT_SCOPE_SECTIONS_CAP,
};
use crate::ffi_guard;

const EXCL_FOOTER_SIZE: u64 = 48;

/// Replaces `sift_scope_read_footer_meta` (`src/col/f2/scope/chunk_part.c`).
///
/// # Safety
/// All non-optional pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_read_footer_meta(
    obj: *const CSiftScopeSection,
    e: *const CSiftScopeSecEntry,
    rec_size: u32,
    nrec: *mut u32,
    recs_off: *mut u64,
    pool_len: *mut u64,
    off64: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `e` is valid.
        let ent = unsafe { *e };
        match read_footer_meta_inner(obj, ent, rec_size)? {
            Some((nr, ro, pl, o64)) => {
                // SAFETY: caller provides writable output pointers (`off64` optional).
                unsafe {
                    *nrec = nr;
                    *recs_off = ro;
                    *pool_len = pl;
                    if !off64.is_null() {
                        *off64 = o64;
                    }
                    *ok_out = true;
                }
            }
            None => {
                // SAFETY: `ok_out` is writable.
                unsafe { *ok_out = false };
            }
        }
        Ok(())
    })
}

/// Replaces `sift_scope_partition_stream_ex` (`src/col/f2/scope/chunk_part.c`).
///
/// # Safety
/// `kl`, `dir` (`nsec` items), `segs` (`SIFT_SCOPE_CTREE_MAX_CHUNKS` items), `nsegs_out`, and `err`
/// must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_partition_stream_ex(
    kl_ptr: *const CScopeKeyLayout,
    dir_ptr: *const CSiftScopeSecEntry,
    nsec: u32,
    stream_start: u64,
    stream_end: u64,
    target: u16,
    max_raw: u64,
    stable: bool,
    split_footers: bool,
    segs_ptr: *mut CScopeStreamSeg,
    nsegs_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if stream_end <= stream_start {
            // SAFETY: `nsegs_out` is writable.
            unsafe { *nsegs_out = 0 };
            return Ok(());
        }
        // SAFETY: `kl_ptr`, `dir_ptr`, and `segs_ptr` are valid pointers.
        let kl = unsafe { *kl_ptr };
        let dir = if nsec == 0 || dir_ptr.is_null() {
            &[]
        } else {
            // SAFETY: `dir_ptr` holds `nsec` entries.
            unsafe { slice::from_raw_parts(dir_ptr, nsec as usize) }
        };
        // SAFETY: `segs_ptr` has capacity `SIFT_SCOPE_CTREE_MAX_CHUNKS`.
        let segs = unsafe { slice::from_raw_parts_mut(segs_ptr, SIFT_SCOPE_CTREE_MAX_CHUNKS) };

        let chunk_b = SIFT_SCOPE_CHUNK_BYTES as u64;
        let stream_len = stream_end - stream_start;
        let cap_limit = (u64::from(u32::MAX) - (16u64 << 20)) & !(chunk_b - 1);
        let mut eff_max = if max_raw > 0 {
            max_raw
        } else {
            SIFT_SCOPE_CHUNK_MAX_RAW
        };
        if eff_max < chunk_b {
            eff_max = chunk_b;
        }
        eff_max = (eff_max / chunk_b) * chunk_b;
        if eff_max > cap_limit {
            eff_max = cap_limit;
        }
        if stream_len > (SIFT_SCOPE_CTREE_MAX_CHUNKS as u64) * cap_limit {
            return Err(SiftError::Limit {
                msg: "scope summary stream exceeds maximum chunk capacity".to_owned(),
                detail: String::new(),
                hint: "Use fewer keys per member or cluster the scope.".to_owned(),
            });
        }
        if stream_len > (SIFT_SCOPE_CTREE_MAX_CHUNKS as u64) * eff_max {
            let need = ceil_div_u64(stream_len, SIFT_SCOPE_CTREE_MAX_CHUNKS as u64);
            eff_max = cap_limit.min(ceil_div_u64(need, chunk_b) * chunk_b);
        }
        if stream_len <= eff_max && (target <= 1 || kl.nkeys <= 1 || kl.l2_roots_base == 0) {
            segs[0] = CScopeStreamSeg {
                off: stream_start,
                len: stream_len,
                k0: 0,
                k1: kl.nkeys,
                has_keys: kl.nkeys > 0,
                pad0: 0,
                reused: 0,
                pad1: 0,
            };
            // SAFETY: `nsegs_out` is writable.
            unsafe { *nsegs_out = 1 };
            return Ok(());
        }

        let mut sp: Vec<SecPlan> = Vec::with_capacity(SIFT_SCOPE_SECTIONS_CAP);
        for &e in dir {
            if sp.len() >= SIFT_SCOPE_SECTIONS_CAP {
                break;
            }
            if e.len > 0 && e.off >= stream_start && e.off < stream_end {
                sp.push(SecPlan {
                    sec: e,
                    span_end: e.off + e.len,
                    ..SecPlan::default()
                });
            }
        }
        sp.sort_by_key(|p| p.sec.off);
        if sp.is_empty() {
            let n = emit_byte_split(
                segs,
                0,
                stream_start,
                stream_len,
                ceil_div_u64(stream_len, eff_max) as u32,
                eff_max,
                0,
                0,
                false,
            );
            // SAFETY: `nsegs_out` is writable.
            unsafe { *nsegs_out = n };
            return Ok(());
        }
        if sp[0].sec.off > stream_start {
            if sp.len() < SIFT_SCOPE_SECTIONS_CAP {
                let first_off = sp[0].sec.off;
                sp.insert(
                    0,
                    SecPlan {
                        sec: CSiftScopeSecEntry {
                            tag: 0,
                            flags: 0,
                            pad: 0,
                            off: stream_start,
                            len: first_off - stream_start,
                        },
                        ..SecPlan::default()
                    },
                );
            } else {
                let n = emit_byte_split(
                    segs,
                    0,
                    stream_start,
                    stream_len,
                    ceil_div_u64(stream_len, eff_max) as u32,
                    eff_max,
                    0,
                    0,
                    false,
                );
                // SAFETY: `nsegs_out` is writable.
                unsafe { *nsegs_out = n };
                return Ok(());
            }
        }
        let nsp = sp.len();
        for i in 0..nsp {
            sp[i].span_end = if i + 1 < nsp {
                sp[i + 1].sec.off
            } else {
                stream_end
            };
        }

        let have_l2 = kl.nkeys > 0 && kl.l2_roots_base > 0;
        for plan in &mut sp {
            match plan.sec.tag {
                SEC_SCOPE_L1 | SEC_SCOPE_L2 | SEC_SCOPE_L2_YEAR | SEC_SCOPE_DAYBLOCKS => {
                    let ok_keys = matches!(plan.sec.tag, SEC_SCOPE_L2_YEAR | SEC_SCOPE_DAYBLOCKS)
                        && kl.nkeys > 0
                        || have_l2;
                    let rec_sz = footer_rec_size(plan.sec.tag);
                    if ok_keys
                        && let Some((nrec, roff, pool, _)) =
                            read_footer_meta_inner(kl.obj, plan.sec, rec_sz)?
                        && pool > 0
                        && plan.sec.off + pool <= plan.span_end
                    {
                        plan.payload_len = pool;
                        plan.recs_off = roff;
                        plan.nrec = nrec;
                        plan.key_split = true;
                    }
                }
                SEC_SCOPE_EXCL => {
                    if kl.nkeys > 0 && plan.sec.len >= EXCL_FOOTER_SIZE {
                        let mut ft = [0u8; EXCL_FOOTER_SIZE as usize];
                        raw_read(
                            kl.obj,
                            plan.sec.off + plan.sec.len - EXCL_FOOTER_SIZE,
                            &mut ft,
                        )?;
                        let nkeys_ft = le_u32(&ft, 0);
                        let keys_off = le_u64(&ft, 16);
                        if keys_off > 0
                            && keys_off <= plan.sec.len - EXCL_FOOTER_SIZE
                            && nkeys_ft > 0
                            && plan.sec.off + keys_off <= plan.span_end
                        {
                            plan.payload_len = keys_off;
                            plan.recs_off = plan.sec.off + keys_off;
                            plan.nrec = nkeys_ft;
                            plan.key_split = true;
                        }
                    }
                }
                SEC_SCOPE_TOPK => {
                    if have_l2
                        && plan.sec.flags == 0
                        && plan.sec.len > 0
                        && plan.sec.off + plan.sec.len <= plan.span_end
                    {
                        plan.payload_len = plan.sec.len;
                        plan.key_split = true;
                    }
                }
                SEC_SCOPE_MONTHMAP
                    if have_l2
                        && plan.sec.len > 0
                        && plan.sec.off + plan.sec.len <= plan.span_end =>
                {
                    plan.payload_len = plan.sec.len;
                    plan.key_split = true;
                }
                _ => {}
            }
            if plan.key_split {
                plan.has_footer = plan.sec.off + plan.payload_len < plan.span_end;
                plan.footer_len = if plan.has_footer {
                    plan.span_end - (plan.sec.off + plan.payload_len)
                } else {
                    0
                };
            }
        }

        let mut all_bins: Vec<KeyBin> = Vec::new();
        let mut items: Vec<PlanItem> = Vec::new();
        let nfixed = match plan_stream_items(
            &kl,
            &mut sp,
            eff_max,
            stable,
            split_footers,
            &mut all_bins,
            &mut items,
        )? {
            Some(nf) => nf,
            None => {
                if eff_max < cap_limit
                    && let Some(nf) = plan_stream_items(
                        &kl,
                        &mut sp,
                        cap_limit,
                        stable,
                        split_footers,
                        &mut all_bins,
                        &mut items,
                    )?
                {
                    eff_max = cap_limit;
                    nf
                } else {
                    let n = emit_byte_split(
                        segs,
                        0,
                        stream_start,
                        stream_len,
                        ceil_div_u64(stream_len, cap_limit) as u32,
                        cap_limit,
                        0,
                        0,
                        false,
                    );
                    // SAFETY: `nsegs_out` is writable.
                    unsafe { *nsegs_out = n };
                    return Ok(());
                }
            }
        };

        let budget = (SIFT_SCOPE_CTREE_MAX_CHUNKS as u32).min(u32::from(target).max(nfixed));
        let mut rem = budget.saturating_sub(nfixed);
        while rem > 0 {
            let mut best: Option<usize> = None;
            let mut best_per = 0u64;
            for (k, it) in items.iter().enumerate() {
                let cur_slots = match it.target {
                    SlotTarget::Bin(b) => all_bins[b].slots,
                    SlotTarget::SecFooter(s) => sp[s].footer_chunks,
                    SlotTarget::SecWhole(s) => sp[s].chunks,
                };
                if cur_slots >= it.max_slots {
                    continue;
                }
                let per = it.bytes / u64::from(cur_slots);
                if per > best_per {
                    best_per = per;
                    best = Some(k);
                }
            }
            let Some(best_idx) = best else {
                break;
            };
            match items[best_idx].target {
                SlotTarget::Bin(b) => all_bins[b].slots += 1,
                SlotTarget::SecFooter(s) => sp[s].footer_chunks += 1,
                SlotTarget::SecWhole(s) => sp[s].chunks += 1,
            }
            rem -= 1;
        }

        let mut nsegs = 0u16;
        for plan in &sp {
            if plan.key_split {
                for b in 0..(plan.nbins as usize) {
                    let kb = all_bins[(plan.bin_first as usize) + b];
                    if kb.oversize_key {
                        nsegs = emit_byte_split(
                            segs,
                            nsegs,
                            plan.sec.off + kb.b0,
                            kb.b1 - kb.b0,
                            kb.slots,
                            eff_max,
                            kb.k0,
                            kb.k1,
                            true,
                        );
                    } else {
                        nsegs = emit_key_bin(&kl, plan, &kb, segs, nsegs)?;
                    }
                }
                if plan.has_footer {
                    nsegs = emit_footer_split(segs, nsegs, plan, plan.footer_chunks, eff_max);
                }
            } else if plan.span_end > plan.sec.off {
                nsegs = emit_byte_split(
                    segs,
                    nsegs,
                    plan.sec.off,
                    plan.span_end - plan.sec.off,
                    plan.chunks,
                    eff_max,
                    0,
                    0,
                    false,
                );
            }
        }
        // SAFETY: `nsegs_out` is writable.
        unsafe { *nsegs_out = nsegs };
        Ok(())
    })
}

/// Replaces `sift_scope_preserve_stream` (`src/col/f2/scope/chunk_part.c`).
///
/// # Safety
/// `obj`, `old`, `segs` (`SIFT_SCOPE_CTREE_MAX_CHUNKS` cap), `nsegs_out`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_preserve_stream(
    obj: *const CSiftScopeSection,
    old: *const c_void,
    hot: bool,
    segs_ptr: *mut CScopeStreamSeg,
    nsegs: u16,
    nsegs_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `sift_f2b_hook_preserve_check` performs pure pointer/field checks.
        if nsegs == 0 || !unsafe { sift_f2b_hook_preserve_check(obj, old, hot) } {
            // SAFETY: `nsegs_out` is writable.
            unsafe { *nsegs_out = nsegs };
            return Ok(());
        }
        // SAFETY: `segs_ptr` has capacity `SIFT_SCOPE_CTREE_MAX_CHUNKS`.
        let segs = unsafe { slice::from_raw_parts_mut(segs_ptr, SIFT_SCOPE_CTREE_MAX_CHUNKS) };
        let mut result = vec![CScopeStreamSeg::default(); SIFT_SCOPE_CTREE_MAX_CHUNKS];
        let mut selected = [false; SIFT_SCOPE_CTREE_MAX_CHUNKS];
        let end_limit = segs[usize::from(nsegs - 1)].off + segs[usize::from(nsegs - 1)].len;
        let mut ref_i = 0u32;
        let mut chunk_k = u16::MAX;
        let mut cursor = segs[0].off;
        let mut n = 0usize;
        let mut next = 0usize;
        let nsegs_usize = usize::from(nsegs);

        loop {
            let mut k = 0u16;
            let mut len = 0u64;
            let mut dst = 0u64;
            let mut key_first = 0u32;
            let mut key_count = 0u32;
            // SAFETY: direct Rust call to `sift_scope_chunk_next_reusable_keys`.
            let found = unsafe {
                super::chunk_part_pack::sift_scope_chunk_next_reusable_keys(
                    obj,
                    old,
                    hot,
                    &mut ref_i,
                    &mut chunk_k,
                    selected.as_ptr(),
                    cursor,
                    end_limit,
                    false,
                    &mut k,
                    &mut len,
                    &mut dst,
                    &mut key_first,
                    &mut key_count,
                )
            };
            if !found {
                break;
            }
            while cursor < dst {
                let first = segs[next];
                let seg_end = first.off + first.len;
                let cap_end = dst.min(cursor + SIFT_SCOPE_CHUNK_MAX_RAW);
                let stop_at_seg =
                    !first.has_keys || (next + 1 < nsegs_usize && !segs[next + 1].has_keys);
                let end = if stop_at_seg && seg_end > cursor {
                    cap_end.min(seg_end)
                } else {
                    cap_end
                };
                if n == SIFT_SCOPE_CTREE_MAX_CHUNKS {
                    // SAFETY: `nsegs_out` is writable.
                    unsafe { *nsegs_out = nsegs };
                    return Ok(());
                }
                result[n] = CScopeStreamSeg {
                    off: cursor,
                    len: end - cursor,
                    k0: first.k0,
                    k1: first.k1,
                    has_keys: first.has_keys,
                    pad0: 0,
                    reused: 0,
                    pad1: 0,
                };
                n += 1;
                cursor = end;
                while next < nsegs_usize && segs[next].off + segs[next].len <= cursor {
                    next += 1;
                }
            }
            if n == SIFT_SCOPE_CTREE_MAX_CHUNKS {
                // SAFETY: `nsegs_out` is writable.
                unsafe { *nsegs_out = nsegs };
                return Ok(());
            }
            result[n] = CScopeStreamSeg {
                off: dst,
                len,
                k0: key_first,
                k1: key_first + key_count,
                has_keys: key_count > 0,
                pad0: 0,
                reused: k + 1,
                pad1: 0,
            };
            n += 1;
            selected[usize::from(k)] = true;
            cursor = dst + len;
            while next < nsegs_usize && segs[next].off + segs[next].len <= cursor {
                next += 1;
            }
        }
        if n == 0 || n + (nsegs_usize - next) > SIFT_SCOPE_CTREE_MAX_CHUNKS {
            // SAFETY: `nsegs_out` is writable.
            unsafe { *nsegs_out = nsegs };
            return Ok(());
        }
        while next < nsegs_usize {
            let mut tail = segs[next];
            let end = tail.off + tail.len;
            tail.off = tail.off.max(cursor);
            tail.len = end - tail.off;
            result[n] = tail;
            n += 1;
            next += 1;
        }
        segs[..n].copy_from_slice(&result[..n]);
        // SAFETY: `nsegs_out` is writable.
        unsafe { *nsegs_out = n as u16 };
        Ok(())
    })
}

/// Replaces `sift_scope_chunk_key_bound` (`src/col/f2/scope/chunk_part.c`).
///
/// # Safety
/// `kl_ptr`, `bound_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_chunk_key_bound(
    kl_ptr: *const CScopeKeyLayout,
    key: i64,
    upper: bool,
    bound_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `kl_ptr` is valid.
        let kl = unsafe { *kl_ptr };
        let mut lo = 0u32;
        let mut hi = kl.nkeys;
        let mut r = [0u8; 8];
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            raw_read(
                kl.obj,
                kl.l2_roots_base + u64::from(mid) * u64::from(L2_ROOT_SIZE),
                &mut r,
            )?;
            let sk = le_i64(&r, 0);
            if sk < key || (upper && sk == key) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        // SAFETY: `bound_out` is writable.
        unsafe { *bound_out = lo };
        Ok(())
    })
}
