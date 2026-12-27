//! Split submodule of `pdl_pg::derived_bind`.

use super::*;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_base_close(base: *mut CDerivedBase, heap: *mut c_void) {
    pg_call(|| derived_base_close_rs(unsafe { &mut *base }, heap));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_identity(
    base: *const CDerivedBase,
    index: *mut c_void,
) -> SiftDerivedLinkHeader {
    pg_call_val(|| {
        let ops = derived_ops_rs(index)?;
        let sh = sift_pdl_pg_describe_columns(index, ops.cast_mut().cast())?;
        let mut h = SiftDerivedLinkHeader {
            spec_hash: sh as u32,
            link_mode: PDL_DERIVED_PART_1TO1,
            ..SiftDerivedLinkHeader::default()
        };
        if derived_kind_rs(rel_am(index)) == PDL_AM_PREAGG
            && (preagg_index_granularity_rs(index) == PDL_PREAGG_GRANULE
                || !list_lookup_option_ptr(index).is_null()
                || preagg_index_uses_part_partials_rs(base, index)?)
        {
            h.link_mode = PDL_DERIVED_GRANULE_LINKS;
        }
        let brel = unsafe { (*base).rel };
        if !brel.is_null() {
            h.base_relnumber = sift_pdl_rel_number(brel);
            h.base_spc_oid = sift_pdl_tablespace(brel);
            h.base_schema_hash = sift_pdl_schema_hash(unsafe { (*base).store.cast() });
        }
        Ok(h)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_set_options(index: *mut c_void, cmds: *const c_void) {
    pg_call(|| derived_set_options_rs(index, cmds));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_localize_base(index: *mut c_void) {
    pg_call(|| derived_localize_base_rs(index));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_sync_parent_depend(index: *mut c_void) {
    pg_call(|| {
        let heap =
            sift_pdl_pg_table_open(u64::from(rel_indrelid(index)), PDL_NO_LOCK, u64::from(true))?;
        let old = derived_base_oid_rs(heap, rel_oid(index))?;
        let baseoid = pinned_base(heap, index)?;
        if baseoid != 0 {
            let base = sift_pdl_pg_index_open(
                u64::from(baseoid),
                PDL_ACCESS_SHARE_LOCK,
                u64::from(false),
            )?;
            derived_depend_rs(index, old, base)?;
            sift_pdl_pg_index_close(base, PDL_ACCESS_SHARE_LOCK)?;
        }
        sift_pdl_pg_table_close(heap, PDL_NO_LOCK)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_sync_index_partitions(oid: u32) {
    pg_call(|| {
        let parent = sift_pdl_pg_index_open(u64::from(oid), PDL_NO_LOCK, u64::from(false))?;
        let ch = sift_pdl_pg_find_inheritance_children(u64::from(oid), PDL_NO_LOCK)?;
        let children = ch;
        unsafe { sift_derived_sync_parent_depend(parent) };
        for i in 0..list_len(children) {
            sync_attached(parent, list_nth_oid(children, i), false)?;
        }
        list_free_pg(children)?;
        sift_pdl_pg_index_close(parent, PDL_NO_LOCK)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_partition_ddl(stmt: *mut c_void) {
    pg_call(|| {
        let mut out = [0u64; 3];
        let kind = sift_pdl_ddl_stmt(stmt, out.as_mut_ptr().cast());
        if kind == 1 {
            sync_table_partition(out[0] as *mut c_void, true)?;
        } else if kind == 2 {
            let cmds = out[0] as *mut c_void;
            let rel_rv = out[1] as *mut c_void;
            let is_idx = out[2] != 0;
            for i in 0..list_len(cmds) {
                let cmd = list_nth_ptr(cmds, i);
                let mut rv_p = 0u64;
                let ck = sift_pdl_partition_cmd(cmd, (&raw mut rv_p).cast());
                if ck == 1 {
                    let name = rv_p as *mut c_void;
                    if is_idx {
                        let pr = sift_pdl_pg_range_var_get_relid(rel_rv, PDL_NO_LOCK, 0)?;
                        let parent = pr as u32;
                        let am_a = sift_pdl_pg_relid_relam(u64::from(parent))?;
                        if unsafe { sift_am_oid_is_derived(am_a as u32) } {
                            let idx = sift_pdl_pg_index_open(
                                u64::from(parent),
                                PDL_NO_LOCK,
                                u64::from(true),
                            )?;
                            let cr = sift_pdl_pg_range_var_get_relid(name, PDL_NO_LOCK, 0)?;
                            sync_attached(idx, cr as u32, true)?;
                            sift_pdl_pg_index_close(idx, PDL_NO_LOCK)?;
                        }
                    } else {
                        sync_table_partition(name, true)?;
                    }
                } else if ck == 2 {
                    sync_table_partition(rv_p as *mut c_void, false)?;
                }
            }
        }
        Ok(())
    });
}
