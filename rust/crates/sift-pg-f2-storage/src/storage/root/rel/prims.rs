use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::storage::root::leaf;
use crate::f2::storage::root::rel::rel::{CColDefInfo, CRelBuildCtx, CSiftCell, CSiftF2Rel};

pub(super) unsafe fn sift_f2s3_meta_reg_seal_xact(unreg: bool) {
    unsafe {
        let _ = leaf::f2r_seal_callback(unreg, &mut SiftErrBuf::zeroed());
    }
}

pub(super) unsafe fn sift_f2s3_meta_run_seal_one_try(
    index_oid: u32,
    witness: u32,
    reindex: bool,
    has_top_xid_out: &mut bool,
    keep_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = leaf::RootSealOpen::default();
            crate::guard::host_try(|eb| leaf::f2r_seal_open(index_oid, &mut c, eb))?;
            *has_top_xid_out = c.has_top_xid;
            *keep_out = c.keep;
            if !c.has_top_xid || c.heap.is_null() {
                return Ok(());
            }
            let heap = c.heap;
            let idx = c.idx;
            let workers_off = c.workers_off;
            let top_xid = c.top_xid;
            let res: Result<(), sift_host::SiftError> = (|| {
                if witness == 0 {
                    crate::guard::host_try(|eb| leaf::f2r_seal_snapshot(heap, eb))?;
                    struct SnapPopGuard;
                    impl Drop for SnapPopGuard {
                        fn drop(&mut self) {
                            unsafe { leaf::f2r_pop_snapshot() };
                        }
                    }
                    let _sg = SnapPopGuard;
                    crate::guard::host_try(|eb| {
                        crate::f2::storage::root::dml::track_prims::sift_f2s3_trk_install_try(
                            heap.cast(),
                            idx.cast(),
                            true,
                            eb,
                        )
                    })?;
                    crate::f2::storage::root::dml::track_prims::journal_if_whole(
                        heap.cast(),
                        idx.cast(),
                    )?;
                }
                let mut w = crate::f2::storage::root::dml::track::CTrackWitness::default();
                let mut whole = false;
                crate::guard::host_try(|eb| {
                    crate::f2::storage::root::dml::track_prims::sift_f2s3_trk_trigger_whole_try(
                        heap.cast(),
                        idx.cast(),
                        true,
                        &mut w,
                        &mut whole,
                        eb,
                    )
                })?;
                let mut xmin_ok = !reindex || w.xmin == 2;
                if whole && w.id == witness && !xmin_ok {
                    let mut xc = false;
                    crate::guard::host_try(|eb| leaf::f2r_seal_visible(heap, w.xmin, &mut xc, eb))?;
                    xmin_ok = xc;
                }
                if whole && w.id == witness && xmin_ok {
                    if !reindex && workers_off {
                        crate::f2::storage::root::rel::meta_api::set_probed_inner(
                            idx.cast(),
                            w.id,
                            top_xid,
                        )?;
                    } else {
                        crate::f2::storage::root::rel::meta_api::set_heard_inner(
                            idx.cast(),
                            true,
                            w.id,
                            top_xid,
                        )?;
                    }
                } else {
                    crate::f2::storage::compact::exec_core::vac_req_plan_api::sift_f2_maint_request(
                        idx.cast(),
                        crate::f2::storage::compact::exec_core::vac_maint_api::SIFT_MK_TRACK_SEAL,
                        0,
                        core::ptr::null(),
                    );
                }
                Ok(())
            })();

            leaf::f2r_seal_close(heap, idx);
            res
        })
    }
}

pub(super) unsafe fn sift_f2s3_meta_rel_id(rel: *mut sift_abi::HostRel) -> u32 {
    unsafe { leaf::f2r_rel_id(rel) }
}

pub(crate) use crate::f2::storage::root::rel::meta_ops::meta_upgrade_apply_try as sift_f2s3_meta_upgrade_apply_try;

pub(super) unsafe fn sift_f2s3_meta_maybe_24_info_try(
    rel: *mut HostRel,
    eligible_out: &mut bool,
    minor_out: &mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = leaf::RootUpgradeInfo::default();
    let st = unsafe { leaf::f2r_upgrade_info(rel, &mut c, err) };
    *eligible_out = c.eligible;
    *minor_out = c.minor;
    st
}

pub(crate) use crate::f2::storage::root::rel::meta_ops::meta_read_direct_try as sift_f2s3_meta_read_direct_try;

pub(super) unsafe fn sift_f2s3_relops_max_leaves() -> c_int {
    unsafe { leaf::f2r_max_leaves() }
}

pub(super) unsafe fn sift_f2s3_relops_init_rel_try(
    index: *mut HostRel,
    r: *mut c_void,
    names: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { leaf::f2r_parse_options(index, r, names, err) }
}

pub(super) unsafe fn sift_f2s3_relops_hook_try(
    index: *mut HostRel,
    relid_out: &mut u32,
    subid_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = leaf::RootHookRelops::default();
    let st = unsafe { leaf::f2r_hook_relops(index, &mut c, err) };
    *relid_out = c.relid;
    *subid_out = c.subid;
    st
}

pub(super) unsafe fn sift_f2s3_relops_write_hash_try(
    index_oid: u32,
    hash: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut oc = core::ptr::null_mut();
            crate::guard::host_try(|eb| leaf::f2r_try_index_open(index_oid, false, &mut oc, eb))?;
            let idx = oc;
            if !idx.is_null() {
                let res = crate::f2::storage::root::rel::meta_ops::meta_set_schema_hash_inner(
                    idx.cast(),
                    hash,
                );

                leaf::f2r_index_close(idx.cast(), false);
                res?;
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_relops_stored_meta_try(
    index: *mut HostRel,
    has_out: &mut bool,
    relid_out: &mut u32,
    hash_out: &mut u32,
    state_flags_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = leaf::RootPhysicalIndex::default();
            crate::guard::host_try(|eb| leaf::f2r_physical_index(index, &mut c, eb))?;
            *has_out = c.physical;
            if c.physical {
                let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(index)?;
                *relid_out = c.oid;
                *hash_out = m.schema_hash;
                *state_flags_out = m.state_flags;
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_relops_rekey_hash_try(
    schema: *const c_void,
    attno: c_int,
    from: *const c_char,
    to: *const c_char,
    before_hash_out: &mut u32,
    schema_hash_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = leaf::RootRenameHash::default();
    let st = unsafe { leaf::f2r_rename_hash(schema, attno as i16, from, to, &mut c, err) };
    *before_hash_out = c.renamed;
    *schema_hash_out = c.original;
    st
}

pub(super) unsafe fn sift_f2s3_relops_take_leaves_try(
    index: *mut HostRel,
    holds_out: &mut bool,
    schema_hash_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = leaf::RootSchemaHash::default();
    let st = unsafe { leaf::f2r_schema_hash(index, &mut c, err) };
    *holds_out = c.holds_rows;
    *schema_hash_out = c.hash;
    st
}

pub(super) unsafe fn sift_f2s3_relops_inval_try(
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { leaf::f2r_invalidate(index, err) }
}

pub(super) unsafe fn sift_f2s3_relops_alter_check_try(
    index: *mut HostRel,
    before: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { leaf::f2r_reconcile(index, before, err) }
}

pub(super) unsafe fn sift_f2s3_relops_cur_ids(
    index: *mut HostRel,
    relid_out: &mut u32,
    subid_out: &mut u32,
) {
    let mut c = leaf::RootRelIds::default();
    unsafe {
        leaf::f2r_rel_ids(index, &mut c);
        *relid_out = c.relid;
        *subid_out = c.subid;
    }
}

pub(super) unsafe fn sift_f2s3_rel_def_info(d: *const c_void, out: *mut CColDefInfo) {
    unsafe { leaf::f2r_def_info(d, out.cast()) };
}

pub(super) unsafe fn sift_f2s3_rel_schema_col_info(
    schema: *const c_void,
    col: c_int,
    out: *mut CColDefInfo,
) {
    unsafe { leaf::f2r_schema_def_info(schema, col, out.cast()) };
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CColValueWire {
    v: u64,
    len: u32,
    _pad0: u32,
    lo: i64,
    isnull: bool,
    overflow: bool,
    _pad1: [u8; 6],
    xp: *const c_char,
    xplen: u32,
    tag: u8,
}

pub(super) unsafe fn sift_f2s3_rel_val_info(v: *const c_void, kind: i32, out: *mut CSiftCell) {
    use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
    use sift_abi::col::{SIFT_COLTAG_JNULL, SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE};
    let vr = unsafe { &*v.cast::<CColValueWire>() };
    let mut cell = CSiftCell::default();
    cell.isnull = vr.isnull;
    cell.tag = if !vr.isnull {
        vr.tag
    } else if vr.overflow {
        if vr.tag == SIFT_COLTAG_UNKNOWN {
            SIFT_COLTAG_UNSURE
        } else {
            vr.tag
        }
    } else if vr.tag == SIFT_COLTAG_JNULL {
        SIFT_COLTAG_JNULL
    } else {
        0
    };
    if vr.isnull {
        cell.xp = vr.xp;
        cell.xplen = vr.xplen;
    } else if kind == SIFT_CELL_INT as i32 {
        cell.i = vr.v as i64;
    } else if kind == SIFT_CELL_F8 as i32 {
        cell.f = f64::from_bits(vr.v);
    } else {
        cell.s = vr.v as usize as *const c_char;
        cell.slen = vr.len;
    }
    unsafe { *out = cell };
}

pub(super) unsafe fn sift_f2s3_rel_scope_key_order_try(
    index: *mut HostRel,
    r: *const c_void,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { leaf::f2r_scope_order(index, r, out, err) }
}

pub(super) unsafe fn sift_f2s3_rel_build_prep_try(
    index: *mut HostRel,
    ctx_out: *mut CRelBuildCtx,
    defs_out: *mut *mut CColDefInfo,
    is_json_out: *mut *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = leaf::RootBuildRel::default();
    let st = unsafe { leaf::f2r_build_rel(index, ctx_out.cast(), &mut c, err) };
    unsafe {
        *defs_out = c.defs.cast();
        *is_json_out = c.is_json.cast();
    }
    st
}

pub(super) unsafe fn sift_f2s3_rel_build_finish_try(
    index: *mut HostRel,
    f: *mut CSiftF2Rel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { leaf::f2r_publish_rel(index, f.cast(), err) }
}

pub(super) unsafe fn sift_f2s3_rel_spec_sizes(
    preagg_sz: &mut usize,
    kll_sz: &mut usize,
    colid_sz: &mut usize,
) {
    let mut c = leaf::RootRelSizes::default();
    unsafe {
        leaf::f2r_rel_sizes(&mut c);
        *preagg_sz = c.preagg;
        *kll_sz = c.kll;
        *colid_sz = c.identity;
    }
}

pub(super) unsafe fn sift_f2s3_rel_key_of_try(
    r: *const c_void,
    f: *const CSiftF2Rel,
    cells: *mut CSiftCell,
    tid: *const c_void,
    values: *const c_void,
    isnull: *const bool,
    key: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut vals = [core::mem::zeroed::<CColValueWire>(); 4];
        let mut c = 0;
        let st = leaf::f2r_key_values(
            r,
            f.cast_mut().cast(),
            vals.as_mut_ptr().cast(),
            tid,
            values.cast(),
            isnull,
            &mut c,
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        let nkey = (*f).nkey as usize;
        for k in 0..nkey {
            let col = (*f).key_cols[k] as usize;
            sift_f2s3_rel_val_info(
                (&raw const vals[k]).cast(),
                *(*f).kinds.add(col),
                cells.add(col),
            );
        }
        crate::f2::storage::l0::rowbuf::sift_r3_row_key(
            (&raw const (*f).spec).cast(),
            cells.cast(),
            c,
            true,
            key,
            err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_rel_make_row_try(
    index: *mut HostRel,
    f: *mut CSiftF2Rel,
    rowcxt: *mut c_void,
    tid: *const c_void,
    values: *const c_void,
    isnull: *const bool,
    cells: *mut CSiftCell,
    elem: *mut *mut CSiftCell,
    key: *mut u8,
    writing: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut c = leaf::RootMakeRow::default();
        let st = leaf::f2r_make_row(
            index,
            f.cast(),
            rowcxt,
            tid,
            values.cast(),
            isnull,
            writing,
            &mut c,
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        let row_vals: *const CColValueWire = c.vals.cast();
        let row_elems: *const *const CColValueWire = c.elems.cast();
        let schema = c.schema;
        let tid_u64 = c.tid;
        let ncols = (*f).ncols as usize;
        for k in 0..ncols {
            if *(*f).parent.add(k) < 0 {
                sift_f2s3_rel_val_info(row_vals.add(k).cast(), *(*f).kinds.add(k), cells.add(k));
            }
        }
        if (*f).has_keys {
            let no_roots = c.no_roots;
            let mut docs: Vec<*mut c_void> = Vec::new();

            for k in 0..ncols {
                if !*(*f).key_leaf.add(k) {
                    continue;
                }
                let cell = &mut *cells.add(k);
                let a = (*(*f).key_attno.add(k) - 1) as usize;
                if !cell.isnull
                    || *isnull.add(a)
                    || (cell.tag != sift_abi::col::SIFT_COLTAG_NONE && (!no_roots || cell.tag != 0))
                {
                    continue;
                }
                if docs.len() <= a {
                    docs.resize(a + 1, core::ptr::null_mut());
                }
                let mut kc = leaf::RootJsonKey::default();
                let st2 = leaf::f2r_root_key(
                    rowcxt,
                    c.detoasted.cast(),
                    a as i32,
                    docs[a],
                    (*(*f).key.add(k)).cast(),
                    (*(*f).key_len.add(k)) as u32,
                    &mut kc,
                    err,
                );
                if st2 != SiftStatus::Ok {
                    return st2;
                }
                docs[a] = kc.doc;
                if kc.found {
                    cell.tag = sift_abi::col::SIFT_COLTAG_ROOTKEY;
                }
            }
        }
        if (*f).has_groups {
            crate::f2::storage::root::rel::rel::sift_f2_overflow_large_groups(
                schema,
                (*f).ncols,
                cells,
            );
        }
        for k in 0..ncols {
            let g = *(*f).parent.add(k);
            if g >= 0 {
                let gc = &*cells.add(g as usize);
                let n = if gc.isnull { 0i64 } else { gc.i };
                if n > 0 {
                    let p = match crate::f2::manifest::common::try_alloc(
                        rowcxt.cast(),
                        (n as usize) * core::mem::size_of::<CSiftCell>(),
                        false,
                        false,
                    ) {
                        Ok(p) => p.cast::<CSiftCell>(),
                        Err(e) => return crate::guard::run_ffi(err, || Err(e)),
                    };
                    let src = *row_elems.add(k);
                    let kind = *(*f).kinds.add(k);
                    for j in 0..(n as usize) {
                        sift_f2s3_rel_val_info(src.add(j).cast(), kind, p.add(j));
                    }
                    *elem.add(k) = p;
                } else {
                    *elem.add(k) = core::ptr::null_mut();
                }
            }
        }
        #[cfg(feature = "testing")]
        if writing {
            let det = c.det;
            let mut leaves = 0u64;
            let nkey = (*f).nkey as usize;
            for k in 0..ncols {
                if (0..nkey).any(|j| (*f).key_cols[j] as usize == k) {
                    continue;
                }
                let g = *(*f).parent.add(k);
                leaves += if g < 0 {
                    1u64
                } else {
                    let gc = &*cells.add(g as usize);
                    if gc.isnull { 0 } else { gc.i.max(0) as u64 }
                };
            }
            crate::f2::storage::root::dml::track_host::add_write_cells(det, leaves);
        }
        if !key.is_null() {
            return crate::f2::storage::l0::rowbuf::sift_r3_row_key(
                (&raw const (*f).spec).cast(),
                cells.cast(),
                tid_u64,
                true,
                key,
                err,
            );
        }
        SiftStatus::Ok
    }
}

pub(super) unsafe fn sift_f2s3_rel_href_bounds_try(
    index: *mut HostRel,
    heap: *mut HostRel,
    tup: *mut c_void,
    values: *const c_void,
    isnull: *const bool,
    key: *const u8,
    row_b: *mut c_void,
    from_tuple: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rb = &mut *row_b.cast::<crate::f2::storage::l0::ops::CL0Bounds>();
        *rb = core::mem::zeroed();
        let mut c0 = leaf::RootBoundsSpec::default();
        let st = leaf::f2r_bounds_spec(index, &mut c0, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let f: *const CSiftF2Rel = c0.f.cast();
        let nsort = c0.nsort;
        let key_sig = c0.key_sig;
        let tcols = [c0.first_time, c0.second_time];
        let mut tvals = [core::mem::zeroed::<CColValueWire>(); 2];
        let mut tmask = 0u64;
        for s in 0..2usize {
            let k = tcols[s] - 1;
            if k < 0 {
                continue;
            }
            let mut c1 = leaf::RootTimeValue::default();
            let st1 = leaf::f2r_time_value(
                index,
                heap,
                tup,
                values.cast(),
                isnull,
                (&raw mut tvals[s]).cast(),
                k,
                from_tuple,
                &mut c1,
                err,
            );
            if st1 != SiftStatus::Ok {
                return st1;
            }
            if c1.expression {
                return SiftStatus::Ok;
            }
            if c1.found {
                tmask |= 1u64 << s;
            }
        }
        rb.flags = 1; // SIFT_L0B_NONEMPTY
        if nsort > 0 {
            crate::f2::storage::l0::ops::slab_flush::sift_l0_bounds_set_keys(rb, key_sig, key, key);
        }
        for s in 0..2usize {
            if (tmask & (1u64 << s)) != 0 && !tvals[s].overflow {
                let mut cell = CSiftCell::default();
                let kind = *(*f).kinds.add((tcols[s] - 1) as usize);
                sift_f2s3_rel_val_info((&raw const tvals[s]).cast(), kind, &mut cell);
                rb.flags |= if s == 0 { 1 << 2 } else { 1 << 3 };
                rb.time_min[s] = if cell.isnull { i64::MAX } else { cell.i };
                rb.time_max[s] = if cell.isnull { i64::MIN } else { cell.i };
            }
        }
        SiftStatus::Ok
    }
}

pub(super) unsafe fn sift_f2s3_rel_stage_prep_try(
    index: *mut HostRel,
    f: *const CSiftF2Rel,
    col_rel_out: *mut *const c_void,
    rowcxt_out: *mut *mut c_void,
    stage_out: *mut *mut c_void,
    row_source_out: &mut c_int,
    tid_in: *const c_void,
    tid_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = leaf::RootStageRow::default();
    let st = unsafe { leaf::f2r_stage_row(index, f.cast_mut().cast(), tid_in, &mut c, err) };
    unsafe {
        (*col_rel_out, *rowcxt_out, *stage_out) = (c.r, c.rowcxt, c.stage);
        *row_source_out = c.source;
        *tid_out = c.tid;
    }
    st
}

pub(super) unsafe fn sift_f2s3_rel_stage_add_try(
    index: *mut HostRel,
    st_ptr: *mut c_void,
    key: *const u8,
    tid: u64,
    by: sift_pg_table::types::CStageBy,
    cells: *const CSiftCell,
    elem: *const *const CSiftCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_add(
            index,
            st_ptr,
            key,
            tid,
            by,
            cells.cast(),
            elem.cast(),
            err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_rel_holds_check_try(
    rel: *mut HostRel,
    entry: *const c_void,
    holds_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if entry.is_null() {
            return crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_holds_in(
                rel,
                0,
                u64::MAX,
                holds_out,
                err,
            );
        }
        crate::guard::run_ffi(err, || {
            let e = &*entry.cast::<sift_f2_manifest::wire::SiftPartitionEntry>();
            let mut tv = crate::f2::manifest::common::CSiftPartTailView::none(false);
            crate::f2::manifest::mf_rt_tail::part_tail_read_inner(rel, e, &mut tv)?;
            *holds_out = tv.l0_head != sift_abi::pg::INVALID_BLOCK_NUMBER
                || tv.pd_head != sift_abi::pg::INVALID_BLOCK_NUMBER;
            Ok(())
        })
    }
}
