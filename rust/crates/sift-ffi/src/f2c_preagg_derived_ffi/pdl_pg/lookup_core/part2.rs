//! Split submodule of `pdl_pg::lookup_core`.

use super::*;

pub(crate) unsafe fn sift_host_lookup_fill_dirty_view(
    entry: *mut CLookupDirtyView,
    r: *const CPdlListLookupResolved,
    snap: *mut c_void,
    h: *const SiftDerivedListHdr,
) -> bool {
    pg_call_val(|| {
        if !unsafe { sift_host_lookup_locators_match(r, h) } {
            return Ok(false);
        }
        let rv = unsafe { &*r };
        let hv = unsafe { &*h.cast::<CPdlDerivedListHdr>() };
        let ent_attrs = journal_attr(hv.entity_pk_attnum) | journal_attr(hv.entity_attr_attnum);
        let spec_sig = unsafe {
            sift_lookup_spec_sig(hv.lk_attr_attnum, hv.lk_key_attnum[0], hv.lk_key_attnum[1])
        };
        let spec64 = kj_make_spec(hv.lk_attr_attnum, hv.lk_key_attnum[0], hv.lk_key_attnum[1]);
        let jk = call_b(2, &[rv.heap[0], rv.journal[0]], &[], &[0, 3])?;
        let ev = unsafe {
            &mut *entry.cast::<crate::f2c_preagg_derived_ffi::lookup_deps::SiftLookupDirtyView>()
        };
        let copy_bloom = |src: &[u8; 40],
                          dst: *mut u8,
                          do_bloom: bool,
                          bloom: &mut u64|
         -> Result<(), SiftError> {
            unsafe { ptr::copy_nonoverlapping(src.as_ptr(), dst, 40) };
            if do_bloom {
                let keys_p = unsafe { *(dst.cast::<*const i64>()) };
                let keys_n = unsafe { *(dst.add(24).cast::<u32>()) };
                crate::guard::host_try(|eb| unsafe {
                    crate::r3_f2_pc_ffi::lookup_build_read_ffi::sift_rs_lookup_bloom_union(
                        keys_p, keys_n, bloom, eb,
                    )
                })?;
            }
            Ok(())
        };
        let fetch_dirty = |idx: usize,
                           stamp: *const SiftConnStamp,
                           us: &[u64]|
         -> Result<Option<CJournalDirty>, SiftError> {
            let mut d = unsafe { core::mem::zeroed::<CJournalDirty>() };
            let r = call_b(
                2,
                &[rv.heap[idx], rv.journal[idx], stamp.cast_mut().cast(), snap, (&raw mut d).cast()],
                us,
                &[0, 4],
            )?;
            Ok((r.u[0] == PDL_CONN_OK).then_some(d))
        };
        if jk.u[0] != 0
            && (jk.i[2] as i16) == rv.entity_pk
            && let Some(ent) = fetch_dirty(0, &raw const hv.entity_stamp, &[ent_attrs])?
        {
            ev.entity_exact = ent.ok;
            ev.entity_unkeyed_add = ent.has_unkeyed_add;
            ev.entity_unchanged = ent.unchanged;
            copy_bloom(
                &ent.keys,
                (&raw mut ev.entity_ids).cast(),
                ev.entity_exact && !ev.entity_unchanged,
                &mut ev.entity_bloom_union,
            )?;
        }
        let lk_mask =
            lookup_attrs_mask(hv, ptr::null_mut(), ptr::null_mut(), rv.where_str, rv.qual)?;
        if let Some(mut lk) = fetch_dirty(
            1,
            &raw const hv.lookup_stamp,
            &[lk_mask, u64::from(spec_sig), spec64],
        )? {
            ev.lookup_exact = lk.ok && lk.map_exact;
            ev.lookup_unchanged = lk.unchanged;
            copy_bloom(
                &lk.map_hashes,
                (&raw mut ev.map_hashes).cast(),
                ev.lookup_exact && !ev.lookup_unchanged,
                &mut ev.map_bloom_union,
            )?;
            let _ = call_b(2, &[lk.keys.as_mut_ptr().cast()], &[], &[0, 13])?;
        }
        Ok(true)
    })
}

pub(crate) unsafe fn sift_derived_list_slots_current(
    lookup: *mut SiftDerivedListPart,
    first_slot: u32,
    nslots: u32,
    base: *mut c_void,
    schema: *const CColSchema,
    snap: *mut c_void,
) -> bool {
    pg_call_val(|| {
        let lp = unsafe { &mut *lookup };
        let index = lp.source;
        let opts = rel_options(index).cast::<CPdlPreaggIndexOptions>();
        let list = list_lookup_option_ptr(index);
        if !lp.deps_loaded {
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let st = unsafe {
                crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
                    sift_derived_list_load_deps(lookup);
                })
            };
            if st != SiftStatus::Ok {
                return Err(crate::guard::err_from_buf(st, &eb));
            }
        }
        let bypass_only = !lp.deps_v2_hdr.is_null()
            && (u32::from(unsafe { (*lp.deps_v2_hdr).flags }) & SIFT_LDEP_HDR_BYPASS_ONLY) != 0;
        let dep_zero = if !lp.dependent.is_null() {
            let ng = unsafe {
                (*lp.part
                    .cast::<crate::f2c_preagg_derived_ffi::preagg_api::abi::CPart>())
                .hdr
                .ngranules
            };
            let nbytes = (u64::from(ng) + 7) / 8;
            qb(1, lp.dependent.cast(), nbytes as *const c_void, 9) == 0
        } else {
            false
        };
        if bypass_only || dep_zero {
            return Ok(true);
        }
        if list.is_null() && (lp.refs.is_null() && lp.deps_v2_slots.is_null()) {
            return Ok(false);
        }
        if list.is_null() || (lp.refs.is_null() && lp.deps_v2_slots.is_null()) {
            return Ok(false);
        }
        let mut val_buf = [0u8; 112]; // sizeof(SiftMemTracker) == 112
        let mut mi = SiftPdlArgs::default();
        mi.i[0] = 6;
        mi.i[1] = 9;
        mi.p[0] = val_buf.as_mut_ptr().cast();
        mi.p[1] = c"sift lookup validation".as_ptr().cast_mut().cast();
        mi.p[2] = lp.cx;
        mi.u[0] = 1;
        mi.u[1] = 0; // SIFT_BUDGET_WORK_MEM
        mi.i[2] = 1;
        mi.i[3] = 1;
        leaf_b(2, &mut mi)?;
        // offsetof(SiftMemTracker, root_cx) == 8 (`const char *name` is at 0).
        let root_cx = unsafe { *(val_buf.as_ptr().add(8).cast::<*mut c_void>()) };
        let old = mcxt_switch(root_cx)?;
        let unnest = if opts.is_null() {
            ptr::null()
        } else {
            opt_str_at(opts.cast(), unsafe { (*opts).unnest })
        };
        let decl = list_lookup_parse_rs(list, unnest)?;
        let source = CListLookupSource {
            index,
            base,
            schema,
            decl,
        };
        let cache = derived_cache_open_rs(
            &source,
            unsafe { (*schema).ncols },
            ptr::null(),
            snap,
            root_cx,
            val_buf.as_mut_ptr().cast(),
        )?;
        mcxt_switch(old)?;
        let mut ok = false;
        if !cache.is_null() {
            let mut bv = unsafe { core::mem::zeroed::<CDerivedListBuildView>() };
            bv.snapshot = unsafe { (*cache).snap };
            bv.header = unsafe { (*cache).h };
            bv.where_str = unsafe { (*cache).r.where_str.cast_mut() };
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let res = unsafe {
                crate::f2c_preagg_derived_ffi::host_try::host_try(&mut eb, || {
                    sift_derived_list_matches_view(lookup, (&raw const bv).cast())
                        && sift_derived_list_refs_current(
                            lookup,
                            first_slot,
                            nslots,
                            cache.cast(),
                            false,
                        )
                })
            };
            unsafe { sift_derived_cache_close(cache.cast(), PDL_ACCESS_SHARE_LOCK as c_int) };
            let me = call_c(7, &[val_buf.as_mut_ptr().cast()], &[], &[5, 30])?;
            match res {
                Ok(v) => ok = v,
                Err(st) => return Err(crate::guard::err_from_buf(st, &eb)),
            }
            return Ok(ok);
        }
        let me = call_c(7, &[val_buf.as_mut_ptr().cast()], &[], &[5, 30])?;
        Ok(ok)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_lookup_begin_for_index(
    index: *mut c_void,
    ncols: c_int,
    _decl: *const c_void,
    view: *mut CDerivedListBuildView,
    int_card: *const u8,
    rows: *const c_void,
    cx: *mut c_void,
    owns_cache_out: *mut bool,
    schema_out: *mut *const CColSchema,
    row_card_out: *mut *mut u8,
) -> *mut CDerivedListCache {
    pg_call_val(|| {
        unsafe { *row_card_out = ptr::null_mut() };
        if list_lookup_option_ptr(index).is_null() {
            return Ok(ptr::null_mut());
        }
        let pa = call_b(2, &[index], &[], &[0, 21])?;
        let dis = call_b(3, &[pa.u[0] as *mut c_void], &[], &[5, 5])?;
        if dis.u[0] != 0 {
            return Ok(ptr::null_mut());
        }
        let source = list_lookup_source_rs(index)?;
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let cache = match unsafe {
            crate::f2c_preagg_derived_ffi::host_try::host_try(&mut eb, || {
                sift_host_lookup_begin_open(
                    (&raw const source).cast(),
                    ncols,
                    view.cast(),
                    cx,
                    owns_cache_out,
                    schema_out.cast(),
                )
            })
        } {
            Ok(p) => p.cast::<CDerivedListCache>(),
            Err(st) => return Err(crate::guard::err_from_buf(st, &eb)),
        };
        if !cache.is_null() {
            let card = palloc_pg(ncols.max(1) as usize, true)?.cast::<u8>();
            let indkey = qa(0, index, ptr::null(), 16) as *const i16;
            let pk = unsafe { (*cache).fact_pk };
            let cols = unsafe { (*source.schema).cols.cast::<CPdlColDef>() };
            for c in 0..(ncols as usize) {
                let d = unsafe { &*cols.add(c) };
                let att = i32::from(unsafe { *indkey.add((d.attno - 1) as usize) });
                let is_wide = d.lanes > 1;
                let is_der = (d.flags & 96) != 0; // SIFT_COLD_DERIVED
                let in_pk = qa(
                    2,
                    pk,
                    (att - PDL_FIRST_LOW_ATTNO) as usize as *const c_void,
                    4,
                ) != 0;
                if d.parent >= 0 || d.kind != 1 || is_wide || is_der || in_pk {
                    continue;
                }
                if d.col_type == 8 {
                    // SIFT_COLT_TEXT
                    unsafe { *card.add(c) = 1 };
                } else if matches!(d.col_type, 1 | 2 | 3 | 4) {
                    // BOOL, INT2, INT4, INT8
                    if !int_card.is_null() {
                        unsafe { *card.add(c) = *int_card.add(c) };
                    } else if !rows.is_null() {
                        // SiftRows: nrows at offset 0, cols at offset 32; sizeof(SiftColIn) == 120.
                        let rnrows = unsafe { *(rows.cast::<c_int>()) };
                        let rcols = unsafe { *(rows.cast::<u8>().add(32).cast::<*const u8>()) };
                        let mut sd = SiftPdlArgs::default();
                        sd.i[0] = 6;
                        sd.i[1] = 12;
                        sd.p[0] = unsafe { rcols.add(c * 120) }.cast_mut().cast();
                        sd.i[2] = i64::from(rnrows);
                        sd.i[3] = SIFT_PAG_DERIVED_CARD;
                        leaf_b(2, &mut sd)?;
                        unsafe { *card.add(c) = sd.u[0] as u8 };
                    }
                }
            }
            unsafe { *row_card_out = card };
        }
        Ok(cache)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_str_hash(p: *const c_char, len: u32) -> u32 {
    qb(1, p.cast(), len as usize as *const c_void, 8) as u32
}

pub(crate) unsafe fn sift_host_lookup_entity_full_find(
    entity_full: *mut c_void,
    key: i64,
) -> *const c_void {
    pg_call_val(|| {
        let mut hs = SiftPdlArgs::default();
        hs.i[0] = 5;
        hs.i[1] = 1;
        hs.p[0] = entity_full;
        hs.p[1] = (&raw const key).cast_mut().cast();
        hs.i[2] = 0; // HASH_FIND
        leaf_b(2, &mut hs)?;
        if hs.p[2].is_null() {
            Ok(ENTITY_ATTR_NULL)
        } else {
            Ok(unsafe { (*hs.p[2].cast::<EntityFullEntry>()).attr })
        }
    })
}

pub(crate) unsafe fn sift_host_lookup_free_estate(estate: *mut c_void) {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 6;
        a.i[1] = 3;
        a.p[0] = estate;
        leaf_b(2, &mut a)
    });
}

pub(crate) unsafe fn sift_host_lookup_entity_probe_one(
    c: *mut CDerivedListCache,
    key: i64,
) -> *const c_void {
    pg_call_val(|| {
        let eidx = unsafe { (*c).entity_idx };
        if eidx.is_null() {
            return Ok(ENTITY_ATTR_NULL);
        }
        let ptrs = cache_ptrs(c.cast());
        let pk_ty = unsafe { *ptrs[1].cast::<u32>() };
        let pk_eq = unsafe { *ptrs[1].cast::<u32>().add(1) };
        let Some(d) = entity_key_datum(pk_ty, key) else {
            unsafe { sift_rs_lookup_entity_cache_put(c.cast(), key, ENTITY_ATTR_NULL.cast()) };
            return Ok(ENTITY_ATTR_NULL);
        };
        let old = mcxt_switch(unsafe { (*c).scan_cx })?;
        let mut sk = [0u8; 80]; // sizeof(ScanKeyData) <= 72
        let coll = unsafe { *(qa(0, eidx, ptr::null(), 18) as *const u32) };
        let ski = call_b(
            2,
            &[sk.as_mut_ptr().cast()],
            &[u64::from(pk_ty), u64::from(coll), u64::from(pk_eq), d],
            &[4, 7, 0, 1],
        )?;
        entity_ensure_scan(c, sk.as_mut_ptr().cast())?;
        let mut attr = ENTITY_ATTR_NULL;
        loop {
            let nx = call_b(2, &[ptrs[2]], &[], &[4, 2])?;
            if nx.u[0] == 0 {
                break;
            }
            if attr == ENTITY_ATTR_NULL
                && nx.u[2] == 0
                && entity_pk_i64(pk_ty, nx.u[1]) == key
                && nx.u[4] == 0
            {
                attr = derived_str_intern_datum_rs(
                    c.cast(),
                    nx.u[3],
                    unsafe { (*c).entity_wide_cx },
                    0,
                )?;
            }
        }
        mcxt_switch(old)?;
        if !attr.is_null()
            && (attr == ENTITY_ATTR_NULL
                || (qb(1, attr, ptr::null(), 7) as *mut c_void) != unsafe { (*c).entity_wide_cx })
        {
            unsafe { sift_rs_lookup_entity_cache_put(c.cast(), key, attr.cast()) };
        }
        Ok(attr)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cache_prefetch_fks(
    c: *mut CDerivedListCache,
    fks: *mut i64,
    nfks: c_int,
    scratch_cx: *mut c_void,
) {
    pg_call(|| {
        let eidx = unsafe { (*c).entity_idx };
        if eidx.is_null() || nfks <= 0 {
            return Ok(());
        }
        let ptrs = cache_ptrs(c.cast());
        let last_fk = unsafe { *ptrs[4].cast::<i64>() };
        let last_fk_valid = unsafe { *ptrs[4].cast::<u8>().add(16).cast::<bool>() };
        let mut m = 0i32;
        crate::guard::host_try(|eb| unsafe {
            crate::r3_f2_pc_ffi::lookup_decl_cache_ffi::sift_rs_entity_filter_missing_fks(
                (*c).rs_cache,
                fks,
                nfks,
                last_fk_valid,
                last_fk,
                &mut m,
                eb,
            )
        })?;
        if m < 2 {
            return Ok(());
        }
        #[repr(C)]
        struct PkMeta {
            ty: u32,
            eq: u32,
            typlen: i16,
            byval: bool,
            align: u8,
        }
        let pm = unsafe { &*ptrs[1].cast::<PkMeta>() };
        let coll = unsafe { *(qa(0, eidx, ptr::null(), 18) as *const u32) };
        let old = mcxt_switch(scratch_cx)?;
        #[cfg(feature = "testing")]
        let mut batches = 0i32;
        let mut off = 0usize;
        while off < (m as usize) {
            let end = (m as usize).min(off + ENTITY_BATCH_MAX);
            let mut vals = [0u64; ENTITY_BATCH_MAX];
            let mut nv = 0usize;
            for i in off..end {
                let fk = unsafe { *fks.add(i) };
                unsafe { sift_rs_lookup_entity_cache_put(c.cast(), fk, ENTITY_ATTR_NULL.cast()) };
                if let Some(d) = entity_key_datum(pm.ty, fk) {
                    vals[nv] = d;
                    nv += 1;
                }
            }
            if nv > 0 {
                let ca = call_b(
                    2,
                    &[vals.as_mut_ptr().cast()],
                    &[u64::from(pm.ty), u64::from(pm.byval), u64::from(pm.align)],
                    &[3, 10, nv as i64, i64::from(pm.typlen)],
                )?;
                let arr = ca.u[0] as *mut c_void;
                let mut sk = [0u8; 80];
                let ski = call_b(
                    2,
                    &[sk.as_mut_ptr().cast()],
                    &[
                        u64::from(pm.ty),
                        u64::from(coll),
                        u64::from(pm.eq),
                        arr as u64,
                    ],
                    &[4, 7, PDL_SK_SEARCHARRAY, 1],
                )?;
                mcxt_switch(unsafe { (*c).scan_cx })?;
                entity_ensure_scan(c, sk.as_mut_ptr().cast())?;
                loop {
                    let nx = call_b(2, &[ptrs[2]], &[], &[4, 2])?;
                    if nx.u[0] == 0 {
                        break;
                    }
                    if nx.u[2] == 0 && nx.u[4] == 0 {
                        let k = entity_pk_i64(pm.ty, nx.u[1]);
                        let attr =
                            derived_str_intern_datum_rs(c.cast(), nx.u[3], ptr::null_mut(), 0)?;
                        if !attr.is_null() {
                            unsafe { sift_rs_lookup_entity_cache_put(c.cast(), k, attr.cast()) };
                        } else {
                            unsafe { sift_rs_lookup_entity_cache_erase(c.cast(), k) };
                        }
                    }
                }
                #[cfg(feature = "testing")]
                {
                    batches += 1;
                }
                mcxt_switch(scratch_cx)?;
                pfree_pg(arr)?;
                let ci = call_a(2, &[], &[], &[13])?;
            }
            off += ENTITY_BATCH_MAX;
        }
        #[cfg(feature = "testing")]
        {
            qc(0, batches as usize as *const c_void, ptr::null(), 7);
        }
        mcxt_switch(old)?;
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cache_prepare_view(
    r: *const CPdlListLookupResolved,
    cx: *mut c_void,
) -> CDerivedListBuildView {
    let mut out = unsafe { core::mem::zeroed::<CDerivedListBuildView>() };
    pg_call(|| {
        out = derived_cache_prepare_view_rs(unsafe { &*r }, cx)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cache_open(
    source: *const CListLookupSource,
    ncols: c_int,
    view: *const CDerivedListBuildView,
    snap: *mut c_void,
    parent_cx: *mut c_void,
    validation: *mut c_void,
) -> *mut CDerivedListCache {
    pg_call_val(|| {
        derived_cache_open_rs(
            unsafe { &*source },
            ncols,
            view,
            snap,
            parent_cx,
            validation,
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_ddl(source: *const CListLookupSource) {
    pg_call(|| {
        let s = unsafe { &*source };
        let mut r = CPdlListLookupResolved::default();
        if !s.decl.is_null()
            && list_lookup_resolve_rs(s, &mut r, true, ptr::null())? == PDL_LOOKUP_OK
        {
            clear_lookup_columns(s.index, ptr::null())?;
            depend_on_lookup(s.index, &r)?;
        }
        list_lookup_resolved_close_rs(&mut r, PDL_NO_LOCK)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_reset(index: *mut c_void, before: u64) {
    pg_call(|| {
        f2c_phase_visit(164);
        let ur = call_b(2, &[], &[before], &[1, 5])?;
        let lookup = ur.p[0].cast::<c_char>();
        let unnest = ur.p[1].cast::<c_char>();
        if lookup.is_null() {
            return Ok(());
        }
        let current = list_lookup_option_ptr(index);
        if !current.is_null() && unsafe { cstr_to_str(lookup) == cstr_to_str(current) } {
            return Ok(());
        }
        let d = list_lookup_parse_rs(lookup, unnest)?
            .cast::<crate::r3_f2_pc_ffi::lookup_decl_cache_ffi::CListLookupDecl>();
        let e1 = call_b(1, &[index], &[], &[4, PDL_ANUM_INDPRED])?;
        let e2 = call_b(1, &[index], &[], &[4, PDL_ANUM_INDPRS])?;
        let fact = rel_indrelid(index);
        let mut deps = OldLookupDeps {
            table: [0; 2],
            fact,
            predicate: e1.p[1],
            expressions: e2.p[1],
            standalone: rel_am(index) == qa(1, ptr::null(), ptr::null(), 1) as u32,
        };
        for i in 0..2 {
            let cr = call_b(
                2,
                &[
                    unsafe { (*d).schema[i] }.cast(),
                    unsafe { (*d).relation[i] }.cast(),
                ],
                &[u64::from(fact), PDL_NO_LOCK, 1],
                &[0, 12],
            )?;
            deps.table[i] = cr.u[0] as u32;
        }
        clear_lookup_columns(index, &deps)
    });
}
