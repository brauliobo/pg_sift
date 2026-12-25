//! Split submodule of `pdl_pg::derived_bind`.

use super::*;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_choose_base(
    heap: *mut c_void,
    index: *mut c_void,
    exclude: *mut c_void,
    required: bool,
    building: bool,
) -> CDerivedBase {
    let mut out = CDerivedBase {
        rel: ptr::null_mut(),
        store: ptr::null_mut(),
        leaf: ptr::null_mut(),
        required: ptr::null_mut(),
    };
    pg_call(|| {
        out = derived_choose_base_rs(heap, index, exclude, required, building)?;
        Ok(())
    });
    out
}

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
        let sh = call_a(5, &[index, ops.cast_mut().cast()], &[], &[17])?;
        let mut h = SiftDerivedLinkHeader {
            spec_hash: sh.u[0] as u32,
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
            h.base_relnumber = qa(0, brel, ptr::null(), 8) as u32;
            h.base_spc_oid = qa(0, brel, ptr::null(), 9) as u32;
            h.base_schema_hash = qa(2, unsafe { (*base).store.cast() }, ptr::null(), 24) as u32;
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
        let heap = rel_open_op(0, rel_indrelid(index), PDL_NO_LOCK, true)?;
        let old = derived_base_oid_rs(heap, rel_oid(index))?;
        let baseoid = pinned_base(heap, index)?;
        if baseoid != 0 {
            let base = rel_open_op(2, baseoid, PDL_ACCESS_SHARE_LOCK, false)?;
            derived_depend_rs(index, old, base)?;
            rel_close_op(3, base, PDL_ACCESS_SHARE_LOCK)?;
        }
        rel_close_op(1, heap, PDL_NO_LOCK)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_sync_index_partitions(oid: u32) {
    pg_call(|| {
        let parent = rel_open_op(2, oid, PDL_NO_LOCK, false)?;
        let ch = call_a(4, &[], &[u64::from(oid), PDL_NO_LOCK], &[11])?;
        let children = ch.u[0] as *mut c_void;
        unsafe { sift_derived_sync_parent_depend(parent) };
        for i in 0..list_len(children) {
            sync_attached(parent, list_nth_oid(children, i), false)?;
        }
        list_free_pg(children)?;
        rel_close_op(3, parent, PDL_NO_LOCK)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_partition_ddl(stmt: *mut c_void) {
    pg_call(|| {
        let mut out = [0u64; 3];
        let kind = qa(2, stmt, out.as_mut_ptr().cast(), 11);
        if kind == 1 {
            sync_table_partition(out[0] as *mut c_void, true)?;
        } else if kind == 2 {
            let cmds = out[0] as *mut c_void;
            let rel_rv = out[1] as *mut c_void;
            let is_idx = out[2] != 0;
            for i in 0..list_len(cmds) {
                let cmd = list_nth_ptr(cmds, i);
                let mut rv_p = 0u64;
                let ck = qa(2, cmd, (&raw mut rv_p).cast(), 12);
                if ck == 1 {
                    let name = rv_p as *mut c_void;
                    if is_idx {
                        let pr = call_a(4, &[rel_rv], &[0, PDL_NO_LOCK], &[12])?;
                        let parent = pr.u[0] as u32;
                        let am_a = call_a(4, &[], &[u64::from(parent)], &[2])?;
                        if unsafe { sift_am_oid_is_derived(am_a.u[0] as u32) } {
                            let idx = rel_open_op(2, parent, PDL_NO_LOCK, true)?;
                            let cr = call_a(4, &[name], &[0, PDL_NO_LOCK], &[12])?;
                            sync_attached(idx, cr.u[0] as u32, true)?;
                            rel_close_op(3, idx, PDL_NO_LOCK)?;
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
