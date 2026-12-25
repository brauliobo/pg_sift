//! Split submodule of `pdl_pg::derived_bind`.

use super::*;

pub(crate) fn derived_choose_base_rs(
    heap: *mut c_void,
    index: *mut c_void,
    exclude: *mut c_void,
    required: bool,
    building: bool,
) -> Result<CDerivedBase, SiftError> {
    let ops = derived_ops_rs(index)?;
    let mut base_error: Option<String> = None;
    let mut reject = BaseReject::default();
    let pr = call_a(5, &[index], &[], &[8])?;
    let predicate = pr.u[0] as *mut c_void;
    let name = derived_base_name_ptr(index);
    let tbl_am = qa(1, ptr::null(), ptr::null(), 4) as u32;
    let col_am = qa(1, ptr::null(), ptr::null(), 3) as u32;
    let indexes = if rel_am(heap) != tbl_am {
        let il = call_a(4, &[heap], &[], &[0])?;
        il.u[0] as *mut c_void
    } else {
        ptr::null_mut()
    };
    let named = if !name.is_null() {
        derived_named_base_rs(heap, name)?
    } else {
        0
    };
    let pinned = derived_partition_base_rs(named, heap)?;
    let mut ancestor = ptr::null_mut();
    let mut ancestor_info = ptr::null_mut();
    let mut map = ptr::null_mut();
    let natts = rel_natts(heap);
    let req_bms = required_attrs(index)?;
    let mut cand = CDerivedBase {
        rel: ptr::null_mut(),
        store: ptr::null_mut(),
        leaf: palloc_pg(((natts + 1) as usize) * size_of::<i16>(), false)?.cast(),
        required: req_bms,
    };
    let mut best = CDerivedBase {
        rel: ptr::null_mut(),
        store: ptr::null_mut(),
        leaf: palloc_pg(((natts + 1) as usize) * size_of::<i16>(), false)?.cast(),
        required: req_bms,
    };
    if building && named != 0 && pinned == 0 {
        let hr = call_a(4, &[], &[u64::from(named)], &[1])?;
        let parent = rel_open_op(0, hr.u[0] as u32, PDL_ACCESS_SHARE_LOCK, true)?;
        ancestor = rel_open_op(2, named, PDL_ACCESS_SHARE_LOCK, false)?;
        let bi = call_a(5, &[ancestor], &[], &[5])?;
        ancestor_info = bi.u[0] as *mut c_void;
        let amap = call_a(5, &[heap, parent], &[], &[6])?;
        map = amap.u[0] as *mut c_void;
        rel_close_op(1, parent, PDL_ACCESS_SHARE_LOCK)?;
    }
    let mut matches = 0i32;
    let mut prefix = -1i32;
    if rel_am(heap) == tbl_am {
        cand.rel = heap;
        if name.is_null() && covering(heap, index, &mut cand, predicate, None)? {
            let err_p = if !(unsafe { (*ops).base_error }).is_null() {
                call_ops_base_error(ops, heap, index, &cand)?
            } else {
                ptr::null()
            };
            if err_p.is_null() {
                return Ok(cand);
            }
            base_error = Some(unsafe { cstr_to_str(err_p) }.to_owned());
        }
    } else {
        for i in 0..list_len(indexes) {
            let oid = list_nth_oid(indexes, i);
            if !name.is_null() && oid != pinned && ancestor.is_null() {
                continue;
            }
            let ex_m = call_c(7, &[exclude], &[u64::from(oid)], &[6, 6])?;
            if ex_m.u[0] != 0 {
                continue;
            }
            let am_a = call_a(4, &[], &[u64::from(oid)], &[2])?;
            if am_a.u[0] as u32 != col_am {
                continue;
            }
            let jm = call_a(5, &[], &[u64::from(oid)], &[19])?;
            if jm.u[0] != 0 {
                continue;
            }
            cand.rel = rel_open_op(6, oid, PDL_ACCESS_SHARE_LOCK, false)?;
            if cand.rel.is_null() {
                continue;
            }
            let anc_ok = if ancestor.is_null() {
                true
            } else {
                let ub = call_a(5, &[cand.rel, ancestor, ancestor_info, map], &[], &[4])?;
                ub.u[0] != 0
            };
            let want_rej = required && !name.is_null() && oid == pinned;
            if anc_ok
                && covering(
                    heap,
                    index,
                    &mut cand,
                    predicate,
                    if want_rej { Some(&mut reject) } else { None },
                )?
            {
                let why_p = if !(unsafe { (*ops).base_error }).is_null() {
                    call_ops_base_error(ops, heap, index, &cand)?
                } else {
                    ptr::null()
                };
                if !why_p.is_null() {
                    if base_error.is_none() {
                        base_error = Some(unsafe { cstr_to_str(why_p) }.to_owned());
                    }
                    derived_base_close_rs(&mut cand, heap)?;
                    continue;
                }
                let n = order_prefix(index, &cand);
                matches += 1;
                let better = if best.rel.is_null() || n > prefix {
                    true
                } else if n == prefix {
                    let cc = qa(2, cand.store.cast(), ptr::null(), 20) as i32;
                    let bc = qa(2, best.store.cast(), ptr::null(), 20) as i32;
                    cc < bc || (cc == bc && oid < rel_oid(best.rel))
                } else {
                    false
                };
                if better {
                    core::mem::swap(&mut best, &mut cand);
                    prefix = n;
                }
            }
            derived_base_close_rs(&mut cand, heap)?;
        }
    }
    if !ancestor.is_null() {
        let fm = call_a(5, &[map], &[], &[7])?;
        rel_close_op(3, ancestor, PDL_ACCESS_SHARE_LOCK)?;
    }
    if required && best.rel.is_null() {
        if let Some(be) = base_error {
            let am = match unsafe { (*ops).kind } {
                PDL_AM_PROJ => "sift_proj",
                PDL_AM_PREAGG => "sift_preagg",
                _ => "sift_scope",
            };
            ereport_err(
                PDL_ERR_INVALID_OBJ_DEF,
                &format!("unsupported {am} index definition"),
                Some(&be),
                None,
            )?;
        }
        if let Some(msg) = reject.msg {
            ereport_err(
                reject.code,
                &msg,
                reject.detail.as_deref(),
                reject.hint.as_deref(),
            )?;
        }
        let req_cols = required_columns(heap, best.required, ptr::null())?;
        ereport_err(
            PDL_ERR_INVALID_OBJ_DEF,
            &format!(
                "no covering Format 2 base for derived index \"{}\"",
                rel_name(index)
            ),
            Some(&format!(
                "The base must store {req_cols} and cover every row that satisfies the derived index predicate."
            )),
            Some("Create a covering sift_col index or choose one with WITH (base = 'index_name')."),
        )?;
    }
    if building && name.is_null() && matches != 0 {
        if matches == 1 {
            ereport_pg(
                PDL_ELEVEL_NOTICE,
                0,
                &format!("bound to base index \"{}\"", rel_name(best.rel)),
                None,
                None,
            )?;
        } else {
            ereport_pg(
                PDL_ELEVEL_NOTICE,
                0,
                &format!(
                    "bound to base index \"{}\" among {matches} covering indexes",
                    rel_name(best.rel)
                ),
                None,
                Some("Pin a base explicitly with WITH (base = 'index_name')."),
            )?;
        }
    }
    Ok(best)
}

pub(super) fn set_option_list(
    options: *mut c_void,
    name: &str,
    value: &str,
) -> Result<*mut c_void, SiftError> {
    let cn = CString::new(name).unwrap_or_default();
    let cv = CString::new(value).unwrap_or_default();
    let a = call_a(
        5,
        &[
            options,
            cn.as_ptr().cast_mut().cast(),
            cv.as_ptr().cast_mut().cast(),
        ],
        &[],
        &[13],
    )?;
    Ok(a.p[0])
}

pub(super) fn derived_set_options_rs(
    index: *mut c_void,
    cmds: *const c_void,
) -> Result<(), SiftError> {
    let mut a = SiftPdlArgs::default();
    a.i[0] = 2;
    a.p[0] = index;
    a.p[1] = cmds.cast_mut();
    leaf_a(5, &mut a)
}

pub(super) fn pinned_base(heap: *mut c_void, index: *mut c_void) -> Result<u32, SiftError> {
    let name = derived_base_name_ptr(index);
    if name.is_null() {
        Ok(0)
    } else {
        derived_named_base_rs(heap, name)
    }
}

pub(super) fn qualified_index(oid: u32) -> Result<String, SiftError> {
    let ns = call_a(4, &[], &[u64::from(oid)], &[4])?;
    let nsn = call_a(4, &[], &[ns.u[0]], &[5])?;
    let rn = call_a(4, &[], &[u64::from(oid)], &[3])?;
    let qq = call_a(
        4,
        &[nsn.u[0] as *mut c_void, rn.u[0] as *mut c_void],
        &[],
        &[15],
    )?;
    Ok(unsafe { cstr_to_str(qq.u[0] as *const c_char) }.to_owned())
}

pub(super) fn sync_partition(
    parent: *mut c_void,
    oid: u32,
    parent_base: u32,
    refresh: c_int,
    attach: bool,
) -> Result<(), SiftError> {
    let hr = call_a(4, &[], &[u64::from(oid)], &[1])?;
    let heap = rel_open_op(0, hr.u[0] as u32, PDL_ACCESS_SHARE_LOCK, true)?;
    let index = rel_open_op(2, oid, PDL_SHARE_UPDATE_EXCL_LOCK, true)?;
    let partitioned = rel_kind(index) == PDL_RELKIND_PART_INDEX;
    let mut base = 0u32;
    let mut options = ptr::null_mut();
    let cs = call_a(2, &[], &[], &[14])?;
    let pops = derived_ops_rs(parent)?;
    let cops = derived_ops_rs(index)?;
    let eq = call_a(
        5,
        &[
            parent,
            index,
            pops.cast_mut().cast(),
            cops.cast_mut().cast(),
        ],
        &[],
        &[18],
    )?;
    if eq.u[0] == 0 {
        ereport_err(
            PDL_ERR_INVALID_OBJ_DEF,
            &format!(
                "derived index \"{}\" definition does not match parent index \"{}\"",
                rel_name(index),
                rel_name(parent)
            ),
            None,
            None,
        )?;
    }
    if parent_base != 0 {
        let name = derived_base_name_ptr(index);
        let bound = if partitioned {
            derived_partition_base_rs(pinned_base(heap, index)?, heap)?
        } else {
            derived_base_oid_rs(heap, oid)?
        };
        base = derived_partition_base_rs(parent_base, heap)?;
        if base == 0 && attach && bound != 0 {
            let sql = format!(
                "ALTER INDEX {} ATTACH PARTITION {}",
                qualified_index(parent_base)?,
                qualified_index(bound)?
            );
            let csql = CString::new(sql).unwrap_or_default();
            let sp = call_a(5, &[csql.as_ptr().cast_mut().cast()], &[], &[3])?;
            base = bound;
        }
        if base == 0 || (!partitioned && bound != base) {
            let rn = call_a(4, &[], &[u64::from(parent_base)], &[3])?;
            ereport_err(
                PDL_ERR_INVALID_OBJ_DEF,
                &format!(
                    "derived index \"{}\" must bind to a partition of base index \"{}\"",
                    rel_name(index),
                    unsafe { cstr_to_str(rn.u[0] as *const c_char) }
                ),
                None,
                None,
            )?;
        }
        let rn = call_a(4, &[], &[u64::from(base)], &[3])?;
        let local = unsafe { cstr_to_str(rn.u[0] as *const c_char) };
        if name.is_null() || unsafe { cstr_to_str(name) } != local {
            options = set_option_list(options, "base", local)?;
        }
    } else if partitioned {
        base = pinned_base(heap, index)?;
    }
    if derived_refresh_mode_rs(index) != refresh {
        let lbl = unsafe { cstr_to_str(sift_derived_refresh_label(refresh)) };
        options = set_option_list(options, "refresh", lbl)?;
    }
    if !options.is_null() {
        derived_set_options_rs(index, options)?;
        if !partitioned {
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let nr = unsafe {
                crate::f2c_preagg_derived_ffi::host_try::host_try(&mut eb, || {
                    sift_derived_needs_refresh(heap, index)
                })
            };
            match nr {
                Ok(true) => derived_request_rs(index)?,
                Ok(false) => {}
                Err(st) => return Err(crate::guard::err_from_buf(st, &eb)),
            }
        }
    }
    if partitioned {
        let ch = call_a(4, &[], &[u64::from(oid), PDL_NO_LOCK], &[11])?;
        let children = ch.u[0] as *mut c_void;
        for i in 0..list_len(children) {
            sync_partition(index, list_nth_oid(children, i), base, refresh, attach)?;
        }
        list_free_pg(children)?;
    }
    rel_close_op(3, index, PDL_NO_LOCK)?;
    rel_close_op(1, heap, PDL_ACCESS_SHARE_LOCK)
}

pub(super) fn sync_attached(
    parent: *mut c_void,
    child: u32,
    attach: bool,
) -> Result<(), SiftError> {
    let heap = rel_open_op(0, rel_indrelid(parent), PDL_NO_LOCK, true)?;
    let named = pinned_base(heap, parent)?;
    let base = derived_partition_base_rs(named, heap)?;
    let refresh = derived_refresh_mode_rs(parent);
    let pname = derived_base_name_ptr(parent);
    if !pname.is_null() && base == 0 {
        ereport_err(
            PDL_ERR_INVALID_OBJ_DEF,
            &format!(
                "derived index \"{}\" must bind to a local base index \"{}\"",
                rel_name(parent),
                unsafe { cstr_to_str(pname) }
            ),
            None,
            None,
        )?;
    }
    sync_partition(parent, child, base, refresh, attach)?;
    rel_close_op(1, heap, PDL_NO_LOCK)
}

pub(super) fn derived_localize_base_rs(index: *mut c_void) -> Result<(), SiftError> {
    let name = derived_base_name_ptr(index);
    if name.is_null() {
        return Ok(());
    }
    let heap = rel_open_op(0, rel_indrelid(index), PDL_NO_LOCK, true)?;
    let base = if rel_kind(index) == PDL_RELKIND_PART_INDEX {
        derived_partition_base_rs(pinned_base(heap, index)?, heap)?
    } else {
        derived_base_oid_rs(heap, rel_oid(index))?
    };
    if base != 0 {
        let rn = call_a(4, &[], &[u64::from(base)], &[3])?;
        let local = unsafe { cstr_to_str(rn.u[0] as *const c_char) };
        if !local.is_empty() && unsafe { cstr_to_str(name) } != local {
            let opts = set_option_list(ptr::null_mut(), "base", local)?;
            derived_set_options_rs(index, opts)?;
        }
    }
    rel_close_op(1, heap, PDL_NO_LOCK)
}

pub(super) fn sync_table_partition(name: *mut c_void, attaching: bool) -> Result<(), SiftError> {
    let rv = call_a(4, &[name], &[0, PDL_NO_LOCK], &[12])?;
    let heap = rel_open_op(0, rv.u[0] as u32, PDL_NO_LOCK, true)?;
    let il = call_a(4, &[heap], &[], &[0])?;
    let indexes = il.u[0] as *mut c_void;
    for i in 0..list_len(indexes) {
        let idxoid = list_nth_oid(indexes, i);
        let am_a = call_a(4, &[], &[u64::from(idxoid)], &[2])?;
        if unsafe { sift_am_oid_is_derived(am_a.u[0] as u32) } {
            let index = rel_open_op(2, idxoid, PDL_ACCESS_SHARE_LOCK, false)?;
            if attaching && qa(0, index, ptr::null(), 4) != 0 {
                let pp = call_a(4, &[], &[u64::from(idxoid)], &[10])?;
                let parent = rel_open_op(2, pp.u[0] as u32, PDL_NO_LOCK, false)?;
                sync_attached(parent, idxoid, false)?;
                rel_close_op(3, parent, PDL_NO_LOCK)?;
            } else if !attaching {
                derived_localize_base_rs(index)?;
            }
            rel_close_op(3, index, PDL_NO_LOCK)?;
        }
    }
    rel_close_op(1, heap, PDL_NO_LOCK)
}

/* ---- C-ABI Exports ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_kind(am: u32) -> c_int {
    derived_kind_rs(am)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_am_oid_is_derived(am: u32) -> bool {
    matches!(
        derived_kind_rs(am),
        PDL_AM_PROJ | PDL_AM_PREAGG | PDL_AM_SCOPE
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_base_oid(heap: *mut c_void, indexoid: u32) -> u32 {
    pg_call_val(|| derived_base_oid_rs(heap, indexoid))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_has_preagg(base: *mut c_void) -> bool {
    pg_call_val(|| {
        let am = qa(1, ptr::null(), ptr::null(), 1) as u32;
        let baseoid = rel_oid(base);
        let heap = rel_open_op(0, rel_indrelid(base), PDL_ACCESS_SHARE_LOCK, true)?;
        let il = call_a(4, &[heap], &[], &[0])?;
        let indexes = il.u[0] as *mut c_void;
        let mut found = false;
        for i in 0..list_len(indexes) {
            let oid = list_nth_oid(indexes, i);
            let am_a = call_a(4, &[], &[u64::from(oid)], &[2])?;
            if am_a.u[0] as u32 == am && derived_base_oid_rs(heap, oid)? == baseoid {
                found = true;
                break;
            }
        }
        rel_close_op(1, heap, PDL_ACCESS_SHARE_LOCK)?;
        Ok(found)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_plan_base_oid(heap: *mut c_void, indexoid: u32) -> u32 {
    pg_call_val(|| {
        let heapoid = rel_oid(heap);
        let inval = qa(1, ptr::null(), ptr::null(), 13);
        let cid = qa(1, ptr::null(), ptr::null(), 14) as u32;
        let mut base = 0u32;
        if unsafe { sift_derived_plan_base_get(indexoid, heapoid, inval, cid, &mut base) } {
            return Ok(base);
        }
        base = derived_base_oid_rs(heap, indexoid)?;
        unsafe { sift_derived_plan_base_put(indexoid, heapoid, inval, cid, base) };
        Ok(base)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_base_of(
    heap: *mut c_void,
    index: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
) -> CDerivedBase {
    let mut out = CDerivedBase {
        rel: ptr::null_mut(),
        store: ptr::null_mut(),
        leaf: ptr::null_mut(),
        required: ptr::null_mut(),
    };
    pg_call(|| {
        out = derived_base_of_rs(heap, index, rel, store)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_bound(
    heap: *mut c_void,
    index: *mut c_void,
    rel: *mut c_void,
) -> CDerivedBase {
    let mut out = CDerivedBase {
        rel: ptr::null_mut(),
        store: ptr::null_mut(),
        leaf: ptr::null_mut(),
        required: ptr::null_mut(),
    };
    pg_call(|| {
        out = derived_bound_rs(heap, index, rel)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_bind(heap: *mut c_void, index: *mut c_void) -> CDerivedBase {
    let mut out = CDerivedBase {
        rel: ptr::null_mut(),
        store: ptr::null_mut(),
        leaf: ptr::null_mut(),
        required: ptr::null_mut(),
    };
    pg_call(|| {
        out = derived_bind_rs(heap, index)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_base_quarantined(
    heap: *mut c_void,
    index: *mut c_void,
) -> bool {
    pg_call_val(|| {
        let oid = derived_base_oid_rs(heap, rel_oid(index))?;
        if oid == 0 || oid == rel_oid(heap) {
            return Ok(false);
        }
        let rel = rel_open_op(9, oid, PDL_ACCESS_SHARE_LOCK, false)?;
        if rel.is_null() {
            return Ok(false);
        }
        let mut peek = CPdlMetaPeek::default();
        let pk = call_a(5, &[rel, (&raw mut peek).cast()], &[], &[15])?;
        let quar = (peek.flags & PDL_META_QUARANTINED) != 0
            || unsafe { crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined(rel) };
        rel_close_op(3, rel, PDL_ACCESS_SHARE_LOCK)?;
        Ok(quar)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_depend(index: *mut c_void, old: u32, base: *mut c_void) {
    pg_call(|| derived_depend_rs(index, old, base));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_base_names(name: *const c_char) -> *mut c_void {
    pg_call_val(|| derived_base_names_rs(name))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_named_base(heap: *mut c_void, name: *const c_char) -> u32 {
    pg_call_val(|| derived_named_base_rs(heap, name))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_partition_base(base: u32, heap: *mut c_void) -> u32 {
    pg_call_val(|| derived_partition_base_rs(base, heap))
}
