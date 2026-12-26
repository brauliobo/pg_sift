//! Split submodule of `pdl_pg::lookup_core`.

use super::*;

pub(crate) fn derived_cache_prepare_view_rs(
    r: &CPdlListLookupResolved,
    cx: *mut c_void,
) -> Result<CDerivedListBuildView, SiftError> {
    let mut view = unsafe { core::mem::zeroed::<CDerivedListBuildView>() };
    view.status = PDL_LOOKUP_SNAPSHOT;
    for i in 0..2 {
        let rls = call_b(2, &[], &[u64::from(rel_oid(r.heap[i]))], &[0, 16])?;
        if rls.u[0] != 0 {
            return Ok(view);
        }
    }
    let mut snap = { crate::maint_pg_ffi::vacuum::sift_vacuum_maint_snap(false) };
    if snap.is_null() {
        return Ok(view);
    }
    if qa(1, ptr::null(), ptr::null(), 10) == 0 {
        unsafe { crate::f2d_storage_ffi::f2_journal_ffi::ops::sift_f2_journal_flush() };
    }
    view.status = PDL_LOOKUP_JOURNAL;
    let mut why = take_stamps(r, snap, false, unsafe {
        &mut *view
            .stamps_raw
            .as_mut_ptr()
            .add(16)
            .cast::<[SiftConnStamp; 2]>()
    })?;
    if why == PDL_CONN_TRIMMED {
        if qa(1, ptr::null(), ptr::null(), 9) != 0 {
            view.status = PDL_LOOKUP_BUSY;
            return Ok(view);
        }
        let ls = call_b(2, &[], &[], &[2, 1])?;
        snap = ls.u[0] as *mut c_void;
        why = take_stamps(r, snap, true, unsafe {
            &mut *view
                .stamps_raw
                .as_mut_ptr()
                .add(16)
                .cast::<[SiftConnStamp; 2]>()
        })?;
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
        let rs = call_b(2, &[snap], &[], &[2, 0])?;
        view.snapshot = rs.u[0] as *mut c_void;
        view.owns_snapshot = true;
        view.header = unsafe { crate::f2::preagg::pod_cast(derived_header(r, &view)) };
        view.probe = derived_lookup_plan_rs(r, snap, cx, &mut view.probe_bytes, &mut view.status)?;
        if !entity.is_null() {
            unsafe { *(view.stamps_raw.as_mut_ptr().add(8).cast::<u32>()) = rel_oid(entity) };
            let lk = if !view.probe.is_null() {
                PDL_NO_LOCK
            } else {
                PDL_ACCESS_SHARE_LOCK
            };
            rel_close_op(3, entity, lk)?;
        }
        for i in 0..2 {
            unsafe { *(view.stamps_raw.as_mut_ptr().cast::<u32>().add(i)) = rel_oid(r.journal[i]) };
        }
    }
    Ok(view)
}

pub(crate) fn derived_cache_open_rs(
    source: &CListLookupSource,
    ncols: c_int,
    view_in: *const CDerivedListBuildView,
    snap: *mut c_void,
    parent_cx: *mut c_void,
    validation: *mut c_void,
) -> Result<*mut CDerivedListCache, SiftError> {
    let mut local = unsafe { core::mem::zeroed::<CDerivedListBuildView>() };
    let cx = mcxt_create(parent_cx, c"sift derived list cache", false)?;
    let old = mcxt_switch(cx)?;
    let cache_sz = qb(1, ptr::null(), ptr::null(), 16) as usize;
    let c = palloc_pg(cache_sz, true)?.cast::<CDerivedListCache>();
    let res = (|| -> Result<bool, SiftError> {
        unsafe { (*c).cx = cx };
        let mut rs_cache = ptr::null_mut();
        crate::guard::host_try(|eb| unsafe {
            crate::r3_f2_pc_ffi::lookup_decl_cache_ffi::sift_rs_lookup_cache_new(&mut rs_cache, eb)
        })?;
        unsafe { (*c).rs_cache = rs_cache };
        let ptrs = cache_ptrs(c.cast());
        // Register rs_cb (MemoryContextCallback { func, arg, next })
        let cb_p = ptrs[0].cast::<[*mut c_void; 3]>();
        unsafe {
            *cb_p = [
                sift_rs_lookup_cache_reset_cb as *mut c_void,
                c.cast(),
                ptr::null_mut(),
            ];
        }
        let _reg = call_c(7, &[cx, ptrs[0]], &[], &[6, 18])?;
        unsafe {
            (*c).validation = validation;
            (*c).str_cx = mcxt_create(cx, c"sift derived list strings", false)?;
            let gx = call_b(
                2,
                &[cx, c"sift derived list lookup".as_ptr().cast_mut().cast()],
                &[],
                &[6, 10],
            )?;
            (*c).lookup_cx = gx.u[0] as *mut c_void;
            (*c).scan_cx = mcxt_create(cx, c"sift derived list scan", false)?;
            (*c).scratch_cx = mcxt_create(cx, c"sift derived list scratch", false)?;
            (*c).entity_wide_cx = mcxt_create(cx, c"sift derived list wide entity", false)?;
            (*c).ncols = ncols;
            *ptrs[10].cast::<u32>() = qa(0, source.index, ptr::null(), 5) as u32;
        }
        let mut stored = unsafe { *source.schema };
        stored.ncols = ncols;
        let binding = CListLookupSource {
            schema: &stored,
            ..*source
        };
        let r = unsafe { &mut *(&raw mut (*c).r).cast::<CPdlListLookupResolved>() };
        let jptr = if !view_in.is_null() {
            unsafe { (*view_in).stamps_raw.as_ptr().cast::<u32>() }
        } else {
            ptr::null()
        };
        if list_lookup_resolve_rs(&binding, r, false, jptr)? != PDL_LOOKUP_OK {
            return Ok(false);
        }
        let view: &CDerivedListBuildView = if !snap.is_null() {
            let mut so = [0u64; 4];
            qb(1, snap, so.as_mut_ptr().cast(), 0);
            let iso = call_b(2, &[], &[], &[2, 4])?;
            if so[0] == 0 || iso.u[0] != 0 || !derived_qual_direct_rs(r.qual) {
                return Ok(false);
            }
            let rs = call_b(2, &[snap], &[], &[2, 0])?;
            local.snapshot = rs.u[0] as *mut c_void;
            unsafe { (*c).snap = local.snapshot };
            local.probe =
                derived_lookup_plan_rs(r, snap, cx, &mut local.probe_bytes, &mut local.status)?;
            &local
        } else if !view_in.is_null() {
            let rs = call_b(2, &[unsafe { (*view_in).snapshot }], &[], &[2, 0])?;
            unsafe { (*c).snap = rs.u[0] as *mut c_void };
            unsafe { &*view_in }
        } else {
            local = derived_cache_prepare_view_rs(r, cx)?;
            unsafe { (*c).snap = local.snapshot };
            if local.snapshot.is_null() {
                return Ok(false);
            }
            &local
        };
        unsafe { (*c).h = crate::f2::preagg::pod_cast(derived_header(r, view)) };
        let at = call_b(
            1,
            &[],
            &[u64::from(rel_oid(r.heap[0]))],
            &[5, 3, i64::from(r.entity_pk)],
        )?;
        let bt = call_b(1, &[], &[at.u[0]], &[5, 2])?;
        let pk_ty = bt.u[0] as u32;
        let tl = call_b(1, &[], &[u64::from(pk_ty)], &[5, 5])?;
        // entity_pk_type(u32), entity_pk_eq(u32), entity_pk_typlen(i16), entity_pk_byval(bool), entity_pk_align(u8)
        #[repr(C)]
        struct PkMeta {
            ty: u32,
            eq: u32,
            typlen: i16,
            byval: bool,
            align: u8,
        }
        unsafe {
            *ptrs[1].cast::<PkMeta>() = PkMeta {
                ty: pk_ty,
                eq: entity_eq(pk_ty),
                typlen: tl.i[2] as i16,
                byval: tl.u[1] != 0,
                align: tl.u[2] as u8,
            };
        }
        if !snap.is_null() {
            let mut eidx = ptr::null_mut();
            if !entity_open_index(r, snap, &mut eidx)? {
                return Ok(false);
            }
            unsafe { (*c).entity_idx = eidx };
        } else {
            let ent_oid = unsafe { *(view.stamps_raw.as_ptr().add(8).cast::<u32>()) };
            if ent_oid != 0 {
                unsafe {
                    (*c).entity_idx = rel_open_op(2, ent_oid, PDL_ACCESS_SHARE_LOCK, true)?;
                }
            }
        }
        if view.probe.is_null() {
            return Ok(false);
        }
        derived_lookup_open_probe_rs(c, view.probe)?;
        let btree = unsafe { *ptrs[5].cast::<*mut c_void>() };
        if btree.is_null() && rel_nblocks(r.heap[1]) > DERIVED_LOOKUP_HEAP_PAGES {
            return Ok(false);
        }
        if unsafe { (*c).entity_idx }.is_null() && !scan_entity_fallback(c)? {
            return Ok(false);
        }
        let fact_heap = rel_open_op(0, rel_indrelid(source.index), PDL_ACCESS_SHARE_LOCK, true)?;
        let pk = call_b(2, &[fact_heap], &[], &[6, 4])?;
        unsafe { (*c).fact_pk = pk.u[0] as *const c_void };
        rel_close_op(1, fact_heap, PDL_ACCESS_SHARE_LOCK)?;
        unsafe { sift_derived_lookup_cache_init(c.cast()) };
        let es = call_b(2, &[], &[], &[6, 0])?;
        let estate = es.u[0] as *mut c_void;
        // ptrs[9] = &c->estate; layout: estate(*mut), qual(*mut), slot(*mut), qual_direct(bool)
        #[repr(C)]
        struct ExecFields {
            estate: *mut c_void,
            qual: *mut c_void,
            slot: *mut c_void,
            qual_direct: bool,
        }
        unsafe { (*ptrs[9].cast::<ExecFields>()).estate = estate };
        let ttbl = qb(1, c.cast(), ptr::null(), 14) as *mut c_void;
        let sl = call_b(2, &[r.heap[1], ttbl], &[], &[3, 3])?;
        let iq = call_b(2, &[r.qual], &[], &[6, 1])?;
        unsafe {
            let ef = &mut *ptrs[9].cast::<ExecFields>();
            ef.slot = sl.u[0] as *mut c_void;
            ef.qual = iq.u[0] as *mut c_void;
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
            unsafe { sift_derived_cache_close(c.cast(), PDL_ACCESS_SHARE_LOCK as c_int) };
            Ok(ptr::null_mut())
        }
        Err(e) => {
            unsafe { sift_derived_cache_close(c.cast(), PDL_ACCESS_SHARE_LOCK as c_int) };
            Err(e)
        }
    }
}

pub(crate) fn walk_native_table_ref(node: *mut c_void, ctx: *mut c_void) -> bool {
    if node.is_null() {
        return false;
    }
    if qb(0, node, ptr::null(), 0) == 2 {
        let mut o = [0u64; 5];
        qb(0, node, o.as_mut_ptr().cast(), 2);
        return o[0] as u32 == PDL_REGCLASSOID
            && o[1] == 0
            && (o[2] as u32) == unsafe { *ctx.cast::<u32>() };
    }
    let mut a = SiftPdlArgs::default();
    a.i[0] = 2;
    a.i[1] = 4;
    a.p[0] = node;
    a.p[1] = ctx;
    leaf_b(1, &mut a).map(|()| a.u[0] != 0).unwrap_or(false)
}

pub(crate) fn check_old_lookup_dep(relid: u32, raw: *mut c_void) -> bool {
    f2c_phase_visit(161);
    let old = unsafe { &*raw.cast::<OldLookupDeps>() };
    let table = if old.standalone {
        let mut hr = SiftPdlArgs::default();
        hr.i[0] = 1;
        hr.u[0] = u64::from(relid);
        hr.u[1] = 1;
        leaf_a(4, &mut hr).map(|()| hr.u[0] as u32).unwrap_or(0)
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
    index: *mut c_void,
    old: *const OldLookupDeps,
) -> Result<(), SiftError> {
    f2c_phase_visit(162);
    let mut a = SiftPdlArgs::default();
    a.i[0] = 1;
    a.i[1] = 3;
    a.p[0] = index;
    a.p[1] = old.cast_mut().cast();
    leaf_b(2, &mut a)
}

pub(super) fn depend_on_lookup(
    index: *mut c_void,
    r: &CPdlListLookupResolved,
) -> Result<(), SiftError> {
    f2c_phase_visit(163);
    let _lk = call_a(3, &[], &[u64::from(r.unique), PDL_ACCESS_SHARE_LOCK], &[12])?;
    let uq = call_b(2, &[r.heap[0]], &[], &[0, 15, i64::from(r.entity_pk)])?;
    if uq.u[0] as u32 != r.unique {
        ereport_err(
            PDL_ERR_INVALID_OBJ_DEF,
            "list_lookup entity key must be unique",
            None,
            None,
        )?;
    }
    let mk = call_c(7, &[], &[u64::from(r.unique)], &[6, 0])?;
    let mut unique = mk.u[0] as *mut c_void;
    for i in 0..2 {
        let mut jid = CPdlJournalIdentity::default();
        let _bl = call_b(
            2,
            &[
                r.heap[i],
                r.journal[i],
                c"list_lookup".as_ptr().cast_mut().cast(),
                (&raw mut jid).cast(),
            ],
            &[],
            &[0, 7, if i == 0 { i64::from(r.entity_pk) } else { 0 }],
        )?;
        let au = call_c(7, &[unique], &[u64::from(jid.unique_oid)], &[6, 19])?;
        unique = au.u[0] as *mut c_void;
    }
    let idx_oid = rel_oid(index);
    for i in 0..list_len(unique) {
        let _dep = call_b(
            2,
            &[],
            &[u64::from(idx_oid), u64::from(list_nth_oid(unique, i))],
            &[1, 4],
        )?;
    }
    list_free_pg(unique)?;
    for att in [r.entity_pk, r.entity_attr] {
        let _dep = call_b(
            2,
            &[],
            &[u64::from(idx_oid), u64::from(rel_oid(r.heap[0]))],
            &[1, 4, i64::from(att)],
        )?;
    }
    let mut columns = r.where_columns;
    for att in [r.lk_attr, r.key[0], r.key[1], r.out[0], r.out[1]] {
        if att != 0 {
            let mv = call_b(1, &[r.heap[1]], &[], &[3, 7, i64::from(att)])?;
            let la = call_c(7, &[columns, mv.p[1]], &[], &[6, 2])?;
            columns = la.u[0] as *mut c_void;
        }
    }
    let rte = call_b(1, &[], &[u64::from(rel_oid(r.heap[1]))], &[3, 8])?;
    let _de = call_b(
        2,
        &[columns, rte.p[0]],
        &[u64::from(idx_oid), 0, 1],
        &[1, 4],
    )?;
    for i in 0..2 {
        let _cd = call_b(2, &[index, r.journal[i]], &[], &[0, 14])?;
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

pub(crate) unsafe fn sift_host_lookup_phase_visit(which: c_int) {
    f2c_phase_visit(if which == 0 { 157 } else { 158 });
}

pub(crate) unsafe fn sift_host_lookup_corrupt(index: *mut c_void, msg: *const c_char) -> ! {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 1;
        a.p[0] = index;
        a.p[1] = msg.cast_mut().cast();
        leaf_a(2, &mut a)
    });
    unreachable!()
}

pub(crate) unsafe fn sift_host_lookup_seg_corrupt(
    rel: *mut c_void,
    gen_v: u64,
    fmt: *const c_char,
    detail: *const c_char,
) -> ! {
    let formatted;
    let msg = if !detail.is_null() {
        let f = unsafe { core::ffi::CStr::from_ptr(fmt) }.to_string_lossy();
        let d = unsafe { core::ffi::CStr::from_ptr(detail) }.to_string_lossy();
        formatted = format!("{}\0", f.replacen("%s", &d, 1));
        formatted.as_ptr().cast()
    } else {
        fmt
    };
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 4;
        a.p[0] = rel;
        a.u[0] = gen_v;
        a.p[1] = msg.cast_mut().cast();
        leaf_a(2, &mut a)
    });
    unreachable!()
}

pub(crate) unsafe fn sift_host_lookup_unavailable_status(
    source: *const CListLookupSource,
    status: c_int,
) -> ! {
    pg_call(|| {
        let s = unsafe { &*source };
        let stage = unsafe {
            cstr_to_str(
                crate::r3_f2_pc_ffi::lookup_decl_cache_ffi::sift_rs_lookup_stage_name(status),
            )
        };
        let decl = s
            .decl
            .cast::<crate::r3_f2_pc_ffi::lookup_decl_cache_ffi::CListLookupDecl>();
        let r0 = unsafe { cstr_to_str((*decl).relation[0]) };
        let r1 = unsafe { cstr_to_str((*decl).relation[1]) };
        ereport_err(
            PDL_ERR_OBJ_NOT_IN_STATE,
            &format!(
                "could not open the list_lookup cache for index \"{}\"",
                rel_name(s.index)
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

pub(crate) unsafe fn sift_host_lookup_unavailable_cache(source: *const CListLookupSource) -> ! {
    unsafe { sift_host_lookup_unavailable_status(source, PDL_LOOKUP_CACHE) }
}

pub(crate) unsafe fn sift_host_lookup_validation_room(cache: *mut c_void, bytes: usize) -> bool {
    qb(1, cache, bytes as *const c_void, 5) != 0
}

pub(crate) unsafe fn sift_host_lookup_locators_match(
    r: *const CPdlListLookupResolved,
    h: *const SiftDerivedListHdr,
) -> bool {
    let rv = unsafe { &*r };
    let hv = unsafe { &*h.cast::<CPdlDerivedListHdr>() };
    rel_loc_eq(hv.entity_rel_loc, rv.heap[0])
        && rel_loc_eq(hv.entity_jrnl_loc, rv.journal[0])
        && rel_loc_eq(hv.lookup_rel_loc, rv.heap[1])
        && rel_loc_eq(hv.lookup_jrnl_loc, rv.journal[1])
}

pub(crate) unsafe fn sift_host_lookup_mvcc_lock(
    dlp: *const SiftDerivedListPart,
    snap: *mut c_void,
    dependent: bool,
) -> bool {
    pg_call_val(|| {
        f2c_phase_visit(160);
        let h = unsafe { &*(&raw const (*dlp).hdr).cast::<CPdlDerivedListHdr>() };
        let ent_attrs = journal_attr(h.entity_pk_attnum) | journal_attr(h.entity_attr_attnum);
        if !unchanged_rel(
            h.entity_relid,
            h.entity_jrnl_oid,
            h.entity_rel_loc,
            h.entity_jrnl_loc,
            if dependent {
                &h.entity_stamp
            } else {
                ptr::null()
            },
            snap,
            ent_attrs,
            ptr::null(),
        )? {
            return Ok(false);
        }
        if unchanged_rel(
            h.lookup_relid,
            h.lookup_jrnl_oid,
            h.lookup_rel_loc,
            h.lookup_jrnl_loc,
            if dependent {
                &h.lookup_stamp
            } else {
                ptr::null()
            },
            snap,
            0,
            dlp,
        )? {
            return Ok(true);
        }
        let _u1 = call_a(
            3,
            &[],
            &[u64::from(h.entity_jrnl_oid), PDL_ACCESS_SHARE_LOCK],
            &[11],
        )?;
        let _u2 = call_a(
            3,
            &[],
            &[u64::from(h.entity_relid), PDL_ACCESS_SHARE_LOCK],
            &[11],
        )?;
        Ok(false)
    })
}
