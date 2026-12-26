//! Live C-ABI cutover for `src/col/f2/marks.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::col::{
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_ISNULL, SIFT_COLOP_LE,
    SIFT_COLOP_LT, SIFT_COLOP_NOTNULL, SIFT_COLOP_PREFIX,
};
use sift_abi::format::{SIFT_BOUND_COMPS, SIFT_PART_EXT_COL_STATS, SIFT_PART_EXT_KEY_MARKS};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::tags::SiftSectionTag;

use crate::f2d_storage_ffi::abi::{
    CColDef, CColIn, CColPred, CPartHeaderData, CSecInput, SIFT_CELL_F8, SIFT_CELL_INT,
    SIFT_CELL_STR, SIFT_CHINT_NUM64, SIFT_CHINT_UUID, pg_alloc, pg_free,
    sift_f2d_part_read_sec_try, sift_f2d_part_section, sift_f2d_undecided,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftF2Rel, CSiftF2Store, CSiftKeyPlan, CSiftPartSpec};
use crate::f2d_storage_ffi::compact_dict_ffi::CDictEnc;
use crate::f2d_storage_ffi::prune_ffi::{CF2KeySet, sift_f2_nan_passes};
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf};
use crate::ffi_guard;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_KEY_BYTES_MAX;
use crate::f2::storage::abi::consts::SIFT_KEY_COLS_MAX;
const SIFT_KEY_SUBGRAN_ROWS: usize = 256;
use crate::f2::storage::abi::consts::SIFT_CHINT_ASTEXT;
use crate::f2::storage::abi::consts::SIFT_MSTATS_JOINT_MAX;
const SIFT_KEYCOL_DESC: u8 = 1;
const SIFT_KEYCOL_NULLS_FIRST: u8 = 2;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_KK_INT8;
const SIFT_KK_FLOAT4: u8 = 5;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_KK_FLOAT8;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_KK_TEXT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_KK_UUID;
#[allow(unused_imports)]
use crate::f2::consts::SEC_COL_STATS;
#[allow(unused_imports)]
use crate::f2::consts::SEC_KEY_MARKS;
#[allow(unused_imports)]
use crate::f2::consts::SEC_MERGEABLE_STATS;
#[allow(unused_imports)]
use crate::f2::consts::SEC_TIME_DAYMASK;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_KEY_PLAN_FULL;
use crate::f2::storage::abi::consts::SIFT_KOP_EQ;
use crate::f2::storage::abi::consts::SIFT_KOP_GE;
use crate::f2::storage::abi::consts::SIFT_KOP_GT;
use crate::f2::storage::abi::consts::SIFT_KOP_IN;
use crate::f2::storage::abi::consts::SIFT_KOP_ISNULL;
use crate::f2::storage::abi::consts::SIFT_KOP_LE;
use crate::f2::storage::abi::consts::SIFT_KOP_LT;
use crate::f2::storage::abi::consts::SIFT_KOP_NOTNULL;
use crate::f2::storage::abi::consts::SIFT_KOP_PREFIX;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CKeyCol {
    pub kind: u8,
    pub flags: u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CKeySpec {
    pub ncols: u8,
    pub key_bytes: u8,
    pub cols: [CKeyCol; SIFT_KEY_COLS_MAX],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CKeyVal {
    pub isnull: bool,
    pub _pad0: [u8; 7],
    pub i: i64,
    pub f: f64,
    pub p: *const u8,
    pub len: u32,
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CKeyPred {
    col: u8,
    op: u8,
    nan: bool,
    _pad: u8,
    nvals: c_int,
    vals: *const CKeyVal,
}

/// Rust-owned `SiftF2KeyMarksStream`.
#[derive(Debug)]
pub struct F2KeyMarksStream {
    spec: CKeySpec,
    sort_cols: [u16; SIFT_KEY_COLS_MAX],
    builder: *mut c_void,
    prev: [CKeyVal; SIFT_KEY_COLS_MAX],
    prev_str: [Vec<u8>; SIFT_KEY_COLS_MAX],
    have_prev: bool,
    ok: bool,
    subgran: bool,
    sub_time_col: u16,
}

const _: () = assert!(core::mem::size_of::<CKeySpec>() == 18);
const _: () = assert!(core::mem::size_of::<CKeyVal>() == 40);
const _: () = assert!(core::mem::size_of::<CKeyPred>() == 16);

use crate::r3_f2_gp_ffi::f2d_rust_hooks::{
    sift_f2d_col_stats_finish, sift_f2d_col_stats_ndv, sift_f2d_col_stats_open,
    sift_f2d_col_stats_set_ndv_exact, sift_f2d_key_marks_add, sift_f2d_key_marks_add_sub,
    sift_f2d_key_marks_begin, sift_f2d_key_marks_cap_subgran, sift_f2d_key_marks_enable_subgran,
    sift_f2d_key_marks_finish, sift_f2d_key_marks_sound, sift_f2d_key_plan_build,
    sift_f2d_key_tuple_cmp, sift_f2d_marks_join_merge, sift_f2d_ndv_add_bytes,
    sift_f2d_ndv_add_i64, sift_f2d_part_add_section, sift_f2d_spec_int_keys,
};

use crate::r3_f2_gp_ffi::f2d_rust_hooks_d::{
    sift_f2d_col_stats_granule, sift_f2d_part_key_marks_load_try, sift_f2d_seed_filter_apply_try,
};

#[inline]
const fn key_kind(kind: i32, hint: u8) -> u8 {
    match kind as u32 {
        SIFT_CELL_INT => SIFT_KK_INT8,
        SIFT_CELL_F8 => SIFT_KK_FLOAT8,
        _ => {
            if (hint & !SIFT_CHINT_ASTEXT) == SIFT_CHINT_UUID {
                SIFT_KK_UUID
            } else {
                SIFT_KK_TEXT
            }
        }
    }
}

/// # Safety
/// `kinds`, `hints`, `flags` (nullable), and `spec` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_spec(
    kinds: *const i32,
    hints: *const u8,
    flags: *const u8,
    n: c_int,
    spec: *mut CKeySpec,
) -> bool {
    let mut s = CKeySpec {
        ncols: 0,
        key_bytes: SIFT_KEY_BYTES_MAX,
        cols: [CKeyCol::default(); SIFT_KEY_COLS_MAX],
    };
    let lim = (n.max(0) as usize).min(SIFT_KEY_COLS_MAX);
    for k in 0..lim {
        // SAFETY: `k < n`.
        let kd = unsafe { *kinds.add(k) };
        // SAFETY: `k < n`.
        let ht = unsafe { *hints.add(k) };
        // SAFETY: `flags` is null or holds `n` u8s.
        let fl = if !flags.is_null() {
            // SAFETY: C-ABI pointers and verified offsets.
            unsafe { *flags.add(k) }
        } else {
            0
        };
        s.cols[k] = CKeyCol {
            kind: key_kind(kd, ht),
            flags: fl,
        };
        s.ncols += 1;
    }
    // SAFETY: `spec` is writable.
    unsafe { *spec = s };
    s.ncols > 0
}

/// # Safety
/// `ps` points to `SiftPartSpec`; `spec` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_part_key_spec(ps: *const c_void, spec: *mut CKeySpec) -> bool {
    // SAFETY: `ps` points to a valid `SiftPartSpec`.
    let psr = unsafe { &*ps.cast::<CSiftPartSpec>() };
    let nsort = psr.nsort.max(0) as usize;
    let kinds_p = psr.kinds;
    let scols = psr.sort_cols;
    let hints_p = psr.hints;
    let sflags = psr.sort_flags.as_ptr();
    let mut kinds = [0i32; SIFT_KEY_COLS_MAX];
    let mut hints = [0u8; SIFT_KEY_COLS_MAX];
    let lim = nsort.min(SIFT_KEY_COLS_MAX);
    for k in 0..lim {
        // SAFETY: `k < nsort`.
        let c = usize::from(unsafe { *scols.add(k) });
        // SAFETY: `c < ps->ncols`.
        kinds[k] = unsafe { *kinds_p.add(c) };
        // SAFETY: `hints_p` is null or holds `ncols` bytes.
        hints[k] = if !hints_p.is_null() {
            // SAFETY: C-ABI pointers and verified offsets.
            unsafe { *hints_p.add(c) }
        } else {
            0
        };
    }
    // SAFETY: fills `spec`.
    unsafe { sift_f2_key_spec(kinds.as_ptr(), hints.as_ptr(), sflags, lim as c_int, spec) }
}

/// # Safety
/// `f` points to `SiftF2Rel`; `spec` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_rel_key_spec(f: *const c_void, spec: *mut CKeySpec) -> bool {
    // SAFETY: `f` points to a valid `SiftF2Rel`.
    unsafe { sift_f2_part_key_spec(ptr::from_ref(&(*f.cast::<CSiftF2Rel>()).spec).cast(), spec) }
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_store_rel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_rel(s: *const u8) -> CSiftF2Rel {
    let mut out: CSiftF2Rel = unsafe { core::mem::zeroed() };
    unsafe { sift_rs_f2_store_rel(s, (&mut out as *mut CSiftF2Rel).cast()) };
    out
}

pub unsafe extern "C" fn sift_rs_f2_store_rel(s: *const u8, out: *mut u8) {
    // SAFETY: `s` points to `SiftF2Store` and `out` is writable `SiftF2Rel`.
    unsafe {
        ptr::write_bytes(out, 0, core::mem::size_of::<CSiftF2Rel>());
        let sr = &*s.cast::<CSiftF2Store>();
        let or = &mut *out.cast::<CSiftF2Rel>();
        or.ncols = sr.ncols;
        or.kinds = sr.kinds;
        or.hints = sr.hints;
        or.scales = sr.scales;
        or.key_cols = sr.key_cols;
        or.nkey = sr.nkey;
        or.parent = sr.parent;
        or.key_leaf = sr.key_leaf;
        or.time_unit = sr.time_unit;
        or.spec = sr.spec;
    }
}

/// # Safety
/// `c` points to 120-byte `SiftColIn`; `row` is in bounds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_marks_cell_val(c: *const c_void, row: c_int) -> CKeyVal {
    let mut v = CKeyVal::default();
    let r = row as usize;
    // SAFETY: `c` points to a valid `SiftColIn`.
    let cr = unsafe { &*c.cast::<CColIn>() };
    // SAFETY: `r` is in bounds.
    if !cr.isnull.is_null() && unsafe { *cr.isnull.add(r) } {
        v.isnull = true;
        return v;
    }
    match cr.kind as u32 {
        SIFT_CELL_INT => {
            // SAFETY: `r` is in bounds.
            v.i = unsafe { *cr.i.add(r) };
        }
        SIFT_CELL_F8 => {
            // SAFETY: `r` is in bounds.
            v.f = unsafe { *cr.f.add(r) };
        }
        _ => {
            if !cr.s.is_null() {
                // SAFETY: `r` is in bounds.
                v.p = unsafe { (*cr.s.add(r)).cast::<u8>() };
                // SAFETY: `r` is in bounds.
                v.len = unsafe { *cr.slen.add(r) };
            } else {
                // SAFETY: `r` is in bounds and `cr.pdict` is valid.
                let dc = unsafe { *cr.dcode.add(r) } as usize;
                // SAFETY: `cr.pdict` is non-null when `cr.s` is null.
                let pd = unsafe { &*cr.pdict };
                // SAFETY: `dc < pd.n`.
                v.p = unsafe { (*pd.p.add(dc)).cast::<u8>() };
                // SAFETY: `dc < pd.n`.
                v.len = unsafe { *pd.len.add(dc) };
            }
        }
    }
    v
}

unsafe fn has_unorderable(c: &CColIn, nrows: usize) -> bool {
    if !c.tag.is_null()
        // SAFETY: `c.tag` holds `nrows` bytes.
        && unsafe { slice::from_raw_parts(c.tag, nrows) }
            .iter()
            .any(|&t| t != 0)
    {
        return true;
    }
    if c.kind == (SIFT_CELL_F8 as i32) {
        let nl = c.isnull;
        let fv = c.f;
        for r in 0..nrows {
            // SAFETY: `r < nrows`.
            if (nl.is_null() || !unsafe { *nl.add(r) }) && unsafe { *fv.add(r) }.is_nan() {
                return true;
            }
        }
    }
    false
}

unsafe fn granule_sorted(
    cols: *const CColIn,
    sort_cols: &[u16],
    spec: &CKeySpec,
    nrows: usize,
) -> bool {
    if spec.ncols == 1
        && spec.cols[0].kind == SIFT_KK_INT8
        && (spec.cols[0].flags & (SIFT_KEYCOL_DESC | SIFT_KEYCOL_NULLS_FIRST)) == 0
    {
        // SAFETY: `sort_cols[0]` indexes `cols`.
        let c = unsafe { &*cols.add(usize::from(sort_cols[0])) };
        let nl = c.isnull;
        let iv = c.i;
        let mut seen_null = false;
        let mut prev = 0i64;
        let mut have = false;
        for r in 0..nrows {
            // SAFETY: `r < nrows`.
            if !nl.is_null() && unsafe { *nl.add(r) } {
                seen_null = true;
            } else {
                // SAFETY: `r < nrows`.
                let v = unsafe { *iv.add(r) };
                if seen_null || (have && v < prev) {
                    return false;
                }
                prev = v;
                have = true;
            }
        }
        return true;
    }
    let mut buf = [[CKeyVal::default(); SIFT_KEY_COLS_MAX]; 2];
    let nc = usize::from(spec.ncols);
    for r in 0..nrows {
        let cur = r & 1;
        for k in 0..nc {
            // SAFETY: `sort_cols[k]` indexes `cols`.
            let col = unsafe { cols.add(usize::from(sort_cols[k])) }.cast::<c_void>();
            // SAFETY: `r < nrows`.
            buf[cur][k] = unsafe { sift_f2_marks_cell_val(col, r as c_int) };
        }
        if r > 0
            // SAFETY: C-ABI pointers and verified offsets.
            && unsafe { sift_f2d_key_tuple_cmp(spec, buf[(r - 1) & 1].as_ptr(), buf[cur].as_ptr()) } > 0
        {
            return false;
        }
    }
    true
}

/// # Safety
/// `cols`, `sort_cols`, and `sort_flags` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_marks_begin(
    cols: *const u8,
    sort_cols: *const u16,
    sort_flags: *const u8,
    nsort: c_int,
) -> *mut F2KeyMarksStream {
    let lim = (nsort.max(0) as usize).min(SIFT_KEY_COLS_MAX);
    let mut kinds = [0i32; SIFT_KEY_COLS_MAX];
    let mut hints = [0u8; SIFT_KEY_COLS_MAX];
    let mut sc = [0u16; SIFT_KEY_COLS_MAX];
    let cols_p = cols.cast::<CColIn>();
    for k in 0..lim {
        // SAFETY: `k < nsort`.
        let c = unsafe { *sort_cols.add(k) };
        sc[k] = c;
        // SAFETY: `c` indexes `cols`.
        let col = unsafe { &*cols_p.add(usize::from(c)) };
        kinds[k] = col.kind;
        hints[k] = col.hint;
    }
    let mut spec = CKeySpec::default();
    // SAFETY: builds `CKeySpec`.
    if !unsafe {
        sift_f2_key_spec(
            kinds.as_ptr(),
            hints.as_ptr(),
            sort_flags,
            lim as c_int,
            &mut spec,
        )
    } {
        return ptr::null_mut();
    }
    // SAFETY: allocates underlying marks builder in CurrentMemoryContext.
    let builder = unsafe { sift_f2d_key_marks_begin(&spec, true) };
    Box::into_raw(Box::new(F2KeyMarksStream {
        spec,
        sort_cols: sc,
        builder,
        prev: [CKeyVal::default(); SIFT_KEY_COLS_MAX],
        prev_str: core::array::from_fn(|_| Vec::new()),
        have_prev: false,
        ok: true,
        subgran: false,
        sub_time_col: 0,
    }))
}

/// # Safety
/// `s` is null or returned by `sift_f2_key_marks_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_marks_enable_subgran(s: *mut F2KeyMarksStream, time_col: u16) {
    if s.is_null() {
        return;
    }
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    sr.subgran = true;
    sr.sub_time_col = time_col;
    // SAFETY: delegates to builder.
    unsafe { sift_f2d_key_marks_enable_subgran(sr.builder, time_col) };
}

/// # Safety
/// `s` is null or returned by `sift_f2_key_marks_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_marks_cap_subgran(
    s: *mut F2KeyMarksStream,
    max_sub_bytes: u64,
) {
    if s.is_null() {
        return;
    }
    // SAFETY: `s` is valid.
    let sr = unsafe { &*s };
    // SAFETY: delegates to builder.
    unsafe { sift_f2d_key_marks_cap_subgran(sr.builder, max_sub_bytes) };
}

/// # Safety
/// `b`, `spec`, `key_cols`, and `gcols` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_marks_add_granule_sub(
    b: *mut c_void,
    spec: *const CKeySpec,
    key_cols: *const u16,
    time_col: c_int,
    gcols: *const u8,
    nrows: c_int,
) {
    // SAFETY: `spec` is readable.
    let sr = unsafe { &*spec };
    let nc = usize::from(sr.ncols);
    let nr = nrows.max(0) as usize;
    let gcols_p = gcols.cast::<CColIn>();
    let mut f0 = 0usize;
    while f0 < nr {
        let f1 = (f0 + SIFT_KEY_SUBGRAN_ROWS).min(nr);
        let mut sfirst = [CKeyVal::default(); SIFT_KEY_COLS_MAX];
        let mut slast = [CKeyVal::default(); SIFT_KEY_COLS_MAX];
        let mut tmin = i64::MAX;
        let mut tmax = i64::MIN;
        for k in 0..nc {
            // SAFETY: `key_cols[k]` indexes `gcols`.
            let c = usize::from(unsafe { *key_cols.add(k) });
            // SAFETY: `gcols[c]` is valid.
            let col = unsafe { gcols_p.add(c) }.cast::<c_void>();
            // SAFETY: `f0 < f1 <= nr`.
            sfirst[k] = unsafe { sift_f2_marks_cell_val(col, f0 as c_int) };
            // SAFETY: `f1 - 1 < nr`.
            slast[k] = unsafe { sift_f2_marks_cell_val(col, (f1 - 1) as c_int) };
        }
        if time_col >= 0 {
            // SAFETY: `time_col` indexes `gcols`.
            let tc = unsafe { &*gcols_p.add(time_col as usize) };
            let iv = tc.i;
            if !iv.is_null() {
                let nl = tc.isnull;
                let tg = tc.tag;
                for r in f0..f1 {
                    // SAFETY: `r < nr`.
                    if !nl.is_null() && unsafe { *nl.add(r) } {
                        continue;
                    }
                    // SAFETY: `r < nr`.
                    if !tg.is_null() && unsafe { *tg.add(r) } != 0 {
                        tmin = i64::MIN;
                        tmax = i64::MAX;
                        break;
                    }
                    // SAFETY: `r < nr`.
                    let v = unsafe { *iv.add(r) };
                    tmin = tmin.min(v);
                    tmax = tmax.max(v);
                }
            }
        }
        // SAFETY: adds subgranule mark.
        unsafe { sift_f2d_key_marks_add_sub(b, sfirst.as_ptr(), slast.as_ptr(), tmin, tmax) };
        f0 += SIFT_KEY_SUBGRAN_ROWS;
    }
}

/// # Safety
/// `s` is null or returned by `sift_f2_key_marks_begin`; `gcols` holds `SiftColIn` array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_marks_add_granule(
    s: *mut F2KeyMarksStream,
    gcols: *const u8,
    nrows: c_int,
) {
    if s.is_null() || nrows <= 0 {
        return;
    }
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    if !sr.ok {
        return;
    }
    let nc = usize::from(sr.spec.ncols);
    let nr = nrows as usize;
    let gcols_p = gcols.cast::<CColIn>();
    for k in 0..nc {
        // SAFETY: `sort_cols[k]` indexes `gcols`.
        let col = unsafe { &*gcols_p.add(usize::from(sr.sort_cols[k])) };
        // SAFETY: checks unorderable NaN/tags.
        if unsafe { has_unorderable(col, nr) } {
            sr.ok = false;
            return;
        }
    }
    // SAFETY: verifies granule rows are sorted.
    if !unsafe { granule_sorted(gcols_p, &sr.sort_cols[..nc], &sr.spec, nr) } {
        sr.ok = false;
        return;
    }
    let mut first = [CKeyVal::default(); SIFT_KEY_COLS_MAX];
    let mut last = [CKeyVal::default(); SIFT_KEY_COLS_MAX];
    for k in 0..nc {
        // SAFETY: `sort_cols[k]` indexes `gcols`.
        let col = unsafe { gcols_p.add(usize::from(sr.sort_cols[k])) }.cast::<c_void>();
        // SAFETY: `0 < nr` and `nr - 1 < nr`.
        first[k] = unsafe { sift_f2_marks_cell_val(col, 0) };
        // SAFETY: `nr - 1 < nr`.
        last[k] = unsafe { sift_f2_marks_cell_val(col, nrows - 1) };
    }
    // SAFETY: C-ABI pointers and verified offsets.
    if sr.have_prev
        // SAFETY: C-ABI pointers and verified offsets.
        && unsafe { sift_f2d_key_tuple_cmp(&sr.spec, sr.prev.as_ptr(), first.as_ptr()) } > 0
    {
        sr.ok = false;
        return;
    }
    if sr.subgran {
        // SAFETY: records subgranule marks.
        unsafe {
            sift_f2_marks_add_granule_sub(
                sr.builder,
                &sr.spec,
                sr.sort_cols.as_ptr(),
                c_int::from(sr.sub_time_col) - 1,
                gcols,
                nrows,
            );
        }
    }
    // SAFETY: records granule mark.
    unsafe { sift_f2d_key_marks_add(sr.builder, first.as_ptr(), last.as_ptr()) };
    for (k, &lv) in last.iter().enumerate().take(nc) {
        sr.prev[k] = lv;
        if !lv.isnull
            && (sr.spec.cols[k].kind == SIFT_KK_TEXT || sr.spec.cols[k].kind == SIFT_KK_UUID)
        {
            sr.prev_str[k].clear();
            if lv.len > 0 && !lv.p.is_null() {
                // SAFETY: copies string bytes into owned buffer.
                sr.prev_str[k]
                    .extend_from_slice(unsafe { slice::from_raw_parts(lv.p, lv.len as usize) });
            }
            sr.prev[k].p = sr.prev_str[k].as_ptr();
        }
    }
    sr.have_prev = true;
}

/// # Safety
/// `s` is null or returned by `sift_f2_key_marks_begin`; consumes `s`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_marks_finish(
    s: *mut F2KeyMarksStream,
    ng: c_int,
    len: *mut u64,
) -> *mut c_void {
    if s.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: reclaims Rust-owned stream box.
    let sb = unsafe { Box::from_raw(s) };
    // SAFETY: finalizes builder blob.
    let blob = unsafe { sift_f2d_key_marks_finish(sb.builder, len) };
    if !sb.ok {
        if !blob.is_null() {
            // SAFETY: frees discarded blob.
            unsafe { pg_free(blob) };
        }
        // SAFETY: `len` is writable.
        unsafe { *len = 0 };
        return ptr::null_mut();
    }
    // SAFETY: validates sound marks blob.
    unsafe { sift_f2d_key_marks_sound(blob, *len, &sb.spec, ng) }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_key_marks`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_part_key_marks`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_key_marks(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *const c_void,
) -> *const c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null(), |out, eb| {
            sift_rs_part_key_marks(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_part_key_marks(
    rel: *mut c_void,
    cpart: *const c_void,
    f: *const c_void,
    km_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut spec = CKeySpec::default();
        // SAFETY: checks whether relation has a key spec.
        if !unsafe { sift_f2_rel_key_spec(f, &mut spec) } {
            // SAFETY: `km_out` is writable.
            unsafe { *km_out = ptr::null() };
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reads/caches key marks under SIFT_HOST_TRY.
        let st = unsafe {
            sift_f2d_part_key_marks_load_try(rel, cpart.cast_mut(), &spec, km_out, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

#[inline]
const fn key_op(op: i32) -> u8 {
    match op as u32 {
        SIFT_COLOP_EQ => SIFT_KOP_EQ,
        SIFT_COLOP_LT => SIFT_KOP_LT,
        SIFT_COLOP_LE => SIFT_KOP_LE,
        SIFT_COLOP_GT => SIFT_KOP_GT,
        SIFT_COLOP_GE => SIFT_KOP_GE,
        SIFT_COLOP_IN => SIFT_KOP_IN,
        SIFT_COLOP_PREFIX => SIFT_KOP_PREFIX,
        SIFT_COLOP_ISNULL => SIFT_KOP_ISNULL,
        SIFT_COLOP_NOTNULL => SIFT_KOP_NOTNULL,
        _ => 0,
    }
}

/// # Safety
/// `f`, `cols`, `preds`, `keys`, and `plan` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_plan(
    f: *const c_void,
    cols: *const u8,
    preds: *const CColPred,
    npreds: c_int,
    keys: *mut CF2KeySet,
    plan: *mut c_void,
) {
    let plan_p = plan.cast::<CSiftKeyPlan>();
    // SAFETY: zeroes `SiftKeyPlan` and sets `state = SIFT_KEY_PLAN_FULL`.
    unsafe {
        ptr::write_bytes(plan_p, 0, 1);
        (*plan_p).state = SIFT_KEY_PLAN_FULL;
    }
    let mut spec = CKeySpec::default();
    // SAFETY: computes relation key spec.
    if !unsafe { sift_f2_rel_key_spec(f, &mut spec) } {
        return;
    }
    // SAFETY: `keys` and `f` point to valid C structs.
    let (kr, fr) = unsafe { (&mut *keys, &*f.cast::<CSiftF2Rel>()) };
    let fspec = ptr::from_ref(&fr.spec).cast::<c_void>();
    let scols = fr.spec.sort_cols;
    let hints = fr.hints.cast_const();
    let pslice = if npreds <= 0 || preds.is_null() {
        &[]
    } else {
        // SAFETY: `preds` holds `npreds` entries.
        unsafe { slice::from_raw_parts(preds, npreds as usize) }
    };
    let mut total = 0usize;
    // SAFETY: C-ABI pointers and verified offsets.
    let lead_col = if !scols.is_null() {
        // SAFETY: C-ABI pointers and verified offsets.
        c_int::from(unsafe { *scols })
    } else {
        -1
    };
    for p in pslice {
        if kr.n_in_vals == 0 || p.col != lead_col {
            total += p.nvals.max(0) as usize;
        }
    }
    let mut kp: Vec<CKeyPred> = Vec::with_capacity(pslice.len());
    let mut vals: Vec<CKeyVal> = Vec::with_capacity(total);
    let nc = usize::from(spec.ncols);
    for p in pslice {
        let op = key_op(p.op);
        if op == 0 {
            continue;
        }
        let mut col_idx: isize = -1;
        for k in 0..nc {
            // SAFETY: `k < spec.ncols`.
            if c_int::from(unsafe { *scols.add(k) }) == p.col {
                col_idx = k as isize;
            }
        }
        if col_idx < 0 || (col_idx == 0 && kr.n_in_vals > 0) {
            continue;
        }
        // SAFETY: `p.col` indexes `cols` (`SiftColDef` array).
        let cdef = unsafe { cols.cast::<CColDef>().add(p.col as usize) }.cast::<c_void>();
        // SAFETY: checks whether predicate is undecided.
        if unsafe { sift_f2d_undecided(cdef, ptr::from_ref(p).cast::<c_void>()) } {
            continue;
        }
        let ckind = spec.cols[col_idx as usize].kind;
        let nan = !hints.is_null()
            // SAFETY: C-ABI pointers and verified offsets.
            && unsafe { *hints.add(p.col as usize) } == SIFT_CHINT_NUM64
            && sift_f2_nan_passes(p.op);
        let start = vals.len();
        for j in 0..(p.nvals.max(0) as usize) {
            // SAFETY: `j < p.nvals`.
            let cv = unsafe { *p.vals.add(j) };
            let mut kv = CKeyVal {
                isnull: cv.is_null(),
                ..CKeyVal::default()
            };
            if ckind == SIFT_KK_FLOAT8 || ckind == SIFT_KK_FLOAT4 {
                kv.f = f64::from_bits(cv.v_bits);
            } else if ckind == SIFT_KK_TEXT || ckind == SIFT_KK_UUID {
                kv.p = cv.v_bits as usize as *const u8;
                kv.len = cv.len;
            } else {
                kv.i = cv.i64_val();
            }
            vals.push(kv);
        }
        // Temporary offset in `vals`, resolved to pointer after `vals` stops growing.
        kp.push(CKeyPred {
            col: col_idx as u8,
            op,
            nan,
            _pad: 0,
            nvals: p.nvals,
            vals: start as *const CKeyVal,
        });
    }
    let vals_base = vals.as_ptr();
    for item in &mut kp {
        let off = item.vals as usize;
        // SAFETY: `off <= vals.len()`.
        item.vals = unsafe { vals_base.add(off) };
    }
    let in_vals_ptr = if kr.n_in_vals > 0 {
        // SAFETY: `kr.n_in_vals > 0` selects the `in_vals` union arm.
        unsafe { kr.extra.in_vals }
    } else {
        ptr::null()
    };
    // SAFETY: builds key plan.
    unsafe {
        sift_f2d_key_plan_build(
            &spec,
            kp.as_ptr().cast::<c_void>(),
            kp.len() as c_int,
            in_vals_ptr,
            kr.n_in_vals,
            plan,
        );
    }
    // SAFETY: reads `spec_int_keys` and inspects built `SiftKeyPlan`.
    let nb = unsafe { sift_f2d_spec_int_keys(fspec) }.min(SIFT_BOUND_COMPS as i32);
    kr.nbound_keys = nb as u8;
    // SAFETY: `plan_p` points to a valid `SiftKeyPlan`.
    let (pcols, rcol) = unsafe { ((*plan_p).prefix_cols, (*plan_p).range_col) };
    if kr.nbound_keys > 1 && (pcols > 1 || (pcols == 1 && rcol)) {
        kr.bound_plan = plan;
        let nb_us = usize::from(kr.nbound_keys);
        kr.bound_flags[..nb_us].copy_from_slice(&fr.spec.sort_flags[..nb_us]);
    }
}

pub(crate) mod ext;
pub use ext::*;
