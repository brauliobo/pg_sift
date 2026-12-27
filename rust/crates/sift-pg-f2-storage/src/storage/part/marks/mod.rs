//! Live C-ABI cutover for `src/col/f2/marks.c`.

use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL,
    SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NOTNULL, SIFT_COL_CMP_PREFIX,
};
use sift_abi::format::{SIFT_BOUND_COMPS, SIFT_PART_EXT_COL_STATS, SIFT_PART_EXT_KEY_MARKS};

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::{
    CColDef, CColIn, CColPred, CCrcSecInput, CPartHeaderData, SIFT_CELL_F8, SIFT_CELL_INT,
    SIFT_CELL_STR, SIFT_CHINT_NUM64, SIFT_CHINT_UUID, pg_alloc, pg_free,
    sift_f2d_part_read_sec_try, sift_f2d_part_section, sift_f2d_undecided,
};
use crate::f2::storage::abi::structs::{CSiftF2Rel, CSiftF2Store, CSiftKeyPlan};
use crate::f2::storage::common::{corrupt_err, err_from_buf};
use crate::f2::storage::compact::dict::CDictEnc;
use crate::f2::storage::part::prune::{CF2KeySet, sift_f2_nan_passes};

use crate::abi::consts::SIFT_KEY_BYTES_MAX;
use crate::f2::storage::abi::consts::SIFT_KEY_COLS_MAX;

use crate::f2::consts::SIFT_KEY_SUBGRAN_ROWS;
use crate::f2::storage::abi::consts::{SIFT_CHINT_ASTEXT, SIFT_MSTATS_JOINT_MAX};

use crate::f2::consts::SIFT_KEYCOL_DESC;
const SIFT_KEYCOL_NULLS_FIRST: u8 = 2;
use crate::abi::consts::SIFT_KK_INT8;
const SIFT_KK_FLOAT4: u8 = 5;
use crate::abi::consts::{SIFT_KK_FLOAT8, SIFT_KK_TEXT, SIFT_KK_UUID};
use crate::f2::consts::{
    SEC_COL_STATS, SEC_KEY_MARKS, SEC_MERGEABLE_STATS, SEC_TIME_DAYMASK, SIFT_KEY_PLAN_FULL,
};
use crate::f2::storage::abi::consts::{
    SIFT_KEY_PRED_EQ, SIFT_KEY_PRED_GE, SIFT_KEY_PRED_GT, SIFT_KEY_PRED_IN, SIFT_KEY_PRED_ISNULL,
    SIFT_KEY_PRED_LE, SIFT_KEY_PRED_LT, SIFT_KEY_PRED_NOTNULL, SIFT_KEY_PRED_PREFIX,
};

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

use crate::f2::storage::build::hooks::{
    sift_f2d_col_stats_finish, sift_f2d_col_stats_ndv, sift_f2d_col_stats_open,
    sift_f2d_col_stats_set_ndv_exact, sift_f2d_key_marks_add, sift_f2d_key_marks_add_sub,
    sift_f2d_key_marks_begin, sift_f2d_key_marks_cap_subgran, sift_f2d_key_marks_enable_subgran,
    sift_f2d_key_marks_finish, sift_f2d_key_marks_sound, sift_f2d_key_plan_build,
    sift_f2d_key_tuple_cmp, sift_f2d_ndv_add_bytes, sift_f2d_ndv_add_i64,
    sift_f2d_part_add_section, sift_f2d_spec_int_keys,
};

use crate::f2::storage::build::granule_hooks::{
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
pub unsafe fn sift_f2_key_spec(
    kinds: *const i32,
    hints: *const u8,
    flags: *const u8,
    n: c_int,
    spec: *mut CKeySpec,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut s = CKeySpec {
            ncols: 0,
            key_bytes: SIFT_KEY_BYTES_MAX,
            cols: [CKeyCol::default(); SIFT_KEY_COLS_MAX],
        };
        let lim = (n.max(0) as usize).min(SIFT_KEY_COLS_MAX);
        for (k, &kd) in sift_pg_base::guard::opt_slice(kinds, lim)
            .iter()
            .enumerate()
        {
            let ht = *hints.add(k);
            let fl = if !flags.is_null() { *flags.add(k) } else { 0 };
            s.cols[k] = CKeyCol {
                kind: key_kind(kd, ht),
                flags: fl,
            };
            s.ncols += 1;
        }
        *spec = s;
        s.ncols > 0
    }
}

/// # Safety
/// `ps` points to `SiftPartSpec`; `spec` is writable.
pub unsafe fn sift_f2_part_key_spec(
    ps: *const sift_pg_base::abi::CSiftPartSpec,
    spec: *mut CKeySpec,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let psr = &*ps;
        let nsort = psr.nsort.max(0) as usize;
        let kinds_p = psr.kinds;
        let scols = psr.sort_cols;
        let hints_p = psr.hints;
        let sflags = psr.sort_flags.as_ptr();
        let mut kinds = [0i32; SIFT_KEY_COLS_MAX];
        let mut hints = [0u8; SIFT_KEY_COLS_MAX];
        let lim = nsort.min(SIFT_KEY_COLS_MAX);
        for k in 0..lim {
            let c = usize::from(*scols.add(k));
            kinds[k] = *kinds_p.add(c);
            hints[k] = if !hints_p.is_null() {
                *hints_p.add(c)
            } else {
                0
            };
        }
        sift_f2_key_spec(kinds.as_ptr(), hints.as_ptr(), sflags, lim as c_int, spec)
    }
}

/// # Safety
/// `f` points to `SiftF2Rel`; `spec` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_rel_key_spec(f: *const c_void, spec: *mut CKeySpec) -> bool {
    // SAFETY: `f` points to a valid `SiftF2Rel`.
    unsafe { sift_f2_part_key_spec(ptr::from_ref(&(*f.cast::<CSiftF2Rel>()).spec), spec) }
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_store_rel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_rel(s: *const u8) -> CSiftF2Rel {
    let mut out: CSiftF2Rel = unsafe { core::mem::zeroed() };
    unsafe { sift_rs_f2_store_rel(s, (&raw mut out).cast()) };
    out
}

pub unsafe fn sift_rs_f2_store_rel(s: *const u8, out: *mut u8) {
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
pub unsafe fn sift_f2_marks_cell_val(c: *const c_void, row: c_int) -> CKeyVal {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut v = CKeyVal::default();
        let r = row as usize;
        let cr = &*c.cast::<CColIn>();
        if !cr.isnull.is_null() && *cr.isnull.add(r) {
            v.isnull = true;
            return v;
        }
        match cr.kind as u32 {
            SIFT_CELL_INT => {
                v.i = *cr.i.add(r);
            }
            SIFT_CELL_F8 => {
                v.f = *cr.f.add(r);
            }
            _ => {
                if !cr.s.is_null() {
                    v.p = (*cr.s.add(r)).cast::<u8>();
                    v.len = *cr.slen.add(r);
                } else {
                    let dc = (*cr.dcode.add(r)) as usize;
                    let pd = &*cr.pdict;
                    v.p = (*pd.p.add(dc)).cast::<u8>();
                    v.len = *pd.len.add(dc);
                }
            }
        }
        v
    }
}

fn has_unorderable(c: &CColIn, nrows: usize) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !c.tag.is_null() && slice::from_raw_parts(c.tag, nrows).iter().any(|&t| t != 0) {
            return true;
        }
        if c.kind == (SIFT_CELL_F8 as i32) {
            let nl = c.isnull;
            let fv = c.f;
            for r in 0..nrows {
                if (nl.is_null() || !*nl.add(r)) && (*fv.add(r)).is_nan() {
                    return true;
                }
            }
        }
        false
    }
}

unsafe fn granule_sorted(
    cols: *const CColIn,
    sort_cols: &[u16],
    spec: &CKeySpec,
    nrows: usize,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if spec.ncols == 1
            && spec.cols[0].kind == SIFT_KK_INT8
            && (spec.cols[0].flags & (SIFT_KEYCOL_DESC | SIFT_KEYCOL_NULLS_FIRST)) == 0
        {
            let c = &*cols.add(usize::from(sort_cols[0]));
            let nl = c.isnull;
            let iv = c.i;
            let mut seen_null = false;
            let mut prev = 0i64;
            let mut have = false;
            for r in 0..nrows {
                if !nl.is_null() && *nl.add(r) {
                    seen_null = true;
                } else {
                    let v = *iv.add(r);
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
                let col = cols.add(usize::from(sort_cols[k])).cast::<c_void>();
                buf[cur][k] = sift_f2_marks_cell_val(col, r as c_int);
            }
            if r > 0
                && sift_f2d_key_tuple_cmp(spec, buf[(r - 1) & 1].as_ptr(), buf[cur].as_ptr()) > 0
            {
                return false;
            }
        }
        true
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let lim = (nsort.max(0) as usize).min(SIFT_KEY_COLS_MAX);
        let mut kinds = [0i32; SIFT_KEY_COLS_MAX];
        let mut hints = [0u8; SIFT_KEY_COLS_MAX];
        let mut sc = [0u16; SIFT_KEY_COLS_MAX];
        let cols_p = cols.cast::<CColIn>();
        for (k, &c) in sift_pg_base::guard::opt_slice(sort_cols, lim)
            .iter()
            .enumerate()
        {
            sc[k] = c;
            let col = &*cols_p.add(usize::from(c));
            kinds[k] = col.kind;
            hints[k] = col.hint;
        }
        let mut spec = CKeySpec::default();
        if !sift_f2_key_spec(
            kinds.as_ptr(),
            hints.as_ptr(),
            sort_flags,
            lim as c_int,
            &mut spec,
        ) {
            return ptr::null_mut();
        }
        let builder = sift_f2d_key_marks_begin(&spec, true);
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
pub unsafe fn sift_f2_marks_add_granule_sub(
    b: *mut c_void,
    spec: *const CKeySpec,
    key_cols: *const u16,
    time_col: c_int,
    gcols: *const u8,
    nrows: c_int,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sr = &*spec;
        let nc = usize::from(sr.ncols);
        let nr = nrows.max(0) as usize;
        let gcols_p = gcols.cast::<CColIn>();
        let mut f0 = 0usize;
        while f0 < nr {
            let f1 = (f0 + SIFT_KEY_SUBGRAN_ROWS as usize).min(nr);
            let mut sfirst = [CKeyVal::default(); SIFT_KEY_COLS_MAX];
            let mut slast = [CKeyVal::default(); SIFT_KEY_COLS_MAX];
            let mut tmin = i64::MAX;
            let mut tmax = i64::MIN;
            for k in 0..nc {
                let c = usize::from(*key_cols.add(k));
                let col = gcols_p.add(c).cast::<c_void>();
                sfirst[k] = sift_f2_marks_cell_val(col, f0 as c_int);
                slast[k] = sift_f2_marks_cell_val(col, (f1 - 1) as c_int);
            }
            if time_col >= 0 {
                let tc = &*gcols_p.add(time_col as usize);
                let iv = tc.i;
                if !iv.is_null() {
                    let nl = tc.isnull;
                    let tg = tc.tag;
                    for r in f0..f1 {
                        if !nl.is_null() && *nl.add(r) {
                            continue;
                        }
                        if !tg.is_null() && *tg.add(r) != 0 {
                            tmin = i64::MIN;
                            tmax = i64::MAX;
                            break;
                        }
                        let v = *iv.add(r);
                        tmin = tmin.min(v);
                        tmax = tmax.max(v);
                    }
                }
            }
            sift_f2d_key_marks_add_sub(b, sfirst.as_ptr(), slast.as_ptr(), tmin, tmax);
            f0 += SIFT_KEY_SUBGRAN_ROWS as usize;
        }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if s.is_null() || nrows <= 0 {
            return;
        }
        let sr = &mut *s;
        if !sr.ok {
            return;
        }
        let nc = usize::from(sr.spec.ncols);
        let nr = nrows as usize;
        let gcols_p = gcols.cast::<CColIn>();
        for k in 0..nc {
            let col = &*gcols_p.add(usize::from(sr.sort_cols[k]));
            if has_unorderable(col, nr) {
                sr.ok = false;
                return;
            }
        }
        if !granule_sorted(gcols_p, &sr.sort_cols[..nc], &sr.spec, nr) {
            sr.ok = false;
            return;
        }
        let mut first = [CKeyVal::default(); SIFT_KEY_COLS_MAX];
        let mut last = [CKeyVal::default(); SIFT_KEY_COLS_MAX];
        for k in 0..nc {
            let col = gcols_p.add(usize::from(sr.sort_cols[k])).cast::<c_void>();
            first[k] = sift_f2_marks_cell_val(col, 0);
            last[k] = sift_f2_marks_cell_val(col, nrows - 1);
        }
        if sr.have_prev && sift_f2d_key_tuple_cmp(&sr.spec, sr.prev.as_ptr(), first.as_ptr()) > 0 {
            sr.ok = false;
            return;
        }
        if sr.subgran {
            sift_f2_marks_add_granule_sub(
                sr.builder,
                &sr.spec,
                sr.sort_cols.as_ptr(),
                c_int::from(sr.sub_time_col) - 1,
                gcols,
                nrows,
            );
        }
        sift_f2d_key_marks_add(sr.builder, first.as_ptr(), last.as_ptr());
        for (k, &lv) in last.iter().enumerate().take(nc) {
            sr.prev[k] = lv;
            if !lv.isnull
                && (sr.spec.cols[k].kind == SIFT_KK_TEXT || sr.spec.cols[k].kind == SIFT_KK_UUID)
            {
                sr.prev_str[k].clear();
                if lv.len > 0 && !lv.p.is_null() {
                    sr.prev_str[k].extend_from_slice(slice::from_raw_parts(lv.p, lv.len as usize));
                }
                sr.prev[k].p = sr.prev_str[k].as_ptr();
            }
        }
        sr.have_prev = true;
    }
}

/// # Safety
/// `s` is null or returned by `sift_f2_key_marks_begin`; consumes `s`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_key_marks_finish(
    s: *mut F2KeyMarksStream,
    ng: c_int,
    len: *mut u64,
) -> *mut c_void {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if s.is_null() {
            return ptr::null_mut();
        }
        let sb = Box::from_raw(s);
        let blob = sift_f2d_key_marks_finish(sb.builder, len);
        if !sb.ok {
            if !blob.is_null() {
                pg_free(blob);
            }
            *len = 0;
            return ptr::null_mut();
        }
        sift_f2d_key_marks_sound(blob, *len, &sb.spec, ng)
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_key_marks`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_part_key_marks`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_key_marks(
    p_0: *mut HostRel,
    p_1: *const sift_pg_col::host::types::CSiftPart,
    p_2: *const c_void,
) -> *const c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(p_0, core::ptr::null(), |out| {
            sift_rs_part_key_marks(p_0, p_1, p_2, out)
        })
    }
}

pub unsafe fn sift_rs_part_key_marks(
    rel: *mut HostRel,
    cpart: *const sift_pg_col::host::types::CSiftPart,
    f: *const c_void,
    km_out: *mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut spec = CKeySpec::default();
        if !sift_f2_rel_key_spec(f, &mut spec) {
            *km_out = ptr::null();
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_f2d_part_key_marks_load_try(rel, cpart.cast_mut(), &spec, km_out, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }
}

#[inline]
const fn key_op(op: i32) -> u8 {
    match op as u32 {
        SIFT_COL_CMP_EQ => SIFT_KEY_PRED_EQ,
        SIFT_COL_CMP_LT => SIFT_KEY_PRED_LT,
        SIFT_COL_CMP_LE => SIFT_KEY_PRED_LE,
        SIFT_COL_CMP_GT => SIFT_KEY_PRED_GT,
        SIFT_COL_CMP_GE => SIFT_KEY_PRED_GE,
        SIFT_COL_CMP_IN => SIFT_KEY_PRED_IN,
        SIFT_COL_CMP_PREFIX => SIFT_KEY_PRED_PREFIX,
        SIFT_COL_CMP_ISNULL => SIFT_KEY_PRED_ISNULL,
        SIFT_COL_CMP_NOTNULL => SIFT_KEY_PRED_NOTNULL,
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let plan_p = plan.cast::<CSiftKeyPlan>();

        ptr::write_bytes(plan_p, 0, 1);
        (*plan_p).state = SIFT_KEY_PLAN_FULL;

        let mut spec = CKeySpec::default();
        if !sift_f2_rel_key_spec(f, &mut spec) {
            return;
        }
        let (kr, fr) = (&mut *keys, &*f.cast::<CSiftF2Rel>());
        let fspec = ptr::from_ref(&fr.spec).cast::<c_void>();
        let scols = fr.spec.sort_cols;
        let hints = fr.hints.cast_const();
        let pslice = if npreds <= 0 || preds.is_null() {
            &[]
        } else {
            slice::from_raw_parts(preds, npreds as usize)
        };
        let mut total = 0usize;
        let lead_col = if !scols.is_null() {
            c_int::from(*scols)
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
                if c_int::from(*scols.add(k)) == p.col {
                    col_idx = k as isize;
                }
            }
            if col_idx < 0 || (col_idx == 0 && kr.n_in_vals > 0) {
                continue;
            }
            let cdef = (cols.cast::<CColDef>().add(p.col as usize)).cast::<c_void>();
            if sift_f2d_undecided(cdef, ptr::from_ref(p).cast::<c_void>()) {
                continue;
            }
            let ckind = spec.cols[col_idx as usize].kind;
            let nan = !hints.is_null()
                && *hints.add(p.col as usize) == SIFT_CHINT_NUM64
                && sift_f2_nan_passes(p.op);
            let start = vals.len();
            for &cv in sift_pg_base::guard::opt_slice(p.vals, p.nvals.max(0) as usize) {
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
            item.vals = vals_base.add(off);
        }
        let in_vals_ptr = if kr.n_in_vals > 0 {
            kr.extra.in_vals
        } else {
            ptr::null()
        };

        sift_f2d_key_plan_build(
            &spec,
            kp.as_ptr().cast::<c_void>(),
            kp.len() as c_int,
            in_vals_ptr,
            kr.n_in_vals,
            plan,
        );

        let nb = sift_f2d_spec_int_keys(fspec).min(SIFT_BOUND_COMPS as i32);
        kr.nbound_keys = nb as u8;
        let (pcols, rcol) = ((*plan_p).prefix_cols, (*plan_p).range_col);
        if kr.nbound_keys > 1 && (pcols > 1 || (pcols == 1 && rcol)) {
            kr.bound_plan = plan;
            let nb_us = usize::from(kr.nbound_keys);
            kr.bound_flags[..nb_us].copy_from_slice(&fr.spec.sort_flags[..nb_us]);
        }
    }
}

pub mod column_stats;
pub use column_stats::*;
