use crate::f2::scope::common::{SEC_SCOPE_COW_MM, SIFT_SCOPE_COW_VERSION};
use crate::scope::store::chunk::cow::{
    CScopeCowDir, CScopeCowSpan, cow_spans, cow_spans_mut, sift_f2b_hook_cow_batch_cost,
    sift_f2b_hook_cow_flush_batch, sift_f2b_hook_cow_plan_read_packed,
    sift_f2b_hook_cow_repack_run, sift_f2b_hook_cow_root_close_cx, sift_f2b_hook_cow_root_open_dir,
    sift_f2b_hook_cow_same_payload, sift_f2b_hook_ctree_cow_ptr, sift_f2b_hook_write_meta,
    sift_scope_cow_size,
};
use crate::scope::store::pg_leaf::{count_cow_spans_deduplicated, count_cow_spans_reused};
use crate::scope::store::{SEC_SCOPE_COW_CHUNK, host_palloc};
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;
use sift_pg_base::host_result;
const SIFT_SCOPE_COW_TAGS: usize = (SEC_SCOPE_COW_MM - SEC_SCOPE_COW_CHUNK + 1) as usize;
use crate::f2::scope::common::SIFT_SCOPE_COW_TARGET_PACKED;
const SIFT_SCOPE_COW_PART_LIVE_DENOM: u64 = 2;
const SIFT_SCOPE_COW_DEAD_PCT: u64 = 25;
use sift_abi::pg::BLCKSZ;
pub(crate) fn cow_dir_dead_bytes_slice(spans: &[CScopeCowSpan]) -> (u64, u64) {
    let n = spans.len();
    let mut part_len = vec![0u64; n];
    let (mut total, mut live_sum) = (0u64, 0u64);
    for s in spans {
        if s.part_gen != 0 {
            let plen = if s.part_len > 0 {
                u64::from(s.part_len)
            } else {
                s.len
            };
            let slot = s.part_slot as usize;
            if part_len[slot] == 0 {
                part_len[slot] = plen;
                total += plen;
            }
            live_sum += s.len;
        }
    }
    let dead = total.saturating_sub(live_sum);
    (dead, total)
}
pub(crate) fn cow_dir_select_slice(
    spans: &[CScopeCowSpan],
    write_out: Option<&mut [bool]>,
) -> bool {
    let n = spans.len();
    let mut live = vec![0u64; n];
    let mut part_len = vec![0u64; n];
    let (mut total_len, mut dead_len) = (0u64, 0u64);
    for s in spans {
        if s.part_gen != 0 {
            let slot = s.part_slot as usize;
            live[slot] += s.len;
            if part_len[slot] == 0 {
                part_len[slot] = if s.part_len > 0 {
                    u64::from(s.part_len)
                } else {
                    s.len
                };
            }
        } else {
            total_len += s.len;
        }
    }
    for i in 0..n {
        if part_len[i] == 0 {
            continue;
        }
        if live[i] < part_len[i] / SIFT_SCOPE_COW_PART_LIVE_DENOM {
            total_len += live[i];
        } else {
            total_len += part_len[i];
            if part_len[i] > live[i] {
                dead_len += part_len[i] - live[i];
            }
        }
    }
    let index_bloated = total_len > 0 && dead_len * 100 >= total_len * SIFT_SCOPE_COW_DEAD_PCT;
    let (mut sparse, mut write_opt) = (false, write_out);
    for (i, s) in spans.iter().enumerate() {
        let plen = if s.part_len > 0 {
            u64::from(s.part_len)
        } else {
            s.len
        };
        let slot = s.part_slot as usize;
        let moved = s.part_gen != 0
            && (live[slot] < plen / SIFT_SCOPE_COW_PART_LIVE_DENOM
                || (index_bloated && live[slot] < plen));
        sparse |= moved;
        if let Some(w) = write_opt.as_deref_mut() {
            w[i] = moved || s.part_gen == 0;
        }
    }
    sparse
}
#[inline]
fn batch_full(pending: u64, len: u64) -> bool {
    pending > 0
        && (pending >= SIFT_SCOPE_COW_TARGET_PACKED || len > SIFT_SCOPE_COW_TARGET_PACKED - pending)
}
fn cow_dir_batches_exec<F>(
    spans: &[CScopeCowSpan],
    write: &[bool],
    mut cb: F,
) -> Result<(), SiftError>
where
    F: FnMut(u16, &[u32], u64) -> Result<(), SiftError>,
{
    let mut idxs: [Vec<u32>; SIFT_SCOPE_COW_TAGS] = Default::default();
    let mut lens = [0u64; SIFT_SCOPE_COW_TAGS];
    for (i, s) in spans.iter().enumerate() {
        if !write[i] {
            continue;
        }
        let t = (s.tag - SEC_SCOPE_COW_CHUNK) as usize;
        if batch_full(lens[t], s.len) {
            cb(s.tag, &idxs[t], lens[t])?;
            idxs[t].clear();
            lens[t] = 0;
        }
        idxs[t].push(i as u32);
        lens[t] += s.len;
    }
    for (t, v) in idxs.iter().enumerate() {
        if !v.is_empty() {
            cb(SEC_SCOPE_COW_CHUNK + (t as u16), v, lens[t])?;
        }
    }
    Ok(())
}
#[inline]
fn cow_span_bucket(tag: u16, len: u64, crc: u32, mask: usize) -> usize {
    let mut h = (u64::from(tag) << 32) | u64::from(crc);
    h ^= len.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    (h as usize) & mask
}
fn copy_local(
    packed: *const c_void,
    local: *mut c_void,
    mut from: u64,
    to: u64,
) -> Result<(), SiftError> {
    let mut buf = [0u8; BLCKSZ];
    while from < to {
        let n = (to - from).min(BLCKSZ as u64);
        unsafe {
            sift_pg_base::host_result!(sift_f2b_hook_cow_plan_read_packed(
                packed.cast(),
                from,
                n,
                buf.as_mut_ptr()
            ))
        }?;
        unsafe { crate::scope::store::write_scope_data(local.cast(), buf.as_ptr().cast(), n) }?;
        from += n;
    }
    Ok(())
}
fn span_crc(packed: *const c_void, base_off: u64, len: u64) -> Result<u32, SiftError> {
    unsafe {
        let mut buf = vec![0u8; (len as usize).clamp(1, 64 * 1024)];
        if len <= buf.len() as u64 {
            host_result!(sift_f2b_hook_cow_plan_read_packed(
                packed.cast(),
                base_off,
                len,
                buf.as_mut_ptr()
            ))?;
            return Ok(crc32c(&buf[..len as usize]));
        }
        let mut full = vec![0u8; len as usize];
        let mut off = 0u64;
        while off < len {
            let n = (len - off).min(BLCKSZ as u64);
            host_result!(sift_f2b_hook_cow_plan_read_packed(
                packed.cast(),
                base_off + off,
                n,
                full[off as usize..].as_mut_ptr()
            ))?;
            off += n;
        }
        Ok(crc32c(&full))
    }
}
pub(crate) struct SiftRsF2bCowPlanArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut HostRel,
    pub(crate) packed: *const c_void,
    pub(crate) old: *mut c_void,
    pub(crate) spans_ptr: &'a0 [CScopeCowSpan],
    pub(crate) nspans: i32,
    pub(crate) local: *mut c_void,
    pub(crate) cost_out: &'a1 mut u64,
    pub(crate) dir_out: &'a2 mut *mut CScopeCowDir,
}
pub(crate) unsafe fn sift_rs_f2b_cow_plan(
    SiftRsF2bCowPlanArgs {
        rel,
        packed,
        old,
        spans_ptr,
        nspans,
        local,
        cost_out,
        dir_out,
    }: SiftRsF2bCowPlanArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = nspans.max(0) as usize;
        let in_spans = spans_ptr;
        let prior_ptr = if old.is_null() {
            ptr::null()
        } else {
            sift_f2b_hook_ctree_cow_ptr(old.cast())
        };
        let prior_spans: &[CScopeCowSpan] = if prior_ptr.is_null() {
            &[]
        } else {
            cow_spans(prior_ptr)
        };
        let mut slots = vec![0u32; prior_spans.len()];
        let need_prior_index = !prior_spans.is_empty() && in_spans.iter().any(|s| s.part_gen == 0);
        let (mut head, mut next, mut mask) = (Vec::new(), Vec::new(), 0usize);
        if need_prior_index {
            let mut nbuckets = 16usize;
            while nbuckets < prior_spans.len() * 2 && nbuckets < (1usize << 24) {
                nbuckets <<= 1;
            }
            mask = nbuckets - 1;
            head = vec![u32::MAX; nbuckets];
            next = vec![u32::MAX; prior_spans.len()];
            for idx in (0..prior_spans.len()).rev() {
                let prev = &prior_spans[idx];
                let b = cow_span_bucket(prev.tag, prev.len, prev.crc, mask);
                next[idx] = head[b];
                head[b] = idx as u32;
            }
        }
        let mut packed_len = 0u64;
        let (mut hm, mut hmr, mut rr) = (false, false, false);
        sift_f2b_hook_write_meta(packed.cast(), &mut packed_len, &mut hm, &mut hmr, &mut rr);
        let dir_sz = sift_scope_cow_size(n as u32) as usize;
        let dir = host_palloc(dir_sz, true)?.cast::<CScopeCowDir>();
        (*dir).len = packed_len;
        (*dir).n = n as u32;
        (*dir).version = SIFT_SCOPE_COW_VERSION;
        let out_spans = cow_spans_mut(dir);
        let mut at = 0u64;
        for (i, &in_s) in in_spans.iter().enumerate() {
            crate::pg::check_interrupts()?;
            let s = &mut out_spans[i];
            *s = in_s;
            copy_local(packed, local, at, s.off)?;
            at = s.off + s.len;
            if s.part_gen != 0 {
                let prev_slot = s.part_slot as usize;
                if slots[prev_slot] == 0 {
                    slots[prev_slot] = (i as u32) + 1;
                }
                s.part_slot = slots[prev_slot] - 1;
                count_cow_spans_reused(1);
                continue;
            }
            s.crc = span_crc(packed, in_s.off, s.len)?;
            if !head.is_empty() {
                let b = cow_span_bucket(s.tag, s.len, s.crc, mask);
                let mut prev_link: Option<usize> = None;
                let mut cur = head[b];
                while cur != u32::MAX {
                    let p = cur as usize;
                    let prev = &prior_spans[p];
                    let mut matched = false;
                    if prev.tag == s.tag && prev.len == s.len && prev.crc == s.crc {
                        host_result!(sift_f2b_hook_cow_same_payload(
                            old.cast(),
                            prev,
                            packed,
                            in_s.off,
                            &mut matched
                        ))?;
                    }
                    if matched {
                        s.part_gen = prev.part_gen;
                        s.part_bytes = prev.part_bytes;
                        s.header_blk = prev.header_blk;
                        s.part_off = prev.part_off;
                        s.part_len = prev.part_len;
                        let ps = prev.part_slot as usize;
                        if slots[ps] == 0 {
                            slots[ps] = (i as u32) + 1;
                        }
                        s.part_slot = slots[ps] - 1;
                        let nxt = next[p];
                        match prev_link {
                            None => head[b] = nxt,
                            Some(pl) => next[pl] = nxt,
                        }
                        count_cow_spans_deduplicated(1);
                        break;
                    }
                    prev_link = Some(p);
                    cur = next[p];
                }
            }
        }
        copy_local(packed, local, at, packed_len)?;
        let mut write = vec![false; n];
        let _ = cow_dir_select_slice(out_spans, Some(&mut write));
        let mut add_cost = 0u64;
        cow_dir_batches_exec(out_spans, &write, |_tag, _idxs, blen| {
            add_cost += sift_f2b_hook_cow_batch_cost(rel, blen);
            Ok(())
        })?;
        *cost_out += add_cost;
        *dir_out = dir;
        Ok(())
    }
}
pub(crate) unsafe fn cow_dir_write_cost_rs(
    rel: *mut HostRel,
    dir: *const CScopeCowDir,
) -> Result<(bool, u64), sift_host::SiftError> {
    unsafe {
        let spans = cow_spans(dir);
        if spans.is_empty() {
            return Ok((false, 0));
        }
        let mut write = vec![false; spans.len()];
        let need = cow_dir_select_slice(spans, Some(&mut write));
        if !need {
            return Ok((false, 0));
        }
        let mut add_cost = 0u64;
        cow_dir_batches_exec(spans, &write, |_tag, _idxs, blen| {
            add_cost += sift_f2b_hook_cow_batch_cost(rel, blen);
            Ok(())
        })?;
        Ok((true, add_cost))
    }
}
pub(crate) unsafe fn sift_rs_f2b_cow_write_from(
    rel: *mut HostRel,
    build: *mut sift_abi::HostBuildGuard,
    packed: *const c_void,
    src_dir: *const CScopeCowDir,
    dir: *mut CScopeCowDir,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let src_spans: Vec<CScopeCowSpan> = cow_spans(src_dir).to_vec();
        if src_spans.is_empty() {
            return Ok(());
        }
        let mut write = vec![false; src_spans.len()];
        let _ = cow_dir_select_slice(&src_spans, Some(&mut write));
        let mut parts_cache: Vec<*mut sift_pg_col::host::types::CSiftPart> =
            vec![ptr::null_mut(); src_spans.len()];
        cow_dir_batches_exec(&src_spans, &write, |tag, idxs, blen| {
            sift_pg_base::guard::call_host(|__err| {
                sift_f2b_hook_cow_flush_batch(
                    crate::scope::store::cow::rt::SiftF2bHookCowFlushBatchArgs {
                        rel,
                        build,
                        packed,
                        src_dir,
                        parts_cache: parts_cache.as_mut_ptr(),
                        dir,
                        tag,
                        idxs: idxs.as_ptr(),
                        nb: idxs.len() as u32,
                        len: blen,
                        err: __err,
                    },
                )
            })
        })
    }
}
pub(crate) unsafe fn sift_rs_f2b_cow_write(
    rel: *mut HostRel,
    build: *mut sift_abi::HostBuildGuard,
    packed: *const c_void,
    dir: *mut CScopeCowDir,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_f2b_cow_write_from(rel, build, packed, dir, dir) }
}
pub(crate) unsafe fn sift_rs_f2b_cow_needs_repack(
    rel: *mut HostRel,
    root: *const sift_abi::HostPlannerInfo,
    need_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut dir, mut cx) = (ptr::null(), ptr::null_mut());
        let prev = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_f2b_hook_cow_root_open_dir(rel, root, &mut dir, &mut cx, output, eb)
        })?;
        let need = if dir.is_null() {
            false
        } else {
            let spans = cow_spans(dir);
            !spans.is_empty() && cow_dir_select_slice(spans, None)
        };
        sift_f2b_hook_cow_root_close_cx(cx, prev);
        *need_out = need;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_cow_dead_bytes(
    rel: *mut HostRel,
    root: *const sift_abi::HostPlannerInfo,
    dead_out: *mut u64,
    total_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut dir, mut cx) = (ptr::null(), ptr::null_mut());
        let prev = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_f2b_hook_cow_root_open_dir(rel, root, &mut dir, &mut cx, output, eb)
        })?;
        let (dead, total) = if dir.is_null() {
            (0, 0)
        } else {
            cow_dir_dead_bytes_slice(cow_spans(dir))
        };
        sift_f2b_hook_cow_root_close_cx(cx, prev);
        *dead_out = dead;
        *total_out = total;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_cow_repack(
    rel: *mut HostRel,
    build: *mut sift_abi::HostBuildGuard,
    root: *mut sift_abi::HostPlannerInfo,
    publication_cost: u64,
    started: u64,
    done_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let done = sift_pg_base::guard::host_out(false, |output, eb| unsafe {
        sift_f2b_hook_cow_repack_run(rel, build, root, publication_cost, started, output, eb)
    })?;
    *done_out = done;
    Ok(())
}
pub(crate) use crate::scope::store::chunk::cow::sift_f2b_hook_cow_link_run as sift_rs_f2b_cow_link;
