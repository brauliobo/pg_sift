//! Direct scalar encoding, key demotion, prefix comparison sort, and Phase 2
//! tie-group tail sort for `Sift Sort`, replacing `src/agg/order/rank_tail.c` (556 LOC).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_planner::sort_layout::{
    PackedRow, PackedRow128, RankKeyKind, maxalign, rank_encode_i32, rank_encode_i64,
    rank_encode_u64, rank_mask_byval, rank_should_demote,
};

use crate::c_host::sift_host_check_interrupts;

use super::rank::{
    RankKeyState, RankState, sift_apc_rank_apply_cmp, sift_apc_rank_cxt_delete,
    sift_apc_rank_cxt_mem, sift_apc_rank_cxt_new, sift_apc_rank_cxt_reset, sift_apc_rank_detoast,
    sift_apc_rank_pfree, sift_apc_rank_slot_drop, sift_apc_rank_slot_getattr,
    sift_apc_rank_slot_new, sift_apc_rank_toast_raw_size, sift_apc_rank_work_mem_bytes,
};
use crate::hooks::check_status;

/// Returns true if PostgreSQL varlena pointer `p` is external (TOAST pointer).
#[inline]
pub unsafe fn varlena_is_external(p: *const u8) -> bool {
    // SAFETY: `p` points to a valid PG varlena header.
    unsafe { *p == 0x01 }
}

/// Returns true if PostgreSQL varlena pointer `p` is extended (short, compressed, or external).
#[inline]
pub unsafe fn varlena_is_extended(p: *const u8) -> bool {
    // SAFETY: `p` points to a valid PG varlena header.
    unsafe { (*p & 0x03) != 0 }
}

/// Returns true if PostgreSQL varlena pointer `p` is 4B compressed.
#[inline]
pub unsafe fn varlena_is_compressed(p: *const u8) -> bool {
    // SAFETY: `p` points to a valid PG varlena header.
    unsafe { (*p & 0x03) == 0x02 }
}

/// Returns `(payload_ptr, payload_len, total_size)` for a non-external PG varlena.
#[inline]
pub unsafe fn varlena_parts(p: *const u8) -> (*const u8, usize, usize) {
    // SAFETY: `p` points to a non-external PG varlena.
    let b0 = unsafe { *p };
    if (b0 & 0x01) != 0 {
        let total = usize::from(b0 >> 1);
        // SAFETY: 1-byte header followed by `total - 1` payload bytes.
        (unsafe { p.add(1) }, total.saturating_sub(1), total)
    } else {
        // SAFETY: reads 4-byte native header.
        let h = u32::from_ne_bytes(unsafe { *p.cast::<[u8; 4]>() });
        let total = (h >> 2) as usize;
        // SAFETY: 4-byte header followed by `total - 4` payload bytes.
        (unsafe { p.add(4) }, total.saturating_sub(4), total)
    }
}

/// Bytewise equality of two non-external PG varlena datums (same compression flag & payload).
#[inline]
pub unsafe fn rank_varlena_eq(a: usize, b: usize) -> bool {
    let pa = a as *const u8;
    let pb = b as *const u8;
    // SAFETY: callers guarantee non-external PG varlena pointers.
    if unsafe { varlena_is_compressed(pa) != varlena_is_compressed(pb) } {
        return false;
    }
    // SAFETY: reads varlena payload slices.
    let (da, la, _) = unsafe { varlena_parts(pa) };
    // SAFETY: reads varlena payload slices.
    let (db, lb, _) = unsafe { varlena_parts(pb) };
    if la != lb {
        return false;
    }
    if la == 0 {
        return true;
    }
    // SAFETY: both slices are valid for `la` bytes.
    unsafe { core::slice::from_raw_parts(da, la) == core::slice::from_raw_parts(db, lb) }
}

/// Checks whether direct-key row `row` is NULL.
#[inline]
pub fn rank_direct_isnull(k: &RankKeyState, row: usize) -> bool {
    if k.nullbits.is_empty() {
        return false;
    }
    ((k.nullbits[row >> 6] >> (row & 63)) & 1) != 0
}

/// Compares two rows on a direct scalar key (`RK_DIRECT_*`).
#[inline]
pub fn rank_cmp_direct(k: &RankKeyState, ra: usize, rb: usize) -> i32 {
    let na = rank_direct_isnull(k, ra);
    let nb = rank_direct_isnull(k, rb);
    if na != nb {
        return if na ^ k.nulls_first { 1 } else { -1 };
    }
    if na {
        return 0;
    }
    if k.kind == RankKeyKind::DirectI32 {
        let ua = k.u32_vals[ra];
        let ub = k.u32_vals[rb];
        i32::from(ua > ub) - i32::from(ua < ub)
    } else {
        let ua = k.u64_vals[ra];
        let ub = k.u64_vals[rb];
        i32::from(ua > ub) - i32::from(ua < ub)
    }
}

/// Stores one direct-encoded scalar key value for row `row`.
pub fn rank_direct_put(
    bytes: &mut usize,
    cap: usize,
    k: &mut RankKeyState,
    row: usize,
    d: usize,
    isnull: bool,
) {
    if isnull {
        k.has_null = true;
        if k.nullbits.is_empty() {
            let words = cap.div_ceil(64);
            k.nullbits.resize(words, 0);
            let sz = words * size_of::<u64>();
            k.row_bytes += sz;
            *bytes += sz;
        }
        k.nullbits[row >> 6] |= 1u64 << (row & 63);
        if k.kind == RankKeyKind::DirectI32 {
            k.u32_vals[row] = 0;
        } else {
            k.u64_vals[row] = 0;
        }
        return;
    }
    let u = match k.kind {
        RankKeyKind::DirectI32 => {
            let v = rank_encode_i32(d as i32, k.reverse);
            k.u32_vals[row] = v;
            u64::from(v)
        }
        RankKeyKind::DirectI64 => {
            let v = rank_encode_i64(d as i64, k.reverse);
            k.u64_vals[row] = v;
            v
        }
        _ => {
            let v = rank_encode_u64(k.typlen, d as u64, k.reverse);
            k.u64_vals[row] = v;
            v
        }
    };
    if !k.has_val {
        k.min_u = u;
        k.max_u = u;
        k.has_val = true;
    } else {
        k.min_u = k.min_u.min(u);
        k.max_u = k.max_u.max(u);
    }
}

/// Releases the distinct-value interning hash table of key `k`.
pub unsafe fn rank_free_hash(key_bytes: &mut usize, k: &mut RankKeyState) {
    k.slot = Vec::new();
    k.val = Vec::new();
    k.hash = Vec::new();
    if !k.valcxt.is_null() {
        // SAFETY: `valcxt` is a valid PG MemoryContext.
        unsafe { sift_apc_rank_cxt_delete(k.valcxt) };
        k.valcxt = ptr::null_mut();
    }
    *key_bytes = key_bytes.saturating_sub(k.hash_bytes);
    k.hash_bytes = 0;
}

/// Demotes high-cardinality `RK_RANKED` keys to `RK_RAW`.
pub unsafe fn rank_demote_varied(st: &mut RankState) {
    let nrows = st.nrows;
    for k in &mut st.keys {
        if k.kind == RankKeyKind::Ranked && rank_should_demote(k.typlen, k.nd, nrows) {
            k.ids = Vec::new();
            // SAFETY: frees key's hash context.
            unsafe { rank_free_hash(&mut st.key_bytes, k) };
            st.bytes = st.bytes.saturating_sub(k.row_bytes);
            k.row_bytes = 0;
            k.nd = 0;
            k.cap = 0;
            k.mask = 0;
            k.has_null = false;
            k.kind = RankKeyKind::Raw;
        }
    }
}

/// Compares rows `ra` and `rb` on prefix keys `0..p`.
pub fn prefix_cmp_rows(keys: &[RankKeyState], p: usize, ra: usize, rb: usize) -> i32 {
    for k in &keys[..p] {
        if k.kind == RankKeyKind::Ranked {
            let a = k.ids[ra];
            let b = k.ids[rb];
            if a != b {
                return if a < b { -1 } else { 1 };
            }
        } else {
            let c = rank_cmp_direct(k, ra, rb);
            if c != 0 {
                return c;
            }
        }
    }
    0
}

/// Fallible introsort for small/medium slices where comparator can report a PG error.
pub fn fallible_sort<T, F>(slice: &mut [T], cmp: &mut F) -> Result<(), SiftStatus>
where
    F: FnMut(&T, &T) -> Result<i32, SiftStatus>,
{
    sift_planner::fallible_sort::fallible_sort(slice, cmp)
}

/// Sorts `st.perm` by prefix keys `0..p` when `prefix_bits > 128`.
pub unsafe fn rank_prefix_sort(
    st: &mut RankState,
    p: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let n = st.nrows as usize;
    st.perm.clear();
    st.perm.reserve(n);
    for i in 0..n {
        if (i & 4095) == 0 {
            // SAFETY: checks interrupts.
            check_status(unsafe { sift_host_check_interrupts(err) })?;
        }
        st.perm.push(i as u32);
    }
    let keys = &st.keys;
    let mut cmp_count = 0u32;
    fallible_sort(&mut st.perm, &mut |a, b| {
        cmp_count = cmp_count.wrapping_add(1);
        if (cmp_count & 4095) == 0 {
            // SAFETY: checks interrupts.
            check_status(unsafe { sift_host_check_interrupts(err) })?;
        }
        let ra = *a as usize;
        let rb = *b as usize;
        let c = prefix_cmp_rows(keys, p, ra, rb);
        Ok(if c != 0 {
            c
        } else {
            i32::from(ra > rb) - i32::from(ra < rb)
        })
    })
}

#[derive(Copy, Clone, Default)]
struct TailRow {
    row: u32,
    val: usize,
    isnull: bool,
}

unsafe fn compare_raw_key(
    rowcxt: *mut c_void,
    k: &RankKeyState,
    da: usize,
    na: bool,
    db: usize,
    nb: bool,
    err: *mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    if na != nb {
        return Ok(if na ^ k.nulls_first { 1 } else { -1 });
    }
    if na {
        return Ok(0);
    }
    let mut cmp: c_int = 0;
    if k.byval {
        if rank_mask_byval(k.typlen, da as u64) == rank_mask_byval(k.typlen, db as u64) {
            return Ok(0);
        }
        // SAFETY: compares datums inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_apc_rank_apply_cmp(k.ssup, da, db, &mut cmp, err) };
        return if st == SiftStatus::Ok {
            Ok(cmp)
        } else {
            Err(st)
        };
    }
    if k.typlen != -1 {
        // SAFETY: fixed-width pass-by-ref datums have `k.typlen` readable bytes.
        let eq = unsafe {
            let sa = core::slice::from_raw_parts(da as *const u8, k.typlen as usize);
            let sb = core::slice::from_raw_parts(db as *const u8, k.typlen as usize);
            sa == sb
        };
        if eq {
            return Ok(0);
        }
        // SAFETY: compares datums inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_apc_rank_apply_cmp(k.ssup, da, db, &mut cmp, err) };
        return if st == SiftStatus::Ok {
            Ok(cmp)
        } else {
            Err(st)
        };
    }
    let mut pa = da;
    let mut pb = db;
    // SAFETY: inspects varlena header for external TOAST pointer.
    if unsafe { varlena_is_external(pa as *const u8) } {
        // SAFETY: detoasts in `rowcxt` inside `SIFT_HOST_TRY`.
        check_status(unsafe { sift_apc_rank_detoast(rowcxt, pa, &mut pa, err) })?;
    }
    // SAFETY: inspects varlena header for external TOAST pointer.
    if unsafe { varlena_is_external(pb as *const u8) } {
        // SAFETY: detoasts in `rowcxt` inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_apc_rank_detoast(rowcxt, pb, &mut pb, err) };
        if st != SiftStatus::Ok {
            if pa != da {
                // SAFETY: frees temporary detoasted datum.
                unsafe { sift_apc_rank_pfree(pa as *mut c_void) };
            }
            return Err(st);
        }
    }
    // SAFETY: `pa` and `pb` are non-external varlenas.
    let res = if unsafe { rank_varlena_eq(pa, pb) } {
        Ok(0)
    } else {
        // SAFETY: compares varlena datums inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_apc_rank_apply_cmp(k.ssup, pa, pb, &mut cmp, err) };
        if st == SiftStatus::Ok {
            Ok(cmp)
        } else {
            Err(st)
        }
    };
    if pa != da {
        // SAFETY: frees temporary detoasted datum.
        unsafe { sift_apc_rank_pfree(pa as *mut c_void) };
    }
    if pb != db {
        // SAFETY: frees temporary detoasted datum.
        unsafe { sift_apc_rank_pfree(pb as *mut c_void) };
    }
    // SAFETY: checks scratch memory usage.
    if unsafe { sift_apc_rank_cxt_mem(rowcxt) } > 16384 {
        // SAFETY: resets scratch context.
        unsafe { sift_apc_rank_cxt_reset(rowcxt) };
    }
    res
}

/// Phase 2 tie-group sort over keys `p..nkeys` after prefix sort.
pub unsafe fn rank_tie_sort(
    st: &mut RankState,
    p: usize,
    pk: Option<&[PackedRow]>,
    pk128: Option<&[PackedRow128]>,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let n = st.nrows as usize;
    let mut groupcxt = ptr::null_mut();
    // SAFETY: creates tie-group scratch context.
    check_status(unsafe {
        sift_apc_rank_cxt_new(st.cxt, c"sift rank tie group".as_ptr(), &mut groupcxt, err)
    })?;
    let mut slot_a = ptr::null_mut();
    let mut slot_b = ptr::null_mut();
    // SAFETY: creates temporary MinimalTuple slots.
    let s1 = unsafe { sift_apc_rank_slot_new(st.desc, &mut slot_a, err) };
    if s1 != SiftStatus::Ok {
        // SAFETY: cleans up context on error.
        unsafe { sift_apc_rank_cxt_delete(groupcxt) };
        return Err(s1);
    }
    // SAFETY: creates second temporary MinimalTuple slot.
    let s2 = unsafe { sift_apc_rank_slot_new(st.desc, &mut slot_b, err) };
    if s2 != SiftStatus::Ok {
        // SAFETY: cleans up slot and context on error.
        unsafe {
            sift_apc_rank_slot_drop(slot_a.cast());
            sift_apc_rank_cxt_delete(groupcxt);
        }
        return Err(s2);
    }

    // SAFETY: queries PG `work_mem` and memory allocated in `cxt`/`tupcxt`.
    let work_bytes = unsafe { sift_apc_rank_work_mem_bytes() };
    // SAFETY: reads PG memory allocated.
    let used_bytes = unsafe { sift_apc_rank_cxt_mem(st.cxt) + sift_apc_rank_cxt_mem(st.tupcxt) }
        + st.bytes
        + st.key_bytes;
    let group_budget = work_bytes.saturating_sub(used_bytes);
    let mut tr: Vec<TailRow> = Vec::new();
    let mut cmp_count = 0u32;
    let mut lo = 0usize;

    let res: Result<(), SiftStatus> = (|| {
        while lo < n {
            // SAFETY: checks interrupts.
            check_status(unsafe { sift_host_check_interrupts(err) })?;
            let mut hi = lo + 1;
            if let Some(pk_slice) = pk {
                let k = pk_slice[lo].key;
                while hi < n && pk_slice[hi].key == k {
                    if ((hi - lo) & 1023) == 0 {
                        // SAFETY: checks interrupts.
                        check_status(unsafe { sift_host_check_interrupts(err) })?;
                    }
                    hi += 1;
                }
            } else if let Some(pk128_slice) = pk128 {
                let (h, l) = (pk128_slice[lo].hi, pk128_slice[lo].lo);
                while hi < n && pk128_slice[hi].hi == h && pk128_slice[hi].lo == l {
                    if ((hi - lo) & 1023) == 0 {
                        // SAFETY: checks interrupts.
                        check_status(unsafe { sift_host_check_interrupts(err) })?;
                    }
                    hi += 1;
                }
            } else {
                let rlo = st.perm[lo] as usize;
                while hi < n && prefix_cmp_rows(&st.keys, p, rlo, st.perm[hi] as usize) == 0 {
                    if ((hi - lo) & 1023) == 0 {
                        // SAFETY: checks interrupts.
                        check_status(unsafe { sift_host_check_interrupts(err) })?;
                    }
                    hi += 1;
                }
            }

            let m = hi - lo;
            if m > 1 {
                st.ntie_groups += 1;
                tr.clear();
                tr.reserve(m);
                let mut detoast_bytes = 0usize;
                let mut kp_pre = true;
                let kp_att = st.keys[p].att;
                let kp_byval = st.keys[p].byval;
                let kp_typlen = st.keys[p].typlen;

                let mut t = 0usize;
                while t < m {
                    if (t & 1023) == 0 {
                        // SAFETY: checks interrupts.
                        check_status(unsafe { sift_host_check_interrupts(err) })?;
                    }
                    let r = st.perm[lo + t];
                    let mut d = 0usize;
                    let mut isnull = false;
                    // SAFETY: extracts `kp_att` from tuple `r`.
                    check_status(unsafe {
                        sift_apc_rank_slot_getattr(
                            slot_a.cast(),
                            st.tups[r as usize],
                            kp_att,
                            &mut d,
                            &mut isnull,
                            err,
                        )
                    })?;
                    let need_detoast = if !isnull && !kp_byval && kp_typlen == -1 {
                        // SAFETY: checks whether datum needs detoasting.
                        unsafe { varlena_is_extended(d as *const u8) }
                    } else {
                        false
                    };
                    if need_detoast {
                        let mut raw_sz = 0usize;
                        // SAFETY: reads toast raw size in `SIFT_HOST_TRY`.
                        check_status(unsafe { sift_apc_rank_toast_raw_size(d, &mut raw_sz, err) })?;
                        if detoast_bytes >= group_budget || raw_sz > group_budget - detoast_bytes {
                            // SAFETY: resets tie-group context.
                            unsafe { sift_apc_rank_cxt_reset(groupcxt) };
                            kp_pre = false;
                            break;
                        }
                        // SAFETY: detoasts into `groupcxt`.
                        check_status(unsafe { sift_apc_rank_detoast(groupcxt, d, &mut d, err) })?;
                        // SAFETY: reads total detoasted size.
                        let (_, _, total_sz) = unsafe { varlena_parts(d as *const u8) };
                        detoast_bytes += maxalign(total_sz as u64) as usize;
                        if detoast_bytes > group_budget {
                            // SAFETY: resets tie-group context.
                            unsafe { sift_apc_rank_cxt_reset(groupcxt) };
                            kp_pre = false;
                            tr.push(TailRow {
                                row: r,
                                val: 0,
                                isnull: false,
                            });
                            t += 1;
                            break;
                        }
                    }
                    tr.push(TailRow {
                        row: r,
                        val: d,
                        isnull,
                    });
                    t += 1;
                }
                while t < m {
                    if (t & 1023) == 0 {
                        // SAFETY: checks interrupts.
                        check_status(unsafe { sift_host_check_interrupts(err) })?;
                    }
                    tr.push(TailRow {
                        row: st.perm[lo + t],
                        val: 0,
                        isnull: false,
                    });
                    t += 1;
                }

                let keys = &st.keys;
                let tups = &st.tups;
                let rowcxt = st.rowcxt;
                fallible_sort(&mut tr, &mut |ta, tb| {
                    cmp_count = cmp_count.wrapping_add(1);
                    if (cmp_count & 1023) == 0 {
                        // SAFETY: checks interrupts and resets scratch context.
                        check_status(unsafe { sift_host_check_interrupts(err) })?;
                        // SAFETY: resets rowcxt.
                        unsafe { sift_apc_rank_cxt_reset(rowcxt) };
                    }
                    let ra = ta.row as usize;
                    let rb = tb.row as usize;
                    let kp = &keys[p];
                    let cmp_raw_slot = |key: &RankKeyState| -> Result<i32, SiftStatus> {
                        let (mut da, mut na, mut db, mut nb) = (0usize, false, 0usize, false);
                        // SAFETY: extracts `key.att` from tuples `ra` and `rb`.
                        check_status(unsafe {
                            sift_apc_rank_slot_getattr(
                                slot_a.cast(),
                                tups[ra],
                                key.att,
                                &mut da,
                                &mut na,
                                err,
                            )
                        })?;
                        // SAFETY: extracts `key.att` from tuple `rb`.
                        check_status(unsafe {
                            sift_apc_rank_slot_getattr(
                                slot_b.cast(),
                                tups[rb],
                                key.att,
                                &mut db,
                                &mut nb,
                                err,
                            )
                        })?;
                        // SAFETY: compares raw key values.
                        unsafe { compare_raw_key(rowcxt, key, da, na, db, nb, err) }
                    };
                    if !kp_pre {
                        let c = cmp_raw_slot(kp)?;
                        if c != 0 {
                            return Ok(c);
                        }
                    } else if ta.isnull != tb.isnull {
                        return Ok(if ta.isnull ^ kp.nulls_first { 1 } else { -1 });
                    } else if !ta.isnull {
                        let need_cmp = if kp.byval {
                            rank_mask_byval(kp.typlen, ta.val as u64)
                                != rank_mask_byval(kp.typlen, tb.val as u64)
                        } else if kp.typlen != -1 {
                            // SAFETY: fixed-width pass-by-ref datums.
                            unsafe {
                                core::slice::from_raw_parts(ta.val as *const u8, kp.typlen as usize)
                                    != core::slice::from_raw_parts(
                                        tb.val as *const u8,
                                        kp.typlen as usize,
                                    )
                            }
                        } else {
                            // SAFETY: pre-detoasted varlenas.
                            !unsafe { rank_varlena_eq(ta.val, tb.val) }
                        };
                        if need_cmp {
                            let mut c: c_int = 0;
                            // SAFETY: compares datums inside `SIFT_HOST_TRY`.
                            check_status(unsafe {
                                sift_apc_rank_apply_cmp(kp.ssup, ta.val, tb.val, &mut c, err)
                            })?;
                            if c != 0 {
                                return Ok(c);
                            }
                        }
                    }

                    for kj in &keys[(p + 1)..] {
                        if kj.kind == RankKeyKind::Ranked {
                            let va = kj.ids[ra];
                            let vb = kj.ids[rb];
                            if va != vb {
                                return Ok(if va < vb { -1 } else { 1 });
                            }
                        } else if kj.kind != RankKeyKind::Raw {
                            let c = rank_cmp_direct(kj, ra, rb);
                            if c != 0 {
                                return Ok(c);
                            }
                        } else {
                            let c = cmp_raw_slot(kj)?;
                            if c != 0 {
                                return Ok(c);
                            }
                        }
                    }
                    Ok(i32::from(ra > rb) - i32::from(ra < rb))
                })?;

                for (i, item) in tr.iter().enumerate() {
                    if (i & 1023) == 0 {
                        // SAFETY: checks interrupts.
                        check_status(unsafe { sift_host_check_interrupts(err) })?;
                    }
                    st.perm[lo + i] = item.row;
                }
                // SAFETY: resets tie-group and row scratch contexts.
                unsafe {
                    sift_apc_rank_cxt_reset(groupcxt);
                    sift_apc_rank_cxt_reset(st.rowcxt);
                }
            }
            lo = hi;
        }
        Ok(())
    })();

    // SAFETY: releases temporary slots and scratch context unconditionally.
    unsafe {
        sift_apc_rank_slot_drop(slot_a.cast());
        sift_apc_rank_slot_drop(slot_b.cast());
        sift_apc_rank_cxt_delete(groupcxt);
    }
    res
}
