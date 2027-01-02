use crate::preagg::pdl::derived_bind::*;
pub unsafe extern "C" fn sift_derived_base_close(base: *mut CDerivedBase, heap: *mut sift_abi::HostRel) {
    pg_call(|| derived_base_close_rs(unsafe { &mut *base }, heap));
}
pub unsafe extern "C" fn sift_derived_identity(
    base: *const CDerivedBase,
    index: *mut sift_abi::HostRel,
) -> SiftDerivedLinkHeader {
    unsafe {
        pg_call_val(|| {
            let ops = derived_ops_rs(index.cast::<sift_abi::HostRel>().as_ref())?;
            let sh = sift_pdl_pg_describe_columns(index.cast(), ptr::from_ref(ops).cast())?;
            let mut h = SiftDerivedLinkHeader {
                spec_hash: sh as u32,
                link_mode: PDL_DERIVED_PART_1TO1,
                ..SiftDerivedLinkHeader::default()
            };
            if derived_kind_rs(rel_am(index.cast())) == PDL_AM_PREAGG
                && (preagg_index_granularity_rs(&*index.cast::<sift_abi::HostRel>()) == PDL_PREAGG_GRANULE
                    || !list_lookup_option_ptr(&*index.cast::<sift_abi::HostRel>()).is_null()
                    || preagg_index_uses_part_partials_rs(base.as_ref(), &*index)?)
            {
                h.link_mode = PDL_DERIVED_GRANULE_LINKS;
            }
            let base = &*base;
            let brel = base.rel;
            if !brel.is_null() {
                h.base_relnumber = sift_pdl_rel_number(brel.cast());
                h.base_spc_oid = sift_pdl_tablespace(brel.cast());
                h.base_schema_hash = sift_pdl_schema_hash(base.store.cast());
            }
            Ok(h)
        })
    }
}
pub extern "C" fn sift_derived_set_options(
    index: &sift_abi::HostRel,
    cmds: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgList>>,
) {
    pg_call(|| derived_set_options_rs(index, cmds.map_or(ptr::null(), |p| p.as_ptr().cast_const()).cast()));
}
pub extern "C" fn sift_derived_localize_base(index: &sift_abi::HostRel) {
    pg_call(|| derived_localize_base_rs(index));
}
pub extern "C" fn sift_derived_sync_parent_depend(index: &sift_abi::HostRel) {
    pg_call(|| {
        let heap =
            sift_pdl_pg_table_open(u64::from(rel_indrelid(index.as_ptr().cast())), PDL_NO_LOCK, u64::from(true))?;
        let heap_r = unsafe { sift_pg_base::pg::held(heap.cast::<sift_abi::HostRel>()) };
        let old = derived_base_oid_rs(heap_r, rel_oid(index.as_ptr().cast()))?;
        let baseoid = pinned_base(heap_r, index)?;
        if baseoid != 0 {
            let base = sift_pdl_pg_index_open(u64::from(baseoid), PDL_ACCESS_SHARE_LOCK, u64::from(false))?;
            derived_depend_rs(index, old, base.cast())?;
            sift_pdl_pg_index_close(base, PDL_ACCESS_SHARE_LOCK)?;
        }
        sift_pdl_pg_table_close(heap, PDL_NO_LOCK)
    });
}
pub extern "C" fn sift_derived_sync_index_partitions(oid: u32) {
    pg_call(|| {
        let parent = sift_pdl_pg_index_open(u64::from(oid), PDL_NO_LOCK, u64::from(false))?;
        let ch = sift_pdl_pg_find_inheritance_children(u64::from(oid), PDL_NO_LOCK)?;
        let parent_r = unsafe { sift_pg_base::pg::held(parent.cast::<sift_abi::HostRel>()) };
        sift_derived_sync_parent_depend(parent_r);
        for child in unsafe { sift_pg_base::pg::ast::list_iter_oid(ch.cast()) } {
            sync_attached(parent_r, child, false)?;
        }
        list_free_pg(ch.cast())?;
        sift_pdl_pg_index_close(parent, PDL_NO_LOCK)
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_partition_ddl(stmt: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>) {
    let stmt = stmt.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
    pg_call(|| {
        let mut out = [0u64; 3];
        let kind = sift_pdl_ddl_stmt(stmt.cast(), out.as_mut_ptr().cast());
        let [o0, o1, o2] = out;
        if kind == 1 {
            sync_table_partition(core::ptr::with_exposed_provenance_mut(o0 as usize), true)?;
        } else if kind == 2 {
            let cmds = o0 as *mut u8;
            let rel_rv = o1 as *mut u8;
            let is_idx = o2 != 0;
            for cmd in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<core::ffi::c_void>(cmds.cast()) } {
                let mut rv_p = 0u64;
                let ck = sift_pdl_partition_cmd(cmd, (&raw mut rv_p).cast());
                if ck == 1 {
                    let name = rv_p as *mut u8;
                    if is_idx {
                        let pr = sift_pdl_pg_range_var_get_relid(rel_rv.cast(), PDL_NO_LOCK, 0)?;
                        let parent = pr as u32;
                        let am_a = sift_pdl_pg_relid_relam(u64::from(parent))?;
                        if is_derived_am(am_a as u32) {
                            let idx = sift_pdl_pg_index_open(u64::from(parent), PDL_NO_LOCK, u64::from(true))?;
                            let cr = sift_pdl_pg_range_var_get_relid(name.cast(), PDL_NO_LOCK, 0)?;
                            sync_attached(
                                unsafe { sift_pg_base::pg::held(idx.cast::<sift_abi::HostRel>()) },
                                cr as u32,
                                true,
                            )?;
                            sift_pdl_pg_index_close(idx, PDL_NO_LOCK)?;
                        }
                    } else {
                        sync_table_partition(name.cast(), true)?;
                    }
                } else if ck == 2 {
                    sync_table_partition(core::ptr::with_exposed_provenance_mut(rv_p as usize), false)?;
                }
            }
        }
        Ok(())
    });
}
