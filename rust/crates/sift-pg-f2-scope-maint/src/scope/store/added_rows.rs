use super::caches::CSiftScopeSpan;
use super::map_cells::sift_host_pg_mcxt_delete;
use super::{host_palloc, host_pfree, status_to_err};
pub use crate::f2::consts::SIFT_F2S_SRC_CACHED_SLAB;
use crate::scope::store::over::core::{
    CSiftF2ScopeCell, CSiftScopeNewest, sift_f2b_hook_key_runs, span_empty,
};
use crate::scope::store::over::dv::sift_f2b_hook_sc_parts;
use core::cmp::Reverse;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostScope, SiftErrBuf, SiftStatus};
const ADDED_MAX_MAX: usize = 4096;
const SIFT_F2S_OWN_IN_MAX: usize = 65536;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2ScopeAdded {
    pub time: i64,
    pub src: u32,
    pub g: u32,
    pub row: u32,
    pub pad: u32,
}
const _: () = assert!(size_of::<CSiftF2ScopeAdded>() == 24);
use super::query_rt::sift_f2b_hook_added_rowset;
use super::query_rt::sift_pg_over_owns_any_fkeys as sift_f2b_hook_owns_any_fkeys;
use crate::scope::store::delta::rt::{
    SiftF2bHookAddedCellsGroupArgs, SiftF2bHookAddedKeysetInfoArgs,
    SiftF2bHookAddedKeysetMemberApplyArgs, SiftF2bHookAddedKeysetTimeArgs,
    SiftF2bHookAddedTopRingInfoArgs, sift_f2b_hook_added_cells_group,
    sift_f2b_hook_added_keys_info, sift_f2b_hook_added_keyset_info,
    sift_f2b_hook_added_keyset_member_apply, sift_f2b_hook_added_keyset_member_pm,
    sift_f2b_hook_added_keyset_time, sift_f2b_hook_added_run_time_null,
    sift_f2b_hook_added_top_ring_info,
};
/* ---- 1. added_keys.c ---- */
pub unsafe fn sift_rs_f2b_added_keyset(
    p: *mut c_void,
    mr: *const c_void,
    f: *const c_void,
    ks: *mut c_void,
    empty: &mut bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *empty = false;
        *ok_out = false;
        let (mut nkey, mut key_col0, mut time_leaf, mut member_leaf) = (0i32, -1i32, -1i32, -1i32);
        let (mut time_unit, mut added_span) = (1i64, CSiftScopeSpan::default());
        let mut can_member_prune = false;
        sift_f2b_hook_added_keyset_info(SiftF2bHookAddedKeysetInfoArgs {
            p_ptr: p.cast(),
            f: f.cast(),
            nk: &mut nkey,
            kc0: &mut key_col0,
            tl: &mut time_leaf,
            tu: &mut time_unit,
            ml: &mut member_leaf,
            sp: &mut added_span,
            cmp: &mut can_member_prune,
        });
        if nkey == 0 {
            return Ok(());
        }
        if !added_span.all && time_leaf >= 0 && key_col0 == time_leaf {
            let unit = time_unit.max(1);
            if span_empty(added_span) {
                *empty = true;
                return Ok(());
            }
            let has_lo = added_span.lo > i64::MIN;
            let lo_val = if has_lo {
                let mut lo = added_span.lo / unit;
                if added_span.lo % unit != 0 && added_span.lo < 0 {
                    lo -= 1;
                }
                lo
            } else {
                0
            };
            let has_hi = !added_span.hi_open;
            let hi_val = if has_hi {
                let mut hi = added_span.hi / unit;
                if added_span.hi % unit > 0 {
                    hi += 1;
                }
                hi - 1
            } else {
                0
            };
            if !has_lo && !has_hi {
                return Ok(());
            }
            let ok = sift_pg_base::guard::host_out(false, |output, eb| {
                sift_f2b_hook_added_keyset_time(SiftF2bHookAddedKeysetTimeArgs {
                    p_ptr: p.cast(),
                    f: f.cast(),
                    tl: time_leaf,
                    hlo: has_lo,
                    lo: lo_val,
                    hhi: has_hi,
                    hi: hi_val,
                    ks: ks.cast(),
                    ok: output,
                    err: eb,
                })
            })?;
            if !ok {
                *empty = true;
            }
            *ok_out = ok;
            return Ok(());
        }
        if can_member_prune {
            let mut nmembers = 0u32;
            let member_ids = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                sift_f2b_hook_added_keyset_member_pm(p.cast(), mr, &mut nmembers, output, eb)
            })?;
            if member_ids.is_null() {
                return Ok(());
            }
            let mut vals: Vec<i64> = Vec::new();
            let mut own_n = 0usize;
            let mut lo = i64::MAX;
            let mut hi = i64::MIN;
            for &m in sift_pg_base::guard::opt_slice(member_ids, nmembers as usize) {
                let owns = sift_pg_base::guard::host_out(false, |output, eb| {
                    sift_f2b_hook_owns_any_fkeys(p.cast(), m, output, eb)
                })?;
                if !owns {
                    continue;
                }
                lo = lo.min(m);
                hi = hi.max(m);
                if vals.len() < SIFT_F2S_OWN_IN_MAX {
                    vals.push(m);
                }
                own_n += 1;
            }
            let mut any = false;
            if own_n > 0 {
                sift_pg_base::guard::call_host(|__err| {
                    sift_f2b_hook_added_keyset_member_apply(SiftF2bHookAddedKeysetMemberApplyArgs {
                        p_ptr: p.cast(),
                        f: f.cast(),
                        ml: member_leaf,
                        use_in: own_n <= SIFT_F2S_OWN_IN_MAX,
                        vals: vals.as_ptr(),
                        nvals: vals.len() as u32,
                        lo,
                        hi,
                        ks: ks.cast(),
                        any: &mut any,
                        err: __err,
                    })
                })?;
            }
            *empty = !any;
            *ok_out = any;
        }
        Ok(())
    }
}
/* ---- 2. added.c ---- */
fn heap_offer(h: &mut Vec<i64>, cap: usize, t: i64) {
    if h.len() == cap {
        if t <= h[0] {
            return;
        }
        let mut i = 0usize;
        loop {
            let mut c = 2 * i + 1;
            if c >= h.len() {
                break;
            }
            if c + 1 < h.len() && h[c + 1] < h[c] {
                c += 1;
            }
            if h[c] >= t {
                break;
            }
            h[i] = h[c];
            i = c;
        }
        h[i] = t;
        return;
    }
    h.push(t);
    let mut i = h.len() - 1;
    while i > 0 && h[(i - 1) / 2] > t {
        h[i] = h[(i - 1) / 2];
        i = (i - 1) / 2;
    }
    h[i] = t;
}
pub unsafe fn sift_rs_f2b_added_null_time(
    sc: *mut HostScope,
    key: i64,
    has_null_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = sift_f2b_hook_sc_parts(sc.cast());
        let added = sift_f2b_hook_added_rowset(&*p);
        if added.is_null() {
            *has_null_out = false;
            return Ok(());
        }
        let (nruns, runs) =
            sift_pg_base::guard::host_out((0u32, ptr::null_mut()), |(nruns, runs), eb| {
                sift_f2b_hook_key_runs(p, added, key, nruns, runs, eb)
            })?;
        let mut has_null = false;
        for &run in sift_pg_base::guard::opt_slice(runs, nruns as usize) {
            let (mut first, mut last) = (0u32, 0u32);
            let mut time_null = ptr::null();
            sift_f2b_hook_added_run_time_null(
                added.cast(),
                run,
                &mut first,
                &mut last,
                &mut time_null,
            );
            if !time_null.is_null() && last > first {
                let sl = core::slice::from_raw_parts(
                    time_null.add(first as usize),
                    (last - first) as usize,
                );
                if sl.contains(&1u8) {
                    has_null = true;
                    break;
                }
            }
        }
        host_pfree(runs as *mut u8);
        *has_null_out = has_null;
        Ok(())
    }
}
fn read_added_keys_info(
    p: &crate::scope::store::structs::CScopeParts,
) -> (u32, usize, *const u8, u32, *const i64, *const u32) {
    let mut out = (
        0u32,
        0usize,
        ptr::null::<u8>(),
        0u32,
        ptr::null::<i64>(),
        ptr::null::<u32>(),
    );
    unsafe {
        sift_f2b_hook_added_keys_info(
            p, &mut out.0, &mut out.1, &mut out.2, &mut out.3, &mut out.4, &mut out.5,
        );
    }
    out
}
pub unsafe fn sift_rs_f2b_added_keys(
    sc: *const HostScope,
    keys: &mut *mut i64,
    n_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            *keys = ptr::null_mut();
            *n_out = 0;
            let p = sift_f2b_hook_sc_parts(sc.cast());
            let (nkey_edits, stride, edits_ptr, ankeys, key_val, key_off) =
                read_added_keys_info(&*p);
            let count = nkey_edits as usize + ankeys as usize;
            if count == 0 {
                return Ok(());
            }
            let mut buf: Vec<i64> = Vec::with_capacity(count);
            for i in 0..(nkey_edits as usize) {
                buf.push(*(edits_ptr.add(i * stride) as *const i64));
            }
            let (key_values, offsets) = (
                crate::guard::opt_slice(key_val, ankeys as usize),
                crate::guard::opt_slice(key_off, ankeys as usize + 1),
            );
            for (&key, pair) in key_values.iter().zip(offsets.windows(2)) {
                if pair[1] > pair[0] {
                    buf.push(key);
                }
            }
            if buf.is_empty() {
                return Ok(());
            }
            buf.sort_unstable();
            buf.dedup();
            let out = host_palloc(buf.len() * size_of::<i64>(), false)? as *mut i64;
            sift_pg_base::guard::write_slice(out, buf.as_ref());
            *keys = out;
            *n_out = buf.len() as u32;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
#[derive(Debug)]
pub struct SiftRsF2bAddedTopRingArgs<'a0, 'a1> {
    pub sc: *const HostScope,
    pub key: i64,
    pub ring: i32,
    pub n: u32,
    pub lo: i64,
    pub hi: i64,
    pub out: &'a0 mut *mut CSiftF2ScopeAdded,
    pub count_out: &'a1 mut u32,
}
pub unsafe fn sift_rs_f2b_added_top_ring(
    SiftRsF2bAddedTopRingArgs {
        sc,
        key,
        ring,
        n,
        lo,
        hi,
        out,
        count_out,
    }: SiftRsF2bAddedTopRingArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        *count_out = 0;
        let p = sift_f2b_hook_sc_parts(sc.cast());
        let a = sift_f2b_hook_added_rowset(&*p);
        if a.is_null() || n == 0 {
            return Ok(());
        }
        let (mut nrings, mut val, mut vnull, mut run_first, mut src, mut g, mut row) = (
            0i32,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
        );
        sift_f2b_hook_added_top_ring_info(SiftF2bHookAddedTopRingInfoArgs {
            p: &*p,
            ring,
            nr: &mut nrings,
            v: &mut val,
            vn: &mut vnull,
            rf: &mut run_first,
            src: &mut src,
            g: &mut g,
            row: &mut row,
        });
        if ring < 0 || (ring > 0 && ring >= nrings) {
            *count_out = u32::MAX;
            return Ok(());
        }
        if val.is_null() {
            return Ok(());
        }
        let (nruns, runs) =
            sift_pg_base::guard::host_out((0u32, ptr::null_mut()), |(nruns, runs), eb| {
                sift_f2b_hook_key_runs(p, a, key, nruns, runs, eb)
            })?;
        let cap_n = n as usize;
        let mut heap: Vec<i64> = Vec::with_capacity(cap_n);
        let run_ids = crate::guard::opt_slice(runs, nruns as usize);
        let values = || {
            run_ids.iter().flat_map(|&run| {
                let (first, last) = {
                    let pair = run_first.add(run as usize);
                    (*pair, *pair.add(1))
                };
                let len = (last - first) as usize;
                let (vs, nulls) = (
                    crate::guard::opt_slice(val.add(first as usize), len),
                    crate::guard::opt_slice(vnull.add(first as usize), len),
                );
                (first..last).zip(vs.iter().zip(nulls))
            })
        };
        for (_, (&v, &is_null)) in values() {
            if is_null == 0 && v >= lo && v <= hi {
                heap_offer(&mut heap, cap_n, v);
            }
        }
        let cut = if heap.len() < cap_n {
            i64::MIN
        } else {
            heap[0]
        };
        let mut picked: Vec<CSiftF2ScopeAdded> =
            Vec::with_capacity((heap.len().max(1) + 16).min(ADDED_MAX_MAX));
        let mut overflowed = false;
        'outer: for (i, (&v, &is_null)) in values() {
            if is_null == 0 && v >= cut && v >= lo && v <= hi {
                if picked.len() == ADDED_MAX_MAX {
                    overflowed = true;
                    break 'outer;
                }
                let (s_val, g_val) = (*src.add(i as usize), *g.add(i as usize));
                let row_val = if (s_val & SIFT_F2S_SRC_CACHED_SLAB) != 0 {
                    i
                } else {
                    *row.add(i as usize)
                };
                picked.push(CSiftF2ScopeAdded {
                    time: v,
                    src: s_val,
                    g: g_val,
                    row: row_val,
                    pad: 0,
                });
            }
        }
        host_pfree(runs as *mut u8);
        if overflowed {
            *count_out = u32::MAX;
            return Ok(());
        }
        sift_host::sort::sort_by_key(&mut picked[..], |a| Reverse(a.time));
        let out_ptr = host_palloc(picked.len().max(1) * size_of::<CSiftF2ScopeAdded>(), false)?
            as *mut CSiftF2ScopeAdded;
        sift_pg_base::guard::write_slice(out_ptr, picked.as_ref());
        *out = out_ptr;
        *count_out = picked.len() as u32;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2b_added_cells(
    sc: *mut HostScope,
    rows: *const CSiftF2ScopeAdded,
    nrows: i32,
    leaves: *const i32,
    nleaves: i32,
    cells: *mut CSiftF2ScopeCell,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = sift_f2b_hook_sc_parts(sc.cast());
        let n = nrows.max(0) as usize;
        let mut order: Vec<*const CSiftF2ScopeAdded> = Vec::with_capacity(n);
        let mut as_rows: Vec<CSiftScopeNewest> = Vec::with_capacity(n);
        for k in 0..n {
            let rp = rows.add(k);
            order.push(rp);
            let r = &*rp;
            as_rows.push(CSiftScopeNewest {
                time: r.time,
                gidx: 0,
                row_ord: r.row,
            });
        }
        sift_host::sort::sort_by_key(&mut order[..], |&ptr| {
            let r = &*ptr;
            (r.src, r.g)
        });
        let (cx, out_cx) = super::create_temp_allocset(c"sift scope added cells")?;
        let mut eb = SiftErrBuf::default();
        let mut res = Ok(());
        let mut k = 0usize;
        while k < n {
            let first = &*order[k];
            let mut e = k + 1;
            while e < n {
                let cur = &*order[e];
                if cur.src != first.src || cur.g != first.g {
                    break;
                }
                e += 1;
            }
            let st2 = sift_f2b_hook_added_cells_group(SiftF2bHookAddedCellsGroupArgs {
                p_ptr: p,
                cx,
                out_cx,
                grp: order.as_ptr().add(k),
                cnt: (e - k) as i32,
                rows,
                as_rows: as_rows.as_ptr(),
                leaves,
                nl: nleaves,
                cells,
                err: &mut eb,
            });
            if st2 != SiftStatus::Ok {
                res = status_to_err(st2, &eb);
                break;
            }
            k = e;
        }
        let _ = sift_host_pg_mcxt_delete(cx, &mut eb);
        res
    }
}
