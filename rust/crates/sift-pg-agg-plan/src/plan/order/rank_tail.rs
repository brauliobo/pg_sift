use super::rank::{
    RankKeyState, RankState, sift_apc_rank_apply_cmp, sift_apc_rank_cxt_delete,
    sift_apc_rank_cxt_mem, sift_apc_rank_cxt_new, sift_apc_rank_cxt_reset, sift_apc_rank_detoast,
    sift_apc_rank_pfree, sift_apc_rank_slot_drop, sift_apc_rank_slot_getattr,
    sift_apc_rank_toast_raw_size, sift_apc_rank_work_mem_bytes, sift_pg_minimal_slot,
};
use crate::c::sift_host_check_interrupts;
use crate::hooks::check_status;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_planner::sort_layout::{
    PackedRow, PackedRow128, RankKeyKind, maxalign, rank_encode_i32, rank_encode_i64,
    rank_encode_u64, rank_mask_byval, rank_should_demote,
};
#[inline]
pub unsafe fn varlena_parts(p: *const u8) -> (*const u8, usize, usize) {
    unsafe {
        let b0 = *p;
        if (b0 & 0x01) != 0 {
            let total = usize::from(b0 >> 1);
            (p.add(1), total.saturating_sub(1), total)
        } else {
            let h = u32::from_ne_bytes(*p.cast::<[u8; 4]>());
            let total = (h >> 2) as usize;
            (p.add(4), total.saturating_sub(4), total)
        }
    }
}
#[inline]
pub unsafe fn rank_varlena_eq(a: usize, b: usize) -> bool {
    unsafe {
        let (pa, pb) = (a as *const u8, b as *const u8);
        if varlena_is_compressed(pa) != varlena_is_compressed(pb) {
            return false;
        }
        let (da, la, _) = varlena_parts(pa);
        let (db, lb, _) = varlena_parts(pb);
        if la != lb {
            return false;
        }
        if la == 0 {
            return true;
        }
        crate::guard::opt_slice(da, la) == crate::guard::opt_slice(db, lb)
    }
}
#[inline]
pub fn rank_direct_isnull(k: &RankKeyState, row: usize) -> bool {
    if k.nullbits.is_empty() {
        return false;
    }
    ((k.nullbits[row >> 6] >> (row & 63)) & 1) != 0
}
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
pub unsafe fn rank_free_hash(key_bytes: &mut usize, k: &mut RankKeyState) {
    k.slot = Vec::new();
    k.val = Vec::new();
    k.hash = Vec::new();
    if !k.valcxt.is_null() {
        unsafe { sift_apc_rank_cxt_delete(k.valcxt.cast()) };
        k.valcxt = ptr::null_mut();
    }
    *key_bytes = key_bytes.saturating_sub(k.hash_bytes);
    k.hash_bytes = 0;
}
pub unsafe fn rank_demote_varied(st: &mut RankState) {
    let nrows = st.nrows;
    for k in &mut st.keys {
        if k.kind == RankKeyKind::Ranked && rank_should_demote(k.typlen, k.nd, nrows) {
            k.ids = Vec::new();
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
pub fn fallible_sort<T, F>(slice: &mut [T], cmp: &mut F) -> Result<(), SiftStatus>
where
    F: FnMut(&T, &T) -> Result<i32, SiftStatus>,
{
    sift_planner::fallible_sort::fallible_sort(slice, cmp)
}
pub unsafe fn rank_prefix_sort(
    st: &mut RankState,
    p: usize,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let n = st.nrows as usize;
        st.perm.clear();
        st.perm.reserve(n);
        for i in 0..n {
            if (i & 4095) == 0 {
                check_status(sift_host_check_interrupts(err))?;
            }
            st.perm.push(i as u32);
        }
        let (keys, mut cmp_count) = (&st.keys, 0u32);
        fallible_sort(&mut st.perm, &mut |a, b| {
            cmp_count = cmp_count.wrapping_add(1);
            if (cmp_count & 4095) == 0 {
                check_status(sift_host_check_interrupts(err))?;
            }
            let (ra, rb) = (*a as usize, *b as usize);
            let c = prefix_cmp_rows(keys, p, ra, rb);
            Ok(if c != 0 {
                c
            } else {
                i32::from(ra > rb) - i32::from(ra < rb)
            })
        })
    }
}
#[derive(Copy, Clone, Default)]
struct TailRow {
    row: u32,
    val: usize,
    isnull: bool,
}
unsafe fn compare_raw_key(
    rowcxt: *mut sift_abi::HostMemCtx,
    k: &RankKeyState,
    da: usize,
    na: bool,
    db: usize,
    nb: bool,
    err: &mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    unsafe {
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
            let st = sift_apc_rank_apply_cmp(k.ssup.cast(), da, db, &mut cmp, err);
            return if st == SiftStatus::Ok {
                Ok(cmp)
            } else {
                Err(st)
            };
        }
        if k.typlen != -1 {
            let eq = {
                let len = k.typlen.max(0) as usize;
                let sa = sift_pg_base::guard::opt_slice(da as *const u8, len);
                let sb = sift_pg_base::guard::opt_slice(db as *const u8, len);
                sa == sb
            };
            if eq {
                return Ok(0);
            }
            let st = sift_apc_rank_apply_cmp(k.ssup.cast(), da, db, &mut cmp, err);
            return if st == SiftStatus::Ok {
                Ok(cmp)
            } else {
                Err(st)
            };
        }
        let (mut pa, mut pb) = (da, db);
        if varlena_is_external(pa as *const u8) {
            check_status(sift_apc_rank_detoast(rowcxt, pa, &mut pa, err))?;
        }
        if varlena_is_external(pb as *const u8) {
            let st = sift_apc_rank_detoast(rowcxt, pb, &mut pb, err);
            if st != SiftStatus::Ok {
                if pa != da {
                    sift_apc_rank_pfree((pa as *mut u8).cast());
                }
                return Err(st);
            }
        }
        let res = if rank_varlena_eq(pa, pb) {
            Ok(0)
        } else {
            let st = sift_apc_rank_apply_cmp(k.ssup.cast(), pa, pb, &mut cmp, err);
            if st == SiftStatus::Ok {
                Ok(cmp)
            } else {
                Err(st)
            }
        };
        if pa != da {
            sift_apc_rank_pfree((pa as *mut u8).cast());
        }
        if pb != db {
            sift_apc_rank_pfree((pb as *mut u8).cast());
        }
        if sift_apc_rank_cxt_mem(rowcxt) > 16384 {
            sift_apc_rank_cxt_reset(rowcxt);
        }
        res
    }
}
pub unsafe fn rank_tie_sort(
    st: &mut RankState,
    p: usize,
    pk: Option<&[PackedRow]>,
    pk128: Option<&[PackedRow128]>,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let (n, mut groupcxt) = (st.nrows as usize, ptr::null_mut());
        check_status(sift_apc_rank_cxt_new(
            st.cxt,
            c"sift rank tie group".as_ptr(),
            &mut groupcxt,
            err,
        ))?;
        let (mut slot_a, mut slot_b) = (ptr::null_mut(), ptr::null_mut());
        let s1 = sift_pg_minimal_slot(st.desc.cast(), &mut slot_a, err);
        if s1 != SiftStatus::Ok {
            sift_apc_rank_cxt_delete(groupcxt);
            return Err(s1);
        }
        let s2 = sift_pg_minimal_slot(st.desc.cast(), &mut slot_b, err);
        if s2 != SiftStatus::Ok {
            sift_apc_rank_slot_drop(slot_a.cast());
            sift_apc_rank_cxt_delete(groupcxt);
            return Err(s2);
        }
        let work_bytes = sift_apc_rank_work_mem_bytes();
        let used_bytes = (sift_apc_rank_cxt_mem(st.cxt) + sift_apc_rank_cxt_mem(st.tupcxt.cast()))
            + st.bytes
            + st.key_bytes;
        let group_budget = work_bytes.saturating_sub(used_bytes);
        let mut tr: Vec<TailRow> = Vec::new();
        let (mut cmp_count, mut lo) = (0u32, 0usize);
        let res: Result<(), SiftStatus> = (|| {
            while lo != n {
                check_status(sift_host_check_interrupts(err))?;
                let mut hi = lo + 1;
                if let Some(pk_slice) = pk {
                    let k = pk_slice[lo].key;
                    for h in lo + 1..n {
                        if pk_slice[h].key != k {
                            break;
                        }
                        if ((h - lo) & 1023) == 0 {
                            check_status(sift_host_check_interrupts(err))?;
                        }
                        hi = h + 1;
                    }
                } else if let Some(pk128_slice) = pk128 {
                    let (h, l) = (pk128_slice[lo].hi, pk128_slice[lo].lo);
                    for cur in lo + 1..n {
                        if pk128_slice[cur].hi != h || pk128_slice[cur].lo != l {
                            break;
                        }
                        if ((cur - lo) & 1023) == 0 {
                            check_status(sift_host_check_interrupts(err))?;
                        }
                        hi = cur + 1;
                    }
                } else {
                    let rlo = st.perm[lo] as usize;
                    for h in lo + 1..n {
                        if prefix_cmp_rows(&st.keys, p, rlo, st.perm[h] as usize) != 0 {
                            break;
                        }
                        if ((h - lo) & 1023) == 0 {
                            check_status(sift_host_check_interrupts(err))?;
                        }
                        hi = h + 1;
                    }
                }
                let m = hi - lo;
                if m > 1 {
                    st.ntie_groups += 1;
                    tr.clear();
                    tr.reserve(m);
                    let (mut detoast_bytes, mut kp_pre) = (0usize, true);
                    let kp_att = st.keys[p].att;
                    let kp_byval = st.keys[p].byval;
                    let kp_typlen = st.keys[p].typlen;
                    for t in 0..m {
                        if (t & 1023) == 0 {
                            check_status(sift_host_check_interrupts(err))?;
                        }
                        let r = st.perm[lo + t];
                        let (mut d, mut isnull) = (0usize, false);
                        check_status(sift_apc_rank_slot_getattr(
                            slot_a.cast(),
                            st.tups[r as usize],
                            kp_att,
                            &mut d,
                            &mut isnull,
                            err,
                        ))?;
                        let need_detoast = if !isnull && !kp_byval && kp_typlen == -1 {
                            varlena_is_extended(d as *const u8)
                        } else {
                            false
                        };
                        if need_detoast {
                            let mut raw_sz = 0usize;
                            check_status(sift_apc_rank_toast_raw_size(d, &mut raw_sz, err))?;
                            if detoast_bytes >= group_budget
                                || raw_sz > group_budget - detoast_bytes
                            {
                                sift_apc_rank_cxt_reset(groupcxt);
                                kp_pre = false;
                                break;
                            }
                            check_status(sift_apc_rank_detoast(groupcxt, d, &mut d, err))?;
                            let (_, _, total_sz) = varlena_parts(d as *const u8);
                            detoast_bytes += maxalign(total_sz as u64) as usize;
                            if detoast_bytes > group_budget {
                                sift_apc_rank_cxt_reset(groupcxt);
                                kp_pre = false;
                                tr.push(TailRow {
                                    row: r,
                                    val: 0,
                                    isnull: false,
                                });
                                break;
                            }
                        }
                        tr.push(TailRow {
                            row: r,
                            val: d,
                            isnull,
                        });
                    }
                    for t in tr.len()..m {
                        if (t & 1023) == 0 {
                            check_status(sift_host_check_interrupts(err))?;
                        }
                        tr.push(TailRow {
                            row: st.perm[lo + t],
                            val: 0,
                            isnull: false,
                        });
                    }
                    let (keys, tups, rowcxt) = (&st.keys, &st.tups, st.rowcxt);
                    fallible_sort(&mut tr, &mut |ta, tb| {
                        cmp_count = cmp_count.wrapping_add(1);
                        if (cmp_count & 1023) == 0 {
                            check_status(sift_host_check_interrupts(err))?;
                            sift_apc_rank_cxt_reset(rowcxt.cast());
                        }
                        let (ra, rb) = (ta.row as usize, tb.row as usize);
                        let kp = &keys[p];
                        let cmp_raw_slot = |key: &RankKeyState| -> Result<i32, SiftStatus> {
                            let (mut da, mut na, mut db, mut nb) = (0usize, false, 0usize, false);
                            check_status(sift_apc_rank_slot_getattr(
                                slot_a.cast(),
                                tups[ra],
                                key.att,
                                &mut da,
                                &mut na,
                                err,
                            ))?;
                            check_status(sift_apc_rank_slot_getattr(
                                slot_b.cast(),
                                tups[rb],
                                key.att,
                                &mut db,
                                &mut nb,
                                err,
                            ))?;
                            compare_raw_key(rowcxt.cast(), key, da, na, db, nb, &mut *err)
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
                                crate::guard::opt_slice(
                                    ta.val as *const u8,
                                    kp.typlen.max(0) as usize,
                                ) != crate::guard::opt_slice(
                                    tb.val as *const u8,
                                    kp.typlen.max(0) as usize,
                                )
                            } else {
                                !rank_varlena_eq(ta.val, tb.val)
                            };
                            if need_cmp {
                                let mut c: c_int = 0;
                                check_status(sift_apc_rank_apply_cmp(
                                    kp.ssup.cast(),
                                    ta.val,
                                    tb.val,
                                    &mut c,
                                    err,
                                ))?;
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
                            check_status(sift_host_check_interrupts(err))?;
                        }
                        st.perm[lo + i] = item.row;
                    }
                    sift_apc_rank_cxt_reset(groupcxt);
                    sift_apc_rank_cxt_reset(st.rowcxt.cast());
                }
                lo = hi;
            }
            Ok(())
        })();
        sift_apc_rank_slot_drop(slot_a.cast());
        sift_apc_rank_slot_drop(slot_b.cast());
        sift_apc_rank_cxt_delete(groupcxt);
        res
    }
}
pub unsafe fn varlena_is_external(p: *const u8) -> bool {
    unsafe { *p == 0x01 }
}
pub unsafe fn varlena_is_extended(p: *const u8) -> bool {
    unsafe { (*p & 0x03) != 0 }
}
pub unsafe fn varlena_is_compressed(p: *const u8) -> bool {
    unsafe { (*p & 0x03) == 0x02 }
}
