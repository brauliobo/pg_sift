//! Live C-ABI exports for `src/agg/group/compact.h`, replacing `src/agg/group/compact.c` (708 LOC).
//!
//! Covers compact table planning, lifecycle, key extraction, batched upsert, slot iteration,
//! accumulator decoding, and upsert back into `SiftSaltedHT`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::pg::NUMERICOID;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_ht::hash::{hash_bytes, hash1};
use sift_vec::VEC_LEN;

use crate::agg::exec::abi::vec::{
    CSiftBatchSel, CSiftStrView, CSiftVec, SVEC_DICT32, SVEC_I32, SVEC_I64,
};
use crate::agg::exec::abi::vec::{CSiftGranuleDict, PG_MAX_ALLOC_SIZE};
use crate::agg::exec::group::cmp::{
    CSiftCompact, cmp_grow_peak, cmp_init, cmp_intern_h, cmp_layout, cmp_reserve,
};
use crate::agg::exec::group::str_keys::sstr_batch;
use crate::c_host::{sift_host_free, sift_host_limit_get};

use crate::agg::exec::abi::agg::{CAggSet, CSiftAggCall, CSiftAggGroup, CSiftAggSpec};
use crate::agg::exec::group::fast::{CSiftInlineKey16, sift_pack_batch};
use crate::agg::exec::{
    abi::agg::CSiftKeyDict,
    common::{
        agg_class_of_oid, agg_col_class, alloc_pg_bytes, int_width_of_oid, set_err, vec_int_at,
        vec_is_valid,
    },
    consts::{
        INT2OID, INT4OID, INT8OID, SAGG_AVG, SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64,
        SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN,
        SAGG_SUM,
    },
};

const CMP_FIRST_CAP: u64 = 1024;
const CMP_ROWS_MAX: u64 = 1u64 << 31;
const CMP_MAX_KW: usize = 8;
use crate::agg::exec::consts::CMP_MAX_WORDS;
use crate::agg::exec::consts::CMP_NO_ID;

#[inline]
unsafe fn spill_arena_limit() -> u64 {
    // SAFETY: reads `max_wide_alloc_bytes` limit without allocating.
    let lim =
        unsafe { sift_host_limit_get(c"max_wide_alloc_bytes".as_ptr(), PG_MAX_ALLOC_SIZE as i64) };
    (lim.max(0) as u64) / 2
}

#[inline]
pub(crate) const fn state_words(call: &CSiftAggCall) -> i32 {
    if call.fclause != 0 || call.nxcols != 0 {
        return -1;
    }
    let kind = call.kind;
    let t = call.arg.typid;
    let cls = agg_col_class(t, call.arg.scale);
    match kind {
        SAGG_COUNT_STAR => 0,
        SAGG_COUNT_DISTINCT => {
            if (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL) && t != NUMERICOID {
                0
            } else {
                -1
            }
        }
        SAGG_COUNT => {
            if matches!(
                t,
                crate::agg::exec::consts::BOOLOID | INT2OID | INT4OID | INT8OID
            ) {
                1
            } else {
                -1
            }
        }
        SAGG_SUM | SAGG_AVG => {
            if t == INT2OID || t == INT4OID {
                2
            } else if t == INT8OID {
                3
            } else if cls == SAGG_C_F64 {
                4
            } else {
                -1
            }
        }
        SAGG_MIN | SAGG_MAX if int_width_of_oid(t) != 0 || cls == SAGG_C_F64 => 2,
        _ => -1,
    }
}

#[inline]
pub(crate) unsafe fn cmp_count(c: &CSiftCompact, s: *const u64) -> u64 {
    // SAFETY: `s` has at least `c.cw + 1` readable words.
    (unsafe { *s.add(c.cw as usize) }) >> (c.cshift as u32)
}

#[inline]
unsafe fn cmp_count_up(c: &CSiftCompact, s: *mut u64) {
    // SAFETY: `s` has at least `c.cw + 1` writable words.
    unsafe {
        let p = s.add(c.cw as usize);
        *p = (*p).wrapping_add(c.cinc);
    }
}

#[inline]
unsafe fn cmp_key_hash(c: &CSiftCompact, k: *const u64) -> u64 {
    if c.kw == 1 {
        // SAFETY: `k` has 1 word.
        return hash1(unsafe { *k });
    }
    if c.kw == 2 && c.strk < 0 {
        // SAFETY: `k` has 2 words.
        let k0 = unsafe { *k };
        // SAFETY: `k[1]` is readable.
        let raw1 = unsafe { *k.add(1) };
        let k1 = if c.cnt_hi {
            u64::from(raw1 as u32)
        } else {
            raw1
        };
        return hash1(k0 ^ hash1(k1));
    }
    let kw = c.kw as usize;
    // SAFETY: `k` has `kw` words.
    let mut h = hash1(unsafe { *k.add(kw - 1) });
    for i in (0..(kw - 1)).rev() {
        // SAFETY: `k[i]` is readable.
        h = hash1(unsafe { *k.add(i) } ^ h);
    }
    h
}

#[inline]
unsafe fn cmp_find(c: &mut CSiftCompact, h: u64, key: *const u64) -> *mut u64 {
    let kw = c.kw as usize;
    let sw = c.sw as usize;
    let mut i = h & c.mask;
    loop {
        // SAFETY: `i < c.cap`.
        let s = unsafe { c.tab.add((i as usize) * sw) };
        // SAFETY: reads slot count and key words.
        unsafe {
            if cmp_count(c, s) == 0 {
                ptr::copy_nonoverlapping(key, s, kw);
                c.count += 1;
                return s;
            }
            let mut w = 0usize;
            while w + 1 < kw && *s.add(w) == *key.add(w) {
                w += 1;
            }
            if w + 1 == kw && ((*s.add(w) ^ *key.add(w)) & c.last_mask) == 0 {
                return s;
            }
        }
        i = (i + 1) & c.mask;
    }
}

#[inline]
unsafe fn key_plan(spec: &CSiftAggSpec, set: &CAggSet, c: &mut CSiftCompact) -> bool {
    c.strk = -1;
    if set.packed {
        c.pack = set.pack;
        c.kw = 2;
        return true;
    }
    let nk = set.nk as usize;
    if !set.wide {
        c.kw = 1;
        // SAFETY: `spec.key` covers `set.kidx[0]`.
        let t = unsafe { (*spec.key.add(set.kidx[0] as usize)).typid };
        return int_width_of_oid(t) != 0;
    }
    if nk == 1 {
        c.kw = 1;
        c.strk = 0;
        return true;
    }
    if nk > CMP_MAX_KW {
        return false;
    }
    for i in 0..nk {
        // SAFETY: `spec.key` covers `set.kidx[i]`.
        let t = unsafe { (*spec.key.add(set.kidx[i] as usize)).typid };
        if agg_class_of_oid(t) == SAGG_C_TEXT && c.strk < 0 {
            c.strk = i as i32;
        } else if int_width_of_oid(t) == 0 && t != NUMERICOID {
            return false;
        }
    }
    c.kw = nk as i32;
    c.strk >= 0
}

unsafe fn compact_plan(g: &CSiftAggGroup, set: &CAggSet, c: &mut CSiftCompact) -> bool {
    // SAFETY: `g.spec` is valid.
    let spec = unsafe { &*g.spec };
    if spec.nsets != 0
        || g.nfilters != 0
        || g.ndist > 0
        || set.nk == 0
        || set.ht.lock_at != 0
        || !g.gkeys.is_null()
    {
        return false;
    }
    let naggs = spec.naggs as usize;
    for j in 0..naggs {
        // SAFETY: `spec.agg` covers `naggs` entries.
        let a = unsafe { &*spec.agg.add(j) };
        let words = state_words(a);
        if words < 0 {
            return false;
        }
        c.nsum += words;
        c.sum32 |= words == 2 && (a.kind == SAGG_SUM || a.kind == SAGG_AVG);
    }
    // SAFETY: checks key layout and `cmp_layout`.
    if !unsafe { key_plan(spec, set, c) } || !unsafe { cmp_layout(c, false, CMP_MAX_WORDS as i32) }
    {
        return false;
    }
    let groups_est = u64::from(spec.groups_est);
    let avail = g.budget.saturating_sub(g.dist_budget);
    let slot_bytes = (c.sw as u64) * 8;
    CMP_FIRST_CAP * slot_bytes <= avail && groups_est * slot_bytes * 12 / 5 <= avail
}

/// Checks compact table eligibility (`group_compact_eligible`).
///
/// # Safety
/// `g_raw` and `set_raw` must be valid pointers.
pub unsafe extern "C" fn group_compact_eligible(
    g_raw: *const c_void,
    set_raw: *const c_void,
) -> bool {
    // SAFETY: zero-initialized `CSiftCompact` is valid.
    let mut c: CSiftCompact = unsafe { core::mem::zeroed() };
    // SAFETY: `g_raw` and `set_raw` point to valid structs.
    unsafe {
        compact_plan(
            &*g_raw.cast::<CSiftAggGroup>(),
            &*set_raw.cast::<CAggSet>(),
            &mut c,
        )
    }
}

unsafe fn cap_for(g: &CSiftAggGroup, sw: i32) -> u64 {
    let slot_bytes = (sw as u64) * 8;
    // SAFETY: `g.spec` is valid.
    let est = u64::from(unsafe { (*g.spec).groups_est });
    let room = g.budget / 4 / slot_bytes;
    if est > 0 && est <= 128 {
        return 256;
    }
    if est > 0 && est <= 256 {
        return 512;
    }
    let mut cap = CMP_FIRST_CAP;
    while est >= 4 * (VEC_LEN as u64) && cap * 5 < est.min(room) * 8 {
        cap *= 2;
    }
    cap
}

unsafe fn compact_new(
    g: &CSiftAggGroup,
    set: &CAggSet,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftCompact, SiftStatus> {
    if g.spilled || set.ht.count != 0 || !set.tlht.is_null() || !set.spill.is_null() {
        return Ok(ptr::null_mut());
    }
    let cx = g.cx;
    // SAFETY: `g.spec` is valid.
    let spec = unsafe { &*g.spec };
    // SAFETY: allocates zeroed `CSiftCompact` in `cx`.
    let c_ptr = unsafe { alloc_pg_bytes(cx, size_of::<CSiftCompact>(), 8, true, err) }
        .cast::<CSiftCompact>();
    if c_ptr.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    // SAFETY: `c_ptr` is valid.
    let c = unsafe { &mut *c_ptr };
    c.cx = cx;
    // SAFETY: plans compact layout.
    if !unsafe { compact_plan(g, set, c) } {
        // SAFETY: frees `c_ptr`.
        unsafe { sift_host_free(c_ptr.cast()) };
        return Ok(ptr::null_mut());
    }
    let naggs = spec.naggs as usize;
    // SAFETY: allocates `c.word`.
    let word = unsafe { alloc_pg_bytes(cx, naggs.max(1), 8, false, err) }.cast::<i8>();
    if word.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    c.word = word;
    let mut w = c.sum0;
    for j in 0..naggs {
        // SAFETY: `spec.agg` covers `naggs` entries.
        let words = state_words(unsafe { &*spec.agg.add(j) });
        // SAFETY: writes `c.word[j]`.
        unsafe { *c.word.add(j) = if words > 0 { w as i8 } else { -1 } };
        w += words;
    }
    if c.strk >= 0 && c.kw >= 2 {
        // SAFETY: allocates `c.rowk`.
        let rowk: *mut u64 =
            unsafe { alloc_pg_bytes(cx, VEC_LEN * (c.kw as usize) * 8, 8, false, err) }.cast();
        if rowk.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        c.rowk = rowk;
    }
    // SAFETY: initializes compact hash table slots.
    let cap = unsafe { cap_for(g, c.sw) };
    // SAFETY: `c` is a valid `CSiftCompact`.
    if !unsafe { cmp_init(c, cap) } {
        set_err(
            err,
            SiftStatus::ErrOom,
            "out of memory initializing compact group table",
        );
        return Err(SiftStatus::ErrOom);
    }
    Ok(c_ptr)
}

unsafe fn codes_of_part(
    c: &mut CSiftCompact,
    g: &CSiftAggGroup,
    kd: &CSiftKeyDict,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if kd.gen_id != 0 && kd.gen_id == c.map_gen && kd.d.n == c.map_n {
        return SiftStatus::Ok;
    }
    if kd.d.n > c.code_cap {
        let cx = g.cx;
        c.code_cap = kd.d.n.max(1024).max(c.code_cap.saturating_mul(2));
        // SAFETY: frees old maps.
        unsafe {
            if !c.code_id.is_null() {
                sift_host_free(c.code_id.cast());
            }
            if !c.code_ent.is_null() {
                sift_host_free(c.code_ent.cast());
            }
        }
        if c.strm {
            c.code_id = ptr::null_mut();
            // SAFETY: allocates `code_ent`.
            let p = unsafe { alloc_pg_bytes(cx, (c.code_cap as usize) * 8, 8, false, err) };
            if p.is_null() {
                return SiftStatus::ErrOom;
            }
            c.code_ent = p.cast();
        } else {
            c.code_ent = ptr::null_mut();
            // SAFETY: allocates `code_id`.
            let p = unsafe { alloc_pg_bytes(cx, (c.code_cap as usize) * 4, 8, false, err) };
            if p.is_null() {
                return SiftStatus::ErrOom;
            }
            c.code_id = p.cast();
        }
    }
    if c.strm {
        // SAFETY: zeroes `code_ent[0..kd.d.n]`.
        unsafe { ptr::write_bytes(c.code_ent, 0, kd.d.n as usize) };
    } else {
        // SAFETY: fills `code_id[0..kd.d.n]` with `0xFF`.
        unsafe { ptr::write_bytes(c.code_id.cast::<u8>(), 0xff, (kd.d.n as usize) * 4) };
    }
    c.map_gen = kd.gen_id;
    c.map_n = kd.d.n;
    c.map_filled = 0;
    SiftStatus::Ok
}

unsafe fn text_id(c: &mut CSiftCompact, kv: &CSiftVec, r: usize) -> u32 {
    if kv.r#type == SVEC_DICT32 {
        // SAFETY: `kv.dict` and `kv.data` are valid.
        let d = unsafe { &*kv.dict.cast::<CSiftGranuleDict>() };
        // SAFETY: reads `codes[r]`.
        let code = unsafe { *kv.data.cast::<u32>().add(r) } as usize;
        // SAFETY: reads `c.code_id[code]`.
        let cur = unsafe { *c.code_id.add(code) };
        if cur == CMP_NO_ID {
            // SAFETY: reads dict string slice and interns it.
            let id = unsafe {
                let off0 = *d.off.add(code) as usize;
                let off1 = *d.off.add(code + 1) as usize;
                let len = (off1 - off0) as u32;
                let p = d.bytes.add(off0);
                let h = hash_bytes(slice::from_raw_parts(p.cast::<u8>(), len as usize));
                cmp_intern_h(c, h, p, len)
            };
            // SAFETY: writes `c.code_id[code]`.
            unsafe { *c.code_id.add(code) = id };
            c.map_filled += 1;
            return id;
        }
        return cur;
    }
    // SAFETY: `kv.data` holds `CSiftStrView`.
    let sv = unsafe { &*kv.data.cast::<CSiftStrView>().add(r) };
    // SAFETY: `sv.as_bytes()` is valid.
    let bytes = unsafe { sv.as_bytes() };
    let h = hash_bytes(bytes);
    // SAFETY: interns string bytes into `c`.
    unsafe { cmp_intern_h(c, h, bytes.as_ptr().cast(), sv.len) }
}

unsafe fn compact_str_fits(
    c: &mut CSiftCompact,
    g: &CSiftAggGroup,
    kv: &CSiftVec,
    n: usize,
    budget: u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let d_ptr = if kv.r#type == SVEC_DICT32 {
        kv.dict.cast::<CSiftKeyDict>()
    } else {
        ptr::null()
    };
    if !d_ptr.is_null() {
        // SAFETY: `d_ptr` is a valid `CSiftKeyDict`.
        let kd = unsafe { &*d_ptr };
        // SAFETY: updates per-part dict map.
        let st = unsafe { codes_of_part(c, g, kd, err) };
        if !st.is_ok() {
            return Err(st);
        }
        if c.map_filled == kd.d.n {
            return Ok(true);
        }
        // SAFETY: reads `kd.d.off[kd.d.n]`.
        let total_bytes = unsafe { *kd.d.off.add(kd.d.n as usize) } as usize;
        let rem_n = if c.strm { 0 } else { kd.d.n - c.map_filled };
        // SAFETY: checks grow peak for `c`.
        if (unsafe { cmp_grow_peak(c, total_bytes, rem_n) } as u64) <= budget {
            return Ok(true);
        }
    }
    let mut added = 0usize;
    let mut nstr = 0u32;
    for k in 0..n {
        let r = usize::from(g.sel[k]);
        // SAFETY: `kv` covers row `r`.
        if !unsafe { vec_is_valid(kv, r) } {
            continue;
        }
        if !d_ptr.is_null() {
            // SAFETY: reads dict code and checks if already seen.
            let code = unsafe { *kv.data.cast::<u32>().add(r) } as usize;
            let seen = if c.strm {
                // SAFETY: `c.code_ent` covers `code`.
                (unsafe { *c.code_ent.add(code) } >> 32) != 0
            } else {
                // SAFETY: `c.code_id` covers `code`.
                (unsafe { *c.code_id.add(code) }) != CMP_NO_ID
            };
            if seen {
                continue;
            }
            // SAFETY: `d_ptr` is a valid `CSiftKeyDict`.
            let kd = unsafe { &*d_ptr };
            // SAFETY: reads string length from `d->off`.
            added += unsafe { (*kd.d.off.add(code + 1) - *kd.d.off.add(code)) as usize };
        } else {
            // SAFETY: reads `CSiftStrView::len`.
            added += unsafe { (*kv.data.cast::<CSiftStrView>().add(r)).len } as usize;
        }
        nstr += 1;
    }
    // SAFETY: checks grow peak for `c`.
    let peak = unsafe { cmp_grow_peak(c, added, if c.strm { 0 } else { nstr }) } as u64;
    Ok(peak <= budget)
}

unsafe fn key_rows(
    c: &mut CSiftCompact,
    g: &mut CSiftAggGroup,
    set: &CAggSet,
    keyvec: *const *mut CSiftVec,
    n: u16,
) {
    if c.kw == 1 {
        // SAFETY: reads `keyvec[set.kidx[0]]`.
        let kv = unsafe { &*(*keyvec.add(set.kidx[0] as usize)) };
        for k in 0..usize::from(n) {
            let r = usize::from(g.sel[k]);
            // SAFETY: `kv` covers row `r`.
            let valid = unsafe { vec_is_valid(kv, r) };
            let x = if !valid {
                0i64
            } else if c.strk == 0 {
                // SAFETY: interns text key.
                i64::from(unsafe { text_id(c, kv, r) })
            } else {
                // SAFETY: reads integer value.
                unsafe { vec_int_at(kv, r) }
            };
            g.ikey[k] = CSiftInlineKey16 {
                u64s: [x as u64, u64::from(!valid)],
            };
            g.hash[k] = hash1(x as u64);
        }
        return;
    }
    let nk = set.nk as usize;
    let mut kvs = [ptr::null_mut::<CSiftVec>(); 12];
    for (i, slot) in kvs.iter_mut().enumerate().take(nk) {
        // SAFETY: reads `keyvec[set.kidx[i]]`.
        *slot = unsafe { *keyvec.add(set.kidx[i] as usize) };
    }
    if c.strk < 0 {
        // SAFETY: packs integer keys.
        unsafe {
            sift_pack_batch(
                &c.pack,
                kvs.as_ptr(),
                g.sel.as_ptr(),
                n,
                g.hash.as_mut_ptr(),
                g.ikey.as_mut_ptr(),
            )
        };
        return;
    }
    let kw = c.kw as usize;
    let strk = c.strk as usize;
    for k in 0..usize::from(n) {
        // SAFETY: `c.rowk` covers `VEC_LEN * kw`.
        let w = unsafe { c.rowk.add(k * kw) };
        let r = usize::from(g.sel[k]);
        let mut nulls = 0u64;
        for (i, &kv_ptr) in kvs.iter().enumerate().take(kw) {
            // SAFETY: `kv_ptr` is valid.
            let kv = unsafe { &*kv_ptr };
            // SAFETY: `kv` covers `r`.
            let valid = unsafe { vec_is_valid(kv, r) };
            nulls |= u64::from(!valid) << i;
            let val = if !valid {
                0u64
            } else if i == strk {
                // SAFETY: interns text key.
                u64::from(unsafe { text_id(c, kv, r) })
            } else {
                // SAFETY: reads integer value.
                unsafe { vec_int_at(kv, r) as u64 }
            };
            // SAFETY: writes `w[i]`.
            unsafe { *w.add(i) = val };
        }
        // SAFETY: encodes null mask into `w[strk]` and computes hash.
        unsafe {
            *w.add(strk) |= nulls << 32;
            g.hash[k] = cmp_key_hash(c, w);
        }
    }
}

/// Outcome of `sift_rs_group_compact_batch`:
/// - `0`: ineligible / not handled (no flush needed)
/// - `1`: batch fully handled in compact table
/// - `2`: flush compact table with `spill = false` and return `false`
/// - `3`: flush compact table with `spill = true` and return `false`
/// - `4`: `cslots[0..n_out]` populated; C must run `group_compact_gid_fold`
/// - `5`: `cslots[0..n_out]` populated; C must run scalar `state_fold` loop
///
/// # Safety
/// All pointers must be valid for their respective counts.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_group_compact_batch(
    g_raw: *mut c_void,
    set_raw: *mut c_void,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    cslots_out: *mut *mut u64,
    n_out: *mut u16,
    action_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `g_raw` and `set_raw` point to valid structs.
    let (g, set) = unsafe {
        (
            &mut *g_raw.cast::<CSiftAggGroup>(),
            &mut *set_raw.cast::<CAggSet>(),
        )
    };
    let mut c_ptr = set.cmp;
    if c_ptr.is_null() {
        if set.cmp_off {
            // SAFETY: `action_out` is writable.
            unsafe { *action_out = 0 };
            return SiftStatus::Ok;
        }
        // SAFETY: attempts to create a new compact table.
        match unsafe { compact_new(g, set, err) } {
            Ok(p) => {
                c_ptr = p;
                set.cmp_off = c_ptr.is_null();
                set.cmp = c_ptr;
                if c_ptr.is_null() {
                    // SAFETY: `action_out` is writable.
                    unsafe { *action_out = 0 };
                    return SiftStatus::Ok;
                }
            }
            Err(st) => return st,
        }
    }

    // SAFETY: `c_ptr` is non-null.
    let c = unsafe { &mut *c_ptr };
    // SAFETY: `g->sel` and `bs` are valid; runs `mask_to_sel16` from `sift_aggk`.
    let n = unsafe {
        (crate::agg::exec::common::aggk().mask_to_sel16)(
            g.sel.as_mut_ptr(),
            (*bs).mask.as_ptr(),
            (*bs).n_raw,
        )
    };
    if (c.sum32 || c.cnt_hi) && c.rows + u64::from(n) >= CMP_ROWS_MAX {
        // SAFETY: `action_out` is writable.
        unsafe { *action_out = 2 };
        return SiftStatus::Ok;
    }

    let budget = if g.budget == u64::MAX {
        u64::MAX
    } else {
        g.budget - g.dist_budget
    };
    // SAFETY: `keyvec` covers `set.kidx[0]`.
    let first = unsafe { &*(*keyvec.add(set.kidx[0] as usize)) };
    let groups = if c.strm && first.r#type == SVEC_DICT32 {
        // SAFETY: `first.dict` is a valid `CSiftGranuleDict`.
        u64::from(u32::from(n).min(unsafe { (*first.dict.cast::<CSiftGranuleDict>()).n }))
    } else {
        u64::from(n)
    };

    // SAFETY: checks `cmp_reserve` and `compact_str_fits`.
    let reserve_ok = unsafe { cmp_reserve(c, groups, budget) };
    let str_ok = if !reserve_ok {
        false
    } else if c.strk >= 0 {
        // SAFETY: reads `keyvec[set.kidx[c.strk]]`.
        let skv = unsafe { &*(*keyvec.add(set.kidx[c.strk as usize] as usize)) };
        // SAFETY: reads `spill_arena_limit`.
        let lim = unsafe { spill_arena_limit() };
        let str_budget = budget.min(lim);
        // SAFETY: checks string fit in compact arena.
        match unsafe { compact_str_fits(c, g, skv, usize::from(n), str_budget, err) } {
            Ok(ok) => ok,
            Err(st) => return st,
        }
    } else {
        true
    };
    if !str_ok {
        // SAFETY: `action_out` is writable.
        unsafe { *action_out = 3 };
        return SiftStatus::Ok;
    }

    if c.strm {
        // SAFETY: runs `sstr_batch` in Rust `flip5_agg_exec::group_str`.
        unsafe { sstr_batch(c, g_raw, first, n) };
        c.rows += u64::from(n);
        // SAFETY: `action_out` is writable.
        unsafe { *action_out = 1 };
        return SiftStatus::Ok;
    }

    if c.kw == 1
        && c.strk < 0
        && first.all_valid
        && (first.r#type == SVEC_I32 || first.r#type == SVEC_I64)
    {
        let is_i32 = first.r#type == SVEC_I32;
        let data_i32 = first.data.cast::<i32>();
        let data_u64 = first.data.cast::<u64>();
        let tab = c.tab;
        let sw = c.sw as usize;
        let mask = c.mask;
        let cw = c.cw as usize;
        let cshift = c.cshift as u32;
        let cinc = c.cinc;
        let last_mask = c.last_mask;
        for k in 0..usize::from(n) {
            let r = usize::from(g.sel[k]);
            // SAFETY: `first.data` covers row `r` with `i32` or `i64`.
            let x = unsafe {
                if is_i32 {
                    i64::from(*data_i32.add(r)) as u64
                } else {
                    *data_u64.add(r)
                }
            };
            let mut i = hash1(x) & mask;
            loop {
                // SAFETY: `i <= mask < c.cap`, `s` has `sw > cw` words, and `cslots_out` covers `k`.
                unsafe {
                    let s = tab.add((i as usize) * sw);
                    let cnt_p = s.add(cw);
                    let cnt_w = *cnt_p;
                    if (cnt_w >> cshift) == 0 {
                        *s = x;
                        *cnt_p = cnt_w.wrapping_add(cinc);
                        *cslots_out.add(k) = s;
                        c.count += 1;
                        break;
                    }
                    if ((*s ^ x) & last_mask) == 0 {
                        *cnt_p = cnt_w.wrapping_add(cinc);
                        *cslots_out.add(k) = s;
                        break;
                    }
                }
                i = (i + 1) & mask;
            }
        }
    } else {
        // SAFETY: populates `g->ikey`/`c->rowk` and `g->hash`.
        unsafe { key_rows(c, g, set, keyvec, n) };
        let kw = c.kw as usize;

        // Populate slot pointers and increment row counts.
        for k in 0..usize::from(n) {
            let key_ptr = if !c.rowk.is_null() {
                // SAFETY: `c.rowk` covers `k * kw`.
                unsafe { c.rowk.add(k * kw) }
            } else {
                g.ikey[k].u64s.as_ptr()
            };
            let is_null_1 = c.kw == 1 && g.ikey[k].u64s[1] != 0;
            let slot = if is_null_1 {
                c.null_group.as_mut_ptr()
            } else {
                // SAFETY: `g.hash[k]` and `key_ptr` are valid.
                unsafe { cmp_find(c, g.hash[k], key_ptr) }
            };
            // SAFETY: increments slot count.
            unsafe { cmp_count_up(c, slot) };
            // SAFETY: writes `cslots_out[k]`.
            unsafe { *cslots_out.add(k) = slot };
        }
    }
    c.rows += u64::from(n);
    let use_gid = n >= 16 && c.nsum > 0 && (c.count <= u64::from(n) / 2 || c.count < c.cap / 2);
    // SAFETY: writes output count and dispatch action (`4` = gid_fold, `5` = scalar fold, `1` = done if `nsum == 0`).
    unsafe {
        *n_out = n;
        *action_out = if c.nsum == 0 {
            1
        } else if use_gid {
            4
        } else {
            5
        };
    }
    SiftStatus::Ok
}
