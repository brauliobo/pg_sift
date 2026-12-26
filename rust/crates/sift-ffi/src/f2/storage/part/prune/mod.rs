//! Live C-ABI cutover for `src/col/f2/prune.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::col::{
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_ISNULL, SIFT_COLOP_LE,
    SIFT_COLOP_LT, SIFT_COLOP_NOTNULL,
};
use sift_abi::format::{
    SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST,
    SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_ZONE_NONE,
};
use sift_abi::pg::USECS_PER_DAY;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_wire::tags::SiftSectionTag;

use crate::f2d_storage_ffi::abi::{
    CColPred, CPartHeaderData, CSecDirEntry, INVALID_BLOCK_NUMBER, SIFT_CHINT_NUM64, pg_alloc,
    sift_f2d_part_read_sec_bytes_try, sift_f2d_part_section,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2Rel, CSiftF2Store, CSiftKeyPlan, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_root_ffi::sift_f2_spec_key_sig;
use crate::f2d_storage_ffi::granule_abi::CZone;
use crate::f2d_storage_ffi::{err_from_buf, oom_err};
use crate::ffi_guard;

use crate::f2::storage::abi::consts::SIFT_F2_MAX_RANGES;
use crate::f2::storage::abi::consts::SIFT_KEY_BYTES_MAX;
use crate::f2::storage::abi::consts::SIFT_MANIFEST_TIME_COLS;
const SIFT_HOT_WINDOW_DAYS: i64 = 30;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_EPOCH_NONE;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_KEY_PLAN_RANGES;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_KEY_PLAN_EMPTY;
use crate::f2::storage::abi::consts::SIFT_L0B_HAS_KEYS;
use crate::f2::storage::abi::consts::SIFT_L0B_HAS_TIME0;
use crate::f2::storage::abi::consts::SIFT_L0B_HAS_TIME1;
use crate::f2::storage::abi::consts::SIFT_L0B_NONEMPTY;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_TIME0;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_TIME1;

#[allow(unused_imports)]
use crate::f2::consts::SEC_ZONES;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2KeyRange {
    pub lo: [u8; SIFT_BOUND_BYTES],
    pub hi: [u8; SIFT_BOUND_BYTES],
    pub has_lo: bool,
    pub has_hi: bool,
    pub null_only: bool,
    pub _pad: [u8; 5],
    pub ilo: i64,
    pub ihi: i64,
}

impl Default for CF2KeyRange {
    fn default() -> Self {
        Self {
            lo: [0; SIFT_BOUND_BYTES],
            hi: [0; SIFT_BOUND_BYTES],
            has_lo: false,
            has_hi: false,
            null_only: false,
            _pad: [0; 5],
            ilo: 0,
            ihi: 0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
pub union CKeySetExtra {
    pub overflow: *mut CF2KeyRange,
    pub in_vals: *mut i64,
}

impl core::fmt::Debug for CKeySetExtra {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("CKeySetExtra(..)")
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CF2KeySet {
    pub n: c_int,
    pub _pad0: c_int,
    pub range: [CF2KeyRange; SIFT_F2_MAX_RANGES],
    pub extra: CKeySetExtra,
    pub n_in_vals: u32,
    pub flags: u32,
    pub hull: CF2KeyRange,
    pub bound_plan: *const c_void,
    pub nbound_keys: u8,
    pub bound_flags: [u8; 3],
    pub _pad1: u32,
    pub trusted_gen: u64,
}

impl core::fmt::Debug for CF2KeySet {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CF2KeySet")
            .field("n", &self.n)
            .field("n_in_vals", &self.n_in_vals)
            .field("trusted_gen", &self.trusted_gen)
            .finish()
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2Spans {
    pub items: *mut [u32; 2],
    pub local: [[u32; 2]; SIFT_F2_MAX_RANGES],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF2TimeWin {
    pub ruse: [bool; SIFT_MANIFEST_TIME_COLS],
    pub _pad: [u8; 6],
    pub lo: [i64; SIFT_MANIFEST_TIME_COLS],
    pub hi: [i64; SIFT_MANIFEST_TIME_COLS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCompactCut {
    pub slot: c_int,
    pub _pad0: c_int,
    pub at: i64,
    pub tier: bool,
    pub _pad1: [u8; 3],
    pub epoch_kind: i32,
    pub epoch_mult: i32,
    pub _pad2: c_int,
    pub time_unit: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScanSpan {
    pub lo: i64,
    pub hi: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScanSpans {
    pub n: c_int,
    pub _pad: c_int,
    pub span: [CScanSpan; 32],
}

const _: () = assert!(core::mem::size_of::<CF2KeyRange>() == 104);
const _: () = assert!(core::mem::size_of::<CF2KeySet>() == 1816);
const _: () = assert!(core::mem::size_of::<CF2Spans>() == 136);
const _: () = assert!(core::mem::size_of::<CF2TimeWin>() == 40);
const _: () = assert!(core::mem::size_of::<CCompactCut>() == 40);
const _: () = assert!(core::mem::size_of::<CScanSpans>() == 520);

#[derive(Copy, Clone)]
struct LeadRange {
    lo: i64,
    hi: i64,
    ints_only: bool,
    null_only: bool,
    nan: bool,
}

use crate::r3_f2_gp_ffi::f2d_rust_hooks::{
    sift_f2d_get_current_timestamp, sift_f2d_key_marks_spans, sift_f2d_key_plan_overlaps,
    sift_f2d_key_span_capacity, sift_f2d_manifest_overlaps, sift_f2d_part_key_marks_try,
    sift_f2d_spec_int_keys,
};
use crate::r3_f2_gp_ffi::f2d_rust_hooks_c::{
    sift_f2d_key_bound_image, sift_f2d_key_trusted_gen_try, sift_f2d_mf_leaf_search,
    sift_f2d_pack_prefix, sift_f2d_row_key_prefix_next,
};

#[inline]
fn lead_empty(r: &mut LeadRange) {
    r.lo = i64::MAX;
    r.hi = i64::MIN;
    r.ints_only = true;
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_nan_passes(op: i32) -> bool {
    op == (SIFT_COLOP_GT as i32)
        || op == (SIFT_COLOP_GE as i32)
        || op == (SIFT_COLOP_NOTNULL as i32)
}

unsafe fn lead_narrow(r: &mut LeadRange, p: &CColPred) {
    let v = if p.nvals > 0 && !p.vals.is_null() {
        // SAFETY: `p.vals` holds at least 1 entry.
        unsafe { (*p.vals).i64_val() }
    } else {
        0
    };
    match p.op as u32 {
        SIFT_COLOP_EQ => {
            r.lo = r.lo.max(v);
            r.hi = r.hi.min(v);
        }
        SIFT_COLOP_LT => {
            if v == i64::MIN {
                lead_empty(r);
            } else {
                r.hi = r.hi.min(v - 1);
            }
        }
        SIFT_COLOP_LE => {
            r.hi = r.hi.min(v);
        }
        SIFT_COLOP_GT => {
            if v == i64::MAX {
                lead_empty(r);
            } else {
                r.lo = r.lo.max(v + 1);
            }
        }
        SIFT_COLOP_GE => {
            r.lo = r.lo.max(v);
        }
        SIFT_COLOP_IN => {
            let mut lo = i64::MAX;
            let mut hi = i64::MIN;
            for j in 0..(p.nvals.max(0) as usize) {
                // SAFETY: `j < p.nvals`.
                let cv = unsafe { *p.vals.add(j) };
                if !cv.is_null() {
                    let iv = cv.i64_val();
                    lo = lo.min(iv);
                    hi = hi.max(iv);
                }
            }
            r.lo = r.lo.max(lo);
            r.hi = r.hi.min(hi);
        }
        SIFT_COLOP_ISNULL => {
            r.null_only = true;
            return;
        }
        SIFT_COLOP_NOTNULL => {}
        _ => return,
    }
    r.ints_only = true;
    r.nan &= sift_f2_nan_passes(p.op);
}

fn range_of(r: &LeadRange, flags: u32) -> CF2KeyRange {
    let desc = (flags & SIFT_KEY_DESC) != 0;
    let nulls_first = (flags & SIFT_KEY_NULLS_FIRST) != 0;
    let open_below = if desc {
        r.hi == i64::MAX
    } else {
        r.lo == i64::MIN
    };
    let mut k = CF2KeyRange {
        ilo: r.lo,
        ihi: r.hi,
        null_only: r.null_only,
        ..CF2KeyRange::default()
    };
    if r.null_only {
        // SAFETY: packs null prefix into `k.lo`/`k.hi`.
        k.has_lo = unsafe { sift_f2d_pack_prefix(0, true, false, flags, k.lo.as_mut_ptr()) };
        // SAFETY: packs null successor prefix.
        k.has_hi = unsafe { sift_f2d_pack_prefix(0, true, true, flags, k.hi.as_mut_ptr()) };
    } else if r.ints_only {
        let want_lo = if nulls_first { !r.nan } else { !open_below };
        let want_hi = nulls_first || !r.nan;
        let vlo = if desc { r.hi } else { r.lo };
        let vhi = if desc { r.lo } else { r.hi };
        // SAFETY: packs key prefixes into `k.lo`/`k.hi`.
        k.has_lo =
            want_lo && unsafe { sift_f2d_pack_prefix(vlo, false, false, flags, k.lo.as_mut_ptr()) };
        // SAFETY: packs upper successor prefix.
        k.has_hi =
            want_hi && unsafe { sift_f2d_pack_prefix(vhi, false, true, flags, k.hi.as_mut_ptr()) };
    }
    k
}

unsafe fn key_ranges(f: *const c_void, preds: &[CColPred], ks: &mut CF2KeySet) -> bool {
    // SAFETY: `f` points to a valid `SiftF2Rel`.
    let fr = unsafe { &*f.cast::<CSiftF2Rel>() };
    let spec = ptr::from_ref(&fr.spec).cast::<c_void>();
    let nkey = fr.nkey;
    let sort_cols = fr.spec.sort_cols;
    let lead_col = if nkey > 0 && !sort_cols.is_null() {
        // SAFETY: `nkey > 0` so `sort_cols[0]` is readable.
        c_int::from(unsafe { *sort_cols })
    } else {
        0
    };
    let hints = fr.hints.cast_const();
    // SAFETY: `lead_col < fr.ncols` when `nkey > 0`.
    let nan = nkey > 0
        && !hints.is_null()
        && unsafe { *hints.add(lead_col as usize) } == SIFT_CHINT_NUM64;
    let flags = if nkey > 0 {
        u32::from(fr.spec.sort_flags[0])
    } else {
        0
    };
    // SAFETY: counts integer sort keys.
    if unsafe { sift_f2d_spec_int_keys(spec) } == 0 {
        ks.n = 1;
        return true;
    }
    let mut r = LeadRange {
        lo: i64::MIN,
        hi: i64::MAX,
        ints_only: false,
        null_only: false,
        nan,
    };
    for p in preds {
        if p.col == lead_col {
            // SAFETY: `p` is valid.
            unsafe { lead_narrow(&mut r, p) };
        }
    }
    if (r.null_only && r.ints_only) || (r.lo > r.hi && !r.nan) {
        return false;
    }
    if r.lo > r.hi {
        r = LeadRange {
            lo: 0,
            hi: 0,
            ints_only: false,
            null_only: true,
            nan: false,
        };
    }
    ks.hull = range_of(&r, flags);
    let mut in_pred: Option<&CColPred> = None;
    for p in preds {
        if p.col == lead_col
            && p.op == (SIFT_COLOP_IN as i32)
            && in_pred.is_none_or(|cur| p.nvals < cur.nvals)
        {
            in_pred = Some(p);
        }
    }
    let Some(inp) = in_pred else {
        ks.n = 1;
        ks.range[0] = ks.hull;
        return true;
    };
    let mut vals = Vec::with_capacity(inp.nvals.max(0) as usize);
    for j in 0..(inp.nvals.max(0) as usize) {
        // SAFETY: `j < inp.nvals`.
        let cv = unsafe { *inp.vals.add(j) };
        if !cv.is_null() && cv.i64_val() >= r.lo && cv.i64_val() <= r.hi {
            vals.push(cv.i64_val());
        }
    }
    if (flags & SIFT_KEY_DESC) != 0 {
        vals.sort_unstable_by(|a, b| b.cmp(a));
    } else {
        vals.sort_unstable();
    }
    vals.dedup();
    if vals.is_empty() {
        return false;
    }
    if (inp.nvals as usize) > SIFT_F2_MAX_RANGES {
        // SAFETY: allocates `in_vals` in CurrentMemoryContext.
        let buf = unsafe { pg_alloc(ptr::null_mut(), vals.len() * 8, false) }.cast::<i64>();
        if buf.is_null() {
            return false;
        }
        // SAFETY: copies sorted deduplicated values.
        unsafe { ptr::copy_nonoverlapping(vals.as_ptr(), buf, vals.len()) };
        ks.extra.in_vals = buf;
        ks.n_in_vals = vals.len() as u32;
        ks.flags = flags;
        return true;
    }
    for &v in &vals {
        let lr = LeadRange {
            lo: v,
            hi: v,
            ints_only: true,
            null_only: false,
            nan: false,
        };
        ks.range[ks.n as usize] = range_of(&lr, flags);
        ks.n += 1;
    }
    true
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_key_set`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_key_set`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_set(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *const CColPred,
    p_3: c_int,
    p_4: *mut CF2KeySet,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, false, |out, eb| {
            sift_rs_f2_key_set(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_key_set(
    rel: *mut c_void,
    f: *const c_void,
    preds: *const CColPred,
    npreds: c_int,
    ks: *mut CF2KeySet,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: zeroes `ks`.
        unsafe { ptr::write_bytes(ks, 0, 1) };
        // SAFETY: `SiftF2Rel.spec` is at offset 136.
        let spec = unsafe { f.cast::<u8>().add(136) }.cast::<c_void>();
        // SAFETY: computes key signature.
        let sig = unsafe { sift_f2_spec_key_sig(spec) };
        let mut tgen = 0u64;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reads trusted gen under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_key_trusted_gen_try(rel, sig, &mut tgen, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: `ks` is writable.
        let ksr = unsafe { &mut *ks };
        ksr.trusted_gen = tgen;
        let pslice = if npreds <= 0 || preds.is_null() {
            &[]
        } else {
            // SAFETY: `preds` holds `npreds` entries.
            unsafe { slice::from_raw_parts(preds, npreds as usize) }
        };
        // SAFETY: narrows lead key ranges.
        let ok = unsafe { key_ranges(f, pslice, ksr) };
        if ok && ksr.trusted_gen != 0 {
            ksr.hull = CF2KeyRange {
                ilo: i64::MIN,
                ihi: i64::MAX,
                ..CF2KeyRange::default()
            };
        }
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/// # Safety
/// `f`, `ranges`, `keys`, and `cx` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_set_union(
    f: *const c_void,
    ranges: *const CScanSpans,
    keys: *mut CF2KeySet,
    cx: *mut HostMemCtx,
) {
    // SAFETY: `f` points to a valid `SiftF2Rel`.
    let flags = u32::from(unsafe { (*f.cast::<CSiftF2Rel>()).spec.sort_flags[0] });
    let desc = (flags & SIFT_KEY_DESC) != 0;
    // SAFETY: pointers are valid.
    let (rr, kr) = unsafe { (&*ranges, &mut *keys) };
    let n = rr.n.max(0) as usize;
    let encoded: *mut CF2KeyRange = if n > SIFT_F2_MAX_RANGES {
        // SAFETY: allocates overflow range array in `cx`.
        let p = unsafe { pg_alloc(cx, n * core::mem::size_of::<CF2KeyRange>(), false) }
            .cast::<CF2KeyRange>();
        kr.extra.overflow = p;
        p
    } else {
        kr.range.as_mut_ptr()
    };
    kr.n = rr.n;
    kr.n_in_vals = 0;
    for i in 0..n {
        let sp = &rr.span[if desc { n - i - 1 } else { i }];
        let lr = LeadRange {
            lo: sp.lo,
            hi: sp.hi - 1,
            ints_only: true,
            null_only: false,
            nan: false,
        };
        // SAFETY: `i < n`.
        unsafe { *encoded.add(i) = range_of(&lr, flags) };
    }
    if kr.trusted_gen == 0 && n > 0 {
        let lr = LeadRange {
            lo: rr.span[0].lo,
            hi: rr.span[n - 1].hi - 1,
            ints_only: true,
            null_only: false,
            nan: false,
        };
        kr.hull = range_of(&lr, flags);
    }
}

#[inline]
unsafe fn key_range_at(ks: &CF2KeySet, i: usize) -> &CF2KeyRange {
    if (ks.n as usize) > SIFT_F2_MAX_RANGES {
        // SAFETY: `overflow` holds `ks.n` elements.
        unsafe { &*ks.extra.overflow.add(i) }
    } else {
        &ks.range[i]
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_row_key_range`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_row_key_range`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_row_key_range(
    p_0: *const c_void,
    p_1: *const c_void,
    p_2: *mut CF2KeyRange,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), false, |out, eb| {
            sift_rs_f2_row_key_range(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_row_key_range(
    spec: *const c_void,
    cells: *const c_void,
    range: *mut CF2KeyRange,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `range` is writable.
        let rr = unsafe { &mut *range };
        let mut has_hi = false;
        let mut ok = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: computes prefix + next bound under SIFT_HOST_TRY.
        let st = unsafe {
            sift_f2d_row_key_prefix_next(
                spec,
                cells,
                rr.lo.as_mut_ptr(),
                rr.hi.as_mut_ptr(),
                &mut has_hi,
                &mut ok,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if ok {
            rr.has_lo = true;
            rr.has_hi = has_hi;
        }
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/// # Safety
/// `entries` holds `n` 192-byte `SiftPartitionEntry`s; `end` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_partitions(
    entries: *const c_void,
    n: c_int,
    range: *const CF2KeyRange,
    end: *mut c_int,
) -> c_int {
    // SAFETY: `end` is writable.
    unsafe { *end = n };
    if range.is_null() || n == 0 {
        return 0;
    }
    // SAFETY: `range` is readable.
    let rr = unsafe { &*range };
    if rr.has_hi {
        // SAFETY: binary searches manifest entries.
        let last = unsafe { sift_f2d_mf_leaf_search(entries, n, rr.hi.as_ptr()) };
        // SAFETY: `entries[last].key_lo` is at stride 192, offset 8.
        let key_lo = unsafe {
            slice::from_raw_parts(
                entries.cast::<u8>().add((last as usize) * 192 + 8),
                SIFT_BOUND_BYTES,
            )
        };
        // SAFETY: `end` is writable.
        unsafe { *end = last + c_int::from(key_lo < &rr.hi[..]) };
    }
    // SAFETY: binary searches manifest entries for `rr.lo`.
    unsafe { sift_f2d_mf_leaf_search(entries, n, rr.lo.as_ptr()) }
}

/// # Safety
/// `d` points to `SiftPartDesc`; `k` points to `CF2KeyRange`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_range_meets(d: *const c_void, k: *const CF2KeyRange) -> bool {
    // SAFETY: `k` is readable; `d.key_lo` @80, `d.key_hi` @120.
    let kr = unsafe { &*k };
    // SAFETY: `SiftPartDesc.key_lo` @80.
    let d_lo = unsafe { slice::from_raw_parts(d.cast::<u8>().add(80), SIFT_BOUND_BYTES) };
    // SAFETY: `SiftPartDesc.key_hi` @120.
    let d_hi = unsafe { slice::from_raw_parts(d.cast::<u8>().add(120), SIFT_BOUND_BYTES) };
    !(kr.has_lo && d_hi < &kr.lo[..]) && !(kr.has_hi && d_lo >= &kr.hi[..])
}

fn prefix_before(v: i64, flags: u32, key: &[u8]) -> bool {
    let mut hi = [0u8; SIFT_BOUND_BYTES];
    // SAFETY: packs successor prefix.
    let ok = unsafe { sift_f2d_pack_prefix(v, false, true, flags, hi.as_mut_ptr()) };
    ok && &hi[..] <= key
}

unsafe fn part_meets_list(d: *const c_void, ks: &CF2KeySet) -> bool {
    // SAFETY: `ks.extra.in_vals` holds `ks.n_in_vals` elements.
    let vals = unsafe { slice::from_raw_parts(ks.extra.in_vals, ks.n_in_vals as usize) };
    // SAFETY: `SiftPartDesc.key_lo` @80, `key_hi` @120.
    let d_lo = unsafe { slice::from_raw_parts(d.cast::<u8>().add(80), SIFT_BOUND_BYTES) };
    // SAFETY: `SiftPartDesc.key_hi` @120.
    let d_hi = unsafe { slice::from_raw_parts(d.cast::<u8>().add(120), SIFT_BOUND_BYTES) };
    let lo = vals.partition_point(|&v| prefix_before(v, ks.flags, d_lo));
    if lo == vals.len() {
        return false;
    }
    let mut key = [0u8; SIFT_BOUND_BYTES];
    // SAFETY: packs lower prefix.
    unsafe { sift_f2d_pack_prefix(vals[lo], false, false, ks.flags, key.as_mut_ptr()) };
    &key[..] <= d_hi
}

fn key_bounds_overlap(lo: *const u8, hi: *const u8, ks: &CF2KeySet) -> bool {
    if ks.bound_plan.is_null() {
        return true;
    }
    let mut first = [0u8; SIFT_KEY_BYTES_MAX];
    let mut last = [0u8; SIFT_KEY_BYTES_MAX];
    // SAFETY: encodes lower and upper bound images.
    unsafe {
        sift_f2d_key_bound_image(
            lo,
            ks.bound_flags.as_ptr(),
            c_int::from(ks.nbound_keys),
            false,
            first.as_mut_ptr(),
        );
        sift_f2d_key_bound_image(
            hi,
            ks.bound_flags.as_ptr(),
            c_int::from(ks.nbound_keys),
            true,
            last.as_mut_ptr(),
        );
        sift_f2d_key_plan_overlaps(
            ks.bound_plan,
            first.as_ptr(),
            last.as_ptr(),
            SIFT_KEY_BYTES_MAX as u32,
        )
    }
}

/// # Safety
/// `f`, `range`, and `plan` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_range_plan(
    f: *const c_void,
    range: *const CF2KeyRange,
    plan: *mut c_void,
) -> bool {
    // SAFETY: `SiftF2Rel.spec` is at offset 136.
    let spec = unsafe { f.cast::<u8>().add(136) }.cast::<c_void>();
    // SAFETY: counts integer keys in spec.
    let nbound = unsafe { sift_f2d_spec_int_keys(spec) }.min(SIFT_BOUND_COMPS as i32);
    if range.is_null() || nbound == 0 {
        return false;
    }
    // SAFETY: `range` is readable.
    let rr = unsafe { &*range };
    if !rr.has_lo && !rr.has_hi {
        return false;
    }
    // SAFETY: zeroes `SiftKeyPlan` (1368 bytes) and fills `state`, `n`, `range[0]`.
    unsafe {
        ptr::write_bytes(plan.cast::<u8>(), 0, 1368);
        ptr::write_unaligned(plan.cast::<c_int>(), SIFT_KEY_PLAN_RANGES);
        ptr::write_unaligned(plan.cast::<u8>().add(4).cast::<c_int>(), 1);
    }
    // SAFETY: `plan->range[0]` at offset 8; `SiftF2Rel.spec.sort_flags` at `f + 168`.
    let r0 = unsafe { plan.cast::<u8>().add(8) };
    // SAFETY: `sort_flags` at `f + 168`.
    let sflags = unsafe { f.cast::<u8>().add(168) };
    if rr.has_lo {
        // SAFETY: writes `r0->lo` @0 and `r0->has_lo` @80.
        unsafe {
            sift_f2d_key_bound_image(rr.lo.as_ptr(), sflags, nbound, false, r0);
            *r0.add(80) = 1;
        }
    }
    if rr.has_hi {
        // SAFETY: writes `r0->hi` @40, `r0->has_hi` @81, `r0->hi_exact` @82.
        unsafe {
            sift_f2d_key_bound_image(rr.hi.as_ptr(), sflags, nbound, true, r0.add(40));
            *r0.add(81) = 1;
            *r0.add(82) = 0;
        }
    }
    true
}

/// # Safety
/// `e` points to `SiftPartitionEntry`; `ks` points to `CF2KeySet`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_entry_overlaps(e: *const c_void, ks: *const CF2KeySet) -> bool {
    // SAFETY: `ks` is readable; `e->key_lo` @8, `e->key_hi` @48.
    let ksr = unsafe { &*ks };
    // SAFETY: verified offsets in `SiftPartitionEntry`.
    let elo = unsafe { e.cast::<u8>().add(8) };
    // SAFETY: verified offsets in `SiftPartitionEntry`.
    let ehi = unsafe { e.cast::<u8>().add(48) };
    let klo = if ksr.hull.has_lo {
        ksr.hull.lo.as_ptr()
    } else {
        ptr::null()
    };
    let khi = if ksr.hull.has_hi {
        ksr.hull.hi.as_ptr()
    } else {
        ptr::null()
    };
    // SAFETY: calls `sift_manifest_overlaps`.
    let overlaps = unsafe { sift_f2d_manifest_overlaps(elo, ehi, klo, khi) };
    overlaps && (ksr.trusted_gen != 0 || key_bounds_overlap(elo, ehi, ksr))
}

/// # Safety
/// `d` points to `SiftPartDesc`; `ks` points to `CF2KeySet`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_part_overlaps(d: *const c_void, ks: *const CF2KeySet) -> bool {
    // SAFETY: `ks` and `d` point to valid C structs.
    let (ksr, dr) = unsafe { (&*ks, &*d.cast::<CSiftPartDesc>()) };
    if dr.part_gen < ksr.trusted_gen {
        return true;
    }
    let dlo = dr.key_lo.as_ptr();
    let dhi = dr.key_hi.as_ptr();
    if ksr.n_in_vals > 0 {
        // SAFETY: checks sorted IN values against part bounds.
        return unsafe { part_meets_list(d, ksr) } && key_bounds_overlap(dlo, dhi, ksr);
    }
    for i in 0..(ksr.n.max(0) as usize) {
        // SAFETY: `i < ksr.n`.
        let kr = unsafe { key_range_at(ksr, i) };
        // SAFETY: checks range overlap.
        if unsafe { sift_f2_key_range_meets(d, kr) } {
            return key_bounds_overlap(dlo, dhi, ksr);
        }
    }
    false
}

pub(crate) mod ext;
pub use ext::*;
