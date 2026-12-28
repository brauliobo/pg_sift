use crate::preagg::pdl::lookup::*;
use sift_pg_base::zero::FromZeros;
pub(crate) fn derived_cache_prepare_view_rs(
    r: &CPdlListLookupResolved,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<CDerivedListBuildView, SiftError> {
    unsafe {
        let mut view = <CDerivedListBuildView as FromZeros>::new_zeroed();
        view.status = PDL_LOOKUP_SNAPSHOT;
        for i in 0..2 {
            let rls = sift_pdl_pg_agg_relid_has_rls(u64::from(rel_oid(r.heap[i])))?;
            if rls != 0 {
                return Ok(view);
            }
        }
        let mut snap = { crate::host::sift_vacuum_maint_snap(false) };
        if snap.is_null() {
            return Ok(view);
        }
        if sift_pdl_parallel_worker() == 0 {
            crate::host::sift_f2_journal_flush();
        }
        view.status = PDL_LOOKUP_JOURNAL;
        let mut why = take_stamps(
            r,
            snap,
            false,
            &mut *view
                .stamps_raw
                .as_mut_ptr()
                .add(16)
                .cast::<[SiftConnStamp; 2]>(),
        )?;
        if why == PDL_CONN_TRIMMED {
            if sift_pdl_parallel_mode() != 0 {
                view.status = PDL_LOOKUP_BUSY;
                return Ok(view);
            }
            let ls = sift_pdl_pg_get_latest_snapshot()?;
            snap = ls;
            why = take_stamps(
                r,
                snap,
                true,
                &mut *view
                    .stamps_raw
                    .as_mut_ptr()
                    .add(16)
                    .cast::<[SiftConnStamp; 2]>(),
            )?;
        }
        if why == PDL_CONN_TRIMMED {
            view.status = PDL_LOOKUP_BUSY;
            return Ok(view);
        }
        if why == PDL_CONN_OK {
            let mut entity = ptr::null_mut();
            if !entity_open_index(r, snap, &mut entity)? {
                view.status = PDL_LOOKUP_BUSY;
                return Ok(view);
            }
            view.status = PDL_LOOKUP_OK;
            let rs = sift_pdl_pg_register_snapshot(snap)?;
            view.snapshot = rs.cast();
            view.owns_snapshot = true;
            view.header = crate::f2::preagg::common::pod_cast(derived_header(r, &view));
            view.probe =
                derived_lookup_plan_rs(r, snap, cx, &mut view.probe_bytes, &mut view.status)?;
            if !entity.is_null() {
                *(view.stamps_raw.as_mut_ptr().add(8).cast::<u32>()) = rel_oid(entity);
                let lk = if !view.probe.is_null() {
                    PDL_NO_LOCK
                } else {
                    PDL_ACCESS_SHARE_LOCK
                };
                sift_pdl_pg_index_close(entity, lk)?;
            }
            for i in 0..2 {
                *(view.stamps_raw.as_mut_ptr().cast::<u32>().add(i)) = rel_oid(r.journal[i]);
            }
        }
        Ok(view)
    }
}
pub(crate) fn derived_cache_open_rs(
    source: &CListLookupSource,
    ncols: c_int,
    view_in: *const CDerivedListBuildView,
    snap: *mut sift_abi::HostSnap,
    parent_cx: *mut sift_abi::HostMemCtx,
    validation: *mut c_void,
) -> Result<*mut CDerivedListCache, SiftError> {
    unsafe {
        let mut local = <CDerivedListBuildView as FromZeros>::new_zeroed();
        let cx = mcxt_create(parent_cx, c"sift derived list cache", false)?;
        let old = mcxt_switch(cx)?;
        let cache_sz = sift_pdl_cache_size();
        let c = palloc_pg(cache_sz, true)?.cast::<CDerivedListCache>();
        let res = (|| -> Result<bool, SiftError> {
            (*c).cx = cx.cast();
            let mut rs_cache = ptr::null_mut();
            (crate::host::sift_rs_lookup_cache_new(&mut rs_cache))?;
            (*c).rs_cache = rs_cache;
            let ptrs = cache_ptrs(c.cast());
            let cb_p = ptrs[0].cast::<[*mut c_void; 3]>();
            *cb_p = [
                sift_rs_lookup_cache_reset_cb as *mut c_void,
                c.cast(),
                ptr::null_mut(),
            ];
            sift_pdl_pg_memory_context_register_reset_callback(cx, ptrs[0])?;
            {
                (*c).validation = validation;
                (*c).str_cx = mcxt_create(cx, c"sift derived list strings", false)?;
                let gx = sift_pdl_pg_mem_generation_create(
                    cx,
                    c"sift derived list lookup".as_ptr().cast_mut().cast(),
                )?;
                (*c).lookup_cx = gx.cast();
                (*c).scan_cx = mcxt_create(cx, c"sift derived list scan", false)?;
                (*c).scratch_cx = mcxt_create(cx, c"sift derived list scratch", false)?;
                (*c).entity_wide_cx = mcxt_create(cx, c"sift derived list wide entity", false)?;
                (*c).ncols = ncols;
                *ptrs[10].cast::<u32>() = sift_pdl_owner(source.index.cast()) as u32;
            }
            let mut stored = *source.schema;
            stored.ncols = ncols;
            let binding = CListLookupSource {
                schema: &stored,
                ..*source
            };
            let r = &mut *(&raw mut (*c).r).cast::<CPdlListLookupResolved>();
            let jptr = if !view_in.is_null() {
                (*view_in).stamps_raw.as_ptr().cast::<u32>()
            } else {
                ptr::null()
            };
            if list_lookup_resolve_rs(&binding, r, false, jptr)? != PDL_LOOKUP_OK {
                return Ok(false);
            }
            let view: &CDerivedListBuildView = if !snap.is_null() {
                let mut so = [0u64; 4];
                sift_pdl_snapshot(snap, so.as_mut_ptr().cast());
                let iso = sift_pdl_pg_isolation_is_serializable();
                if so[0] == 0 || iso != 0 || !derived_qual_direct_rs(r.qual) {
                    return Ok(false);
                }
                let rs = sift_pdl_pg_register_snapshot(snap)?;
                local.snapshot = rs.cast();
                (*c).snap = local.snapshot;
                local.probe =
                    derived_lookup_plan_rs(r, snap, cx, &mut local.probe_bytes, &mut local.status)?;
                &local
            } else if !view_in.is_null() {
                let rs = sift_pdl_pg_register_snapshot((*view_in).snapshot)?;
                (*c).snap = rs.cast();
                &*view_in
            } else {
                local = derived_cache_prepare_view_rs(r, cx)?;
                (*c).snap = local.snapshot;
                if local.snapshot.is_null() {
                    return Ok(false);
                }
                &local
            };
            (*c).h = crate::f2::preagg::common::pod_cast(derived_header(r, view));
            let at =
                sift_pdl_pg_get_atttype(i64::from(r.entity_pk), u64::from(rel_oid(r.heap[0])))?;
            let bt = sift_pdl_pg_get_base_type(at)?;
            let pk_ty = bt as u32;
            let tl = sift_pdl_pg_get_typlenbyvalalign(u64::from(pk_ty))?;
            *ptrs[1].cast::<PkMeta>() = PkMeta {
                ty: pk_ty,
                eq: entity_eq(pk_ty),
                typlen: tl.0 as i16,
                byval: tl.1 != 0,
                align: tl.2 as u8,
            };
            if !snap.is_null() {
                let mut eidx = ptr::null_mut();
                if !entity_open_index(r, snap, &mut eidx)? {
                    return Ok(false);
                }
                (*c).entity_idx = eidx;
            } else {
                let ent_oid = *(view.stamps_raw.as_ptr().add(8).cast::<u32>());
                if ent_oid != 0 {
                    (*c).entity_idx = sift_pdl_pg_index_open(
                        u64::from(ent_oid),
                        PDL_ACCESS_SHARE_LOCK,
                        u64::from(true),
                    )?;
                }
            }
            if view.probe.is_null() {
                return Ok(false);
            }
            derived_lookup_open_probe_rs(c, view.probe.cast())?;
            let btree = *ptrs[5].cast::<*mut c_void>();
            if btree.is_null() && rel_nblocks(r.heap[1]) > DERIVED_LOOKUP_HEAP_PAGES {
                return Ok(false);
            }
            if ((*c).entity_idx).is_null() && !scan_entity_fallback(c)? {
                return Ok(false);
            }
            let fact_heap = sift_pdl_pg_table_open(
                u64::from(rel_indrelid(source.index.cast())),
                PDL_ACCESS_SHARE_LOCK,
                u64::from(true),
            )?;
            let pk = sift_pdl_pg_relation_get_index_attr_bitmap(fact_heap)?;
            (*c).fact_pk = pk;
            sift_pdl_pg_table_close(fact_heap, PDL_ACCESS_SHARE_LOCK)?;
            sift_derived_lookup_cache_init(c.cast());
            let es = sift_pdl_pg_create_executor_state()?;
            let estate = es;
            (*ptrs[9].cast::<ExecFields>()).estate = estate.cast();
            let ttbl = sift_pdl_tuple_table(c.cast());
            let sl = sift_pdl_pg_table_slot_create(r.heap[1], ttbl)?;
            let iq = sift_pdl_pg_exec_init_qual(r.qual)?;
            {
                let ef = &mut *ptrs[9].cast::<ExecFields>();
                ef.slot = sl.cast();
                ef.qual = iq;
                ef.qual_direct = derived_qual_direct_rs(r.qual);
            }
            if btree.is_null() && !derived_scan_lookup_rs(c)? {
                return Ok(false);
            }
            Ok(true)
        })();
        mcxt_switch(old)?;
        match res {
            Ok(true) => Ok(c),
            Ok(false) => {
                sift_derived_cache_close(c.cast(), PDL_ACCESS_SHARE_LOCK as i32);
                Ok(ptr::null_mut())
            }
            Err(e) => {
                sift_derived_cache_close(c.cast(), PDL_ACCESS_SHARE_LOCK as i32);
                Err(e)
            }
        }
    }
}
pub(crate) fn walk_native_table_ref(node: *mut c_void, ctx: *mut c_void) -> bool {
    if node.is_null() {
        return false;
    }
    if sift_pdl_node_tag(node) == 2 {
        let mut o = [0u64; 5];
        sift_pdl_constant(node, o.as_mut_ptr().cast());
        return o[0] as u32 == PDL_REGCLASSOID
            && o[1] == 0
            && (o[2] as u32) == unsafe { *ctx.cast::<u32>() };
    }
    sift_pdl_pg_expression_tree_walker(4, node, ctx)
        .map(|a| a != 0)
        .unwrap_or(false)
}
pub(crate) fn check_old_lookup_dep(relid: u32, raw: *mut c_void) -> bool {
    f2c_phase_visit(161);
    let old = unsafe { &*raw.cast::<OldLookupDeps>() };
    let table = if old.standalone {
        sift_pdl_pg_index_get_relation(u64::from(relid), 1)
            .map(|hr| hr as u32)
            .unwrap_or(0)
    } else {
        0
    };
    let mut matches = false;
    for t in old.table {
        if t != 0 && (relid == t || (table != old.fact && table == t)) {
            matches = true;
        }
    }
    let mut r = relid;
    matches
        && !walk_native_table_ref(old.predicate, (&raw mut r).cast())
        && !walk_native_table_ref(old.expressions, (&raw mut r).cast())
}
pub(super) fn clear_lookup_columns(
    index: *mut sift_abi::HostRel,
    old: *const OldLookupDeps,
) -> Result<(), SiftError> {
    f2c_phase_visit(162);
    sift_pdl_pg_dependencies(index.cast(), old.cast_mut().cast())
}
pub(super) fn depend_on_lookup(
    index: *mut sift_abi::HostRel,
    r: &CPdlListLookupResolved,
) -> Result<(), SiftError> {
    f2c_phase_visit(163);
    sift_pdl_pg_lock_relation_oid(u64::from(r.unique), PDL_ACCESS_SHARE_LOCK)?;
    let uq = sift_pdl_pg_col_row_key_unique(i64::from(r.entity_pk), r.heap[0])?;
    if uq as u32 != r.unique {
        ereport_err(
            PDL_ERR_INVALID_OBJ_DEF,
            "list_lookup entity key must be unique",
            None,
            None,
        )?;
    }
    let mk = sift_pdl_pg_list_make1_oid(u64::from(r.unique))?;
    let mut unique = mk;
    for i in 0..2 {
        let mut jid = CPdlJournalIdentity::default();
        sift_pdl_pg_f2_journal_bind_lock(
            if i == 0 { i64::from(r.entity_pk) } else { 0 },
            r.heap[i],
            r.journal[i],
            c"list_lookup".as_ptr().cast_mut().cast(),
            (&raw mut jid).cast(),
        )?;
        let au = sift_pdl_pg_list_append_unique_oid(unique, u64::from(jid.unique_oid))?;
        unique = au;
    }
    let idx_oid = rel_oid(index.cast());
    for i in 0..list_len(unique.cast()) {
        sift_pdl_pg_object_address_set(
            0,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            u64::from(idx_oid),
            u64::from(list_nth_oid(unique.cast(), i)),
            0,
        )?;
    }
    list_free_pg(unique.cast())?;
    for att in [r.entity_pk, r.entity_attr] {
        sift_pdl_pg_object_address_set(
            i64::from(att),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            u64::from(idx_oid),
            u64::from(rel_oid(r.heap[0])),
            0,
        )?;
    }
    let mut columns = r.where_columns;
    for att in [r.lk_attr, r.key[0], r.key[1], r.out[0], r.out[1]] {
        if att != 0 {
            let mv = sift_pdl_pg_make_var(i64::from(att), r.heap[1])?;
            let la = sift_pdl_pg_lappend(columns, mv)?;
            columns = la;
        }
    }
    let rte = sift_pdl_pg_make_range_table(u64::from(rel_oid(r.heap[1])))?;
    sift_pdl_pg_object_address_set(0, columns, rte, u64::from(idx_oid), 0, 1)?;
    for i in 0..2 {
        sift_pdl_pg_conn_depend(index.cast(), r.journal[i])?;
    }
    Ok(())
}
/* ---- C-ABI Exports & Rust-internal Helpers ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_decode(
    section: *const c_void,
    len: u64,
    ncols: c_int,
    h: *mut SiftDerivedListHdr,
    dict: *mut c_void,
) -> *const c_char {
    unsafe { sift_rs_derived_list_decode_api(section, len, ncols, h.cast(), dict.cast()) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_raw_decode(
    sec: *const c_void,
    len: u64,
    ncols: c_int,
    h: *mut c_void,
    dict: *mut c_void,
) -> *const c_char {
    unsafe { sift_rs_lookup_raw_decode_api(sec, len, ncols, h.cast(), dict.cast()) }
}
pub(crate) fn sift_host_lookup_phase_visit(which: c_int) {
    f2c_phase_visit(if which == 0 { 157 } else { 158 });
}
pub use crate::f2::preagg::pdl::derived_run::sift_host_derived_corrupt as sift_host_lookup_corrupt;
pub unsafe fn sift_host_lookup_seg_corrupt(
    rel: *mut sift_abi::HostRel,
    gen_v: u64,
    fmt: *const c_char,
    detail: *const c_char,
) -> ! {
    unsafe {
        let formatted;
        let msg = if !detail.is_null() {
            let f = core::ffi::CStr::from_ptr(fmt).to_string_lossy();
            let d = core::ffi::CStr::from_ptr(detail).to_string_lossy();
            formatted = format!("{}\0", f.replacen("%s", &d, 1));
            formatted.as_ptr().cast()
        } else {
            fmt
        };
        pg_call(|| sift_pdl_pg_seg_corrupt(rel.cast(), msg.cast_mut().cast(), gen_v));
        unreachable!()
    }
}
pub(crate) unsafe fn sift_host_lookup_unavailable_status(
    source: *const CListLookupSource,
    status: c_int,
) -> ! {
    unsafe {
        pg_call(|| {
            let s = &*source;
            let stage = cstr_to_str(crate::host::sift_rs_lookup_stage_name(status));
            let decl = s.decl.cast::<crate::shared::CListLookupDecl>();
            let r0 = cstr_to_str((*decl).relation[0]);
            let r1 = cstr_to_str((*decl).relation[1]);
            ereport_err(
                PDL_ERR_OBJ_NOT_IN_STATE,
                &format!(
                    "could not open the list_lookup cache for index \"{}\"",
                    rel_name(s.index.cast())
                ),
                Some(&format!(
                    "Failed at {stage} for relations \"{r0}\" and \"{r1}\"."
                )),
                Some(
                    "Check the lookup tables and their key journals. A large lookup table needs a matching btree index.",
                ),
            )
        });
        unreachable!()
    }
}
pub unsafe fn sift_host_lookup_unavailable_cache(source: *const CListLookupSource) -> ! {
    unsafe { sift_host_lookup_unavailable_status(source, PDL_LOOKUP_CACHE) }
}
pub(crate) fn sift_host_lookup_validation_room(cache: *mut c_void, bytes: usize) -> bool {
    sift_pdl_validation_room(cache, bytes) != 0
}
pub(crate) unsafe fn sift_host_lookup_locators_match(
    r: *const CPdlListLookupResolved,
    h: *const SiftDerivedListHdr,
) -> bool {
    let (rv, hv) = unsafe { (&*r, &*h.cast::<CPdlDerivedListHdr>()) };
    rel_loc_eq(hv.entity_rel_loc, rv.heap[0])
        && rel_loc_eq(hv.entity_jrnl_loc, rv.journal[0])
        && rel_loc_eq(hv.lookup_rel_loc, rv.heap[1])
        && rel_loc_eq(hv.lookup_jrnl_loc, rv.journal[1])
}
pub(crate) unsafe fn sift_host_lookup_mvcc_lock(
    dlp: *const SiftDerivedListPart,
    snap: *mut sift_abi::HostSnap,
    dependent: bool,
) -> bool {
    pg_call_val(|| {
        f2c_phase_visit(160);
        let h = unsafe { &*(&raw const (*dlp).hdr).cast::<CPdlDerivedListHdr>() };
        let ent_attrs = journal_attr(h.entity_pk_attnum) | journal_attr(h.entity_attr_attnum);
        if !unchanged_rel(UnchangedRelArgs {
            heap_oid: h.entity_relid,
            jrnl_oid: h.entity_jrnl_oid,
            heap_loc: h.entity_rel_loc,
            jrnl_loc: h.entity_jrnl_loc,
            stamp: if dependent {
                &h.entity_stamp
            } else {
                ptr::null()
            },
            snap,
            attrs: ent_attrs,
            lookup_dlp: ptr::null(),
        })? {
            return Ok(false);
        }
        if unchanged_rel(UnchangedRelArgs {
            heap_oid: h.lookup_relid,
            jrnl_oid: h.lookup_jrnl_oid,
            heap_loc: h.lookup_rel_loc,
            jrnl_loc: h.lookup_jrnl_loc,
            stamp: if dependent {
                &h.lookup_stamp
            } else {
                ptr::null()
            },
            snap,
            attrs: 0,
            lookup_dlp: dlp,
        })? {
            return Ok(true);
        }
        sift_pdl_pg_unlock_relation_oid(u64::from(h.entity_jrnl_oid), PDL_ACCESS_SHARE_LOCK)?;
        sift_pdl_pg_unlock_relation_oid(u64::from(h.entity_relid), PDL_ACCESS_SHARE_LOCK)?;
        Ok(false)
    })
}
