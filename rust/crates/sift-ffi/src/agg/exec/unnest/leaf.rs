//! Direct C-ABI exports and thin bridges for `src/agg/unnest/{jsonb,array_elem,late,
//! month_shift,elem_quals,cells_two_dead}.c` and `src/agg/win/{runner,window}.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_agg_exec::unnest_leaf`.

use crate::agg::exec::par::wordsink::SAGG_SRC_ATTR;
use crate::agg2_planner_ffi::star_intersect::SAGG_SRC_ELEM;
use crate::pg::externs::work_mem;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLD_LOSSY;
use sift_abi::col::SIFT_COLD_NOIMAGE;
use sift_abi::col::SIFT_COLD_SHAPE;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLT_VARLENA;
use sift_abi::pg::INT8OID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TEXTOID;

use sift_agg_exec::unnest_leaf::{
    LEAF_HELD_OIDS, date_is_month_start, elem_fn_oid, extract_unit_month_inv, image_arr_kind,
    month_unit_by_name, number_cast_read, numeric_cmp_op, path_has_hash_key, path_is_present,
    path_matches_map_group, path_matches_member_leaf, path_matches_unnest_group,
    unnest_input_of_joins, win_decode_frame_bits, win_encode_frame_bits, win_finish_total_cost,
};
use sift_agg_exec::unnest_plan::{
    leaf_holds_type, month_unit_stride, shift_date, shift_interval_ok,
};

use crate::agg::exec::abi::agg::CSiftAggInput;
use crate::agg::exec::abi::spec::{
    CSiftAggExt, CSiftAggSpec, CSiftAggXDim, CSiftAggXElem, SIFT_AGG_XELEM_COLS,
    SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
use crate::agg::exec::abi::vec::{CSiftVec, SVEC_I64};
use crate::agg::exec::unnest::plan::sift_agg_elem_late;
use crate::agg::exec::vexpr::expr_str::CSiftAggCol;
use crate::agg::exec::win::datebin::CSiftWinxSpec;
use crate::agg::exec::win::partsort::CSiftWinPsSpec;
use crate::agg::exec::win::stream_abi::{CSiftWinFrame, CSiftWindowSpec};
use crate::agg::exec::{common::agg_class_of_oid, consts::SAGG_C_TEXT};
use crate::agg2_planner_ffi::CSiftArrayLayout;

use crate::abi::consts::SIFT_AGG_ELEM_VATT;
use crate::abi::consts::SIFT_AGG_SCALE_DATUM;

pub use sift_abi::ffi::CSiftColDef;

/// C-ABI mirror of `SiftColSchema` (`src/col/api/schema.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColSchema {
    pub ncols: c_int,
    pub ngroups: c_int,
    pub contain: bool,
    pub wide: bool,
    pub kinds: bool,
    pub connected: bool,
    pub coded: bool,
    pub scoped: bool,
    pub cols: *mut CSiftColDef,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub hash: u32,
}

/// C-ABI mirror of `SiftAggLeaves` (`src/agg/plan/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggLeaves {
    pub schema: *const CSiftColSchema,
    pub first: *const c_int,
    pub nleaves: *const c_int,
    pub json: *const bool,
}

/// C-ABI mirror of PG `Interval` (`datatype/timestamp.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPgInterval {
    pub time: i64,
    pub day: i32,
    pub month: i32,
}

/// C-ABI mirror of `SiftAggWinx` (`src/agg/win/x_glue.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggWinx {
    pub spec: CSiftWinxSpec,
    pub arg_slot: *mut c_int,
    pub arg_typid: *mut u32,
    pub res_typid: *mut u32,
}

/// C-ABI mirror of `SiftAggWindowSpec` (`src/agg/win/window.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggWindowSpec {
    pub indexoid: u32,
    pub rti: u32,
    pub win: CSiftWindowSpec,
    pub part_slot: *mut c_int,
    pub ord_slot: *mut c_int,
    pub arg_slot: *mut c_int,
    pub arg2_slot: *mut c_int,
    pub arg_typid: *mut u32,
    pub res_typid: *mut u32,
    pub arg_scale: *mut i16,
    pub part_collid: *mut u32,
    pub ord_collid: *mut u32,
    pub winx: *mut CSiftAggWinx,
    pub partsort: bool,
    pub regroup: bool,
    pub empty: bool,
    pub ps: CSiftWinPsSpec,
}

#[inline]
unsafe fn opt_cstr_bytes<'a>(p: *const c_char) -> Option<&'a [u8]> {
    if p.is_null() {
        None
    } else {
        // SAFETY: caller provides a valid NUL-terminated C string.
        Some(unsafe { CStr::from_ptr(p) }.to_bytes())
    }
}

#[inline]
const fn interval_is_finite(iv: &CPgInterval) -> bool {
    !((iv.month == i32::MAX && iv.day == i32::MAX && iv.time == i64::MAX)
        || (iv.month == i32::MIN && iv.day == i32::MIN && iv.time == i64::MIN))
}

/* ---- 1. Direct exports for jsonb.c & array_elem.c (0 C lines!) ---- */

/// Direct C-ABI export of `sift_agg_leaf_holds` (`src/agg/unnest/jsonb.h`).
///
/// # Safety
/// `d` must point to a valid `SiftColDef`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_leaf_holds(
    typid: u32,
    typmod: i32,
    d: *const CSiftColDef,
) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: `d` is valid.
    let col = unsafe { &*d };
    leaf_holds_type(
        typid,
        typmod,
        col.kind as u32,
        col.lane as c_int,
        col.flags as u32,
        col.store as u32,
        col.col_type as u32,
    )
}

/// Direct C-ABI export of `sift_agg_leaf_oid` (`src/agg/unnest/jsonb.h`).
///
/// # Safety
/// `d` must point to a valid `SiftColDef`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_leaf_oid(d: *const CSiftColDef) -> u32 {
    if d.is_null() {
        return 0;
    }
    for oid in LEAF_HELD_OIDS {
        // SAFETY: `d` is valid.
        if unsafe { sift_agg_leaf_holds(oid, -1, d) } {
            return oid;
        }
    }
    0
}

/// Direct C-ABI export of `sift_agg_elem_vatt_col` (`src/agg/unnest/jsonb.h`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_elem_vatt_col(attno: c_int, typid: u32) -> CSiftAggCol {
    let elem =
        attno >= SIFT_AGG_ELEM_VATT && attno < SIFT_AGG_ELEM_VATT + (SIFT_AGG_XELEM_COLS as c_int);
    CSiftAggCol {
        attno,
        typid,
        scale: if elem && typid == NUMERICOID {
            SIFT_AGG_SCALE_DATUM
        } else {
            0
        },
        collid: 0,
        src: if elem { SAGG_SRC_ELEM } else { SAGG_SRC_ATTR },
        dim: 0,
        slot: if elem { attno - SIFT_AGG_ELEM_VATT } else { 0 },
        derive: 0,
        jleaf: 0,
        jmember: 0,
        jtype: false,
        jsonb_cast: false,
        jint: false,
    }
}

#[inline]
unsafe fn att_leaf_range(
    lv: &CSiftAggLeaves,
    att: c_int,
) -> (*mut CSiftColDef, core::ops::Range<c_int>) {
    // SAFETY: caller guarantees `lv` covers `att`.
    unsafe {
        let first = *lv.first.add(att as usize);
        let n = *lv.nleaves.add(att as usize);
        ((*lv.schema).cols, first..(first + n))
    }
}

#[inline]
unsafe fn find_map_group(lv: &CSiftAggLeaves, att: c_int, mkey: *const c_char) -> c_int {
    // SAFETY: caller guarantees `lv` covers `att` and `mkey` is null or C string.
    unsafe {
        if !*lv.json.add(att as usize) {
            return -1;
        }
        let (cols, range) = att_leaf_range(lv, att);
        let key_opt = opt_cstr_bytes(mkey);
        for i in range {
            let d = &*cols.add(i as usize);
            if (d.attno as c_int) == att
                && d.kind == SIFT_COLK_GROUP
                && path_matches_map_group(opt_cstr_bytes(d.path), key_opt)
            {
                return i;
            }
        }
        -1
    }
}

/// Direct C-ABI export of `sift_agg_unnest_group_of` (`src/agg/unnest/jsonb.h`).
///
/// # Safety
/// `r` and its schema/arrays must be valid for `att`; `key` is null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unnest_group_of(
    r: *const CSiftAggLeaves,
    att: c_int,
    key: *const c_char,
) -> c_int {
    if r.is_null() || att < 0 {
        return -1;
    }
    // SAFETY: `r`, `r.schema`, `r.first`, `r.nleaves` cover `att`.
    unsafe {
        let (cols, range) = att_leaf_range(&*r, att);
        let key_opt = opt_cstr_bytes(key);
        let mut group: c_int = -1;
        for i in range {
            let d = &*cols.add(i as usize);
            if (d.attno as c_int) == att
                && d.kind == SIFT_COLK_GROUP
                && path_matches_unnest_group(opt_cstr_bytes(d.path), key_opt)
            {
                group = i;
            }
        }
        group
    }
}

/// Direct C-ABI export of `sift_agg_unnest_member_leaf` (`src/agg/unnest/jsonb.h`).
///
/// # Safety
/// `r` must be valid for `att`; `name` must be NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unnest_member_leaf(
    r: *const CSiftAggLeaves,
    att: c_int,
    group: c_int,
    name: *const c_char,
) -> c_int {
    if r.is_null() || name.is_null() || att < 0 {
        return -1;
    }
    // SAFETY: `r` covers `att` and `name` is NUL-terminated.
    unsafe {
        let (cols, range) = att_leaf_range(&*r, att);
        let name_b = CStr::from_ptr(name).to_bytes();
        for i in range {
            let d = &*cols.add(i as usize);
            if (d.attno as c_int) == att
                && (d.parent as c_int) == group
                && path_matches_member_leaf(opt_cstr_bytes(d.path), name_b)
            {
                return i;
            }
        }
        -1
    }
}

unsafe fn seed_map_elem(
    r: *const CSiftAggLeaves,
    e: *mut CSiftAggXElem,
    mkey: *const c_char,
    att: c_int,
    need_val: bool,
) -> bool {
    if r.is_null() || e.is_null() || att < 0 {
        return false;
    }
    // SAFETY: `r` covers `att` and `e` is writable.
    unsafe {
        let lv = &*r;
        let grp = find_map_group(lv, att, mkey);
        if grp < 0 {
            return false;
        }
        let (cols, range) = att_leaf_range(lv, att);
        let mut kl: c_int = -1;
        let mut vl: c_int = -1;
        for i in range {
            let d = &*cols.add(i as usize);
            if (d.attno as c_int) != att || (d.parent as c_int) != grp {
                continue;
            }
            if path_has_hash_key(opt_cstr_bytes(d.path)) {
                kl = i;
                if !need_val {
                    break;
                }
            } else if need_val {
                if vl < 0 {
                    vl = i;
                } else {
                    return false;
                }
            }
        }
        if kl < 0 || !sift_agg_leaf_holds(TEXTOID, -1, cols.add(kl as usize)) {
            return false;
        }
        let el = &mut *e;
        el.group_leaf = grp;
        el.col_leaf[0] = kl;
        el.col_type[0] = TEXTOID;
        if !need_val {
            el.ncols = 1;
            return true;
        }
        if vl < 0 {
            return false;
        }
        let void = sift_agg_leaf_oid(cols.add(vl as usize));
        if void == 0 {
            return false;
        }
        el.col_leaf[1] = vl;
        el.col_type[1] = void;
        el.ncols = 2;
        true
    }
}

/// Seeds `jsonb_each` / `jsonb_each_text` leaves (`seed_each` in `src/agg/unnest/jsonb.c`).
///
/// # Safety
/// `r` and `e` must be valid; `mkey` is null or NUL-terminated.
pub(crate) unsafe fn sift_rs_un_seed_each(
    r: *const CSiftAggLeaves,
    e: *mut CSiftAggXElem,
    mkey: *const c_char,
    att: c_int,
) -> bool {
    // SAFETY: forwarded to `seed_map_elem`.
    unsafe { seed_map_elem(r, e, mkey, att, true) }
}

/// Seeds `jsonb_object_keys` leaf (`seed_object_keys` in `src/agg/unnest/jsonb.c`).
///
/// # Safety
/// `r` and `e` must be valid; `mkey` is null or NUL-terminated.
pub(crate) unsafe fn sift_rs_un_seed_object_keys(
    r: *const CSiftAggLeaves,
    e: *mut CSiftAggXElem,
    mkey: *const c_char,
    att: c_int,
) -> bool {
    // SAFETY: forwarded to `seed_map_elem`.
    unsafe { seed_map_elem(r, e, mkey, att, false) }
}

/// Seeds `unnest(array)` leaves (`seed_unnest_array` in `src/agg/unnest/jsonb.c`).
///
/// # Safety
/// `r` and `e` must be valid.
pub(crate) unsafe fn sift_rs_un_seed_unnest_array(
    r: *const CSiftAggLeaves,
    e: *mut CSiftAggXElem,
    elem_oid: u32,
    att: c_int,
    is_table: bool,
) -> bool {
    if r.is_null() || e.is_null() || att < 0 {
        return false;
    }
    // SAFETY: `r` covers `att` and `e` is writable.
    unsafe {
        let lv = &*r;
        let first = *lv.first.add(att as usize);
        let n = *lv.nleaves.add(att as usize);
        let cols = (*lv.schema).cols;
        let cls = agg_class_of_oid(elem_oid);
        let el = &mut *e;
        el.group_leaf = -1;
        el.col_leaf[0] = -1;
        for i in first..(first + n) {
            let d = &*cols.add(i as usize);
            if (d.attno as c_int) == att && d.kind == SIFT_COLK_GROUP {
                el.group_leaf = i;
            }
        }
        if el.group_leaf >= 0 {
            let want_store = if cls == SAGG_C_TEXT {
                SIFT_COLS_STR
            } else {
                SIFT_COLS_INT
            };
            for i in first..(first + n) {
                let d = &*cols.add(i as usize);
                if (d.attno as c_int) == att
                    && (d.parent as c_int) == el.group_leaf
                    && d.kind == SIFT_COLK_SCALAR
                    && d.lane == 0
                    && (d.flags & SIFT_COLD_LOSSY) == 0
                    && d.store == want_store
                {
                    el.col_leaf[0] = i;
                }
            }
        }
        el.col_type[0] = elem_oid;
        el.ncols = 1;
        el.col_leaf[0] >= 0
            || (!is_table && el.group_leaf < 0 && sift_agg_image_elems_seed(r, e, elem_oid, att))
    }
}

/// Finds the `#present` leaf for attribute `att` (`sift_agg_unnest_doc_leaf`).
///
/// # Safety
/// `r` must be valid for `att`.
pub(crate) unsafe fn sift_rs_un_present_leaf(r: *const CSiftAggLeaves, att: c_int) -> c_int {
    if r.is_null() || att <= 0 {
        return -1;
    }
    // SAFETY: `r` covers `att`.
    unsafe {
        let lv = &*r;
        let first = *lv.first.add(att as usize);
        let n = *lv.nleaves.add(att as usize);
        let cols = (*lv.schema).cols;
        let mut leaf: c_int = -1;
        for i in first..(first + n) {
            let d = &*cols.add(i as usize);
            if (d.attno as c_int) == att && path_is_present(opt_cstr_bytes(d.path)) {
                leaf = i;
            }
        }
        leaf
    }
}

/// Maps `funcid` to `SiftAggValueRead` (`number_cast_read` in `jsonb.c`).
pub(crate) fn sift_rs_un_number_cast_read(funcid: u32) -> u32 {
    number_cast_read(funcid)
}

/// Adds or finds the kind slot for `jsonb_each` (`sift_agg_each_kind_slot` core).
///
/// # Safety
/// `el` must be valid mutable `SiftAggXElem`.
pub(crate) unsafe fn sift_rs_un_each_kind_slot(el: *mut CSiftAggXElem) -> c_int {
    if el.is_null() {
        return -1;
    }
    // SAFETY: `el` is valid mutable `SiftAggXElem`.
    unsafe {
        let e = &mut *el;
        if e.group_leaf < 0 {
            return -1;
        }
        let mut at = 2usize;
        let nc = e.ncols.max(0) as usize;
        while at < nc && !e.col_kind[at] {
            at += 1;
        }
        if at == nc {
            if nc == SIFT_AGG_XELEM_COLS {
                return -1;
            }
            e.col_leaf[at] = e.col_leaf[1];
            e.col_type[at] = INT8OID;
            e.col_kind[at] = true;
            e.ncols += 1;
        }
        at as c_int
    }
}

/// Direct C-ABI export of `sift_agg_elem_fn_oid` (`src/agg/unnest/jsonb.h`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_elem_fn_oid(elem_fn: u32) -> u32 {
    elem_fn_oid(elem_fn)
}

/// Direct C-ABI export of `sift_agg_elems_leaf` (`src/agg/unnest/jsonb.h`).
///
/// # Safety
/// `r` must be valid for `att` and `group`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_elems_leaf(
    r: *const CSiftAggLeaves,
    att: c_int,
    group: c_int,
) -> c_int {
    if r.is_null() || att < 0 || group < 0 {
        return -1;
    }
    // SAFETY: `r` covers `att` and `group`.
    unsafe {
        let lv = &*r;
        let cols = (*lv.schema).cols;
        let gpath = opt_cstr_bytes((*cols.add(group as usize)).path);
        let first = *lv.first.add(att as usize);
        let n = *lv.nleaves.add(att as usize);
        for i in first..(first + n) {
            let d = &*cols.add(i as usize);
            if (d.attno as c_int) != att {
                continue;
            }
            if (d.parent as c_int) == group
                && d.kind == SIFT_COLK_SCALAR
                && opt_cstr_bytes(d.path) == gpath
                && gpath.is_some()
            {
                return i;
            }
        }
        -1
    }
}

/// Direct C-ABI export of `sift_agg_image_elems_seed` (`src/agg/unnest/jsonb.h`).
///
/// # Safety
/// `r` and `e` must be valid.
pub unsafe extern "C" fn sift_agg_image_elems_seed(
    r: *const CSiftAggLeaves,
    e: *mut CSiftAggXElem,
    elem: u32,
    att: c_int,
) -> bool {
    let kind = image_arr_kind(elem);
    if kind == 0 || r.is_null() || e.is_null() || att < 0 {
        return false;
    }
    // SAFETY: `r` covers `att` and `e` is writable.
    unsafe {
        let lv = &*r;
        let first = *lv.first.add(att as usize);
        let n = *lv.nleaves.add(att as usize);
        let cols = (*lv.schema).cols;
        for i in first..(first + n) {
            let d = &*cols.add(i as usize);
            if (d.attno as c_int) != att {
                continue;
            }
            if d.col_type == SIFT_COLT_VARLENA
                && d.lane == 0
                && (d.flags & (SIFT_COLD_SHAPE | SIFT_COLD_NOIMAGE | SIFT_COLD_LOSSY)) == 0
            {
                let prev = *e;
                ptr::write_bytes(e, 0, 1);
                let out = &mut *e;
                out.r#fn = prev.r#fn;
                out.attno = prev.attno;
                out.r#type = prev.r#type;
                out.left = prev.left;
                out.image = kind;
                out.group_leaf = i;
                out.ncols = 1;
                out.col_leaf[0] = i;
                out.col_type[0] = elem;
                return true;
            }
        }
        false
    }
}

/// Direct C-ABI export of `sift_agg_unnest_cardinality` (`src/agg/unnest/array_len.h`).
///
/// # Safety
/// `layout` and `values[..layout.n_parents]` must be valid; `valid` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unnest_cardinality(
    layout: *const CSiftArrayLayout,
    valid: *const u64,
    values: *mut i64,
) -> CSiftVec {
    // SAFETY: caller provides valid `layout` and `values` buffer.
    unsafe {
        let lay = &*layout;
        let n = lay.n_parents as usize;
        let lens = slice::from_raw_parts(lay.lengths, n);
        let vals = slice::from_raw_parts_mut(values, n);
        for (dst, &src) in vals.iter_mut().zip(lens.iter()) {
            *dst = src as i64;
        }
        let mut v = core::mem::MaybeUninit::<CSiftVec>::zeroed().assume_init();
        v.r#type = SVEC_I64;
        v.len = lay.n_parents as u16;
        v.data = values.cast();
        v.valid = valid.cast_mut();
        v.all_valid = valid.is_null();
        v.dense = true;
        v
    }
}

/* ---- 2. Direct exports for late.c, month_shift.c, elem_quals.c, cells_two_dead.c ---- */

/// Direct C-ABI export of `sift_agg_late_col` (`src/agg/unnest/late.h`).
///
/// # Safety
/// `x` must point to a valid `SiftAggExt`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_late_col(x: *const CSiftAggExt, src: u32, slot: c_int) -> bool {
    if x.is_null() || src != SAGG_SRC_ELEM {
        return false;
    }
    // SAFETY: `x` is valid.
    unsafe { sift_agg_elem_late(ptr::addr_of!((*x).elem), slot) }
}

/// Direct C-ABI export of `sift_agg_late_key` (`src/agg/unnest/late.h`).
///
/// # Safety
/// `x` and `d` must be valid pointers with `k` in bounds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_late_key(
    x: *const CSiftAggExt,
    d: *const CSiftAggXDim,
    k: c_int,
) -> bool {
    if x.is_null() || d.is_null() || k < 0 || (k as usize) >= SIFT_STAR_MAX_KEYS {
        return false;
    }
    // SAFETY: `x` and `d` are valid.
    unsafe {
        let dim = &*d;
        let ku = k as usize;
        dim.kx[ku] == 0 && sift_agg_late_col(x, dim.fsrc[ku], dim.fslot[ku])
    }
}

/// Direct C-ABI export of `sift_agg_month_unit_stride` (`src/agg/unnest/cells.h`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_month_unit_stride(unit: u32) -> i64 {
    month_unit_stride(unit)
}

/// Direct C-ABI export of `sift_agg_shift_interval_ok` (`src/agg/unnest/cells.h`).
///
/// # Safety
/// `iv` must point to a valid `Interval`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_shift_interval_ok(iv: *const CPgInterval) -> bool {
    if iv.is_null() {
        return false;
    }
    // SAFETY: `iv` is valid.
    let v = unsafe { &*iv };
    shift_interval_ok(interval_is_finite(v), v.time, v.day, v.month)
}

/// Direct C-ABI export of `sift_agg_shift_date` (`src/agg/unnest/cells.h`).
///
/// # Safety
/// `iv` must be valid; `out` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_shift_date(
    d0: i32,
    iv: *const CPgInterval,
    out: *mut i32,
) -> bool {
    if iv.is_null() {
        return false;
    }
    // SAFETY: `iv` is valid.
    let v = unsafe { &*iv };
    let Some(res) = shift_date(d0, interval_is_finite(v), v.time, v.day, v.month) else {
        return false;
    };
    if !out.is_null() {
        // SAFETY: `out` is writable.
        unsafe { *out = res };
    }
    true
}

/// Maps `date_trunc` unit name to `SiftMonthUnit` (`match_month_trunc`).
///
/// # Safety
/// `name` must be NUL-terminated; `out` writable.
pub(crate) unsafe fn sift_rs_un_month_unit_by_name(name: *const c_char, out: *mut u32) -> bool {
    if name.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: `name` is a valid C string and `out` is writable.
    let Some(u) = month_unit_by_name(unsafe { CStr::from_ptr(name) }.to_bytes()) else {
        return false;
    };
    // SAFETY: `out` is writable.
    unsafe { *out = u };
    true
}

/// Checks whether an `EXTRACT`/`date_trunc` unit name is month-invariant.
///
/// # Safety
/// `name` must be NUL-terminated.
pub(crate) unsafe fn sift_rs_un_extract_unit_month_inv(name: *const c_char) -> bool {
    if name.is_null() {
        return false;
    }
    // SAFETY: `name` is a valid C string.
    extract_unit_month_inv(unsafe { CStr::from_ptr(name) }.to_bytes())
}

/// Checks whether PG `DateADT` `d` is the 1st of its month (`date_is_month_start`).
pub(crate) fn sift_rs_un_date_is_month_start(d: i32) -> bool {
    date_is_month_start(d)
}

/// Maps `numeric_*` comparison funcid to `SiftCmpOp` (`numeric_cmp_op` in `elem_quals.c`).
///
/// # Safety
/// `op_out` must be writable.
pub(crate) unsafe fn sift_rs_un_numeric_cmp_op(fid: u32, flip: bool, op_out: *mut u32) -> bool {
    let Some(op) = numeric_cmp_op(fid, flip) else {
        return false;
    };
    if !op_out.is_null() {
        // SAFETY: `op_out` is writable.
        unsafe { *op_out = op };
    }
    true
}

/// Checks `input_of_joins` directly on `const SiftAggExt *` (`elem_quals.c`).
///
/// # Safety
/// `x` must point to a valid `SiftAggExt`.
pub(crate) unsafe fn sift_rs_un_input_of_joins(x: *const CSiftAggExt) -> bool {
    if x.is_null() {
        return true;
    }
    // SAFETY: `x` is valid.
    let xe = unsafe { &*x };
    let nd = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as c_int) as usize;
    let modes: [u32; SIFT_STAR_MAX_DIMS] = core::array::from_fn(|i| xe.dim[i].mode);
    unnest_input_of_joins(&modes[..nd])
}

/// Direct C-ABI export of `sift_agg_two_dim_deferred` (`src/agg/unnest/cells_two.h`).
///
/// # Safety
/// `spec` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_two_dim_deferred(
    spec: *const CSiftAggSpec,
    nsources: c_int,
) -> c_int {
    if spec.is_null() || nsources != 1 {
        return -1;
    }
    // SAFETY: `spec` is valid.
    unsafe {
        let sp = &*spec;
        if sp.ext.is_null() || !(*sp.ext).unnest || sp.derived_list_preagg == 0 || sp.rows {
            return -1;
        }
        crate::unnest_pg::cells_two_dead::sift_agg_two_dead_left_dim(sp.ext)
    }
}

/* ---- 3. Direct exports for win/runner.c and win/window.c ---- */

/// Direct C-ABI export of `sift_agg_window_partsort` (`src/agg/win/window.h`).
///
/// # Safety
/// `spec` and `in_spec` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_window_partsort(
    spec: *mut CSiftAggWindowSpec,
    in_spec: *const CSiftAggInput,
) {
    if spec.is_null() || in_spec.is_null() {
        return;
    }
    // SAFETY: `spec` and `in_spec` are valid; `work_mem` is a PG GUC int.
    unsafe {
        let sp = &mut *spec;
        let inp = &*in_spec;
        let ps = &mut sp.ps;
        let ncols = inp.ncols.clamp(0, 64) as usize;
        ps.ncols = inp.ncols;
        for i in 0..ncols {
            ps.r#type[i] = inp.col[i].r#type;
            ps.scale[i] = inp.col[i].scale;
            ps.typid[i] = inp.col[i].typid;
        }
        let n_part = sp.win.n_part.max(0) as usize;
        for k in 0..n_part {
            let sl = *sp.part_slot.add(k) as usize;
            ps.collid[sl] = *sp.part_collid.add(k);
        }
        let n_ord = sp.win.n_ord.max(0) as usize;
        for k in 0..n_ord {
            let ord_k = &mut *ps.ord.cast_mut().add(k);
            let sl = ord_k.slot as usize;
            ord_k.typid = inp.col[sl].typid;
            ord_k.collid = *sp.ord_collid.add(k);
            ps.collid[sl] = *sp.ord_collid.add(k);
        }
        ps.n_part = sp.win.n_part;
        if n_part > 0 {
            ptr::copy_nonoverlapping(sp.part_slot, ps.part_slot.cast_mut(), n_part);
        }
        ps.n_ord = sp.win.n_ord;
        ps.max_bytes = (work_mem.max(0) as u64) * 1024 / 4;
        let keep = if sp.win.topk.active
            && !sp.win.funcs.is_null()
            && (*sp.win.funcs.add(sp.win.topk.func as usize)).kind == 0
        {
            sp.win.topk.k as u64
        } else {
            0
        };
        ps.keep = keep;
        *sp.part_slot = ps.ncols;
        sp.win.n_part = 1;
        for j in 0..n_ord {
            *sp.ord_slot.add(j) = ps.ncols + 1 + (j as c_int);
        }
        if !sp.winx.is_null() {
            (*sp.winx).spec.n_part = 1;
            (*sp.winx).spec.n_ord = sp.win.n_ord;
        }
    }
}

pub(crate) fn sift_rs_win_encode_frame_bits(
    has_frame: bool,
    mode: u32,
    start_kind: u32,
    end_kind: u32,
    exclude: u32,
) -> c_int {
    win_encode_frame_bits(has_frame, mode, start_kind, end_kind, exclude)
}

/// Decodes `fbits` + `(start_off, end_off)` into `SiftWinFrame` (`sift_agg_window_spec`).
///
/// # Safety
/// `fr_out` must be writable.
pub(crate) unsafe fn sift_rs_win_decode_frame_bits(
    fbits: c_int,
    start_off: i64,
    end_off: i64,
    fr_out: *mut CSiftWinFrame,
) -> bool {
    let (has_frame, mode, start_kind, end_kind, exclude) = win_decode_frame_bits(fbits);
    if has_frame && !fr_out.is_null() {
        // SAFETY: `fr_out` is writable.
        unsafe {
            *fr_out = CSiftWinFrame {
                mode,
                start_kind,
                end_kind,
                start_off,
                end_off,
                exclude,
            };
        }
    }
    has_frame
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_win_finish_total_cost(
    base_total: f64,
    out_rows: f64,
    rel_rows: f64,
    n_funcs: c_int,
    n_quals: c_int,
    part_mode: c_int,
    n_ord: c_int,
    whole_cost: f64,
    cpu_tuple_cost: f64,
    cpu_operator_cost: f64,
) -> f64 {
    win_finish_total_cost(
        base_total,
        out_rows,
        rel_rows,
        n_funcs,
        n_quals,
        part_mode,
        n_ord,
        whole_cost,
        cpu_tuple_cost,
        cpu_operator_cost,
    )
}
