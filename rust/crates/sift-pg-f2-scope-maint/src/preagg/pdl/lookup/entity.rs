use crate::preagg::pdl::lookup::*;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sift_host_lookup_fill_dirty_view(
    entry: *mut CLookupDirtyView,
    r: *const CPdlListLookupResolved,
    snap: *mut sift_abi::HostSnap,
    h: *const SiftDerivedListHdr,
) -> bool {
    pg_call_val(|| {
        if !unsafe { sift_host_lookup_locators_match(r, h) } {
            return Ok(false);
        }
        let (rv, hv) = unsafe { (&*r, &*h.cast::<CPdlDerivedListHdr>()) };
        let ent_attrs = journal_attr(hv.entity_pk_attnum) | journal_attr(hv.entity_attr_attnum);
        let spec_sig =
            sift_lookup_spec_sig(hv.lk_attr_attnum, hv.lk_key_attnum[0], hv.lk_key_attnum[1]);
        let spec64 = kj_make_spec(hv.lk_attr_attnum, hv.lk_key_attnum[0], hv.lk_key_attnum[1]);
        let jk = sift_pdl_pg_f2_journal_key(rv.heap[0], rv.journal[0])?;
        let ev =
            unsafe { &mut *entry.cast::<crate::f2::preagg::lookup::deps::SiftLookupDirtyView>() };
        let copy_bloom = |src: &[u8; 40],
                          dst: *mut u8,
                          do_bloom: bool,
                          bloom: &mut u64|
         -> Result<(), SiftError> {
            unsafe { sift_pg_base::guard::copy_opt(src.as_ptr(), dst, 40) };
            if do_bloom {
                let (keys_p, keys_n) = unsafe {
                    (
                        *(dst.cast::<*const i64>()),
                        core::ptr::read_unaligned(dst.add(24).cast::<u32>()),
                    )
                };
                unsafe {
                    crate::host::sift_rs_lookup_bloom_union(
                        opt_slice(keys_p, keys_n as usize),
                        bloom,
                    )
                }?;
            }
            Ok(())
        };
        let fetch_dirty = |idx: usize,
                           stamp: *const SiftConnStamp,
                           us: [u64; 3]|
         -> Result<Option<CJournalDirty>, SiftError> {
            let mut d = CJournalDirty::default();
            let r = sift_pdl_pg_f2_journal_dirty(
                rv.heap[idx],
                rv.journal[idx],
                stamp.cast_mut().cast(),
                snap.cast(),
                (&raw mut d).cast(),
                us[0],
                us[1],
                us[2],
            )?;
            Ok((r == PDL_CONN_OK).then_some(d))
        };
        if jk.1 != 0
            && (jk.0 as i16) == rv.entity_pk
            && let Some(ent) = fetch_dirty(0, &raw const hv.entity_stamp, [ent_attrs, 0, 0])?
        {
            ev.entity_exact = ent.ok;
            ev.entity_unkeyed_add = ent.has_unkeyed_add;
            ev.entity_unchanged = ent.unchanged;
            copy_bloom(
                unsafe { &*(&raw const ent.keys).cast() },
                (&raw mut ev.entity_ids).cast(),
                ev.entity_exact && !ev.entity_unchanged,
                &mut ev.entity_bloom_union,
            )?;
        }
        let lk_mask = lookup_attrs_mask(
            hv,
            ptr::null_mut(),
            ptr::null_mut(),
            rv.where_str,
            rv.qual.cast(),
        )?;
        if let Some(mut lk) = fetch_dirty(
            1,
            &raw const hv.lookup_stamp,
            [lk_mask, u64::from(spec_sig), spec64],
        )? {
            ev.lookup_exact = lk.ok && lk.map_exact;
            ev.lookup_unchanged = lk.unchanged;
            copy_bloom(
                unsafe { &*(&raw const lk.map_hashes).cast() },
                (&raw mut ev.map_hashes).cast(),
                ev.lookup_exact && !ev.lookup_unchanged,
                &mut ev.map_bloom_union,
            )?;
            let _ = sift_pdl_pg_conn_keys_free((&raw mut lk.keys).cast())?;
        }
        Ok(true)
    })
}
pub(crate) unsafe fn sift_derived_list_slots_current(
    lookup: *mut SiftDerivedListPart,
    first_slot: u32,
    nslots: u32,
    base: *mut u8,
    schema: *const CColSchema,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    unsafe {
        pg_call_val(|| {
            let lp = &mut *lookup;
            let index = lp.source;
            let opts = rel_options(index.cast()).cast::<CPdlPreaggIndexOptions>();
            let list = list_lookup_option_ptr(index.cast());
            if !lp.deps_loaded {
                sift_pg_base::pg::pg_try_call(|| {
                    sift_derived_list_load_deps(lookup);
                })?;
            }
            let bypass_only = !lp.deps_v2_hdr.is_null()
                && (u32::from((*lp.deps_v2_hdr).flags) & SIFT_LDEP_HDR_BYPASS_ONLY) != 0;
            let dep_zero = if !lp.dependent.is_null() {
                let ng = (*lp.part.cast::<crate::f2::preagg::api::abi::CPart>())
                    .hdr
                    .ngranules;
                let nbytes = (u64::from(ng) + 7) / 8;
                sift_pdl_popcount(lp.dependent.cast(), (nbytes) as usize) == 0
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
            let mut val_buf = [0u64; 14]; // sizeof(SiftMemTracker) == 112
            sift_pdl_pg_mem_init(
                1,
                1,
                val_buf.as_mut_ptr().cast(),
                c"sift lookup validation".as_ptr().cast_mut().cast(),
                lp.cx.cast(),
                1,
                0,
            )?;
            let root_cx = *(val_buf.as_ptr().cast::<u8>().add(8).cast::<*mut c_void>());
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(root_cx.cast());
            let unnest = if opts.is_null() {
                ptr::null()
            } else {
                opt_str_at(opts.cast(), (*opts).unnest)
            };
            let decl = list_lookup_parse_rs(list, unnest)?;
            let source = CListLookupSource {
                index: index.cast(),
                base,
                schema,
                decl,
            };
            let cache = derived_cache_open_rs(
                &source,
                (*schema).ncols,
                ptr::null(),
                snap,
                root_cx.cast(),
                val_buf.as_mut_ptr().cast(),
            )?;
            drop(_mcxt);
            let mut ok = false;
            if !cache.is_null() {
                let mut bv = <CDerivedListBuildView as FromZeros>::new_zeroed();
                bv.snapshot = (*cache).snap;
                bv.header = (*cache).h;
                bv.where_str = (*cache).r.where_str.cast_mut();
                let mut eb = sift_abi::SiftErrBuf::default();
                let res = sift_pg_f2_storage::host::try_thunk(&mut eb, || {
                    sift_derived_list_matches_view(lookup, &raw const bv)
                        && sift_derived_list_refs_current(
                            lookup,
                            first_slot,
                            nslots,
                            cache.cast(),
                            false,
                        )
                });
                sift_derived_cache_close(cache.cast(), PDL_ACCESS_SHARE_LOCK as i32);
                sift_pdl_pg_mem_end(val_buf.as_mut_ptr().cast())?;
                match res {
                    Ok(v) => ok = v,
                    Err(st) => return Err(crate::guard::err_from_buf(st, &eb)),
                }
                return Ok(ok);
            }
            sift_pdl_pg_mem_end(val_buf.as_mut_ptr().cast())?;
            Ok(ok)
        })
    }
}
#[derive(Debug)]
pub struct SiftHostLookupBeginForIndexArgs {
    pub index: *mut sift_abi::HostRel,
    pub ncols: c_int,
    pub _decl: *const c_void,
    pub view: *mut CDerivedListBuildView,
    pub int_card: *const u8,
    pub rows: *const c_void,
    pub cx: *mut sift_abi::HostMemCtx,
    pub owns_cache_out: *mut bool,
    pub schema_out: *mut *const CColSchema,
    pub row_card_out: *mut *mut u8,
}
pub unsafe fn sift_host_lookup_begin_for_index(
    SiftHostLookupBeginForIndexArgs {
        index,
        ncols,
        _decl,
        view,
        int_card,
        rows,
        cx,
        owns_cache_out,
        schema_out,
        row_card_out,
    }: SiftHostLookupBeginForIndexArgs,
) -> *mut CDerivedListCache {
    unsafe {
        pg_call_val(|| {
            *row_card_out = ptr::null_mut();
            if list_lookup_option_ptr(index.cast()).is_null() {
                return Ok(ptr::null_mut());
            }
            let pa = sift_pdl_pg_col_options_preagg(index.cast())?;
            let dis = sift_pdl_pg_preagg_decl_disabled(pa);
            if dis != 0 {
                return Ok(ptr::null_mut());
            }
            let source = list_lookup_source_rs(index)?;
            let mut eb = sift_abi::SiftErrBuf::default();
            let cache = match sift_pg_f2_storage::host::try_thunk(&mut eb, || {
                sift_host_lookup_begin_open(
                    (&raw const source).cast(),
                    ncols,
                    view,
                    cx,
                    owns_cache_out,
                    schema_out.cast(),
                )
            }) {
                Ok(p) => p.cast::<CDerivedListCache>(),
                Err(st) => return Err(crate::guard::err_from_buf(st, &eb)),
            };
            if !cache.is_null() {
                let card = palloc_pg(ncols.max(1) as usize, true)?.cast::<u8>();
                let indkey = sift_pdl_indkey(index.cast());
                let (pk, cols) = ((*cache).fact_pk, (*source.schema).cols.cast::<CPdlColDef>());
                for (c, d) in opt_slice(cols, ncols.max(0) as usize).iter().enumerate() {
                    let att = i32::from(*indkey.add((d.attno - 1) as usize));
                    let is_wide = d.lanes > 1;
                    let is_der = (d.flags & 96) != 0; // SIFT_COLD_DERIVED
                    let in_pk =
                        sift_pdl_bms_has(pk.cast(), (att - PDL_FIRST_LOW_ATTNO) as usize) != 0;
                    if d.parent >= 0 || d.kind != 1 || is_wide || is_der || in_pk {
                        continue;
                    }
                    if d.col_type == 8 {
                        *card.add(c) = 1;
                    } else if matches!(d.col_type, 1 | 2 | 3 | 4) {
                        if !int_card.is_null() {
                            *card.add(c) = *int_card.add(c);
                        } else if !rows.is_null() {
                            let rnrows = *(rows.cast::<c_int>());
                            let rcols = *(rows.cast::<u8>().add(32).cast::<*const u8>());
                            let sd = sift_pdl_pg_pag_sample_distinct(
                                i64::from(rnrows),
                                SIFT_PAG_DERIVED_CARD as i64,
                                rcols.add(c * 120).cast_mut().cast(),
                            )?;
                            *card.add(c) = sd as u8;
                        }
                    }
                }
                *row_card_out = card;
            }
            Ok(cache)
        })
    }
}
pub unsafe fn sift_derived_str_hash(p: *const c_char, len: u32) -> u32 {
    sift_pdl_hash_bytes(p.cast(), len as usize)
}
pub(crate) unsafe fn sift_host_lookup_entity_full_find(
    entity_full: *mut c_void,
    key: i64,
) -> *const c_void {
    pg_call_val(|| {
        let hs = sift_pdl_pg_hash_search(0, entity_full, (&raw const key).cast_mut().cast())?;
        if hs.0.is_null() {
            Ok(ENTITY_ATTR_NULL)
        } else {
            Ok(unsafe { (*hs.0.cast::<EntityFullEntry>()).attr })
        }
    })
}
pub(crate) unsafe fn sift_host_lookup_free_estate(estate: *mut sift_abi::PgExecutorState) {
    pg_call(|| sift_pdl_pg_exec_reset_tuple_table(estate.cast()));
}
pub(crate) unsafe fn sift_host_lookup_entity_probe_one(
    c: *mut CDerivedListCache,
    key: i64,
) -> *const c_void {
    unsafe {
        pg_call_val(|| {
            let eidx = (*c).entity_idx;
            if eidx.is_null() {
                return Ok(ENTITY_ATTR_NULL);
            }
            let ptrs = cache_ptrs(c.cast());
            let (pk_ty, pk_eq) = (
                core::ptr::read_unaligned(ptrs[1].cast::<u32>()),
                core::ptr::read_unaligned(ptrs[1].cast::<u32>().add(1)),
            );
            let Some(d) = entity_key_datum(pk_ty, key) else {
                sift_rs_lookup_entity_cache_put(c.cast(), key, ENTITY_ATTR_NULL);
                return Ok(ENTITY_ATTR_NULL);
            };
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*c).scan_cx);
            let mut sk = [0u8; 80]; // sizeof(ScanKeyData) <= 72
            let coll = *(sift_pdl_indcollation(eidx.cast()));
            sift_pdl_pg_scan_key_entry_initialize(
                0,
                1,
                sk.as_mut_ptr().cast(),
                u64::from(pk_ty),
                u64::from(coll),
                u64::from(pk_eq),
                d,
            )?;
            entity_ensure_scan(c, sk.as_mut_ptr().cast())?;
            let mut attr = ENTITY_ATTR_NULL;
            loop {
                let nx = sift_pdl_pg_ixscan_next(ptrs[2])?;
                if nx.0 == 0 {
                    break;
                }
                if attr == ENTITY_ATTR_NULL
                    && nx.2 == 0
                    && entity_pk_i64(pk_ty, nx.1) == key
                    && nx.4 == 0
                {
                    attr = derived_str_intern_datum_rs(c.cast(), nx.3, (*c).entity_wide_cx, 0)?;
                }
            }
            drop(_mcxt);
            if !attr.is_null()
                && (attr == ENTITY_ATTR_NULL
                    || (sift_pdl_chunk_context(attr)) != (*c).entity_wide_cx.cast())
            {
                sift_rs_lookup_entity_cache_put(c.cast(), key, attr);
            }
            Ok(attr)
        })
    }
}
pub unsafe fn sift_derived_cache_prefetch_fks(
    c: *mut CDerivedListCache,
    fks: *mut i64,
    nfks: c_int,
    scratch_cx: *mut sift_abi::HostMemCtx,
) {
    unsafe {
        pg_call(|| {
            let eidx = (*c).entity_idx;
            if eidx.is_null() || nfks <= 0 {
                return Ok(());
            }
            let ptrs = cache_ptrs(c.cast());
            #[repr(C)]
            struct LastFkState {
                fk: i64,
                _mid: [u8; 8],
                valid: bool,
            }
            const _: () = assert!(core::mem::offset_of!(LastFkState, valid) == 16);
            let last_fk_state = &*ptrs[4].cast::<LastFkState>();
            let (last_fk, last_fk_valid) = (last_fk_state.fk, last_fk_state.valid);
            let mut m = 0i32;
            (crate::host::sift_rs_entity_filter_missing_fks(
                (*c).rs_cache,
                opt_slice_mut(fks, nfks.max(0) as usize),
                last_fk_valid,
                last_fk,
                &mut m,
            ))?;
            if m < 2 {
                return Ok(());
            }
            let (pm, coll) = (
                &*ptrs[1].cast::<PkMeta>(),
                *(sift_pdl_indcollation(eidx.cast())),
            );
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch_cx);
            #[cfg(feature = "testing")]
            let mut batches = 0i32;
            let mut off = 0usize;
            while off < (m as usize) {
                let end = (m as usize).min(off + ENTITY_BATCH_MAX);
                let mut vals = [0u64; ENTITY_BATCH_MAX];
                let mut nv = 0usize;
                for i in off..end {
                    let fk = *fks.add(i);
                    sift_rs_lookup_entity_cache_put(c.cast(), fk, ENTITY_ATTR_NULL);
                    if let Some(d) = entity_key_datum(pm.ty, fk) {
                        vals[nv] = d;
                        nv += 1;
                    }
                }
                if nv > 0 {
                    let ca = sift_pdl_pg_construct_array(
                        nv as i64,
                        i64::from(pm.typlen),
                        vals.as_mut_ptr().cast(),
                        u64::from(pm.ty),
                        u64::from(pm.byval),
                        u64::from(pm.align),
                    )?;
                    let arr = ca;
                    let mut sk = [0u8; 80];
                    sift_pdl_pg_scan_key_entry_initialize(
                        PDL_SK_SEARCHARRAY,
                        1,
                        sk.as_mut_ptr().cast(),
                        u64::from(pm.ty),
                        u64::from(coll),
                        u64::from(pm.eq),
                        arr as u64,
                    )?;
                    let _scan_mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*c).scan_cx);
                    entity_ensure_scan(c, sk.as_mut_ptr().cast())?;
                    loop {
                        let nx = sift_pdl_pg_ixscan_next(ptrs[2])?;
                        if nx.0 == 0 {
                            break;
                        }
                        if nx.2 == 0 && nx.4 == 0 {
                            let k = entity_pk_i64(pm.ty, nx.1);
                            let attr =
                                derived_str_intern_datum_rs(c.cast(), nx.3, ptr::null_mut(), 0)?;
                            if !attr.is_null() {
                                sift_rs_lookup_entity_cache_put(c.cast(), k, attr);
                            } else {
                                sift_rs_lookup_entity_cache_erase(c.cast(), k);
                            }
                        }
                    }
                    #[cfg(feature = "testing")]
                    {
                        batches += 1;
                    }
                    drop(_scan_mcxt);
                    pfree_pg(arr)?;
                    sift_pdl_pg_check_for_interrupts()?;
                }
                off += ENTITY_BATCH_MAX;
            }
            #[cfg(feature = "testing")]
            {
                sift_pdl_note_batches(batches as usize);
            }
            drop(_mcxt);
            Ok(())
        });
    }
}
pub(crate) unsafe fn sift_derived_cache_prepare_view(
    r: *const CPdlListLookupResolved,
    cx: *mut sift_abi::HostMemCtx,
) -> CDerivedListBuildView {
    unsafe {
        let mut out = <CDerivedListBuildView as FromZeros>::new_zeroed();
        pg_call(|| {
            out = derived_cache_prepare_view_rs(&*r, cx)?;
            Ok(())
        });
        out
    }
}
pub unsafe extern "C" fn sift_derived_cache_open(
    source: *const CListLookupSource,
    ncols: c_int,
    view: *const CDerivedListBuildView,
    snap: *mut sift_abi::HostSnap,
    parent_cx: *mut sift_abi::HostMemCtx,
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
pub unsafe extern "C" fn sift_list_lookup_reset(index: *mut sift_abi::HostRel, before: u64) {
    unsafe {
        pg_call(|| {
            f2c_phase_visit(164);
            let ur = sift_pdl_pg_find_options(before)?;
            let lookup = ur.0.cast::<c_char>();
            let unnest = ur.1.cast::<c_char>();
            if lookup.is_null() {
                return Ok(());
            }
            let current = list_lookup_option_ptr(index.cast());
            if !current.is_null() && cstr_to_str(lookup) == cstr_to_str(current) {
                return Ok(());
            }
            let d = list_lookup_parse_rs(lookup, unnest)?.cast::<crate::shared::CListLookupDecl>();
            let e1 = sift_pdl_pg_sys_cache_get_attr(PDL_ANUM_INDPRED, index.cast())?;
            let e2 = sift_pdl_pg_sys_cache_get_attr(PDL_ANUM_INDPRS, index.cast())?;
            let fact = rel_indrelid(index.cast());
            let mut deps = OldLookupDeps {
                table: [0; 2],
                fact,
                predicate: e1.cast(),
                expressions: e2.cast(),
                standalone: rel_am(index.cast()) == sift_pdl_preagg_am(),
            };
            for i in 0..2 {
                let cr = sift_pdl_pg_conn_relation_oid(
                    ((*d).schema[i]).cast(),
                    ((*d).relation[i]).cast(),
                    u64::from(fact),
                    PDL_NO_LOCK,
                    1,
                )?;
                deps.table[i] = cr as u32;
            }
            clear_lookup_columns(index, &deps)
        });
    }
}
