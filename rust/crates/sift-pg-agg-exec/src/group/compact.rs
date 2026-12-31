use crate::abi::agg::{CAggSet, CSiftAggGroup, CSiftKeyDict};
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::abi::svec_typed::SvecSlice;
use crate::abi::vec::{
    CSiftBatchSel, CSiftGranuleDict, CSiftStrView, PG_MAX_ALLOC_SIZE, SVEC_DICT32, SVEC_I32, SVEC_I64,
};
use crate::c::{sift_host_free, sift_host_limit_get};
use crate::common::{agg_class_of_oid, agg_col_class, int_width_of_oid, pg_alloc_bytes, vec_int_at, vec_is_valid};
use crate::consts::{
    INT2OID, INT4OID, INT8OID, SAGG_AVG, SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT,
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};
use crate::group::cmp::{CSiftCompact, cmp_grow_peak, cmp_init, cmp_intern_h, cmp_layout, cmp_reserve};
use crate::group::fast::{CSiftInlineKey16, sift_pack_batch};
use crate::group::str_keys::sstr_batch;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::views::DictView;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::NUMERICOID;
use sift_host::SiftError;
use sift_ht::hash::{hash_bytes, hash1};
use sift_pg_base::guard::opt_slice;
use sift_vec::VEC_LEN;
const CMP_FIRST_CAP: u64 = 1024;
const CMP_ROWS_MAX: u64 = 1u64 << 31;
const CMP_MAX_KW: usize = 8;
use crate::consts::{CMP_MAX_WORDS, CMP_NO_ID};
#[inline]
unsafe fn spill_arena_limit() -> u64 {
    let lim = unsafe { sift_host_limit_get(c"max_wide_alloc_bytes".as_ptr(), PG_MAX_ALLOC_SIZE as i64) };
    (lim.max(0) as u64) / 2
}
#[inline]
pub const fn state_words(call: &CSiftAggCall) -> i32 {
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
            if matches!(t, crate::consts::BOOLOID | INT2OID | INT4OID | INT8OID) {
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
pub unsafe fn cmp_count(c: &CSiftCompact, s: *const u64) -> u64 {
    (unsafe { *s.add(c.cw as usize) }) >> (c.cshift as u32)
}
#[inline]
unsafe fn cmp_count_up(c: &CSiftCompact, s: *mut u64) {
    unsafe {
        let p = s.add(c.cw as usize);
        *p = (*p).wrapping_add(c.cinc);
    }
}
use crate::group::cmp::cmp_key_hash;
#[inline(always)]
pub(crate) unsafe fn cmp_find(c: &mut CSiftCompact, h: u64, key: *const u64) -> *mut u64 {
    let kw = c.kw as usize;
    let key = unsafe { opt_slice(key, kw) };
    let sw = c.sw as usize;
    let mut i = h & c.mask;
    loop {
        let s = unsafe { c.tab.add((i as usize) * sw) };
        unsafe {
            if cmp_count(c, s) == 0 {
                sift_pg_base::guard::copy_opt(key.as_ptr(), s, kw);
                c.count += 1;
                return s;
            }
            let stored = opt_slice(s, kw);
            if stored[..kw - 1] == key[..kw - 1] && ((stored[kw - 1] ^ key[kw - 1]) & c.last_mask) == 0 {
                return s;
            }
        }
        i = (i + 1) & c.mask;
    }
}
#[inline]
fn key_plan(spec: &CSiftAggSpec, set: &CAggSet, c: &mut CSiftCompact) -> bool {
    c.strk = -1;
    if set.packed {
        c.pack = set.pack;
        c.kw = 2;
        return true;
    }
    let nk = set.nk as usize;
    if !set.wide {
        c.kw = 1;
        let t = spec.keys[set.kidx[0] as usize].typid;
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
        let t = spec.keys[set.kidx[i] as usize].typid;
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
    let spec = unsafe { &*g.spec };
    if spec.sets.count() != 0
        || g.nfilters != 0
        || g.ndist() > 0
        || set.nk == 0
        || set.ht.lock_at() != 0
        || !g.gkeys.is_null()
    {
        return false;
    }
    let naggs = spec.calls.len();
    for a in &spec.calls[..naggs] {
        let words = state_words(a);
        if words < 0 {
            return false;
        }
        c.nsum += words;
        c.sum32 |= words == 2 && (a.kind == SAGG_SUM || a.kind == SAGG_AVG);
    }
    if !key_plan(spec, set, c) || !cmp_layout(c, false, CMP_MAX_WORDS as i32) {
        return false;
    }
    let groups_est = u64::from(spec.groups_est);
    let avail = g.budget.saturating_sub(g.dist_budget);
    let slot_bytes = (c.sw as u64) * 8;
    CMP_FIRST_CAP * slot_bytes <= avail && groups_est * slot_bytes * 12 / 5 <= avail
}
pub unsafe fn group_compact_eligible(g_raw: *const CSiftAggGroup, set_raw: *const CAggSet) -> bool {
    let mut c: CSiftCompact = sift_pg_base::zero::FromZeros::new_zeroed();
    unsafe { compact_plan(&*g_raw, &*set_raw, &mut c) }
}
unsafe fn cap_for(g: &CSiftAggGroup, sw: i32) -> u64 {
    let slot_bytes = (sw as u64) * 8;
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
unsafe fn compact_new(g: &CSiftAggGroup, set: &CAggSet) -> Result<*mut CSiftCompact, SiftError> {
    if g.spilled || set.ht.count() != 0 || !set.tlht.is_null() || !set.spill.is_null() {
        return Ok(ptr::null_mut());
    }
    let cx = g.cx;
    // SAFETY: `g.spec` is live and `cx` owns all compact-table allocations.
    unsafe {
        let spec = &*g.spec;
        let c_ptr = pg_alloc_bytes(cx, size_of::<CSiftCompact>(), 8, true)?.cast::<CSiftCompact>();
        let c = &mut *c_ptr;
        c.cx = cx;
        if !compact_plan(g, set, c) {
            sift_host_free(c_ptr);
            return Ok(ptr::null_mut());
        }
        let naggs = spec.calls.len();
        c.word = pg_alloc_bytes(cx, naggs.max(1), 8, false)?.cast::<i8>();
        let mut w = c.sum0;
        for j in 0..naggs {
            let words = state_words(&spec.calls[j]);
            *c.word.add(j) = if words > 0 { w as i8 } else { -1 };
            w += words;
        }
        if c.strk >= 0 && c.kw >= 2 {
            c.rowk = pg_alloc_bytes(cx, VEC_LEN * (c.kw as usize) * 8, 8, false)?.cast();
        }
        let cap = cap_for(g, c.sw);
        if !cmp_init(c, cap) {
            return Err(SiftError::oom("out of memory initializing compact group table", ""));
        }
        Ok(c_ptr)
    }
}
unsafe fn codes_of_part(c: &mut CSiftCompact, g: &CSiftAggGroup, kd: &CSiftKeyDict) -> Result<(), SiftError> {
    if kd.gen_id != 0 && kd.gen_id == c.map_gen && kd.d.n == c.map_n {
        return Ok(());
    }
    if kd.d.n > c.code_cap {
        let cx = g.cx;
        let new_cap = kd.d.n.max(1024).max(c.code_cap.saturating_mul(2));
        unsafe {
            if !c.code_id.is_null() {
                sift_host_free(c.code_id);
                c.code_id = ptr::null_mut();
            }
            if !c.code_ent.is_null() {
                sift_host_free(c.code_ent);
                c.code_ent = ptr::null_mut();
            }
        }
        c.code_cap = 0;
        if c.strm {
            c.code_ent = unsafe { pg_alloc_bytes(cx, (new_cap as usize) * 8, 8, false)? }.cast();
        } else {
            c.code_id = unsafe { pg_alloc_bytes(cx, (new_cap as usize) * 4, 8, false)? }.cast();
        }
        c.code_cap = new_cap;
    }
    if c.strm {
        unsafe {
            sift_pg_base::guard::opt_slice_mut(c.code_ent, kd.d.n as usize).fill(0);
        }
    } else {
        unsafe {
            sift_pg_base::guard::opt_slice_mut(c.code_id.cast::<u8>(), (kd.d.n as usize) * 4).fill(0xff);
        }
    }
    c.map_gen = kd.gen_id;
    c.map_n = kd.d.n;
    c.map_filled = 0;
    Ok(())
}
/// The text key column of a batch.
#[derive(Clone, Copy)]
enum TextKeys<'a> {
    Codes(&'a [u32], DictView<'a>),
    Views(&'a [CSiftStrView]),
}
impl<'a> TextKeys<'a> {
    /// `None` for a vector without text storage, which only a batch of NULL keys may have.
    ///
    /// # Safety
    /// The first `rows` lanes of `kv` are initialized, and its dictionary is valid when it has codes.
    unsafe fn new(kv: &'a CSiftVec, rows: usize) -> Option<Self> {
        match unsafe { SvecSlice::from_raw(kv.ty(), kv.data_mut_ptr(), rows) }? {
            SvecSlice::Dict32(codes) => {
                let dict = unsafe { DictView::new(&*kv.dict_ptr().cast::<CSiftGranuleDict>()) };
                Some(Self::Codes(codes, dict))
            }
            SvecSlice::StrView(views) => Some(Self::Views(views)),
            _ => None,
        }
    }
}
#[inline]
unsafe fn code_id(c: &mut CSiftCompact, dict: DictView<'_>, code: usize) -> u32 {
    let cached = unsafe { *c.code_id.add(code) };
    if cached != CMP_NO_ID {
        return cached;
    }
    let id = unsafe { intern(c, dict.entry(code)) };
    unsafe { *c.code_id.add(code) = id };
    c.map_filled += 1;
    id
}
#[inline]
unsafe fn intern(c: &mut CSiftCompact, bytes: &[u8]) -> u32 {
    unsafe { cmp_intern_h(c, hash_bytes(bytes), bytes.as_ptr().cast(), bytes.len() as u32) }
}
unsafe fn compact_str_fits(
    c: &mut CSiftCompact,
    g: &CSiftAggGroup,
    kv: &CSiftVec,
    keys: Option<TextKeys<'_>>,
    n: usize,
    budget: u64,
) -> Result<bool, SiftError> {
    if keys.is_none() && g.sel[..n].iter().any(|&r| unsafe { vec_is_valid(kv, usize::from(r)) }) {
        return Err(SiftError::invariant("invalid compact text vector"));
    }
    let d_ptr = if kv.ty() == SVEC_DICT32 { kv.dict_ptr().cast::<CSiftKeyDict>() } else { ptr::null() };
    if !d_ptr.is_null() {
        let kd = unsafe { &*d_ptr };
        unsafe { codes_of_part(c, g, kd)? };
        if c.map_filled == kd.d.n {
            return Ok(true);
        }
        let total_bytes = unsafe { *kd.d.off.add(kd.d.n as usize) } as usize;
        let rem_n = if c.strm { 0 } else { kd.d.n - c.map_filled };
        if (unsafe { cmp_grow_peak(c, total_bytes, rem_n) } as u64) <= budget {
            return Ok(true);
        }
    }
    let mut added = 0usize;
    let mut nstr = 0u32;
    for &row in &g.sel[..n] {
        let r = usize::from(row);
        if !unsafe { vec_is_valid(kv, r) } {
            continue;
        }
        match keys {
            Some(TextKeys::Codes(codes, dict)) => {
                let code = codes[r] as usize;
                let seen = if c.strm {
                    (unsafe { *c.code_ent.add(code) } >> 32) != 0
                } else {
                    (unsafe { *c.code_id.add(code) }) != CMP_NO_ID
                };
                if seen {
                    continue;
                }
                added += dict.entry(code).len();
            }
            Some(TextKeys::Views(views)) => added += views[r].len as usize,
            None => continue,
        }
        nstr += 1;
    }
    let peak = unsafe { cmp_grow_peak(c, added, if c.strm { 0 } else { nstr }) } as u64;
    Ok(peak <= budget)
}
unsafe fn key_rows(
    c: &mut CSiftCompact,
    g: &mut CSiftAggGroup,
    set: &CAggSet,
    keyvec: *const *mut CSiftVec,
    n: u16,
    text_id: impl Fn(&mut CSiftCompact, usize) -> u32,
) {
    if c.kw == 1 {
        let kv = unsafe { &*(*keyvec.add(set.kidx[0] as usize)) };
        for k in 0..usize::from(n) {
            let r = usize::from(g.sel[k]);
            let valid = unsafe { vec_is_valid(kv, r) };
            let x = if !valid {
                0i64
            } else if c.strk == 0 {
                i64::from(text_id(c, r))
            } else {
                unsafe { vec_int_at(kv, r) }
            };
            g.ikey[k] = CSiftInlineKey16 { u64s: [x as u64, u64::from(!valid)] };
            g.hash[k] = hash1(x as u64);
        }
        return;
    }
    let nk = set.nk as usize;
    let mut kvs = [ptr::null_mut::<CSiftVec>(); 12];
    for (i, slot) in kvs.iter_mut().enumerate().take(nk) {
        *slot = unsafe { *keyvec.add(set.kidx[i] as usize) };
    }
    if c.strk < 0 {
        unsafe { sift_pack_batch(&c.pack, kvs.as_ptr(), g.sel.as_ptr(), n, g.hash.as_mut_ptr(), g.ikey.as_mut_ptr()) };
        return;
    }
    let kw = c.kw as usize;
    let strk = c.strk as usize;
    for k in 0..usize::from(n) {
        let w = unsafe { c.rowk.add(k * kw) };
        let r = usize::from(g.sel[k]);
        let mut nulls = 0u64;
        for (i, &kv_ptr) in kvs.iter().enumerate().take(kw) {
            let kv = unsafe { &*kv_ptr };
            let valid = unsafe { vec_is_valid(kv, r) };
            nulls |= u64::from(!valid) << i;
            let val = if !valid {
                0u64
            } else if i == strk {
                u64::from(text_id(c, r))
            } else {
                unsafe { vec_int_at(kv, r) as u64 }
            };
            unsafe { *w.add(i) = val };
        }
        unsafe {
            *w.add(strk) |= nulls << 32;
            g.hash[k] = cmp_key_hash(c, w);
        }
    }
}
pub unsafe fn sift_rs_group_compact_batch(
    g_raw: *mut CSiftAggGroup,
    set_raw: *mut CAggSet,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    cslots_out: *mut *mut u64,
) -> Result<(u16, u8), SiftError> {
    let (g, set) = unsafe { (&mut *g_raw, &mut *set_raw) };
    let mut c_ptr = set.cmp;
    if c_ptr.is_null() {
        if set.cmp_off {
            return Ok((0, 0));
        }
        c_ptr = unsafe { compact_new(g, set)? };
        set.cmp_off = c_ptr.is_null();
        set.cmp = c_ptr;
        if c_ptr.is_null() {
            return Ok((0, 0));
        }
    }
    let c = unsafe { &mut *c_ptr };
    let n = unsafe {
        let bs = &*bs;
        sift_simd::bits::mask_to_sel16(&mut g.sel, &bs.mask, bs.n_raw)
    };
    if (c.sum32 || c.cnt_hi) && c.rows + u64::from(n) >= CMP_ROWS_MAX {
        return Ok((0, 2));
    }
    let budget = if g.budget == u64::MAX { u64::MAX } else { g.budget - g.dist_budget };
    let first = unsafe { &*(*keyvec.add(set.kidx[0] as usize)) };
    let groups = if c.strm && first.ty() == SVEC_DICT32 {
        u64::from(u32::from(n).min(unsafe { (*first.dict_ptr().cast::<CSiftGranuleDict>()).n }))
    } else {
        u64::from(n)
    };
    let reserve_ok = cmp_reserve(c, groups, budget);
    let keys = (c.strk >= 0).then(|| set.kidx[c.strk as usize] as usize);
    let keys = keys.and_then(|at| unsafe { TextKeys::new(&**keyvec.add(at), usize::from((*bs).n_raw)) });
    let str_ok = if !reserve_ok {
        false
    } else if c.strk >= 0 {
        let skv = unsafe { &*(*keyvec.add(set.kidx[c.strk as usize] as usize)) };
        let lim = unsafe { spill_arena_limit() };
        let str_budget = budget.min(lim);
        unsafe { compact_str_fits(c, g, skv, keys, usize::from(n), str_budget)? }
    } else {
        true
    };
    if !str_ok {
        return Ok((0, 3));
    }
    if c.strm {
        let rows = usize::from(n);
        unsafe { sstr_batch(c, first, &g.sel[..rows], &mut g.hash[..rows]) };
        c.rows += u64::from(n);
        return Ok((0, 1));
    }
    if c.kw == 1 && c.strk < 0 && first.all_valid && (first.ty() == SVEC_I32 || first.ty() == SVEC_I64) {
        let is_i32 = first.ty() == SVEC_I32;
        let data_i32 = first.data_mut_ptr().cast::<i32>();
        let data_u64 = first.data_mut_ptr().cast::<u64>();
        let tab = c.tab;
        let sw = c.sw as usize;
        let mask = c.mask;
        let cw = c.cw as usize;
        let cshift = c.cshift as u32;
        let cinc = c.cinc;
        let last_mask = c.last_mask;
        for k in 0..usize::from(n) {
            let r = usize::from(g.sel[k]);
            let x = unsafe { if is_i32 { i64::from(*data_i32.add(r)) as u64 } else { *data_u64.add(r) } };
            let mut i = hash1(x) & mask;
            loop {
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
        match keys {
            Some(TextKeys::Codes(codes, dict)) => unsafe {
                key_rows(c, g, set, keyvec, n, |c, r| code_id(c, dict, codes[r] as usize));
            },
            Some(TextKeys::Views(views)) => unsafe {
                key_rows(c, g, set, keyvec, n, |c, r| intern(c, views[r].as_bytes()));
            },
            None => unsafe { key_rows(c, g, set, keyvec, n, |_, _| CMP_NO_ID) },
        }
        let kw = c.kw as usize;
        for k in 0..usize::from(n) {
            let key_ptr = if !c.rowk.is_null() { unsafe { c.rowk.add(k * kw) } } else { g.ikey[k].u64s.as_ptr() };
            let is_null_1 = c.kw == 1 && g.ikey[k].u64s[1] != 0;
            let slot = if is_null_1 { c.null_group.as_mut_ptr() } else { unsafe { cmp_find(c, g.hash[k], key_ptr) } };
            unsafe { cmp_count_up(c, slot) };
            unsafe { *cslots_out.add(k) = slot };
        }
    }
    c.rows += u64::from(n);
    let use_gid = n >= 16 && c.nsum > 0 && (c.count <= u64::from(n) / 2 || c.count < c.cap / 2);
    let action = if c.nsum == 0 {
        1
    } else if use_gid {
        4
    } else {
        5
    };
    Ok((n, action))
}
