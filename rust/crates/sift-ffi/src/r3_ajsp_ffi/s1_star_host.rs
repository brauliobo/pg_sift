//! Full Rust implementation of `agg_plan_star_host.c` (722 LOC): lazy B-tree probe
//! driver, parallel DSM map, scope probe, first-row open, and `SiftAggStarRun` accessors.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;
use sift_planner::star_run_plan::StarPassDim;
use sift_vec::VEC_LEN;

use crate::agg_exec_f2_ffi::CSiftStrView;
use crate::agg2_planner_ffi::s1_star_run::{
    CSiftAggStarRun, star_dim_budget_impl, star_filters_fact_impl, star_free_dim,
    star_set_pair_empty, star_shape_emptied_by_dim,
};
use crate::agg2_planner_ffi::star_abi::{
    CSiftStarDim, CSiftStarProbe, CSiftStarRow, CSiftStarShape, SIFT_STAR_MAX_KEYS, SSC_INT,
    SSC_STR, sift_star_dim_flat_map,
};
use crate::agg2_planner_ffi::star_exec::sift_star_dim_init;
use crate::flip6_planner::star_lazy_ffi::{CLazyShared, SiftRsLazySpecPrefix, star_lazy_try};
use crate::flip6_planner::star_leaves_ffi::dim_leaves_reads;
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, SIFT_STAR_MAX_DIMS};
use crate::r3_apv_ffi::s1_host::{s1_exec_6, s1_exec_q, s1_pg_call};
use crate::r3_core_ffi::host_cb::pg_op;

use super::star_lazy_probe::{
    CItemPointerData, CLazyMemoEntry, CLazyProbeView, CLazySharedEnt,
    sift_rs_lazy_extract_slot_keys, sift_rs_lazy_maybe_reset, sift_rs_lazy_probe_chunk,
    sift_rs_lazy_probe_scatter, sift_rs_lazy_range_end, sift_rs_lazy_shared_finish_row,
    sift_rs_lazy_shared_probe, sift_rs_lazy_shared_put_pay, sift_rs_lazy_shared_store,
};

const SAGG_EMPTY_ALL: u32 = 2;
const SAGG_EMPTY_FIRST: u32 = 1;
const SSO_SCAN: u64 = 2;
const SSO_EMPTY: u64 = 1;
const TAG_CONST: u64 = 2;
const BT_EQ_STRAT: u64 = 3;
const BT_GE_STRAT: u64 = 4;
const BT_LE_STRAT: u64 = 2;
const FORWARD_SCAN: u64 = 1;
const SKEY_BYTES: usize = 72;

#[repr(C)]
#[derive(Debug)]
pub struct S1StarRunParView {
    pub ndims: c_int,
    pub dim: *mut CSiftStarDim,
    pub found: *mut *mut c_void,
}

fn fill_probe_view(lz: u64, dim_cx: u64, v: &mut CLazyProbeView) -> Result<(), SiftError> {
    let m1 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 1)?;
    let m8 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 8)?;
    let f1 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 4, 1)?;
    let f2 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 4, 2)?;
    // SAFETY: `m1[1]` is valid `SiftRsLazySpecPrefix`.
    let spec = unsafe { &*(m1[1] as usize as *const SiftRsLazySpecPrefix) };
    let npay = (m8[0] & 0xffff_ffff) as i32;
    *v = unsafe { core::mem::zeroed() };
    v.lz_raw = lz as usize as *mut c_void;
    v.cx = m1[0] as usize as *mut sift_abi::HostMemCtx;
    v.dim_cx = dim_cx as usize as *mut sift_abi::HostMemCtx;
    v.nkeys = spec.nkeys;
    v.npay = npay;
    v.can_range = (f2[0] & 1) != 0;
    let c2k = unsafe { opt_slice(m8[1] as usize as *const u8, spec.nkeys as usize) };
    let spm = unsafe { opt_slice(m8[2] as usize as *const i8, npay as usize) };
    for k in 0..(spec.nkeys as usize) {
        let ki = s1_exec_6(22, [lz, k as u64, 0, 0, 0, 0], 4, 7)?[0];
        v.key_cls[k] = ki as u8;
        v.col_to_key[k] = c2k[k];
    }
    for p in 0..(npay as usize) {
        let pi = s1_exec_6(22, [lz, p as u64, 0, 0, 0, 0], 4, 7)?[0];
        v.pay_cls[p] = ((pi >> 16) & 0xff) as u8;
        v.shared_pay_map[p] = spm[p];
    }
    v.memo = m8[3] as usize as *mut *mut CLazyMemoEntry;
    v.memo_cap = f1[1] as usize as *mut u32;
    v.memo_used = f1[2] as usize as *mut u32;
    v.memo_arena = f1[3] as usize as *mut *mut c_char;
    v.memo_arena_used = f1[0] as usize as *mut u64;
    v.memo_arena_cap = f2[1] as usize as *mut u64;
    v.orig_budget = f2[3];
    v.shared_pay_mask = (f2[0] >> 32) as u32;
    if f2[2] != 0 {
        // SAFETY: `f2[2]` is valid `CLazyShared`.
        let sh = unsafe { &mut *(f2[2] as usize as *mut CLazyShared) };
        v.sh_present = true;
        v.sh_cx = sh.cx.cast();
        v.sh_ht = (&raw mut sh.ht).cast();
        v.sh_cap = &raw mut sh.cap;
        v.sh_used = &raw mut sh.used;
        v.sh_arena = (&raw mut sh.arena).cast();
        v.sh_arena_used = &raw mut sh.arena_used;
        v.sh_arena_cap = &raw mut sh.arena_cap;
        v.sh_budget = sh.budget;
    }
    Ok(())
}

fn add_star_row(dim_cx: u64, d: *mut CSiftStarDim, row: &CSiftStarRow) -> Result<u32, SiftError> {
    let old = s1_exec_q(1, dim_cx, 0, 0, 0, 7)?[0];
    let ok1 = s1_exec_6(23, [d as usize as u64, (row as *const CSiftStarRow) as usize as u64, 0, 0, 0, 0], 3, 3)?[0] != 0;
    if !ok1 {
        // SAFETY: `d` is valid `CSiftStarDim`.
        unsafe { (*d).shape.budget = ((*d).shape.budget * 2).max((*d).bytes + 65536) };
        let ok2 = s1_exec_6(23, [d as usize as u64, (row as *const CSiftStarRow) as usize as u64, 0, 0, 0, 0], 3, 3)?[0] != 0;
        if !ok2 {
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            return Err(SiftError::Oom { msg: "sift lazy lookup row exceeds memory limit".into(), hint: String::new() });
        }
    }
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    // SAFETY: `d` is valid.
    Ok(unsafe { (*d).nrows })
}

fn slot_better(lz: u64, spec: &SiftRsLazySpecPrefix, cand: u64, best: u64) -> Result<bool, SiftError> {
    for i in 0..(spec.ntb as usize) {
        let att = spec.tb_attnum[i] as u64;
        let a = s1_exec_q(2, cand, att, 0, 0, 8)?;
        let b = s1_exec_q(2, best, att, 0, 0, 8)?;
        let cmp = s1_exec_6(22, [lz, a[0], a[1], b[0], b[1], i as u64], 4, 5)?[0] as i64;
        if cmp != 0 {
            return Ok(cmp < 0);
        }
    }
    Ok(false)
}

unsafe fn finish_winner(
    v: &CLazyProbeView,
    lz: u64,
    pay_att: &[i16],
    d: *mut CSiftStarDim,
    hash: u64,
    ivals: &[i64; SIFT_STAR_MAX_KEYS],
    svals: &[CSiftStrView; SIFT_STAR_MAX_KEYS],
    winner: u64,
) -> Result<u32, SiftError> {
    // SAFETY: zero-init `CSiftStarRow`.
    let mut row: CSiftStarRow = unsafe { core::mem::zeroed() };
    let mut row_id = 0u32;
    let mut tid = CItemPointerData { bi_hi: 0, bi_lo: 0, ip_posid: 0 };
    if winner != 0 {
        for k in 0..(v.nkeys as usize) {
            if u32::from(v.key_cls[k]) == SSC_STR {
                // SAFETY: `svals[k]` holds a valid string slice.
                let bs = unsafe { svals[k].as_bytes() };
                row.key_p[k] = bs.as_ptr().cast::<c_char>();
                row.key_len[k] = bs.len() as u32;
            } else {
                row.key_i[k] = ivals[k];
            }
        }
        for p in 0..(v.npay as usize) {
            let _ = s1_exec_6(22, [lz, winner, pay_att[p] as u64, (&raw mut row) as usize as u64, p as u64, 0], 6, 2)?;
        }
        let _ = s1_exec_6(22, [winner, (&raw mut tid) as usize as u64, 0, 0, 0, 0], 6, 4)?;
        row_id = add_star_row(v.dim_cx as usize as u64, d, &row)?;
    }
    // SAFETY: `v`, `ivals`, `svals`, `row` are valid.
    unsafe {
        sift_rs_lazy_shared_store(
            v,
            hash,
            ivals.as_ptr(),
            svals.as_ptr(),
            winner != 0,
            &row,
            if winner != 0 { &tid } else { ptr::null() },
        );
    }
    Ok(row_id)
}

unsafe fn shared_lookup_host(
    v: &CLazyProbeView,
    lz: u64,
    probe_cx: u64,
    lz_slot: u64,
    pay_att: &[i16],
    d: *mut CSiftStarDim,
    hash: u64,
    ivals: &[i64; SIFT_STAR_MAX_KEYS],
    svals: &[CSiftStrView; SIFT_STAR_MAX_KEYS],
) -> Result<Option<u32>, SiftError> {
    let mut ent: *mut CLazySharedEnt = ptr::null_mut();
    // SAFETY: zero-init `CSiftStarRow`.
    let mut row: CSiftStarRow = unsafe { core::mem::zeroed() };
    // SAFETY: `v` and arrays are valid.
    let rc = unsafe { sift_rs_lazy_shared_probe(v, hash, ivals.as_ptr(), svals.as_ptr(), &mut ent, &mut row) };
    if rc == 0 {
        return Ok(None);
    }
    if rc == 1 {
        return Ok(Some(0));
    }
    if rc == 2 {
        return Ok(Some(add_star_row(v.dim_cx as usize as u64, d, &row)?));
    }
    // SAFETY: `ent` is non-null when `rc == 3`.
    let ent_ref = unsafe { &mut *ent };
    let can_cache = v.sh_present && unsafe {
        *v.sh_arena_cap + u64::from(*v.sh_cap) * (size_of::<CLazySharedEnt>() as u64) < v.sh_budget
    };
    let _ = s1_exec_q(1, probe_cx, 0, 0, 0, 2)?;
    let old = s1_exec_q(1, probe_cx, 0, 0, 0, 7)?[0];
    let fetched = s1_exec_6(22, [lz, (&raw const ent_ref.tid) as usize as u64, 0, 0, 0, 0], 6, 3)?[0] != 0;
    if !fetched {
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(None);
    }
    let mut filled = 0u32;
    for p in 0..(v.npay as usize) {
        if ((ent_ref.pay_valid >> v.shared_pay_map[p]) & 1) != 0 {
            continue;
        }
        let _ = s1_exec_6(22, [lz, lz_slot, pay_att[p] as u64, (&raw mut row) as usize as u64, p as u64, 0], 6, 2)?;
        filled |= 1u32 << p;
    }
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    if can_cache {
        for p in 0..(v.npay as usize) {
            if ((filled >> p) & 1) != 0 {
                // SAFETY: `v`, `ent`, `row` valid.
                unsafe { sift_rs_lazy_shared_put_pay(v, ent, p as c_int, &row) };
            }
        }
    }
    // SAFETY: `v`, `ent`, `ivals`, `svals`, `row` valid.
    unsafe { sift_rs_lazy_shared_finish_row(v, ent, ivals.as_ptr(), svals.as_ptr(), filled, &mut row) };
    Ok(Some(add_star_row(v.dim_cx as usize as u64, d, &row)?))
}

#[inline]
fn zero_svals() -> [CSiftStrView; SIFT_STAR_MAX_KEYS] {
    // SAFETY: `CSiftStrView` is a plain C-ABI struct.
    unsafe { core::mem::zeroed() }
}

pub(crate) fn lazy_probe(d: *mut CSiftStarDim, p: *const CSiftStarProbe, match_out: *mut u32) -> Result<u32, SiftError> {
    // SAFETY: `d` and `p` are valid pointers.
    let (lz, pn) = unsafe { ((*d).lazy as usize as u64, u32::from((*p).n)) };
    let m1 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 1)?;
    let arrs = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 5)?;
    let m10 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 10)?;
    let f4 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 4, 4)?;
    let (probe_cx, econtext, lz_slot, best_slot, qual) = (m10[0], f4[0], f4[1], f4[2], f4[3]);
    // SAFETY: `m1[1]` is valid `SiftRsLazySpecPrefix`; `arrs` pointers cover `STAR_MAX_KEYS`/`STAR_MAX_PAY`.
    let spec = unsafe { &*(m1[1] as usize as *const SiftRsLazySpecPrefix) };
    let idx_col = unsafe { opt_slice(arrs[1] as usize as *const i16, spec.nkeys as usize) };
    let eq_proc = unsafe { opt_slice(arrs[2] as usize as *const u32, spec.nkeys as usize) };
    let const_skey = arrs[3] as usize as *const u8;
    // SAFETY: `dim_cx` is parent context of `lz->cx`? We read `lz->dim_cx` via `s1_exec_q(1, 0, ..., 11)`? Better: `dim_cx` is needed for `add_star_row`; read `lz->dim_cx` from `m1`? Wait: `s1_star_lazy_leaf_op` `sub 3, i1 == 1` returned `lz->cx`! Let's get `dim_cx` from `s1_exec_6` or keep `dim_cx` in `lz->cx`'s parent? No, `v.dim_cx` IS `lz->dim_cx` — let's check: `lz->dim_cx` is the 2nd field of `SiftStarLazy` (`MemoryContext cx, dim_cx, probe_cx`)!
    // SAFETY: `SiftStarLazy` starts with `{ MemoryContext cx; MemoryContext dim_cx; MemoryContext probe_cx; }`.
    let dim_cx = unsafe { *(lz as usize as *const u64).add(1) };
    // SAFETY: zero-init `CLazyProbeView`.
    let mut view: CLazyProbeView = unsafe { core::mem::zeroed() };
    fill_probe_view(lz, dim_cx, &mut view)?;
    let pay_att = unsafe { opt_slice(arrs[0] as usize as *const i16, view.npay as usize) };
    // SAFETY: `view` and `d` are valid.
    unsafe { sift_rs_lazy_maybe_reset(&view, d) };
    let mut hits = 0u32;
    let mut pending_row = [0u32; VEC_LEN];
    let mut pending_slot = [0u32; VEC_LEN];
    let mut unique_slots = [0u32; VEC_LEN];
    let mut uncached = [0u32; VEC_LEN];
    let mut skeys = [0u8; (2 * SIFT_STAR_MAX_KEYS + 1) * SKEY_BYTES];
    let mut base = 0u32;
    while base < pn {
        let chunk = (pn - base).min(VEC_LEN as u32);
        let (mut npending, mut nunique, mut nuncached) = (0u32, 0u32, 0u32);
        // SAFETY: `view`, `d`, `p`, and stack buffers are valid.
        hits += unsafe {
            sift_rs_lazy_probe_chunk(
                &view, d, p, base, chunk, match_out,
                pending_row.as_mut_ptr(), pending_slot.as_mut_ptr(), &mut npending,
                unique_slots.as_mut_ptr(), &mut nunique,
            )
        };
        for &slot in &unique_slots[..(nunique as usize)] {
            let mut ivals = [0i64; SIFT_STAR_MAX_KEYS];
            let mut svals = zero_svals();
            let hash = unsafe {
                sift_rs_lazy_extract_slot_keys(&view, slot, ivals.as_mut_ptr(), svals.as_mut_ptr());
                (*(*view.memo).add(slot as usize)).hash
            };
            if let Some(rid) = unsafe { shared_lookup_host(&view, lz, probe_cx, lz_slot, pay_att, d, hash, &ivals, &svals)? } {
                unsafe { (*(*view.memo).add(slot as usize)).row = rid };
            } else {
                uncached[nuncached as usize] = slot;
                nuncached += 1;
            }
        }
        let mut u = 0u32;
        while u < nuncached {
            let end_excl = unsafe { sift_rs_lazy_range_end(&view, uncached.as_ptr(), nuncached, u) };
            let _ = s1_exec_q(1, probe_cx, 0, 0, 0, 2)?;
            let old = s1_exec_q(1, probe_cx, 0, 0, 0, 7)?[0];
            if spec.nconst > 0 {
                // SAFETY: copy `nconst` `ScanKeyData`.
                unsafe { ptr::copy_nonoverlapping(const_skey, skeys.as_mut_ptr(), (spec.nconst as usize) * SKEY_BYTES) };
            }
            if end_excl > u + 1 {
                let slots = &uncached[(u as usize)..(end_excl as usize)];
                let lc = (spec.nkeys - 1) as usize;
                let lic = (spec.nconst as usize) + lc;
                let lk = view.col_to_key[lc] as usize;
                let mut iv_lo = [0i64; SIFT_STAR_MAX_KEYS];
                let mut sv_lo = zero_svals();
                let hi_key = unsafe {
                    sift_rs_lazy_extract_slot_keys(&view, slots[0], iv_lo.as_mut_ptr(), sv_lo.as_mut_ptr());
                    (*(*view.memo).add(slots[slots.len() - 1] as usize)).key.ival[lk]
                };
                for c in 0..lc {
                    let k = view.col_to_key[c] as usize;
                    let ic = (spec.nconst as usize) + c;
                    let mut io = crate::r3_apv_ffi::s1_host::S1Io {
                        a: [skeys.as_mut_ptr() as usize as u64 + (ic * SKEY_BYTES) as u64, (ic + 1) as u64, BT_EQ_STRAT | (u64::from(eq_proc[k]) << 16), u64::from(spec.key_typid[k]), iv_lo[k] as u64, (&raw const sv_lo[k]) as usize as u64],
                        i: [6, 1, i64::from(spec.key_coll[k]), 0],
                        f: [0.0; 4],
                        out: [0; 4],
                    };
                    let _ = crate::r3_apv_ffi::s1_host::s1_exec(22, &mut io)?;
                }
                // Read `range_ge_proc` / `range_le_proc` directly or via `s1_exec_6`
                let ix_rel = m10[2];
                let ge = s1_exec_6(22, [ix_rel, lic as u64, u64::from(spec.key_typid[lk]), BT_GE_STRAT, 0, 0], 2, 4)?[0];
                let le = s1_exec_6(22, [ix_rel, lic as u64, u64::from(spec.key_typid[lk]), BT_LE_STRAT, 0, 0], 2, 4)?[0];
                let zsv: CSiftStrView = unsafe { core::mem::zeroed() };
                for (off, strat, proc_o, val) in [(lic, BT_GE_STRAT, ge, iv_lo[lk]), (lic + 1, BT_LE_STRAT, le, hi_key)] {
                    let mut io = crate::r3_apv_ffi::s1_host::S1Io {
                        a: [skeys.as_mut_ptr() as usize as u64 + (off * SKEY_BYTES) as u64, (lic + 1) as u64, strat | (proc_o << 16), u64::from(spec.key_typid[lk]), val as u64, (&raw const zsv) as usize as u64],
                        i: [6, 1, i64::from(spec.key_coll[lk]), 0],
                        f: [0.0; 4],
                        out: [0; 4],
                    };
                    let _ = crate::r3_apv_ffi::s1_host::s1_exec(22, &mut io)?;
                }
                let _ = s1_exec_6(22, [lz, skeys.as_ptr() as usize as u64, (spec.nconst + spec.nkeys + 1) as u64, 0, 0, 0], 5, 1)?;
                let mut cur = 0usize;
                let mut cur_has_winner = false;
                while cur < slots.len() {
                    if s1_exec_6(22, [lz, 1, FORWARD_SCAN, 0, 0, 0], 6, 0)?[0] == 0 {
                        break;
                    }
                    let kd = s1_exec_q(2, lz_slot, spec.key_attnum[lk] as u64, 0, 0, 8)?;
                    if kd[1] != 0 {
                        continue;
                    }
                    let kv = s1_exec_6(22, [u64::from(spec.key_typid[lk]), kd[0], 0, 0, 0, 0], 6, 6)?[0] as i64;
                    while cur < slots.len() {
                        let ck = unsafe { (*(*view.memo).add(slots[cur] as usize)).key.ival[lk] };
                        if ck >= kv { break; }
                        let (mut ivc, mut svc) = ([0i64; SIFT_STAR_MAX_KEYS], zero_svals());
                        let h = unsafe {
                            sift_rs_lazy_extract_slot_keys(&view, slots[cur], ivc.as_mut_ptr(), svc.as_mut_ptr());
                            (*(*view.memo).add(slots[cur] as usize)).hash
                        };
                        let rid = unsafe { finish_winner(&view, lz, pay_att, d, h, &ivc, &svc, if cur_has_winner { best_slot } else { 0 })? };
                        unsafe { (*(*view.memo).add(slots[cur] as usize)).row = rid };
                        cur += 1;
                        cur_has_winner = false;
                        if best_slot != 0 {
                            let _ = s1_exec_q(2, best_slot, 0, 0, 0, 6)?;
                        }
                    }
                    if cur >= slots.len() { break; }
                    let ck = unsafe { (*(*view.memo).add(slots[cur] as usize)).key.ival[lk] };
                    if ck > kv { continue; }
                    if qual != 0 {
                        let _ = s1_exec_q(3, econtext, 0, 0, 0, 1)?;
                        if s1_exec_q(3, qual, econtext, 0, 0, 7)?[0] == 0 { continue; }
                    }
                    if spec.ntb == 0 {
                        let (mut ivc, mut svc) = ([0i64; SIFT_STAR_MAX_KEYS], zero_svals());
                        let h = unsafe {
                            sift_rs_lazy_extract_slot_keys(&view, slots[cur], ivc.as_mut_ptr(), svc.as_mut_ptr());
                            (*(*view.memo).add(slots[cur] as usize)).hash
                        };
                        let rid = unsafe { finish_winner(&view, lz, pay_att, d, h, &ivc, &svc, lz_slot)? };
                        unsafe { (*(*view.memo).add(slots[cur] as usize)).row = rid };
                        cur += 1;
                    } else if !cur_has_winner || slot_better(lz, spec, lz_slot, best_slot)? {
                        let _ = s1_exec_q(2, best_slot, lz_slot, 0, 0, 11)?;
                        let _ = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 6, 5)?;
                        cur_has_winner = true;
                    }
                }
                while cur < slots.len() {
                    let (mut ivc, mut svc) = ([0i64; SIFT_STAR_MAX_KEYS], zero_svals());
                    let h = unsafe {
                        sift_rs_lazy_extract_slot_keys(&view, slots[cur], ivc.as_mut_ptr(), svc.as_mut_ptr());
                        (*(*view.memo).add(slots[cur] as usize)).hash
                    };
                    let rid = unsafe { finish_winner(&view, lz, pay_att, d, h, &ivc, &svc, if cur_has_winner { best_slot } else { 0 })? };
                    unsafe { (*(*view.memo).add(slots[cur] as usize)).row = rid };
                    cur += 1;
                    cur_has_winner = false;
                }
                let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
                u = end_excl;
            } else {
                let slot = uncached[u as usize];
                let (mut ivals, mut svals) = ([0i64; SIFT_STAR_MAX_KEYS], zero_svals());
                let hash = unsafe {
                    sift_rs_lazy_extract_slot_keys(&view, slot, ivals.as_mut_ptr(), svals.as_mut_ptr());
                    (*(*view.memo).add(slot as usize)).hash
                };
                for k in 0..(spec.nkeys as usize) {
                    let pos = (idx_col[k] - 1) as usize;
                    let mut io = crate::r3_apv_ffi::s1_host::S1Io {
                        a: [skeys.as_mut_ptr() as usize as u64 + (pos * SKEY_BYTES) as u64, idx_col[k] as u64, BT_EQ_STRAT | (u64::from(eq_proc[k]) << 16), u64::from(spec.key_typid[k]), ivals[k] as u64, (&raw const svals[k]) as usize as u64],
                        i: [6, 1, i64::from(spec.key_coll[k]), 0],
                        f: [0.0; 4],
                        out: [0; 4],
                    };
                    let _ = crate::r3_apv_ffi::s1_host::s1_exec(22, &mut io)?;
                }
                let _ = s1_exec_6(22, [lz, skeys.as_ptr() as usize as u64, (spec.nconst + spec.nkeys) as u64, 0, 0, 0], 5, 0)?;
                let mut winner = 0u64;
                while s1_exec_6(22, [lz, 0, spec.dir as u32 as u64, 0, 0, 0], 6, 0)?[0] != 0 {
                    if qual != 0 {
                        let _ = s1_exec_q(3, econtext, 0, 0, 0, 1)?;
                        if s1_exec_q(3, qual, econtext, 0, 0, 7)?[0] == 0 { continue; }
                    }
                    if spec.ntb == 0 {
                        winner = lz_slot;
                        break;
                    }
                    if winner == 0 || slot_better(lz, spec, lz_slot, best_slot)? {
                        let _ = s1_exec_q(2, best_slot, lz_slot, 0, 0, 11)?;
                        let _ = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 6, 5)?;
                        winner = best_slot;
                    }
                }
                let rid = unsafe { finish_winner(&view, lz, pay_att, d, hash, &ivals, &svals, winner)? };
                let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
                unsafe { (*(*view.memo).add(slot as usize)).row = rid };
                u += 1;
            }
        }
        hits += unsafe {
            sift_rs_lazy_probe_scatter(&view, pending_row.as_ptr(), pending_slot.as_ptr(), npending, match_out)
        };
        base += VEC_LEN as u32;
    }
    Ok(hits)
}

pub(crate) fn star_try_scope_probe(r_u64: u64, d: i32, budget: u64) -> Result<bool, SiftError> {
    // SAFETY: `r_u64` is a valid `CSiftAggStarRun` and `r.x` is valid `CSiftAggExt`.
    let r = unsafe { &mut *(r_u64 as usize as *mut CSiftAggStarRun) };
    let x = unsafe { &*r.x };
    let xd = &x.dim[d as usize];
    if xd.scope_summary_oid == 0
        || xd.scope_keys.is_null()
        || xd.nkeys != 1
        || xd.npay != 0
        || !x.on[d as usize].is_null()
        || r.fact_src.is_null()
    {
        return Ok(false);
    }
    let mut src: i32 = -1;
    for s in 0..(x.ndims as usize) {
        let xs = &x.dim[s];
        if s == (d as usize)
            || !r.have[s]
            || !r.found[s].is_null()
            || !star_shape_emptied_by_dim(xs.mode)
            || xs.nkeys != 1
            || xs.fsrc[0] != xd.fsrc[0]
            || xs.fatt[0] != xd.fatt[0]
            || r.dim[s].exact.is_null()
            || r.dim[s].nexact == 0
            || r.dim[s].shape.kcls[0] != SSC_INT
        {
            continue;
        }
        if src < 0 || r.dim[s].nexact < r.dim[src as usize].nexact {
            src = s as i32;
        }
    }
    if src < 0 {
        return Ok(false);
    }
    let kexpr = pg_op(5, xd.scope_keys as usize as u64, 0, 0)?;
    if kexpr == 0 || pg_op(9, kexpr, 0, 0)? != TAG_CONST || (pg_op(11, kexpr, 0, 0)? >> 32) != 0 {
        return Ok(false);
    }
    let nm = r.dim[src as usize].nexact as usize;
    // SAFETY: `exact` covers `nm`.
    let members = unsafe { opt_slice(r.dim[src as usize].exact, nm) }.to_vec();
    let mut keep = vec![false; nm];
    let ok = s1_exec_6(
        23,
        [
            r.fact_src as usize as u64,
            u64::from(xd.scope_summary_oid),
            kexpr,
            members.as_ptr() as usize as u64,
            nm as u64,
            keep.as_mut_ptr() as usize as u64,
        ],
        0,
        i64::from(xd.scope_ord),
    )?[0] != 0;
    if !ok {
        return Ok(false);
    }
    let mut sh: CSiftStarShape = unsafe { core::mem::zeroed() };
    let _ = s1_exec_6(23, [r.x as usize as u64, d as u64, budget, (&raw mut sh) as usize as u64, 0, 0], 3, 0)?;
    // SAFETY: `r.dim[d]` and `sh` valid.
    unsafe { sift_star_dim_init(&mut r.dim[d as usize], &sh) };
    let mut kept = 0u32;
    for i in 0..nm {
        if keep[i] {
            let mut row: CSiftStarRow = unsafe { core::mem::zeroed() };
            row.key_i[0] = members[i];
            let _ = s1_exec_6(23, [(&raw mut r.dim[d as usize]) as usize as u64, (&raw const row) as usize as u64, 0, 0, 0, 0], 3, 4)?;
            kept += 1;
        }
    }
    let _ = s1_exec_6(23, [(&raw mut r.dim[d as usize]) as usize as u64, 0, 0, 0, 0, 0], 3, 2)?;
    r.dim[d as usize].nnull = 0;
    r.pass[d as usize].any_row = kept > 0;
    r.have[d as usize] = true;
    r.pass[d as usize].dirty = false;
    Ok(true)
}

pub(crate) fn first_row_open(x_u64: u64, f_u64: u64) -> Result<u64, SiftError> {
    // SAFETY: `x_u64` is a valid `CSiftAggExt`.
    let x = unsafe { &*(x_u64 as usize as *const CSiftAggExt) };
    if x.empty_reads == SAGG_EMPTY_ALL {
        return Ok(SSO_SCAN);
    }
    if x.empty_reads == SAGG_EMPTY_FIRST {
        let init = s1_exec_6(23, [f_u64, x.first_quals as usize as u64, 0, 0, 0, 0], 1, 0)?;
        let (ec, slot, row, scan) = (init[0], init[1], init[2], init[3]);
        let _ = s1_exec_q(3, ec, row, 1, 0, 11)?;
        // `SiftAggFirstRow` is `{ PlanState *ps; Relation heap; ExprState *qual; }` -> `qual` at index 2.
        // SAFETY: `f_u64` is `SiftAggFirstRow*`.
        let fq = unsafe { *(f_u64 as usize as *const u64).add(2) };
        while s1_exec_6(23, [scan, slot, 0, 0, 0, 0], 1, 1)?[0] != 0 {
            let _ = s1_exec_q(1, 0, 0, 0, 0, 5)?;
            let _ = s1_exec_q(3, ec, 0, 0, 0, 1)?;
            let _ = s1_exec_q(2, row, slot, 0, 0, 11)?;
            if s1_exec_q(3, fq, ec, 0, 0, 7)?[0] != 0 {
                break;
            }
        }
        let _ = s1_exec_6(23, [f_u64, scan, 0, 0, 0, 0], 1, 2)?;
        let _ = s1_exec_q(2, row, 0, 0, 0, 5)?;
        let _ = s1_exec_q(2, slot, 0, 0, 0, 5)?;
        let _ = s1_exec_q(3, ec, 0, 0, 0, 3)?;
    }
    Ok(SSO_EMPTY)
}

fn star_map_impl(r_u64: u64, src: u64) -> Result<(), SiftError> {
    // SAFETY: `r_u64` is a valid `CSiftAggStarRun`.
    let r = unsafe { &mut *(r_u64 as usize as *mut CSiftAggStarRun) };
    let ndims = unsafe { (*r.x).ndims } as usize;
    let off_ptr = src as usize as *const u64;
    for d in 0..ndims {
        let (off, tag) = unsafe { (*off_ptr.add(2 * d), *off_ptr.add(2 * d + 1)) };
        if tag == 2 {
            if !(r.have[d] && !r.dim[d].lazy.is_null()) {
                star_free_dim(r, d)?;
                if r.ps[d].is_null() && !r.css.is_null() {
                    r.ps[d] = s1_exec_6(23, [r_u64, d as u64, 0, 0, 0, 0], 2, 0)?[0] as usize as *mut c_void;
                }
                let budget = star_dim_budget_impl(r_u64, d)?;
                if !star_lazy_try(r.ps[d] as usize as u64, r.x as usize as u64, d as i32, budget, 0.0, r.fact_src as usize as u64, r.cx as usize as u64, (&raw mut r.dim[d]) as usize as u64)? {
                    return Err(SiftError::InvalidParam { msg: "parallel lazy lookup initialization failed".into() });
                }
            }
            r.found[d] = ptr::null_mut();
            r.have[d] = true;
            r.shared[d] = false;
        } else {
            star_free_dim(r, d)?;
            r.found[d] = if tag == 1 {
                s1_exec_6(23, [src + off, r.cx as usize as u64, 0, 0, 0, 0], 5, 2)?[0] as usize as *mut c_void
            } else {
                ptr::null_mut()
            };
            let is_dim = r.found[d].is_null();
            r.have[d] = is_dim;
            r.shared[d] = is_dim;
            if is_dim {
                // SAFETY: `r.dim[d]` and `src + off` are valid.
                unsafe { sift_star_dim_flat_map(&mut r.dim[d], (src + off) as usize as *const c_char) };
            }
        }
    }
    let mut pushes = [false; SIFT_STAR_MAX_DIMS];
    for d in 0..ndims {
        r.pass[d] = StarPassDim { part: 0, nparts: 1, chunk: 0, chunk_more: false, keyed: false, in_keys: false, dirty: false, any_row: false };
        pushes[d] = star_filters_fact_impl(r_u64, d)?;
    }
    r.passes = 1;
    star_set_pair_empty(r, &pushes)
}

// ---- Direct `#[unsafe(no_mangle)] extern "C"` exports for `star_host` ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_lazy_probe(d: *mut CSiftStarDim, p: *const CSiftStarProbe, match_out: *mut u32) -> u32 {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe { s1_pg_call(0u32, || lazy_probe(d, p, match_out)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_host_run_view(r: *const CSiftAggStarRun, out: *mut S1StarRunParView) {
    // SAFETY: `r` and `out` are valid pointers.
    unsafe {
        (*out).ndims = (*(*r).x).ndims;
        (*out).dim = (*r).dim.as_ptr().cast_mut();
        (*out).found = (*r).found.as_ptr().cast_mut();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_map(r: *mut c_void, src: *const c_char) {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe { s1_pg_call((), || star_map_impl(r as usize as u64, src as usize as u64)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_try_scope_probe(r: *mut c_void, d: c_int, budget: u64) -> bool {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe { s1_pg_call(false, || star_try_scope_probe(r as usize as u64, d, budget)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_first_row_open(x: *const c_void, f: *mut c_void) -> u32 {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe { s1_pg_call(0u32, || Ok(first_row_open(x as usize as u64, f as usize as u64)? as u32)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_passes(r: *const CSiftAggStarRun) -> u32 {
    // SAFETY: valid `r`.
    unsafe { (*r).passes }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_shared(r: *const CSiftAggStarRun) -> u32 {
    // SAFETY: valid `r`.
    unsafe { (*r).nshared }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_key_filters(r: *const CSiftAggStarRun) -> u32 {
    // SAFETY: valid `r`.
    unsafe { (*r).key_filters }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_leaf_reads(r: *const CSiftAggStarRun) -> u64 {
    // SAFETY: valid `r` and `r.x`.
    let (r, ndims) = unsafe { (&*r, (*(*r).x).ndims as usize) };
    let mut total = 0u64;
    for d in 0..ndims {
        total += dim_leaves_reads(r.leaves[d] as usize as u64);
    }
    total
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_cache(r: *const CSiftAggStarRun, hits: *mut u32, built: *mut u32) -> bool {
    // SAFETY: valid `r`, `hits`, `built`.
    unsafe {
        *hits = (*r).hits;
        *built = (*r).built;
        (*r).hits + (*r).built > 0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_add_key_filters(r: *mut CSiftAggStarRun, columns: u32) {
    // SAFETY: valid `r`.
    unsafe { (*r).key_filters += columns };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_set_key_filters(r: *mut CSiftAggStarRun, columns: u32) {
    // SAFETY: valid `r`.
    unsafe { (*r).key_filters = columns };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_set_budget(r: *mut CSiftAggStarRun, b: *mut c_void) {
    // SAFETY: valid `r`.
    unsafe { (*r).exec_budget = b };
}
