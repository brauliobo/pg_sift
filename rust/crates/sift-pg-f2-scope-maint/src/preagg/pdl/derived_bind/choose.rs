use super::*;
use core::ffi::c_void;
use sift_abi::handles::SiftF2Store;
pub(crate) fn derived_choose_base_rs(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    exclude: *mut c_void,
    required: bool,
    building: bool,
) -> Result<CDerivedBase, SiftError> {
    unsafe {
        let ops = derived_ops_rs(Some(index))?;
        let mut base_error: Option<String> = None;
        let mut reject = BaseReject::default();
        let pr = sift_pdl_pg_relation_get_index_predicate(index.as_ptr().cast())?;
        let predicate = pr;
        let name = derived_base_name_ptr(index);
        let tbl_am = sift_pdl_tbl_am();
        let col_am = sift_pdl_col_am();
        let indexes = if rel_am(heap.as_ptr().cast()) != tbl_am {
            let il = sift_pdl_pg_relation_get_index_list(heap.as_ptr().cast())?;
            il
        } else {
            ptr::null_mut()
        };
        let named = if !name.is_null() { derived_named_base_rs(heap, name)? } else { 0 };
        let pinned = derived_partition_base_rs(named, heap)?;
        let (mut ancestor, mut ancestor_info) = (ptr::null_mut(), ptr::null_mut());
        let mut map = ptr::null_mut();
        let natts = rel_natts(heap.as_ptr().cast());
        let req_bms = required_attrs(index)?;
        let mut cand = CDerivedBase {
            rel: ptr::null_mut(),
            store: ptr::null_mut(),
            leaf: palloc_pg(((natts + 1) as usize) * size_of::<i16>(), false)?.cast(),
            required: req_bms.cast(),
        };
        let mut best = CDerivedBase {
            rel: ptr::null_mut(),
            store: ptr::null_mut(),
            leaf: palloc_pg(((natts + 1) as usize) * size_of::<i16>(), false)?.cast(),
            required: req_bms.cast(),
        };
        if building && named != 0 && pinned == 0 {
            let hr = sift_pdl_pg_index_get_relation(u64::from(named), 0)?;
            let parent = sift_pdl_pg_table_open(u64::from(hr as u32), PDL_ACCESS_SHARE_LOCK, u64::from(true))?;
            ancestor = sift_pdl_pg_index_open(u64::from(named), PDL_ACCESS_SHARE_LOCK, u64::from(false))?;
            let bi = sift_pdl_pg_build_index_info(ancestor)?;
            ancestor_info = bi;
            let amap = sift_pdl_pg_build_attrmap_by_name(heap.as_ptr().cast(), parent)?;
            map = amap;
            sift_pdl_pg_table_close(parent, PDL_ACCESS_SHARE_LOCK)?;
        }
        let (mut matches, mut prefix) = (0i32, -1i32);
        if rel_am(heap.as_ptr().cast()) == tbl_am {
            cand.rel = heap.as_ptr();
            if name.is_null() && covering(&*heap.as_ptr(), &*index.as_ptr(), &mut cand, predicate.cast(), None)? {
                let err_p =
                    if !ops.base_error.is_null() { call_ops_base_error(ops, heap, index, &cand)? } else { ptr::null() };
                if err_p.is_null() {
                    return Ok(cand);
                }
                base_error = Some(cstr_to_str(err_p).to_owned());
            }
        } else {
            for oid in sift_pg_base::pg::ast::list_iter_oid(indexes.cast()) {
                if !name.is_null() && oid != pinned && ancestor.is_null() {
                    continue;
                }
                let ex_m = sift_pdl_pg_list_member_oid(exclude.cast(), u64::from(oid));
                if ex_m != 0 {
                    continue;
                }
                let am_a = sift_pdl_pg_relid_relam(u64::from(oid))?;
                if am_a as u32 != col_am {
                    continue;
                }
                let jm = sift_pdl_pg_scope_journal_managed(u64::from(oid))?;
                if jm != 0 {
                    continue;
                }
                cand.rel = sift_pdl_pg_try_relation_open(u64::from(oid), PDL_ACCESS_SHARE_LOCK)?.cast();
                if cand.rel.is_null() {
                    continue;
                }
                let anc_ok = if ancestor.is_null() {
                    true
                } else {
                    let ub = sift_pdl_pg_compare_index_info(cand.rel.cast(), ancestor, ancestor_info, map)?;
                    ub != 0
                };
                let want_rej = required && !name.is_null() && oid == pinned;
                if anc_ok
                    && covering(
                        &*heap.as_ptr(),
                        &*index.as_ptr(),
                        &mut cand,
                        predicate.cast(),
                        if want_rej { Some(&mut reject) } else { None },
                    )?
                {
                    let why_p = if !ops.base_error.is_null() {
                        call_ops_base_error(ops, heap, index, &cand)?
                    } else {
                        ptr::null()
                    };
                    if !why_p.is_null() {
                        if base_error.is_none() {
                            base_error = Some(cstr_to_str(why_p).to_owned());
                        }
                        derived_base_close_rs(&mut cand, heap.as_ptr())?;
                        continue;
                    }
                    let n = order_prefix(index, &cand);
                    matches += 1;
                    let better = if best.rel.is_null() || n > prefix {
                        true
                    } else if n == prefix {
                        let cc = sift_pdl_store_ncols(cand.store.cast()) as i32;
                        let bc = sift_pdl_store_ncols(best.store.cast()) as i32;
                        cc < bc || (cc == bc && oid < rel_oid(best.rel.cast()))
                    } else {
                        false
                    };
                    if better {
                        core::mem::swap(&mut best, &mut cand);
                        prefix = n;
                    }
                }
                derived_base_close_rs(&mut cand, heap.as_ptr())?;
            }
        }
        if !ancestor.is_null() {
            sift_pdl_pg_free_attrmap(map)?;
            sift_pdl_pg_index_close(ancestor, PDL_ACCESS_SHARE_LOCK)?;
        }
        if required && best.rel.is_null() {
            if let Some(be) = base_error {
                let am = match ops.kind {
                    PDL_AM_PROJ => "sift_proj",
                    PDL_AM_PREAGG => "sift_preagg",
                    _ => "sift_scope",
                };
                ereport_err(PDL_ERR_INVALID_OBJ_DEF, &format!("unsupported {am} index definition"), Some(&be), None)?;
            }
            if let Some(msg) = reject.msg {
                ereport_err(reject.code, &msg, reject.detail.as_deref(), reject.hint.as_deref())?;
            }
            let req_cols =
                required_columns(&*heap.as_ptr(), best.required.cast::<sift_abi::PgBitmapset>().as_ref(), None)?;
            ereport_err(
                PDL_ERR_INVALID_OBJ_DEF,
                &format!("no covering Format 2 base for derived index \"{}\"", rel_name(index.as_ptr().cast())),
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
                    &format!("bound to base index \"{}\"", rel_name(best.rel.cast())),
                    None,
                    None,
                )?;
            } else {
                ereport_pg(
                    PDL_ELEVEL_NOTICE,
                    0,
                    &format!("bound to base index \"{}\" among {matches} covering indexes", rel_name(best.rel.cast())),
                    None,
                    Some("Pin a base explicitly with WITH (base = 'index_name')."),
                )?;
            }
        }
        Ok(best)
    }
}
pub(super) fn set_option_list(options: *mut c_void, name: &str, value: &str) -> Result<*mut c_void, SiftError> {
    let cn = CString::new(name).unwrap_or_default();
    let cv = CString::new(value).unwrap_or_default();
    let a = sift_pdl_pg_make_options(options.cast(), cn.as_ptr(), cv.as_ptr())?;
    Ok(a.cast())
}
pub(super) fn derived_set_options_rs(index: &sift_abi::HostRel, cmds: *const c_void) -> Result<(), SiftError> {
    sift_pdl_pg_update_options(index.as_ptr().cast(), cmds.cast_mut())
}
pub(super) fn pinned_base(heap: &sift_abi::HostRel, index: &sift_abi::HostRel) -> Result<u32, SiftError> {
    let name = derived_base_name_ptr(index);
    if name.is_null() { Ok(0) } else { derived_named_base_rs(heap, name) }
}
pub(super) fn qualified_index(oid: u32) -> Result<String, SiftError> {
    let ns = sift_pdl_pg_get_rel_namespace(u64::from(oid))?;
    let nsn = sift_pdl_pg_namespace_name(ns)?;
    let rn = sift_pdl_pg_rel_name(u64::from(oid))?;
    let qq = sift_pdl_pg_quote_qualified_identifier(nsn, rn)?;
    Ok(unsafe { cstr_to_str(qq as *const c_char) }.to_owned())
}
pub(super) fn sync_partition(
    parent: &sift_abi::HostRel,
    oid: u32,
    parent_base: u32,
    refresh: c_int,
    attach: bool,
) -> Result<(), SiftError> {
    let hr = sift_pdl_pg_index_get_relation(u64::from(oid), 0)?;
    let heap = sift_pdl_pg_table_open(u64::from(hr as u32), PDL_ACCESS_SHARE_LOCK, u64::from(true))?;
    let index = sift_pdl_pg_index_open(u64::from(oid), PDL_SHARE_UPDATE_EXCL_LOCK, u64::from(true))?;
    let partitioned = rel_kind(index.cast()) == PDL_RELKIND_PART_INDEX;
    let mut base = 0u32;
    let mut options = ptr::null_mut();
    sift_pdl_pg_check_stack_depth()?;
    let pops = derived_ops_rs(Some(parent))?;
    let cops = derived_ops_rs(unsafe { index.cast::<sift_abi::HostRel>().as_ref() })?;
    let eq = sift_pdl_pg_describe_keys(parent.as_ptr(), index, ptr::from_ref(pops).cast(), ptr::from_ref(cops).cast())?;
    if eq == 0 {
        ereport_err(
            PDL_ERR_INVALID_OBJ_DEF,
            &format!(
                "derived index \"{}\" definition does not match parent index \"{}\"",
                rel_name(index.cast()),
                rel_name(parent.as_ptr().cast())
            ),
            None,
            None,
        )?;
    }
    if parent_base != 0 {
        let name = derived_base_name_ptr(unsafe { &*index.cast::<sift_abi::HostRel>() });
        let bound = if partitioned {
            derived_partition_base_rs(
                pinned_base(unsafe { sift_pg_base::pg::held(heap.cast::<sift_abi::HostRel>()) }, unsafe {
                    &*index.cast::<sift_abi::HostRel>()
                })?,
                unsafe { &*heap.cast::<sift_abi::HostRel>() },
            )?
        } else {
            derived_base_oid_rs(unsafe { sift_pg_base::pg::held(heap.cast::<sift_abi::HostRel>()) }, oid)?
        };
        base = derived_partition_base_rs(parent_base, unsafe {
            sift_pg_base::pg::held(heap.cast::<sift_abi::HostRel>())
        })?;
        if base == 0 && attach && bound != 0 {
            let sql =
                format!("ALTER INDEX {} ATTACH PARTITION {}", qualified_index(parent_base)?, qualified_index(bound)?);
            let csql = CString::new(sql).unwrap_or_default();
            sift_pdl_pg_attach_partition(csql.as_ptr().cast())?;
            base = bound;
        }
        if base == 0 || (!partitioned && bound != base) {
            let rn = sift_pdl_pg_rel_name(u64::from(parent_base))?;
            ereport_err(
                PDL_ERR_INVALID_OBJ_DEF,
                &format!(
                    "derived index \"{}\" must bind to a partition of base index \"{}\"",
                    rel_name(index.cast()),
                    unsafe { cstr_to_str(rn as *const c_char) }
                ),
                None,
                None,
            )?;
        }
        let rn = sift_pdl_pg_rel_name(u64::from(base))?;
        let local = unsafe { cstr_to_str(rn as *const c_char) };
        if name.is_null() || unsafe { cstr_to_str(name) } != local {
            options = set_option_list(options, "base", local)?;
        }
    } else if partitioned {
        base = pinned_base(unsafe { sift_pg_base::pg::held(heap.cast::<sift_abi::HostRel>()) }, unsafe {
            &*index.cast::<sift_abi::HostRel>()
        })?;
    }
    if derived_refresh_mode_rs(unsafe { &*index.cast::<sift_abi::HostRel>() }) != refresh {
        options = set_option_list(options, "refresh", sift_derived_refresh_label(refresh))?;
    }
    if !options.is_null() {
        derived_set_options_rs(unsafe { &*index.cast::<sift_abi::HostRel>() }, options)?;
        if !partitioned {
            if unsafe {
                sift_pg_base::pg::pg_try_call(|| {
                    sift_derived_needs_refresh(
                        sift_pg_base::pg::held(heap.cast::<sift_abi::HostRel>()),
                        &*index.cast::<sift_abi::HostRel>(),
                    )
                })
            }? {
                derived_request_rs(unsafe { &*index.cast::<sift_abi::HostRel>() })?;
            }
        }
    }
    if partitioned {
        let ch = sift_pdl_pg_find_inheritance_children(u64::from(oid), PDL_NO_LOCK)?;
        let children = ch;
        for child in unsafe { sift_pg_base::pg::ast::list_iter_oid(children.cast()) } {
            sync_partition(unsafe { &*index }, child, base, refresh, attach)?;
        }
        list_free_pg(children.cast())?;
    }
    sift_pdl_pg_index_close(index, PDL_NO_LOCK)?;
    sift_pdl_pg_table_close(heap, PDL_ACCESS_SHARE_LOCK)
}
pub(super) fn sync_attached(parent: &sift_abi::HostRel, child: u32, attach: bool) -> Result<(), SiftError> {
    let heap = sift_pdl_pg_table_open(u64::from(rel_indrelid(parent.as_ptr().cast())), PDL_NO_LOCK, u64::from(true))?;
    let named = pinned_base(unsafe { sift_pg_base::pg::held(heap.cast::<sift_abi::HostRel>()) }, parent)?;
    let base = derived_partition_base_rs(named, unsafe { &*heap.cast::<sift_abi::HostRel>() })?;
    let refresh = derived_refresh_mode_rs(parent);
    let pname = derived_base_name_ptr(parent);
    if !pname.is_null() && base == 0 {
        ereport_err(
            PDL_ERR_INVALID_OBJ_DEF,
            &format!(
                "derived index \"{}\" must bind to a local base index \"{}\"",
                rel_name(parent.as_ptr().cast()),
                unsafe { cstr_to_str(pname) }
            ),
            None,
            None,
        )?;
    }
    sync_partition(parent, child, base, refresh, attach)?;
    sift_pdl_pg_table_close(heap, PDL_NO_LOCK)
}
pub(super) fn derived_localize_base_rs(index: &sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe {
        let name = derived_base_name_ptr(index);
        if name.is_null() {
            return Ok(());
        }
        let heap =
            sift_pdl_pg_table_open(u64::from(rel_indrelid(index.as_ptr().cast())), PDL_NO_LOCK, u64::from(true))?;
        let base = if rel_kind(index.as_ptr().cast()) == PDL_RELKIND_PART_INDEX {
            derived_partition_base_rs(
                pinned_base(sift_pg_base::pg::held(heap.cast::<sift_abi::HostRel>()), index)?,
                &*heap.cast::<sift_abi::HostRel>(),
            )?
        } else {
            derived_base_oid_rs(
                sift_pg_base::pg::held(heap.cast::<sift_abi::HostRel>()),
                rel_oid(index.as_ptr().cast()),
            )?
        };
        if base != 0 {
            let rn = sift_pdl_pg_rel_name(u64::from(base))?;
            let local = cstr_to_str(rn as *const c_char);
            if !local.is_empty() && cstr_to_str(name) != local {
                let opts = set_option_list(ptr::null_mut(), "base", local)?;
                derived_set_options_rs(index, opts)?;
            }
        }
        sift_pdl_pg_table_close(heap, PDL_NO_LOCK)
    }
}
pub(super) fn sync_table_partition(name: *mut core::ffi::c_char, attaching: bool) -> Result<(), SiftError> {
    let rv = sift_pdl_pg_range_var_get_relid(name.cast(), PDL_NO_LOCK, 0)?;
    let heap = sift_pdl_pg_table_open(u64::from(rv as u32), PDL_NO_LOCK, u64::from(true))?;
    let il = sift_pdl_pg_relation_get_index_list(heap)?;
    let indexes = il;
    for idxoid in unsafe { sift_pg_base::pg::ast::list_iter_oid(indexes.cast()) } {
        let am_a = sift_pdl_pg_relid_relam(u64::from(idxoid))?;
        if unsafe { sift_am_oid_is_derived(am_a as u32) } {
            let index = sift_pdl_pg_index_open(u64::from(idxoid), PDL_ACCESS_SHARE_LOCK, u64::from(false))?;
            if attaching && sift_pdl_is_partition(index.cast()) != 0 {
                let pp = sift_pdl_pg_get_partition_parent(u64::from(idxoid), 0)?;
                let parent = sift_pdl_pg_index_open(u64::from(pp as u32), PDL_NO_LOCK, u64::from(false))?;
                sync_attached(unsafe { sift_pg_base::pg::held(parent.cast::<sift_abi::HostRel>()) }, idxoid, false)?;
                sift_pdl_pg_index_close(parent, PDL_NO_LOCK)?;
            } else if !attaching {
                derived_localize_base_rs(unsafe { sift_pg_base::pg::held(index.cast::<sift_abi::HostRel>()) })?;
            }
            sift_pdl_pg_index_close(index, PDL_NO_LOCK)?;
        }
    }
    sift_pdl_pg_table_close(heap, PDL_NO_LOCK)
}
/* ---- C-ABI Exports ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_kind(am: u32) -> c_int {
    derived_kind_rs(am)
}
pub fn is_derived_am(am: u32) -> bool {
    derived_kind_rs(am) != 0
}
pub unsafe extern "C" fn sift_am_oid_is_derived(am: u32) -> bool {
    is_derived_am(am)
}
pub unsafe extern "C" fn sift_derived_base_oid(heap: *mut sift_abi::HostRel, indexoid: u32) -> u32 {
    pg_call_val(|| derived_base_oid_rs(unsafe { &*heap }, indexoid))
}
pub unsafe fn sift_derived_has_preagg(base: *mut u8) -> bool {
    pg_call_val(|| {
        let am = sift_pdl_preagg_am();
        let baseoid = rel_oid(base.cast());
        let heap =
            sift_pdl_pg_table_open(u64::from(rel_indrelid(base.cast())), PDL_ACCESS_SHARE_LOCK, u64::from(true))?;
        let il = sift_pdl_pg_relation_get_index_list(heap)?;
        let (indexes, mut found) = (il, false);
        for oid in unsafe { sift_pg_base::pg::ast::list_iter_oid(indexes.cast()) } {
            let am_a = sift_pdl_pg_relid_relam(u64::from(oid))?;
            if am_a as u32 == am
                && derived_base_oid_rs(unsafe { sift_pg_base::pg::held(heap.cast::<sift_abi::HostRel>()) }, oid)?
                    == baseoid
            {
                found = true;
                break;
            }
        }
        sift_pdl_pg_table_close(heap, PDL_ACCESS_SHARE_LOCK)?;
        Ok(found)
    })
}
pub unsafe extern "C" fn sift_derived_plan_base_oid(heap: *mut sift_abi::HostRel, indexoid: u32) -> u32 {
    pg_call_val(|| {
        let heapoid = rel_oid(heap.cast());
        let inval = sift_pdl_invalidations();
        let cid = sift_pdl_command_id();
        let mut base = 0u32;
        if sift_derived_plan_base_get(indexoid, heapoid, inval, cid, &mut base) {
            return Ok(base);
        }
        base = derived_base_oid_rs(unsafe { &*heap }, indexoid)?;
        {
            sift_derived_plan_base_put(indexoid, heapoid, inval, cid, base)
        };
        Ok(base)
    })
}
pub unsafe extern "C" fn sift_derived_base_of(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut SiftF2Store,
) -> CDerivedBase {
    let mut out =
        CDerivedBase { rel: ptr::null_mut(), store: ptr::null_mut(), leaf: ptr::null_mut(), required: ptr::null_mut() };
    pg_call(|| {
        out = derived_base_of_rs(unsafe { &*heap }, unsafe { &*index }, unsafe { &*rel }, store.cast())?;
        Ok(())
    });
    out
}
pub unsafe extern "C" fn sift_derived_bound(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
) -> CDerivedBase {
    let mut out =
        CDerivedBase { rel: ptr::null_mut(), store: ptr::null_mut(), leaf: ptr::null_mut(), required: ptr::null_mut() };
    pg_call(|| {
        out = derived_bound_rs(unsafe { &*heap }, unsafe { &*index }, unsafe {
            rel.cast::<sift_abi::HostRel>().as_ref()
        })?;
        Ok(())
    });
    out
}
pub unsafe extern "C" fn sift_derived_bind(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> CDerivedBase {
    let mut out =
        CDerivedBase { rel: ptr::null_mut(), store: ptr::null_mut(), leaf: ptr::null_mut(), required: ptr::null_mut() };
    pg_call(|| {
        out = derived_bind_rs(unsafe { &*heap }, unsafe { &*index })?;
        Ok(())
    });
    out
}
pub(crate) unsafe fn sift_derived_base_quarantined(heap: &sift_abi::HostRel, index: &sift_abi::HostRel) -> bool {
    pg_call_val(|| {
        let oid = derived_base_oid_rs(heap, rel_oid(index.as_ptr().cast()))?;
        if oid == 0 || oid == rel_oid(heap.as_ptr().cast()) {
            return Ok(false);
        }
        let rel = sift_pdl_pg_try_index_open_nowait(u64::from(oid), PDL_ACCESS_SHARE_LOCK)?;
        if rel.is_null() {
            return Ok(false);
        }
        let mut peek = CPdlMetaPeek::default();
        sift_pdl_pg_meta_peek_format(rel, (&raw mut peek).cast())?;
        let quar =
            (peek.flags & PDL_META_QUARANTINED) != 0 || unsafe { crate::host::sift_index_quarantined(rel.cast()) };
        sift_pdl_pg_index_close(rel, PDL_ACCESS_SHARE_LOCK)?;
        Ok(quar)
    })
}
