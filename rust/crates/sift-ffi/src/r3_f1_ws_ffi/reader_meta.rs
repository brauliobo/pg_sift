//! Live C-ABI cutover for `src/col/f1/reader_meta.c`.

use crate::guard::host_try;
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLD_ASTEXT;
use sift_abi::col::SIFT_COLD_DERIVED;
use sift_abi::col::SIFT_COLD_FOUND;
use sift_abi::col::SIFT_COLD_LOSSY;
use sift_abi::col::SIFT_COLD_NOIMAGE;
use sift_abi::col::SIFT_COLD_SCOPE;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::col::SIFT_COLS_F4;
use sift_abi::col::SIFT_COLS_F8;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLS_VAR;
use sift_abi::col::SIFT_COLT_INT8;
use sift_abi::col::SIFT_COLT_MONEY;
use sift_abi::col::SIFT_COLT_NUMERIC;
use sift_abi::col::SIFT_COLT_TIME;
use sift_abi::col::SIFT_COLT_TIMESTAMP;
use sift_abi::col::SIFT_COLT_TIMESTAMPTZ;
use sift_abi::pg::NAMEDATALEN;
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColDef;
use crate::ffi_guard;
use crate::flip2_f1::f1_limit;
use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcLeafC, SiftSrcStatsC};
use crate::r3_f1_bm_ffi::seg::SiftColLeafStatsC;
use crate::r3_f1_ws_ffi::abi::{
    SCL_ARRAY, SCL_OBJECT, SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SCV_I64, SIFT_COLSRC_MAX_LEAVES,
    SiftColLeafMemoC, col_ovf_bit, r3_a_col_att_expr_try, r3_a_col_index_meta_try,
    r3_a_def_arrlen_head, r3_a_def_arrlen_lane, r3_a_def_is_image, r3_a_def_lane_tested,
    r3_a_def_shape, r3_a_def_typid_try, r3_a_index_meta_copy_try, r3_a_inval_counter,
    r3_a_list_append_ptr_try, r3_a_list_append_str_try, r3_a_rel_oid, r3_a_tupdesc_attname,
    sift_col_plan_memo, sift_r3_mcxt_switch, sift_scope_time_leaf,
};
use crate::r3_f1_ws_ffi::abi_src::SiftColIndexStatsC;
use crate::r3_f1_ws_ffi::{invariant_err, pg_alloc};

#[derive(Default)]
struct LayoutMemoCache {
    plan: u64,
    entries: HashMap<u32, (u64, *mut SiftSrcLayoutC)>,
}

thread_local! {
    static LAYOUT_MEMO: RefCell<LayoutMemoCache> = RefCell::new(LayoutMemoCache::default());
}

#[inline]
unsafe fn leaf_wide(def: &SiftColDef) -> bool {
    // SAFETY: `def` is a valid `SiftColDef`.
    def.lane == 0 && (def.lanes > 0 || unsafe { r3_a_def_is_image(def) })
}

unsafe fn leaf_vtype(def: &SiftColDef) -> Result<c_int, SiftError> {
    // SAFETY: `def` is valid.
    if unsafe { leaf_wide(def) } {
        return Ok(SCV_CODE);
    }
    match def.store {
        SIFT_COLS_INT => {
            let is64 = matches!(
                def.col_type,
                SIFT_COLT_INT8
                    | SIFT_COLT_TIMESTAMP
                    | SIFT_COLT_TIMESTAMPTZ
                    | SIFT_COLT_NUMERIC
                    | SIFT_COLT_MONEY
                    | SIFT_COLT_TIME
            );
            Ok(if is64 { SCV_I64 } else { SCV_I32 })
        }
        SIFT_COLS_F4 | SIFT_COLS_F8 => Ok(SCV_F64),
        SIFT_COLS_STR => Ok(SCV_CODE),
        other => Err(invariant_err(format!(
            "sift: leaf of storage {other} has no column vector type"
        ))),
    }
}

#[inline]
unsafe fn leaf_hidden(def: &SiftColDef) -> bool {
    // SAFETY: `def` is valid.
    (def.lane > 0 && !unsafe { r3_a_def_arrlen_lane(def) }) || (def.flags & SIFT_COLD_FOUND) != 0
}

unsafe fn path_below(
    path_ptr: *const c_char,
    att_ptr: *const c_char,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `path_ptr` and `att_ptr` are NUL-terminated C strings.
    let path = unsafe { CStr::from_ptr(path_ptr).to_bytes() };
    // SAFETY: `att_ptr` is NUL-terminated.
    let att = unsafe { CStr::from_ptr(att_ptr).to_bytes() };
    if path.is_empty() {
        return Ok(ptr::null_mut());
    }
    if !path.starts_with(att) {
        return Err(invariant_err(format!(
            "sift: leaf path \"{}\" does not start with its attribute \"{}\"",
            String::from_utf8_lossy(path),
            String::from_utf8_lossy(att)
        )));
    }
    let mut keys: *mut c_void = ptr::null_mut();
    let mut cur = Vec::<u8>::new();
    let mut p = att.len();
    while p < path.len() {
        let ch = path[p];
        if ch == b'.'
            || (ch == b'-' && p + 1 < path.len() && path[p + 1] == b'>')
            || ch == b'['
            || ch == b'#'
        {
            if !cur.is_empty() {
                crate::guard::host_try(|eb| {
                    // SAFETY: `cur` bytes are valid; appends a PG String node.
                    unsafe {
                        r3_a_list_append_str_try(
                            keys,
                            cur.as_ptr().cast(),
                            cur.len(),
                            &mut keys,
                            eb,
                        )
                    }
                })?;
                cur.clear();
            }
            if ch == b'[' || ch == b'#' {
                break;
            }
            p += if ch == b'.' { 1 } else { 2 };
        } else if ch == b'*' {
            break;
        } else {
            cur.push(ch);
            p += 1;
        }
    }
    if !cur.is_empty() {
        crate::guard::host_try(|eb| {
            // SAFETY: `cur` bytes are valid; appends a PG String node.
            unsafe { r3_a_list_append_str_try(keys, cur.as_ptr().cast(), cur.len(), &mut keys, eb) }
        })?;
    }
    Ok(keys)
}

fn copy_cstr_buf(src: &[u8], dst: &mut [c_char; NAMEDATALEN]) {
    dst.fill(0);
    let n = src.len().min(NAMEDATALEN - 1);
    for (i, &b) in src[..n].iter().enumerate() {
        dst[i] = b as c_char;
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

unsafe fn pg_strdup_bytes(bytes: &[u8]) -> Result<*const c_char, SiftError> {
    // SAFETY: allocates in `CurrentMemoryContext`.
    let dst = unsafe { pg_alloc(ptr::null_mut(), bytes.len() + 1, 1, false)? } as *mut u8;
    // SAFETY: `dst` has `bytes.len() + 1` bytes.
    unsafe {
        if !bytes.is_empty() {
            ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        }
        *dst.add(bytes.len()) = 0;
    }
    Ok(dst.cast())
}

pub(crate) unsafe fn src_def_leaf_impl(
    cols: *const SiftColDef,
    i: c_int,
    desc: *const c_void,
    l: &mut SiftSrcLeafC,
) -> Result<(), SiftError> {
    // SAFETY: `cols` has at least `i + 1` elements.
    let def = unsafe { &*cols.add(i as usize) };
    // SAFETY: `desc` is a valid TupleDesc and `def.attno >= 1`.
    let att_ptr = unsafe { r3_a_tupdesc_attname(desc, c_int::from(def.attno)) };
    // SAFETY: `def.path` is NUL-terminated.
    let path_bytes = unsafe { CStr::from_ptr(def.path).to_bytes() };
    let is_map = if def.parent >= 0 {
        // SAFETY: `def.parent` indexes `cols`.
        let ppath = unsafe { CStr::from_ptr((*cols.add(def.parent as usize)).path).to_bytes() };
        contains_bytes(ppath, b".*")
    } else {
        false
    };

    l.id = c_int::from(def.id);
    l.attno = c_int::from(def.attno);
    l.parent = c_int::from(def.parent);
    // SAFETY: `def` is valid.
    l.typid = if unsafe { leaf_hidden(def) } {
        0
    } else {
        let mut t = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: `desc`, `def`, `t`, `eb` are valid.
            unsafe { r3_a_def_typid_try(desc, def, &mut t, eb) }
        })?;
        t
    };
    // SAFETY: `def` is valid.
    l.arrhead = unsafe { r3_a_def_arrlen_head(def) };
    l.noimage = l.arrhead && (def.flags & SIFT_COLD_NOIMAGE) != 0;
    // SAFETY: `def` is valid.
    l.arrlen = if unsafe { r3_a_def_arrlen_lane(def) } {
        c_int::from(def.lane)
    } else {
        0
    };
    // SAFETY: `def` is valid.
    l.wide = unsafe { leaf_wide(def) };
    // SAFETY: `def` is valid.
    l.shape = unsafe { r3_a_def_shape(def) };
    // SAFETY: `def` is valid.
    l.wtypid = if unsafe { r3_a_def_lane_tested(def) } {
        let mut t = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: `desc`, `def`, `t`, `eb` are valid.
            unsafe { r3_a_def_typid_try(desc, def, &mut t, eb) }
        })?;
        t
    } else {
        0
    };
    l.scale = c_int::from(def.scale);
    l.lossy = (def.flags & SIFT_COLD_LOSSY) != 0;
    l.astext = (def.flags & SIFT_COLD_ASTEXT) != 0;
    l.scope = (def.flags & SIFT_COLD_SCOPE) != 0;

    if def.kind == SIFT_COLK_GROUP {
        l.kind = if contains_bytes(path_bytes, b".*") {
            SCL_OBJECT
        } else {
            SCL_ARRAY
        };
        l.vtype = SCV_I32;
        // SAFETY: `def.path` and `att_ptr` are valid C strings.
        l.path = unsafe { path_below(def.path, att_ptr)? };
    } else {
        l.kind = SCL_SCALAR;
        let shape_lane = def.lane > 0
            && i >= c_int::from(def.lane)
            // SAFETY: `i - def.lane >= 0` indexes `cols`.
            && unsafe { r3_a_def_shape(cols.add((i - c_int::from(def.lane)) as usize)) != 0 };
        l.vtype = if def.store == SIFT_COLS_VAR || shape_lane {
            SCV_I64
        } else {
            // SAFETY: `def` is valid.
            unsafe { leaf_vtype(def)? }
        };
        l.lossy |= def.store == SIFT_COLS_VAR;
        if def.parent < 0 && (def.flags & SIFT_COLD_DERIVED) == 0 {
            // SAFETY: `def.path` and `att_ptr` are valid C strings.
            l.path = unsafe { path_below(def.path, att_ptr)? };
        } else if (def.flags & SIFT_COLD_SCOPE) != 0 {
            let mut list: *mut c_void = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: appends a single String node.
                unsafe {
                    r3_a_list_append_str_try(
                        list,
                        path_bytes.as_ptr().cast(),
                        path_bytes.len(),
                        &mut list,
                        eb,
                    )
                }
            })?;
            l.path = list;
        }
        if is_map {
            let nm: &[u8] = if contains_bytes(path_bytes, b"#key") {
                b"key"
            } else {
                b"value"
            };
            copy_cstr_buf(nm, &mut l.name);
        } else if let Some(pos) = find_bytes(path_bytes, b"[].") {
            copy_cstr_buf(&path_bytes[pos + 3..], &mut l.name);
        } else if contains_bytes(path_bytes, b"#present") {
            copy_cstr_buf(b"#present", &mut l.name);
        } else {
            l.name[0] = 0;
        }
    }
    l.colpath = if l.kind != SCL_SCALAR || !l.path.is_null() || l.parent >= 0 {
        // SAFETY: allocates in `CurrentMemoryContext`.
        unsafe { pg_strdup_bytes(path_bytes)? }
    } else {
        ptr::null()
    };
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_src_def_leaf(
    cols: *const SiftColDef,
    i: c_int,
    desc: *const c_void,
    l: *mut SiftSrcLeafC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { src_def_leaf_impl(cols, i, desc, &mut *l) }
    })
}

unsafe fn idx_layout_build(index: *mut c_void) -> Result<*mut SiftSrcLayoutC, SiftError> {
    let (mut heapoid, mut natts, mut ncols): (u32, c_int, c_int) = (0, 0, 0);
    let mut cols: *const SiftColDef = ptr::null();
    let mut tupdesc: *const c_void = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: `index` is a valid PG Relation.
        unsafe {
            r3_a_index_meta_copy_try(
                index,
                &mut heapoid,
                &mut natts,
                &mut ncols,
                &mut cols,
                &mut tupdesc,
                eb,
            )
        }
    })?;
    // SAFETY: allocates in `CurrentMemoryContext`.
    let lay =
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        unsafe { pg_alloc(ptr::null_mut(), size_of::<SiftSrcLayoutC>(), 8, true)? }
            as *mut SiftSrcLayoutC;
    // SAFETY: `lay` was just allocated.
    unsafe {
        (*lay).heapoid = heapoid;
        (*lay).natts = natts;
        let mut attexprs: *mut c_void = ptr::null_mut();
        for a in 1..=natts {
            let mut expr: *mut c_void = ptr::null_mut();
            host_try(|eb| r3_a_col_att_expr_try(index, a, &mut expr, eb))?;
            host_try(|eb| r3_a_list_append_ptr_try(attexprs, expr, &mut attexprs, eb))?;
        }
        (*lay).attexprs = attexprs;
        (*lay).nleaves = ncols;
        let leaf_arr = pg_alloc(
            ptr::null_mut(),
            (ncols.max(1) as usize) * size_of::<SiftSrcLeafC>(),
            8,
            true,
        )? as *mut SiftSrcLeafC;
        (*lay).leaf = leaf_arr;
        for i in 0..ncols {
            src_def_leaf_impl(cols, i, tupdesc, &mut *leaf_arr.add(i as usize))?;
        }
    }
    Ok(lay)
}

pub(crate) unsafe fn f1_idx_layout_impl(
    index: *mut c_void,
) -> Result<*mut SiftSrcLayoutC, SiftError> {
    let mut plan: u64 = 0;
    // SAFETY: queries planner memo context.
    let cx = unsafe { sift_col_plan_memo(&mut plan) };
    if cx.is_null() {
        // SAFETY: `index` is valid.
        return unsafe { idx_layout_build(index) };
    }
    // SAFETY: queries RelationGetRelid and SharedInvalidMessageCounter.
    let oid = unsafe { r3_a_rel_oid(index) };
    // SAFETY: infallible counter read.
    let inval = unsafe { r3_a_inval_counter() };

    if let Some(hit) = LAYOUT_MEMO.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.plan != plan {
            cache.entries.clear();
            cache.plan = plan;
            return None;
        }
        cache
            .entries
            .get(&oid)
            .and_then(|&(v, p)| if v == inval { Some(p) } else { None })
    }) {
        return Ok(hit);
    }

    // SAFETY: switches into `cx` and always restores `old` on both Ok and Err.
    let old = unsafe { sift_r3_mcxt_switch(cx) };
    // SAFETY: `index` is valid.
    let built = unsafe { idx_layout_build(index) };
    // SAFETY: restores caller memory context.
    unsafe { sift_r3_mcxt_switch(old) };
    let lay = built?;
    LAYOUT_MEMO.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.plan != plan {
            cache.entries.clear();
            cache.plan = plan;
        }
        cache.entries.insert(oid, (inval, lay));
    });
    Ok(lay)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_layout(
    index: *mut c_void,
    out: *mut *mut SiftSrcLayoutC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let lay = unsafe { f1_idx_layout_impl(index)? };
        // SAFETY: `out` is valid.
        unsafe { *out = lay };
        Ok(())
    })
}

#[inline]
unsafe fn max_layout_leaves() -> usize {
    // SAFETY: static NUL-terminated limit name.
    let lim = f1_limit(c"layout_leaves", SIFT_COLSRC_MAX_LEAVES as i64);
    (lim.max(0) as usize).min(SIFT_COLSRC_MAX_LEAVES)
}

/// Direct C-ABI export of `sift_src_leaf_stats`.
///
/// # Safety
/// `cols`, `ls`, `wovf`, `wjnull`, and `st` must be valid pointers for `ncols` leaves.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_src_leaf_stats(
    cols: *const SiftColDef,
    ncols: c_int,
    ls_base: *const c_void,
    wovf: *const bool,
    wjnull: *const bool,
    st: *mut SiftSrcStatsC,
) {
    // SAFETY: `max_layout_leaves` is infallible.
    let max_leaves = unsafe { max_layout_leaves() };
    let n = (ncols.max(0) as usize).min(max_leaves);
    // SAFETY: `st` is valid writable memory.
    let st = unsafe { &mut *st };

    let ls_arr = ls_base as *const SiftColLeafStatsC;

    for i in 0..n {
        // SAFETY: `cols[i]` and `ls_arr[i]` are valid.
        unsafe {
            let def = &*cols.add(i);
            let ls = &*ls_arr.add(i);

            let nonnull = ls.nvals - ls.nnull;
            st.ovf[i] = (ls.has_ovf || *wovf.add(i)) && def.col_type != SIFT_COLT_NUMERIC;
            st.nokinds[i] = ls.nokinds;
            st.null_frac[i] = if ls.nvals > 0.0 {
                (ls.nnull / ls.nvals).min(1.0)
            } else {
                0.0
            };
            st.rootless[i] = if ls.nvals > 0.0 {
                ls.rootless * ls.nnull / ls.nvals
            } else {
                ls.rootless
            };
            st.jnull[i] = ls.has_jnull || ls.nokinds || *wjnull.add(i);
            if def.kind == SIFT_COLK_GROUP {
                st.elems_per_row[i] = if ls.has_sum && ls.nvals > 0.0 {
                    ls.sum / ls.nvals
                } else {
                    0.0
                };
                if ls.has_range && ls.max >= ls.min {
                    st.min[i] = ls.min as f64;
                    st.max[i] = ls.max as f64;
                } else {
                    st.min[i] = 0.0;
                    st.max[i] = 0.0;
                }
                continue;
            }
            if ls.set_units > 0.0 {
                st.set_cover[i] = ls.set_units / ls.set_sampled;
                st.set_keys[i] = ls.set_keys / ls.set_units;
            }
            st.head_cover[i] = if ls.nunits > 0.0 {
                (ls.head_units / ls.nunits).min(1.0)
            } else {
                0.0
            };
            st.gord_free[i] = if ls.gord_rows + ls.gord_ends_rows > 0.0 {
                ls.gord_free_rows
            } else {
                0.0
            };
            st.gord_cover[i] = if ls.nvals > 0.0 {
                ((ls.gord_rows - ls.gord_grp_rows + ls.gord_ends_rows + st.gord_free[i]) / ls.nvals)
                    .min(1.0)
            } else {
                0.0
            };
            st.gord_coll[i] = ls.gord_coll;
            st.gord_group[i] = if ls.nvals > 0.0
                && ls.gord_grp_rows > 0.0
                && ls.gord_grp_rows + ls.gord_free_rows >= 0.9 * ls.nvals
            {
                ls.gord_gcol
            } else {
                -1
            };
            if def.store == SIFT_COLS_STR && !ls.inl {
                st.ndistinct[i] = nonnull.min(f64::from(ls.dict_n));
            } else if def.store == SIFT_COLS_INT && ls.has_range && nonnull > 0.0 && !leaf_wide(def)
            {
                let span = (ls.max as f64) - (ls.min as f64) + 1.0;
                st.ndistinct[i] = if span <= nonnull { span } else { 0.0 };
                st.min[i] = ls.min as f64;
                st.max[i] = ls.max as f64;
            }
        }
    }

    for i in 0..n {
        // SAFETY: `ls_arr[i]` and `cols[i]` are valid.
        unsafe {
            let ls = &*ls_arr.add(i);
            if st.ovf[i] && ls.novf > 0.0 {
                let parent = (*cols.add(i)).parent;
                let elems = if parent >= 0 {
                    st.elems_per_row[parent as usize].max(1.0)
                } else {
                    1.0
                };
                let share = if ls.ovf_vals > 0.0 {
                    (ls.ovf_slots / ls.ovf_vals * elems).min(1.0)
                } else {
                    1.0
                };
                st.unheld_rows[i] = st.nrows * (ls.novf / ls.nunits.max(1.0)) * share;
            }
        }
    }

    // stats_bygroup
    for j in 0..n {
        // SAFETY: `ls_arr[j]` and `ls_arr[giu]` are valid.
        unsafe {
            let ls_j = &*ls_arr.add(j);
            let gi = ls_j.gord_gcol;
            if ls_j.gord_grp_rows > 0.0 && gi >= 0 && (gi as usize) < n {
                let giu = gi as usize;
                let ls_g = &*ls_arr.add(giu);
                if ls_g.nnull == 0.0
                    && ls_j.gord_grp_rows + ls_j.gord_free_rows >= 0.999 * ls_g.nvals
                {
                    st.gord_bygroup[giu] = true;
                    if ls_j.gord_free_rows > st.gord_free[giu] {
                        st.gord_free[giu] = ls_j.gord_free_rows;
                    }
                }
            }
        }
    }
}

unsafe fn fetch_col_index_meta(
    index: *mut c_void,
) -> Result<
    (
        SiftColLeafMemoC,
        c_int,
        *const SiftColDef,
        SiftColIndexStatsC,
    ),
    SiftError,
> {
    let mut memo = SiftColLeafMemoC {
        leaves: ptr::null(),
        scope_leaves: ptr::null(),
    };
    let mut ncols: c_int = 0;
    let mut cols: *const SiftColDef = ptr::null();
    let mut stats = SiftColIndexStatsC::default();
    // SAFETY: `index` is valid; `stats` is 80-byte aligned `SiftColIndexStatsC`.
    host_try(|eb| unsafe {
        r3_a_col_index_meta_try(
            index,
            &mut memo,
            &mut ncols,
            &mut cols,
            (&mut stats as *mut SiftColIndexStatsC).cast::<[u8; 80]>(),
            eb,
        )
    })?;
    Ok((memo, ncols, cols, stats))
}

pub(crate) unsafe fn f1_idx_stats_impl(
    index: *mut c_void,
    st: *mut SiftSrcStatsC,
) -> Result<(), SiftError> {
    // SAFETY: `index` is valid.
    let (memo, ncols, cols, stats) = unsafe { fetch_col_index_meta(index)? };
    // SAFETY: zero-init `st`.
    unsafe { ptr::write_bytes(st, 0, 1) };
    // SAFETY: `st` is valid.
    let st_ref = unsafe { &mut *st };
    st_ref.nrows = stats.nrows as f64;
    st_ref.nunits = f64::from(stats.nunits);
    st_ref.bytes = stats.bytes as f64;
    st_ref.keyed_frac = stats.keyed_frac;
    st_ref.allvisible_frac = stats.allvisible_frac;
    st_ref.exact_frac = (1.0 - stats.keyed_frac) * stats.clean_frac
        + if stats.clean_frac >= 1.0 {
            stats.keyed_frac
        } else {
            0.0
        };

    // SAFETY: infallible limit query.
    let max_leaves = unsafe { max_layout_leaves() };
    let n = (ncols.max(0) as usize).min(max_leaves);
    let mut wovf = [false; SIFT_COLSRC_MAX_LEAVES];
    let mut wjnull = [false; SIFT_COLSRC_MAX_LEAVES];
    for i in 0..n {
        let bit = col_ovf_bit(i as c_int);
        wovf[i] = (stats.wbuf_ovf & bit) != 0;
        wjnull[i] = (stats.wbuf_jnull & bit) != 0;
    }
    // SAFETY: `cols`, `memo.leaves`, `wovf`, `wjnull`, `st` are valid.
    unsafe { sift_src_leaf_stats(cols, ncols, memo.leaves, wovf.as_ptr(), wjnull.as_ptr(), st) };
    for (i, wv) in wovf.iter().enumerate().take(n) {
        if *wv && st_ref.ovf[i] {
            st_ref.unheld_rows[i] += stats.wbuf_ovf_rows as f64;
        }
    }
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_stats(
    index: *mut c_void,
    st: *mut SiftSrcStatsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { f1_idx_stats_impl(index, st) }
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_scope_stats(
    index: *mut c_void,
    st: *mut SiftSrcStatsC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `index` is valid.
        let (memo, ncols, cols, stats) = unsafe { fetch_col_index_meta(index)? };
        if memo.scope_leaves.is_null() {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: zero-init `st`.
        unsafe { ptr::write_bytes(st, 0, 1) };
        let clean_frac = stats.clean_frac;
        // SAFETY: `st` and `cols` are valid.
        let st_ref = unsafe { &mut *st };
        st_ref.scope = true;
        // SAFETY: `cols` has `ncols` entries.
        let has_time = unsafe { sift_scope_time_leaf(cols, ncols) >= 0 };
        st_ref.exact_frac = if has_time || clean_frac >= 1.0 {
            clean_frac
        } else {
            0.0
        };
        let wovf = [false; SIFT_COLSRC_MAX_LEAVES];
        let wjnull = [false; SIFT_COLSRC_MAX_LEAVES];
        // SAFETY: `cols`, `memo.scope_leaves`, `wovf`, `wjnull`, `st` are valid.
        unsafe {
            sift_src_leaf_stats(
                cols,
                ncols,
                memo.scope_leaves,
                wovf.as_ptr(),
                wjnull.as_ptr(),
                st,
            );
            *out = true;
        }
        Ok(())
    })
}
