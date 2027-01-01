use crate::abi::spec::{
    CSiftAggExt, CSiftAggSpec, CSiftAggXDim, CSiftAggXElem, SIFT_AGG_XELEM_COLS, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
use crate::abi::vec::SVEC_I64;
use crate::common::agg_class_of_oid;
use crate::consts::SAGG_C_TEXT;
use crate::par::wordsink::SAGG_SRC_ATTR;
use crate::pg::externs::work_mem;
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::unnest::plan::sift_agg_elem_late;
use crate::win::datebin::CSiftWinxSpec;
use crate::win::partsort::CSiftWinPsSpec;
use crate::win::stream_abi::{CSiftWinFrame, CSiftWindowSpec};
use core::ffi::{CStr, c_char, c_int};
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLD_NOIMAGE, SIFT_COLD_SHAPE, SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_INT,
    SIFT_COLS_STR, SIFT_COLT_VARLENA,
};
pub use sift_abi::ffi::CSiftColDef;
use sift_abi::pg::{INT8OID, NUMERICOID, TEXTOID};
use sift_agg_exec::unnest::leaf::{
    LEAF_HELD_OIDS, date_is_month_start, elem_fn_oid, extract_unit_month_inv, image_arr_kind, month_unit_by_name,
    number_cast_read, numeric_cmp_op, path_has_hash_key, path_is_present, path_matches_map_group,
    path_matches_member_leaf, path_matches_unnest_group, unnest_input_of_joins, win_decode_frame_bits,
};
use sift_agg_exec::unnest::plan::{leaf_holds_type, month_unit_stride, shift_date, shift_interval_ok};
use sift_pg_base::abi::consts::{SAGG_SRC_ELEM, SIFT_AGG_ELEM_VATT, SIFT_AGG_SCALE_DATUM};
pub type CSiftColSchema = sift_pg_base::abi::shared_types::CSiftColSchema<CSiftColDef>;
/// C-ABI mirror of `SiftAggLeaves` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
sift_pg_base::from_zeros!(CSiftAggWinx);
/// C-ABI mirror of `SiftAggWindowSpec` (`src/agg/par/ffi.h`).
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
sift_pg_base::from_zeros!(CSiftAggWindowSpec);
#[inline]
unsafe fn opt_cstr_bytes<'a>(p: *const c_char) -> Option<&'a [u8]> {
    if p.is_null() { None } else { Some(unsafe { CStr::from_ptr(p) }.to_bytes()) }
}
#[inline]
const fn interval_is_finite(iv: &CPgInterval) -> bool {
    !((iv.month == i32::MAX && iv.day == i32::MAX && iv.time == i64::MAX)
        || (iv.month == i32::MIN && iv.day == i32::MIN && iv.time == i64::MIN))
}
/* ---- 1. Direct exports for jsonb.c & array_elem.c (0 C lines!) ---- */
#[inline]
fn leaf_holds_ref(typid: u32, typmod: i32, col: &CSiftColDef) -> bool {
    leaf_holds_type(
        typid,
        typmod,
        col.kind as u32,
        i32::from(col.lane),
        col.flags as u32,
        col.store as u32,
        col.col_type as u32,
    )
}
#[inline]
fn leaf_oid_ref(col: &CSiftColDef) -> u32 {
    LEAF_HELD_OIDS.into_iter().find(|&oid| leaf_holds_ref(oid, -1, col)).unwrap_or(0)
}
pub fn sift_agg_leaf_holds(typid: u32, typmod: i32, col: &CSiftColDef) -> bool {
    leaf_holds_ref(typid, typmod, col)
}
pub fn sift_agg_leaf_oid(col: &CSiftColDef) -> u32 {
    leaf_oid_ref(col)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_elem_vatt_col(attno: c_int, typid: u32) -> CSiftAggCol {
    let elem = attno >= SIFT_AGG_ELEM_VATT && attno < SIFT_AGG_ELEM_VATT + (SIFT_AGG_XELEM_COLS as i32);
    CSiftAggCol {
        attno,
        typid,
        scale: if elem && typid == NUMERICOID { SIFT_AGG_SCALE_DATUM } else { 0 },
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
/// Validated slice view of the leaves belonging to one attribute in `CSiftAggLeaves`.
struct AttLeaves<'a> {
    first: c_int,
    slice: &'a [CSiftColDef],
    all: &'a [CSiftColDef],
    is_json: bool,
}
impl<'a> AttLeaves<'a> {
    unsafe fn from_leaves(lv: &'a CSiftAggLeaves, att: c_int) -> Option<Self> {
        if att < 0 || lv.schema.is_null() || lv.first.is_null() || lv.nleaves.is_null() {
            return None;
        }
        unsafe {
            let au = att as usize;
            let first = *lv.first.add(au);
            let n = (*lv.nleaves.add(au)).max(0) as usize;
            let schema = &*lv.schema;
            let all = schema.cols();
            let f = first.max(0) as usize;
            let end = f.saturating_add(n).min(all.len());
            let slice = if f <= end { &all[f..end] } else { &[] };
            let is_json = !lv.json.is_null() && *lv.json.add(au);
            Some(Self { first, slice, all, is_json })
        }
    }
    fn iter(&self) -> impl Iterator<Item = (c_int, &'a CSiftColDef)> {
        let base = self.first;
        self.slice.iter().enumerate().map(move |(off, d)| (base + off as c_int, d))
    }
    fn col(&self, idx: c_int) -> Option<&'a CSiftColDef> {
        (idx >= 0).then(|| self.all.get(idx as usize)).flatten()
    }
    fn col_path(&self, d: &CSiftColDef) -> Option<&'a [u8]> {
        // SAFETY: `d.path` inside a schema leaf is null or a live NUL-terminated C string.
        unsafe { opt_cstr_bytes(d.path) }
    }
}
fn find_map_group(lv: &AttLeaves<'_>, att: c_int, key_opt: Option<&[u8]>) -> c_int {
    if !lv.is_json {
        return -1;
    }
    for (i, d) in lv.iter() {
        if i32::from(d.attno) == att && d.kind == SIFT_COLK_GROUP && path_matches_map_group(lv.col_path(d), key_opt) {
            return i;
        }
    }
    -1
}
pub unsafe extern "C" fn sift_agg_unnest_group_of(r: *const CSiftAggLeaves, att: c_int, key: *const c_char) -> c_int {
    let (Some(lv), key_opt) =
        (unsafe { (r.as_ref().and_then(|lv| AttLeaves::from_leaves(lv, att)), opt_cstr_bytes(key)) })
    else {
        return -1;
    };
    let mut group: c_int = -1;
    for (i, d) in lv.iter() {
        if i32::from(d.attno) == att && d.kind == SIFT_COLK_GROUP && path_matches_unnest_group(lv.col_path(d), key_opt)
        {
            group = i;
        }
    }
    group
}
pub unsafe fn sift_agg_unnest_member_leaf(r: &CSiftAggLeaves, att: c_int, group: c_int, name: &CStr) -> c_int {
    let Some(lv) = (unsafe { AttLeaves::from_leaves(r, att) }) else {
        return -1;
    };
    let name_b = name.to_bytes();
    for (i, d) in lv.iter() {
        if i32::from(d.attno) == att && i32::from(d.parent) == group && path_matches_member_leaf(lv.col_path(d), name_b)
        {
            return i;
        }
    }
    -1
}
fn seed_map_elem(
    lv: &AttLeaves<'_>,
    el: &mut CSiftAggXElem,
    key_opt: Option<&[u8]>,
    att: c_int,
    need_val: bool,
) -> bool {
    let grp = find_map_group(lv, att, key_opt);
    if grp < 0 {
        return false;
    }
    let (mut kl, mut vl) = (-1, -1);
    for (i, d) in lv.iter() {
        if i32::from(d.attno) != att || i32::from(d.parent) != grp {
            continue;
        }
        if path_has_hash_key(lv.col_path(d)) {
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
    if !lv.col(kl).is_some_and(|c| leaf_holds_ref(TEXTOID, -1, c)) {
        return false;
    }
    el.group_leaf = grp;
    el.col_leaf[0] = kl;
    el.col_type[0] = TEXTOID;
    if !need_val {
        el.ncols = 1;
        return true;
    }
    let void = lv.col(vl).map_or(0, leaf_oid_ref);
    if void == 0 {
        return false;
    }
    el.col_leaf[1] = vl;
    el.col_type[1] = void;
    el.ncols = 2;
    true
}
pub unsafe fn sift_rs_un_seed_each(
    r: &CSiftAggLeaves,
    el: &mut CSiftAggXElem,
    mkey: Option<&CStr>,
    att: c_int,
) -> bool {
    let Some(lv) = (unsafe { AttLeaves::from_leaves(r, att) }) else {
        return false;
    };
    seed_map_elem(&lv, el, mkey.map(CStr::to_bytes), att, true)
}
pub unsafe fn sift_rs_un_seed_object_keys(
    r: &CSiftAggLeaves,
    el: &mut CSiftAggXElem,
    mkey: Option<&CStr>,
    att: c_int,
) -> bool {
    let Some(lv) = (unsafe { AttLeaves::from_leaves(r, att) }) else {
        return false;
    };
    seed_map_elem(&lv, el, mkey.map(CStr::to_bytes), att, false)
}
pub unsafe fn sift_rs_un_seed_unnest_array(
    r: &CSiftAggLeaves,
    el: &mut CSiftAggXElem,
    elem_oid: u32,
    att: c_int,
    is_table: bool,
) -> bool {
    let Some(lv) = (unsafe { AttLeaves::from_leaves(r, att) }) else {
        return false;
    };
    let cls = agg_class_of_oid(elem_oid);
    el.group_leaf = -1;
    el.col_leaf[0] = -1;
    for (i, d) in lv.iter() {
        if i32::from(d.attno) == att && d.kind == SIFT_COLK_GROUP {
            el.group_leaf = i;
        }
    }
    if el.group_leaf >= 0 {
        let want_store = if cls == SAGG_C_TEXT { SIFT_COLS_STR } else { SIFT_COLS_INT };
        for (i, d) in lv.iter() {
            if i32::from(d.attno) == att
                && i32::from(d.parent) == el.group_leaf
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
    el.col_leaf[0] >= 0 || (!is_table && el.group_leaf < 0 && seed_image_elems(&lv, el, elem_oid, att))
}
pub unsafe fn sift_rs_un_present_leaf(r: &CSiftAggLeaves, att: c_int) -> c_int {
    let Some(lv) = (att > 0).then(|| unsafe { AttLeaves::from_leaves(r, att) }).flatten() else {
        return -1;
    };
    let mut leaf: c_int = -1;
    for (i, d) in lv.iter() {
        if i32::from(d.attno) == att && path_is_present(lv.col_path(d)) {
            leaf = i;
        }
    }
    leaf
}
pub fn sift_rs_un_number_cast_read(funcid: u32) -> u32 {
    number_cast_read(funcid)
}
pub fn sift_rs_un_each_kind_slot(el: &mut CSiftAggXElem) -> c_int {
    let e = &mut *el;
    if e.group_leaf < 0 {
        return -1;
    }
    let nc = e.ncols.max(0) as usize;
    let at = e.col_kind[2.min(nc)..nc].iter().position(|&k| k).map_or(nc, |off| 2 + off);
    if at == nc {
        if nc == SIFT_AGG_XELEM_COLS {
            return -1;
        }
        e.col_leaf[at] = e.col_leaf[1];
        e.col_type[at] = INT8OID;
        e.col_kind[at] = true;
        e.ncols += 1;
    }
    at as i32
}
pub fn sift_agg_elem_fn_oid(elem_fn: u32) -> u32 {
    elem_fn_oid(elem_fn)
}
pub unsafe fn sift_agg_elems_leaf(r: &CSiftAggLeaves, att: c_int, group: c_int) -> c_int {
    let Some(lv) = (unsafe { AttLeaves::from_leaves(r, att) }) else {
        return -1;
    };
    let Some(gpath) = lv.col(group).and_then(|c| lv.col_path(c)) else {
        return -1;
    };
    for (i, d) in lv.iter() {
        if i32::from(d.attno) == att
            && i32::from(d.parent) == group
            && d.kind == SIFT_COLK_SCALAR
            && lv.col_path(d) == Some(gpath)
        {
            return i;
        }
    }
    -1
}
fn seed_image_elems(lv: &AttLeaves<'_>, out: &mut CSiftAggXElem, elem: u32, att: c_int) -> bool {
    let kind = image_arr_kind(elem);
    if kind == 0 {
        return false;
    }
    for (i, d) in lv.iter() {
        if i32::from(d.attno) == att
            && d.col_type == SIFT_COLT_VARLENA
            && d.lane == 0
            && (d.flags & (SIFT_COLD_SHAPE | SIFT_COLD_NOIMAGE | SIFT_COLD_LOSSY)) == 0
        {
            let prev = *out;
            *out = CSiftAggXElem::zero();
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
pub fn sift_agg_unnest_cardinality(lens: &[u32], valid: Option<&[u64]>, values: &mut [i64]) -> CSiftVec {
    let values = &mut values[..lens.len()];
    for (dst, &src) in values.iter_mut().zip(lens) {
        *dst = src as i64;
    }
    unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            r#type: SVEC_I64,
            len: lens.len() as u16,
            data: values.as_mut_ptr().cast(),
            valid: valid.map_or(core::ptr::null_mut(), |s| s.as_ptr().cast_mut()),
            all_valid: valid.is_none(),
            dense: true,
            ..Default::default()
        })
        .unwrap_or_else(|_| CSiftVec::empty_typed(SVEC_I64))
    }
}
/* ---- 2. Direct exports for late.c, month_shift.c, elem_quals.c, cells_two_dead.c ---- */
pub fn sift_agg_late_col(x: &CSiftAggExt, src: u32, slot: c_int) -> bool {
    src == SAGG_SRC_ELEM && sift_agg_elem_late(&x.elem, slot)
}
pub fn sift_agg_late_key(x: &CSiftAggExt, dim: &CSiftAggXDim, k: c_int) -> bool {
    if k < 0 || (k as usize) >= SIFT_STAR_MAX_KEYS {
        return false;
    }
    let ku = k as usize;
    dim.kx[ku] == 0 && sift_agg_late_col(x, dim.fsrc[ku], dim.fslot[ku])
}
pub fn sift_agg_month_unit_stride(unit: u32) -> i64 {
    month_unit_stride(unit)
}
pub fn sift_agg_shift_interval_ok(v: &CPgInterval) -> bool {
    shift_interval_ok(interval_is_finite(v), v.time, v.day, v.month)
}
pub unsafe extern "C" fn sift_agg_shift_date(d0: i32, iv: *const CPgInterval, out: *mut i32) -> bool {
    unsafe {
        if iv.is_null() {
            return false;
        }
        let v = &*iv;
        let Some(res) = shift_date(d0, interval_is_finite(v), v.time, v.day, v.month) else {
            return false;
        };
        sift_pg_base::guard::write_opt(out, res);
        true
    }
}
pub fn sift_rs_un_month_unit_by_name(name: &CStr, out: &mut u32) -> bool {
    let Some(u) = month_unit_by_name(name.to_bytes()) else {
        return false;
    };
    *out = u;
    true
}
pub fn sift_rs_un_extract_unit_month_inv(name: &CStr) -> bool {
    extract_unit_month_inv(name.to_bytes())
}
pub fn sift_rs_un_date_is_month_start(d: i32) -> bool {
    date_is_month_start(d)
}
pub fn sift_rs_un_numeric_cmp_op(fid: u32, swapped: bool, op_out: &mut u32) -> bool {
    let Some(op) = numeric_cmp_op(fid, swapped) else {
        return false;
    };
    *op_out = op;
    true
}
pub fn sift_rs_un_input_of_joins(xe: &CSiftAggExt) -> bool {
    let nd = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
    let modes: [u32; SIFT_STAR_MAX_DIMS] = core::array::from_fn(|i| xe.dim[i].mode);
    unnest_input_of_joins(&modes[..nd])
}
pub unsafe fn sift_agg_two_dim_deferred(sp: &CSiftAggSpec, nsources: c_int) -> c_int {
    if nsources != 1 || sp.ext.is_null() || sp.derived_list_preagg == 0 || sp.rows {
        return -1;
    }
    unsafe {
        if !(*sp.ext).unnest {
            return -1;
        }
        crate::host::sift_agg_two_dead_left_dim(sp.ext)
    }
}
/* ---- 3. Direct exports for win/runner.c and win/window.c ---- */
pub unsafe fn sift_agg_window_partsort(spec: *mut CSiftAggWindowSpec, in_spec: *const CSiftAggInput) {
    if spec.is_null() || in_spec.is_null() {
        return;
    }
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
        let n_ord = sp.win.n_ord.max(0) as usize;
        let part_slots = crate::guard::opt_slice_mut(sp.part_slot, n_part.max(1));
        for (&sl, &coll) in part_slots[..n_part].iter().zip(crate::guard::opt_slice(sp.part_collid, n_part)) {
            ps.collid[sl as usize] = coll;
        }
        let ords = crate::guard::opt_slice_mut(ps.ord.cast_mut(), n_ord);
        for (ord_k, &coll) in ords.iter_mut().zip(crate::guard::opt_slice(sp.ord_collid, n_ord)) {
            let sl = ord_k.slot as usize;
            ord_k.typid = inp.col[sl].typid;
            ord_k.collid = coll;
            ps.collid[sl] = coll;
        }
        ps.n_part = sp.win.n_part;
        if n_part > 0 {
            crate::guard::opt_slice_mut(ps.part_slot.cast_mut(), n_part).copy_from_slice(&part_slots[..n_part]);
        }
        ps.n_ord = sp.win.n_ord;
        ps.max_bytes = (work_mem.max(0) as u64) * 1024 / 4;
        let keep = if sp.win.topk.active
            && !sp.win.funcs.is_null()
            && crate::guard::opt_slice(sp.win.funcs, (sp.win.topk.func as usize) + 1)[sp.win.topk.func as usize].kind
                == 0
        {
            sp.win.topk.k as u64
        } else {
            0
        };
        ps.keep = keep;
        part_slots[0] = ps.ncols;
        sp.win.n_part = 1;
        for (j, slot) in crate::guard::opt_slice_mut(sp.ord_slot, n_ord).iter_mut().enumerate() {
            *slot = ps.ncols + 1 + (j as i32);
        }
        if !sp.winx.is_null() {
            (*sp.winx).spec.n_part = 1;
            (*sp.winx).spec.n_ord = sp.win.n_ord;
        }
    }
}
pub fn sift_rs_win_decode_frame_bits(fbits: c_int, start_off: i64, end_off: i64, fr_out: &mut CSiftWinFrame) -> bool {
    let (has_frame, mode, start_kind, end_kind, exclude) = win_decode_frame_bits(fbits);
    if has_frame {
        *fr_out = CSiftWinFrame { mode, start_kind, end_kind, start_off, end_off, exclude };
    }
    has_frame
}
