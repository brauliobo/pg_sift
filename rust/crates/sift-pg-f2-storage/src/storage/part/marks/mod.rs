use crate::abi::consts::SIFT_KEY_BYTES_MAX;
use crate::f2::consts::{SIFT_KEY_SUBGRAN_ROWS, SIFT_KEYCOL_DESC};
use crate::f2::storage::abi::base::{
    CColDef, CColIn, CColPred, CCrcSecInput, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_NUM64,
    SIFT_CHINT_UUID, sift_f2d_part_read_sec_try,
};
use crate::f2::storage::abi::consts::{SIFT_CHINT_ASTEXT, SIFT_KEY_COLS_MAX, SIFT_MSTATS_JOINT_MAX};
use crate::f2::storage::abi::structs::{CSiftF2Rel, CSiftF2Store, CSiftKeyPlan};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::compact::dict::CDictEnc;
use crate::f2::storage::meta::key_marks::{HeldKeyMarks, SiftKeyMarksBuilder};
use crate::f2::storage::part::prune::{CF2KeySet, sift_f2_nan_passes};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT, SIFT_COL_CMP_NOTNULL, SIFT_COL_CMP_PREFIX,
};
use sift_abi::format::{SIFT_BOUND_COMPS, SIFT_PART_EXT_COL_STATS, SIFT_PART_EXT_KEY_MARKS};
use sift_abi::handles::SiftF2Rel;
use sift_pg_base::guard::opt_slice;
const SIFT_KEYCOL_NULLS_FIRST: u8 = 2;
use crate::abi::consts::SIFT_KK_INT8;
const SIFT_KK_FLOAT4: u8 = 5;
use crate::abi::consts::{SIFT_KK_FLOAT8, SIFT_KK_TEXT, SIFT_KK_UUID};
use crate::f2::consts::{SEC_COL_STATS, SEC_KEY_MARKS, SEC_MERGEABLE_STATS, SEC_TIME_DAYMASK, SIFT_KEY_PLAN_FULL};
use crate::f2::storage::abi::consts::{
    SIFT_KEY_PRED_EQ, SIFT_KEY_PRED_GE, SIFT_KEY_PRED_GT, SIFT_KEY_PRED_IN, SIFT_KEY_PRED_ISNULL, SIFT_KEY_PRED_LE,
    SIFT_KEY_PRED_LT, SIFT_KEY_PRED_NOTNULL, SIFT_KEY_PRED_PREFIX,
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
pub(crate) struct CKeyPred {
    col: u8,
    op: u8,
    nan: bool,
    _pad: u8,
    nvals: c_int,
    vals: *const CKeyVal,
}
#[derive(Debug)]
pub struct F2KeyMarksStream {
    spec: CKeySpec,
    sort_cols: [u16; SIFT_KEY_COLS_MAX],
    builder: *mut SiftKeyMarksBuilder,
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
use crate::f2::storage::build::granule_hooks::{
    sift_f2d_col_stats_granule, sift_f2d_part_key_marks_load_try, sift_f2d_seed_filter_apply_try,
};
use crate::f2::storage::build::hooks::{
    sift_f2d_key_marks_add, sift_f2d_key_plan_build, sift_f2d_ndv_add_bytes, sift_f2d_spec_int_keys,
    sift_key_tuple_cmp, sift_part_add_section,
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
pub fn sift_f2_key_spec(kinds: &[i32], hints: &[u8], flags: Option<&[u8]>, spec: &mut CKeySpec) -> bool {
    let mut s = CKeySpec { ncols: 0, key_bytes: SIFT_KEY_BYTES_MAX, cols: [CKeyCol::default(); SIFT_KEY_COLS_MAX] };
    let lim = kinds.len().min(SIFT_KEY_COLS_MAX);
    for (k, &kd) in kinds[..lim].iter().enumerate() {
        let ht = hints.get(k).copied().unwrap_or(0);
        let fl = flags.and_then(|f| f.get(k).copied()).unwrap_or(0);
        s.cols[k] = CKeyCol { kind: key_kind(kd, ht), flags: fl };
        s.ncols += 1;
    }
    *spec = s;
    s.ncols > 0
}
pub fn sift_f2_part_key_spec(ps: &sift_pg_base::abi::CSiftPartSpec, spec: &mut CKeySpec) -> bool {
    unsafe {
        let nsort = ps.nsort.max(0) as usize;
        let ncols = ps.ncols as usize;
        let kinds_p = opt_slice(ps.kinds, ncols);
        let hints_p = opt_slice(ps.hints, ncols);
        let mut kinds = [0i32; SIFT_KEY_COLS_MAX];
        let mut hints = [0u8; SIFT_KEY_COLS_MAX];
        let lim = nsort.min(SIFT_KEY_COLS_MAX);
        for (k, &col) in opt_slice(ps.sort_cols, lim).iter().enumerate() {
            let c = usize::from(col);
            kinds[k] = kinds_p[c];
            hints[k] = if !hints_p.is_empty() { hints_p[c] } else { 0 };
        }
        sift_f2_key_spec(&kinds[..lim], &hints[..lim], Some(&ps.sort_flags[..lim]), spec)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_rel_key_spec(f: *const SiftF2Rel, spec: *mut CKeySpec) -> bool {
    unsafe { sift_f2_part_key_spec(&(*f.cast::<CSiftF2Rel>()).spec, &mut *spec) }
}
pub unsafe extern "C" fn sift_f2_store_rel(s: *const u8) -> CSiftF2Rel {
    unsafe {
        let sr = &*s.cast::<CSiftF2Store>();
        CSiftF2Rel::from_store(sr)
    }
}
pub fn sift_f2_marks_cell_val(cr: &CColIn, row: c_int) -> CKeyVal {
    use sift_pg_base::guard::some_slice;
    unsafe {
        let (mut v, r) = (CKeyVal::default(), row as usize);
        if some_slice(cr.isnull, r + 1).is_some_and(|s| s[r]) {
            v.isnull = true;
            return v;
        }
        match cr.kind as u32 {
            SIFT_CELL_INT => {
                v.i = some_slice(cr.i, r + 1).map_or(0, |s| s[r]);
            }
            SIFT_CELL_F8 => {
                v.f = some_slice(cr.f, r + 1).map_or(0.0, |s| s[r]);
            }
            _ => {
                if let Some(s) = some_slice(cr.s, r + 1) {
                    v.p = s[r].cast::<u8>();
                    v.len = some_slice(cr.slen, r + 1).map_or(0, |sl| sl[r]);
                } else {
                    let dc = some_slice(cr.dcode, r + 1).map_or(0, |s| s[r] as usize);
                    let pd = &*cr.pdict;
                    v.p = some_slice(pd.p, dc + 1).map_or(ptr::null(), |s| s[dc].cast::<u8>());
                    v.len = some_slice(pd.len, dc + 1).map_or(0, |s| s[dc]);
                }
            }
        }
        v
    }
}
fn has_unorderable(c: &CColIn, nrows: usize) -> bool {
    unsafe {
        if !c.tag.is_null() && sift_pg_base::guard::opt_slice(c.tag, nrows).iter().any(|&t| t != 0) {
            return true;
        }
        if c.kind == (SIFT_CELL_F8 as i32) {
            let (nl, fv) = (opt_slice(c.isnull, nrows), opt_slice(c.f, nrows));
            for r in 0..nrows {
                if (nl.is_empty() || !nl[r]) && fv[r].is_nan() {
                    return true;
                }
            }
        }
        false
    }
}
fn granule_sorted(cols: &[CColIn], sort_cols: &[u16], spec: &CKeySpec, nrows: usize) -> bool {
    unsafe {
        if spec.ncols == 1
            && spec.cols[0].kind == SIFT_KK_INT8
            && (spec.cols[0].flags & (SIFT_KEYCOL_DESC | SIFT_KEYCOL_NULLS_FIRST)) == 0
        {
            let c = &cols[usize::from(sort_cols[0])];
            let (nl, iv) = (opt_slice(c.isnull, nrows), opt_slice(c.i, nrows));
            let (mut seen_null, mut prev, mut have) = (false, 0i64, false);
            for r in 0..nrows {
                if !nl.is_empty() && nl[r] {
                    seen_null = true;
                } else {
                    let v = iv[r];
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
                buf[cur][k] = sift_f2_marks_cell_val(&cols[usize::from(sort_cols[k])], r as c_int);
            }
            if r > 0
                && sift_key_tuple_cmp(
                    &*ptr::from_ref(spec).cast(),
                    sift_pg_base::guard::opt_slice(
                        (buf[(r - 1) & 1].as_ptr()).cast(),
                        usize::from(spec.ncols).min(SIFT_KEY_COLS_MAX),
                    ),
                    sift_pg_base::guard::opt_slice(
                        buf[cur].as_ptr().cast(),
                        usize::from(spec.ncols).min(SIFT_KEY_COLS_MAX),
                    ),
                ) > 0
            {
                return false;
            }
        }
        true
    }
}
pub unsafe extern "C" fn sift_f2_key_marks_begin(
    cols: *const u8,
    sort_cols: *const u16,
    sort_flags: *const u8,
    nsort: c_int,
) -> *mut F2KeyMarksStream {
    unsafe {
        let lim = (nsort.max(0) as usize).min(SIFT_KEY_COLS_MAX);
        let mut kinds = [0i32; SIFT_KEY_COLS_MAX];
        let mut hints = [0u8; SIFT_KEY_COLS_MAX];
        let mut sc = [0u16; SIFT_KEY_COLS_MAX];
        let cols_p = cols.cast::<CColIn>();
        for (k, &c) in sift_pg_base::guard::opt_slice(sort_cols, lim).iter().enumerate() {
            sc[k] = c;
            let cu = usize::from(c);
            let col = &sift_pg_base::guard::some_slice(cols_p, cu + 1).unwrap()[cu];
            kinds[k] = col.kind;
            hints[k] = col.hint;
        }
        let mut spec = CKeySpec::default();
        let flags_sl = (!sort_flags.is_null()).then(|| opt_slice(sort_flags, lim));
        if !sift_f2_key_spec(&kinds[..lim], &hints[..lim], flags_sl, &mut spec) {
            return ptr::null_mut();
        }
        let Some(builder) = crate::storage::meta::key_marks::sift_key_marks_begin(&*ptr::from_ref(&spec).cast(), true)
        else {
            return ptr::null_mut();
        };
        let builder = builder.into_raw();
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
pub unsafe extern "C" fn sift_f2_key_marks_enable_subgran(s: *mut F2KeyMarksStream, time_col: u16) {
    unsafe {
        if s.is_null() {
            return;
        }
        let sr = &mut *s;
        sr.subgran = true;
        sr.sub_time_col = time_col;
        crate::storage::meta::key_marks::sift_key_marks_enable_subgran(sr.builder.as_mut(), time_col);
    }
}
pub unsafe extern "C" fn sift_f2_key_marks_cap_subgran(s: *mut F2KeyMarksStream, max_sub_bytes: u64) {
    unsafe {
        if s.is_null() {
            return;
        }
        let sr = &*s;
        crate::storage::meta::key_marks::sift_key_marks_cap_subgran(sr.builder.as_mut(), max_sub_bytes);
    }
}
pub fn sift_f2_marks_add_granule_sub(
    b: Option<&mut SiftKeyMarksBuilder>,
    spec: &CKeySpec,
    key_cols: &[u16],
    time_col: c_int,
    gcols: &[CColIn],
    nrows: c_int,
) {
    let mut b = b;
    unsafe {
        let nc = usize::from(spec.ncols);
        let nr = nrows.max(0) as usize;
        for f0 in (0..nr).step_by(SIFT_KEY_SUBGRAN_ROWS as usize) {
            let f1 = (f0 + SIFT_KEY_SUBGRAN_ROWS as usize).min(nr);
            let mut sfirst = [CKeyVal::default(); SIFT_KEY_COLS_MAX];
            let mut slast = [CKeyVal::default(); SIFT_KEY_COLS_MAX];
            let mut tmin = i64::MAX;
            let mut tmax = i64::MIN;
            for k in 0..nc {
                let col = &gcols[usize::from(key_cols[k])];
                sfirst[k] = sift_f2_marks_cell_val(col, f0 as c_int);
                slast[k] = sift_f2_marks_cell_val(col, (f1 - 1) as c_int);
            }
            if time_col >= 0 {
                let tc = &gcols[time_col as usize];
                let iv = opt_slice(tc.i, nr);
                if !iv.is_empty() {
                    let (nl, tg) = (opt_slice(tc.isnull, nr), opt_slice(tc.tag, nr));
                    for r in f0..f1 {
                        if !nl.is_empty() && nl[r] {
                            continue;
                        }
                        if !tg.is_empty() && tg[r] != 0 {
                            tmin = i64::MIN;
                            tmax = i64::MAX;
                            break;
                        }
                        let v = iv[r];
                        tmin = tmin.min(v);
                        tmax = tmax.max(v);
                    }
                }
            }
            crate::f2::storage::meta::key_marks::sift_key_marks_add_sub(
                b.as_deref_mut(),
                opt_slice(sfirst.as_ptr().cast(), nc),
                opt_slice(slast.as_ptr().cast(), nc),
                tmin,
                tmax,
            );
        }
    }
}
pub unsafe extern "C" fn sift_f2_key_marks_add_granule(s: *mut F2KeyMarksStream, gcols: *const u8, nrows: c_int) {
    unsafe {
        if s.is_null() || nrows <= 0 {
            return;
        }
        let sr = &mut *s;
        if !sr.ok {
            return;
        }
        let (nc, nr) = (usize::from(sr.spec.ncols), nrows as usize);
        let gcols_p = gcols.cast::<CColIn>();
        let width = sr.sort_cols[..nc].iter().map(|&c| c as usize + 1).max().unwrap_or_default();
        let cols = opt_slice(gcols_p, width);
        for k in 0..nc {
            let col = &cols[usize::from(sr.sort_cols[k])];
            if has_unorderable(col, nr) {
                sr.ok = false;
                return;
            }
        }
        if !granule_sorted(cols, &sr.sort_cols[..nc], &sr.spec, nr) {
            sr.ok = false;
            return;
        }
        let mut first = [CKeyVal::default(); SIFT_KEY_COLS_MAX];
        let mut last = [CKeyVal::default(); SIFT_KEY_COLS_MAX];
        for k in 0..nc {
            let col = &cols[usize::from(sr.sort_cols[k])];
            first[k] = sift_f2_marks_cell_val(col, 0);
            last[k] = sift_f2_marks_cell_val(col, nrows - 1);
        }
        if sr.have_prev
            && sift_key_tuple_cmp(
                &*(&raw const sr.spec).cast(),
                sift_pg_base::guard::opt_slice(
                    sr.prev.as_ptr().cast(),
                    usize::from(sr.spec.ncols).min(SIFT_KEY_COLS_MAX),
                ),
                sift_pg_base::guard::opt_slice(
                    first.as_ptr().cast(),
                    usize::from(sr.spec.ncols).min(SIFT_KEY_COLS_MAX),
                ),
            ) > 0
        {
            sr.ok = false;
            return;
        }
        if sr.subgran {
            let tcol = c_int::from(sr.sub_time_col) - 1;
            let sub_width = if tcol >= 0 { width.max(tcol as usize + 1) } else { width };
            let sub_cols = opt_slice(gcols_p, sub_width);
            sift_f2_marks_add_granule_sub(sr.builder.as_mut(), &sr.spec, &sr.sort_cols[..nc], tcol, sub_cols, nrows);
        }
        sift_f2d_key_marks_add(sr.builder.as_mut(), &first[..nc], &last[..nc]);
        for (k, &lv) in last.iter().enumerate().take(nc) {
            sr.prev[k] = lv;
            if !lv.isnull && (sr.spec.cols[k].kind == SIFT_KK_TEXT || sr.spec.cols[k].kind == SIFT_KK_UUID) {
                sr.prev_str[k].clear();
                if lv.len > 0 && !lv.p.is_null() {
                    sr.prev_str[k].extend_from_slice(sift_pg_base::guard::opt_slice(lv.p, lv.len as usize));
                }
                sr.prev[k].p = sr.prev_str[k].as_ptr();
            }
        }
        sr.have_prev = true;
    }
}
pub unsafe extern "C" fn sift_f2_key_marks_finish(s: *mut F2KeyMarksStream, ng: c_int, len: *mut u64) -> *mut c_void {
    unsafe {
        let Some(sb) = sift_pg_base::guard::take_raw_box(s) else {
            return ptr::null_mut();
        };
        *len = 0;
        let Some(builder) = sift_pg_base::pg::PgBox::from_raw(sb.builder) else { return ptr::null_mut() };
        let Some(blob) = crate::storage::meta::key_marks::sift_key_marks_finish(builder) else {
            return ptr::null_mut();
        };
        if !sb.ok
            || crate::storage::meta::key_marks::sift_key_marks_verify(
                &blob,
                &*ptr::from_ref(&sb.spec).cast(),
                ng as u32,
            )
            .is_err()
        {
            return ptr::null_mut();
        }
        *len = blob.len() as u64;
        blob.leak().as_mut_ptr().cast()
    }
}
pub fn sift_part_key_marks<'a>(
    rel: &HostRel,
    part: &'a sift_pg_col::host::types::CSiftPart,
    f: &CSiftF2Rel,
) -> Option<&'a HeldKeyMarks> {
    sift_pg_base::pg::frame::pg_result_out_on(Some(rel), None, |out| {
        *out = sift_rs_part_key_marks(rel, part, f)?;
        Ok(())
    })
}
/// The key marks of a part, which live as long as the part.
pub fn sift_rs_part_key_marks<'p>(
    rel: &HostRel,
    part: &'p sift_pg_col::host::types::CSiftPart,
    f: &CSiftF2Rel,
) -> Result<Option<&'p HeldKeyMarks>, sift_host::SiftError> {
    let mut spec = CKeySpec::default();
    {
        if !sift_f2_part_key_spec(&f.spec, &mut spec) {
            return Ok(None);
        }
        sift_f2d_part_key_marks_load_try(rel, part, &spec)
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
pub unsafe extern "C" fn sift_f2_key_plan(
    f: *const SiftF2Rel,
    cols: *const u8,
    preds: *const CColPred,
    npreds: c_int,
    keys: *mut CF2KeySet,
    plan: *mut sift_pg_table::types::CSiftKeyPlan,
) {
    unsafe {
        let plan_p = plan.cast::<CSiftKeyPlan>();
        *plan_p = sift_pg_base::zero::FromZeros::new_zeroed();
        let initial = &mut *plan_p;
        initial.state = SIFT_KEY_PLAN_FULL;
        let mut spec = CKeySpec::default();
        if !sift_f2_rel_key_spec(f, &mut spec) {
            return;
        }
        let (kr, fr) = (&mut *keys, &*f.cast::<CSiftF2Rel>());
        let scols = fr.spec.sort_cols;
        let hints = fr.hints();
        let pslice = if npreds <= 0 || preds.is_null() {
            &[]
        } else {
            sift_pg_base::guard::opt_slice(preds, npreds.max(0) as usize)
        };
        let mut total = 0usize;
        let lead_col = if !scols.is_null() { c_int::from(*scols) } else { -1 };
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
            let mut col_idx = -1isize;
            for k in 0..nc {
                if c_int::from(opt_slice(scols, nc)[k]) == p.col {
                    col_idx = k as isize;
                }
            }
            if col_idx < 0 || (col_idx == 0 && kr.n_in_vals > 0) {
                continue;
            }
            let cdef = ptr::from_ref(
                &sift_pg_base::guard::some_slice(cols.cast::<CColDef>(), p.col as usize + 1).unwrap()[p.col as usize],
            )
            .cast();
            if (crate::host::bindings().agg.sift_f2_undecided)(cdef, ptr::from_ref(p).cast()) {
                continue;
            }
            let ckind = spec.cols[col_idx as usize].kind;
            let nan = hints.get(p.col as usize) == Some(&SIFT_CHINT_NUM64) && sift_f2_nan_passes(p.op);
            let start = vals.len();
            for &cv in sift_pg_base::guard::opt_slice(p.vals, p.nvals.max(0) as usize) {
                let mut kv = CKeyVal { isnull: cv.is_null(), ..CKeyVal::default() };
                if ckind == SIFT_KK_FLOAT8 || ckind == SIFT_KK_FLOAT4 {
                    kv.f = f64::from_bits(cv.v_bits);
                } else if ckind == SIFT_KK_TEXT || ckind == SIFT_KK_UUID {
                    kv.p = core::ptr::with_exposed_provenance::<u8>(cv.v_bits as usize);
                    kv.len = cv.len;
                } else {
                    kv.i = cv.i64_val();
                }
                vals.push(kv);
            }
            kp.push(CKeyPred { col: col_idx as u8, op, nan, _pad: 0, nvals: p.nvals, vals: start as *const CKeyVal });
        }
        for item in &mut kp {
            let off = item.vals as usize;
            item.vals = vals[off..].as_ptr();
        }
        let in_vals = if kr.n_in_vals > 0 {
            sift_pg_base::guard::opt_slice(kr.extra.in_vals, kr.n_in_vals as usize)
        } else {
            &[]
        };
        sift_f2d_key_plan_build(&spec, &kp, in_vals, &mut *plan.cast());
        let nb = sift_f2d_spec_int_keys(&fr.spec).min(SIFT_BOUND_COMPS as i32);
        kr.nbound_keys = nb as u8;
        let key_plan = &*plan_p;
        let (pcols, rcol) = (key_plan.prefix_cols, key_plan.range_col);
        if kr.nbound_keys > 1 && (pcols > 1 || (pcols == 1 && rcol)) {
            kr.bound_plan = plan.cast();
            let nb_us = usize::from(kr.nbound_keys);
            kr.bound_flags[..nb_us].copy_from_slice(&fr.spec.sort_flags[..nb_us]);
        }
    }
}
pub mod column_stats;
pub use column_stats::*;

sift_pg_base::from_zeros!(CKeyVal);
