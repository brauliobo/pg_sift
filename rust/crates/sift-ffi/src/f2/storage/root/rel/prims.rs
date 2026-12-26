//! Thin `F2rCall` opcode wrappers for `f2_root_rel_ffi` (`meta`, `rel_ops`, `rel`).

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::{
    CColDefInfo, CRelBuildCtx, CSiftCell, CSiftF2Rel, CSiftStageBy,
};

// ---- meta ops (20..25) ----

pub(super) unsafe fn sift_f2s3_meta_reg_seal_xact(unreg: bool) {
    let mut c = F2rCall::new();
    c.b[0] = unreg;
    unsafe { c.r_void(20) };
}

pub(super) unsafe fn sift_f2s3_meta_run_seal_one_try(
    index_oid: u32,
    witness: u32,
    reindex: bool,
    has_top_xid_out: *mut bool,
    keep_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = F2rCall::new();
            c.i[0] = 0;
            c.u[0] = u64::from(index_oid);
            c.u[1] = u64::from(witness);
            crate::guard::host_try(|eb| c.r(21, eb))?;
            *has_top_xid_out = c.b[0];
            *keep_out = c.b[2];
            if !c.b[0] || c.p[0].is_null() {
                return Ok(());
            }
            let heap = c.p[0];
            let idx = c.p[1];
            let workers_off = c.b[1];
            let top_xid = c.u[2] as u32;
            let res: Result<(), sift_host::SiftError> = (|| {
                if witness == 0 {
                    let mut sc = F2rCall::new();
                    sc.i[0] = 4;
                    sc.p[0] = heap;
                    crate::guard::host_try(|eb| sc.r(21, eb))?;
                    struct SnapPopGuard;
                    impl Drop for SnapPopGuard {
                        fn drop(&mut self) {
                            let mut pc = F2rCall::new();
                            pc.i[0] = 5;
                            unsafe { pc.r_void(21) };
                        }
                    }
                    let _sg = SnapPopGuard;
                    crate::guard::host_try(|eb| {
                        crate::f2d_storage_ffi::f2_root_dml_ffi::track_prims::sift_f2s3_trk_install_try(
                            heap, idx, true, eb,
                        )
                    })?;
                    let mut tw =
                        crate::f2d_storage_ffi::f2_root_dml_ffi::track::CTrackWitness::default();
                    let mut ok = false;
                    crate::guard::host_try(|eb| {
                        crate::f2d_storage_ffi::f2_root_dml_ffi::track_prims::sift_f2s3_trk_trigger_whole_try(
                            heap, idx, false, &mut tw, &mut ok, eb,
                        )
                    })?;
                    if ok {
                        let _ = crate::f2d_storage_ffi::f2_journal_ffi::ops::make_journal_impl(
                            heap, idx, false, 0,
                        )?;
                    }
                }
                let mut w =
                    crate::f2d_storage_ffi::f2_root_dml_ffi::track::CTrackWitness::default();
                let mut whole = false;
                crate::guard::host_try(|eb| {
                    crate::f2d_storage_ffi::f2_root_dml_ffi::track_prims::sift_f2s3_trk_trigger_whole_try(
                        heap, idx, true, &mut w, &mut whole, eb,
                    )
                })?;
                let mut xmin_ok = !reindex || w.xmin == 2;
                if whole && w.id == witness && !xmin_ok {
                    let mut xc = F2rCall::new();
                    xc.i[0] = 1;
                    xc.p[0] = heap;
                    xc.u[0] = u64::from(w.xmin);
                    crate::guard::host_try(|eb| xc.r(21, eb))?;
                    xmin_ok = xc.b[0];
                }
                if whole && w.id == witness && xmin_ok {
                    if !reindex && workers_off {
                        crate::f2d_storage_ffi::f2_root_rel_ffi::meta_api::set_probed_inner(
                            idx, w.id, top_xid,
                        )?;
                    } else {
                        crate::f2d_storage_ffi::f2_root_rel_ffi::meta_api::set_heard_inner(
                            idx, true, w.id, top_xid,
                        )?;
                    }
                } else {
                    crate::f2d_storage_ffi::compact_core_ffi::vac_req_plan_api::sift_f2_maint_request(
                        idx,
                        crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::SIFT_MK_TRACK_SEAL,
                        0,
                        core::ptr::null(),
                    );
                }
                Ok(())
            })();
            let mut cc = F2rCall::new();
            cc.i[0] = 3;
            cc.p[0] = heap;
            cc.p[1] = idx;
            cc.r_void(21);
            res
        })
    }
}

pub(super) unsafe fn sift_f2s3_meta_rel_id(rel: *mut c_void) -> u32 {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    unsafe { c.r_void(22) };
    c.u[0] as u32
}

pub(crate) unsafe fn sift_f2s3_meta_upgrade_apply_try(
    rel: *mut c_void,
    target_minor: u16,
    add_compat: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::meta_upgrade_apply_try(
            rel,
            target_minor,
            add_compat,
            err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_meta_maybe_24_info_try(
    rel: *mut c_void,
    eligible_out: *mut bool,
    minor_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    let st = unsafe { c.r(24, err) };
    unsafe {
        *eligible_out = c.b[0];
        *minor_out = c.u[0] as u16;
    }
    st
}

pub(crate) unsafe fn sift_f2s3_meta_read_direct_try(
    rel: *mut c_void,
    out: *mut SiftColMetaPageData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::meta_read_direct_try(rel, out, err)
    }
}

// ---- rel_ops ops (30..39) ----

pub(super) unsafe fn sift_f2s3_relops_max_leaves() -> c_int {
    let mut c = F2rCall::new();
    unsafe { c.r_void(30) };
    c.i[0] as c_int
}

pub(super) unsafe fn sift_f2s3_relops_init_rel_try(
    index: *mut c_void,
    r: *mut c_void,
    defs: *const c_void,
    names: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.p[1] = r;
    c.p[2] = defs.cast_mut();
    c.p[3] = names.cast();
    unsafe { c.r(31, err) }
}

pub(super) unsafe fn sift_f2s3_relops_hook_try(
    index: *mut c_void,
    relid_out: *mut u32,
    subid_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    let st = unsafe { c.r(32, err) };
    unsafe {
        *relid_out = c.u[0] as u32;
        *subid_out = c.u[1] as u32;
    }
    st
}

pub(super) unsafe fn sift_f2s3_relops_write_hash_try(
    index_oid: u32,
    hash: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut oc = F2rCall::new();
            oc.i[0] = 0;
            oc.u[0] = u64::from(index_oid);
            crate::guard::host_try(|eb| oc.r(19, eb))?;
            let idx = oc.p[0];
            if !idx.is_null() {
                let res =
                    crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::meta_set_schema_hash_inner(
                        idx, hash,
                    );
                let mut cc = F2rCall::new();
                cc.i[0] = 1;
                cc.p[0] = idx;
                cc.r_void(19);
                res?;
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_relops_stored_meta_try(
    index: *mut c_void,
    has_out: *mut bool,
    relid_out: *mut u32,
    hash_out: *mut u32,
    state_flags_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = F2rCall::new();
            c.p[0] = index;
            crate::guard::host_try(|eb| c.r(34, eb))?;
            *has_out = c.b[0];
            if c.b[0] {
                let m = crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::read_meta_inner(index)?;
                *relid_out = c.u[0] as u32;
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
    before_hash_out: *mut u32,
    schema_hash_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = schema.cast_mut();
    c.i[0] = i64::from(attno);
    c.p[1] = from.cast_mut().cast();
    c.p[2] = to.cast_mut().cast();
    let st = unsafe { c.r(35, err) };
    unsafe {
        *before_hash_out = c.u[0] as u32;
        *schema_hash_out = c.u[1] as u32;
    }
    st
}

pub(super) unsafe fn sift_f2s3_relops_take_leaves_try(
    index: *mut c_void,
    holds_out: *mut bool,
    schema_hash_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    let st = unsafe { c.r(36, err) };
    unsafe {
        *holds_out = c.b[0];
        *schema_hash_out = c.u[0] as u32;
    }
    st
}

pub(super) unsafe fn sift_f2s3_relops_inval_try(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    unsafe { c.r(37, err) }
}

pub(super) unsafe fn sift_f2s3_relops_alter_check_try(
    index: *mut c_void,
    before: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.u[0] = before as u64;
    unsafe { c.r(38, err) }
}

pub(super) unsafe fn sift_f2s3_relops_cur_ids(
    index: *mut c_void,
    relid_out: *mut u32,
    subid_out: *mut u32,
) {
    let mut c = F2rCall::new();
    c.p[0] = index;
    unsafe {
        c.r_void(39);
        *relid_out = c.u[0] as u32;
        *subid_out = c.u[1] as u32;
    }
}

// ---- rel ops (40..52) ----

pub(super) unsafe fn sift_f2s3_rel_def_info(d: *const c_void, out: *mut CColDefInfo) {
    let mut c = F2rCall::new();
    c.p[0] = d.cast_mut();
    c.p[1] = out.cast();
    c.b[0] = false;
    unsafe { c.r_void(40) };
}

pub(super) unsafe fn sift_f2s3_rel_schema_col_info(
    schema: *const c_void,
    col: c_int,
    out: *mut CColDefInfo,
) {
    let mut c = F2rCall::new();
    c.p[0] = schema.cast_mut();
    c.i[0] = i64::from(col);
    c.p[1] = out.cast();
    c.b[0] = true;
    unsafe { c.r_void(40) };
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
    index: *mut c_void,
    r: *const c_void,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.p[1] = r.cast_mut();
    let st = unsafe { c.r(42, err) };
    unsafe { *out = c.p[2].cast() };
    st
}

pub(super) unsafe fn sift_f2s3_rel_build_prep_try(
    index: *mut c_void,
    ctx_out: *mut CRelBuildCtx,
    defs_out: *mut *mut CColDefInfo,
    is_json_out: *mut *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.p[1] = ctx_out.cast();
    let st = unsafe { c.r(43, err) };
    unsafe {
        *defs_out = c.p[2].cast();
        *is_json_out = c.p[3].cast();
    }
    st
}

pub(super) unsafe fn sift_f2s3_rel_build_finish_try(
    index: *mut c_void,
    f: *mut CSiftF2Rel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.p[1] = f.cast();
    unsafe { c.r(44, err) }
}

pub(super) unsafe fn sift_f2s3_rel_spec_sizes(
    preagg_sz: *mut usize,
    kll_sz: *mut usize,
    colid_sz: *mut usize,
) {
    let mut c = F2rCall::new();
    unsafe {
        c.r_void(45);
        *preagg_sz = c.u[0] as usize;
        *kll_sz = c.u[1] as usize;
        *colid_sz = c.u[2] as usize;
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
        let mut c = F2rCall::new();
        c.set_ptrs(&[
            r.cast_mut(),
            f.cast_mut().cast(),
            vals.as_mut_ptr().cast(),
            tid.cast_mut(),
            values.cast_mut(),
            isnull.cast_mut().cast(),
        ]);
        let st = c.r(46, err);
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
        crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_row_key(
            (&raw const (*f).spec).cast(),
            cells.cast(),
            c.u[0],
            true,
            key,
            err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_rel_make_row_try(
    index: *mut c_void,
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
        let mut c = F2rCall::new();
        c.p[0] = index;
        c.p[1] = f.cast();
        c.p[2] = rowcxt;
        c.p[3] = tid.cast_mut();
        c.p[4] = values.cast_mut();
        c.p[5] = isnull.cast_mut().cast();
        c.p[6] = cells.cast();
        c.b[0] = writing;
        let st = c.r(47, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let row_vals: *const CColValueWire = c.p[6].cast();
        let row_elems: *const *const CColValueWire = c.p[7].cast();
        let schema = c.p[4];
        let tid_u64 = c.u[0];
        let ncols = (*f).ncols as usize;
        for k in 0..ncols {
            if *(*f).parent.add(k) < 0 {
                sift_f2s3_rel_val_info(row_vals.add(k).cast(), *(*f).kinds.add(k), cells.add(k));
            }
        }
        if (*f).has_keys {
            let no_roots = c.b[1];
            let mut docs: Vec<*mut c_void> = Vec::new();
            let mut kc = F2rCall::new();
            kc.i[0] = 1;
            kc.p[0] = index;
            kc.p[2] = rowcxt;
            kc.p[3] = c.p[3];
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
                kc.p[4] = docs[a];
                kc.p[5] = (*(*f).key.add(k)).cast_mut().cast();
                kc.i[1] = a as i64;
                kc.u[0] = u64::from(*(*f).key_len.add(k));
                let st2 = kc.r(47, err);
                if st2 != SiftStatus::Ok {
                    return st2;
                }
                docs[a] = kc.p[4];
                if kc.b[0] {
                    cell.tag = sift_abi::col::SIFT_COLTAG_ROOTKEY;
                }
            }
        }
        if (*f).has_groups {
            crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_overflow_large_groups(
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
                    let p = match crate::r3_f2_fm_ffi::r3_alloc(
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
            let det = c.u[1];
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
            crate::f2d_storage_ffi::f2_root_dml_ffi::track_host::add_write_cells(det, leaves);
        }
        if !key.is_null() {
            return crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_row_key(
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
    index: *mut c_void,
    heap: *mut c_void,
    tup: *mut c_void,
    values: *const c_void,
    isnull: *const bool,
    key: *const u8,
    row_b: *mut c_void,
    from_tuple: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rb = &mut *row_b.cast::<crate::r3_f2_gp_ffi::l0_ffi::CL0Bounds>();
        *rb = core::mem::zeroed();
        let mut c0 = F2rCall::new();
        c0.i[0] = 0;
        c0.p[0] = index;
        let st = c0.r(48, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let f: *const CSiftF2Rel = c0.p[1].cast();
        let nsort = c0.i[1];
        let key_sig = c0.u[0] as u32;
        let tcols = [c0.i[2], c0.i[3]];
        let mut tvals = [core::mem::zeroed::<CColValueWire>(); 2];
        let mut tmask = 0u64;
        for s in 0..2usize {
            let k = tcols[s] - 1;
            if k < 0 {
                continue;
            }
            let mut c1 = F2rCall::new();
            c1.i[0] = 1;
            c1.i[1] = k;
            c1.set_ptrs(&[
                index,
                heap,
                tup,
                values.cast_mut(),
                isnull.cast_mut().cast(),
                (&raw mut tvals[s]).cast(),
            ]);
            c1.b[0] = from_tuple;
            let st1 = c1.r(48, err);
            if st1 != SiftStatus::Ok {
                return st1;
            }
            if c1.b[2] {
                return SiftStatus::Ok;
            }
            if c1.b[1] {
                tmask |= 1u64 << s;
            }
        }
        rb.flags = 1; // SIFT_L0B_NONEMPTY
        if nsort > 0 {
            crate::r3_f2_gp_ffi::l0_ffi::slab_flush::sift_l0_bounds_set_keys(rb, key_sig, key, key);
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
    index: *mut c_void,
    f: *const CSiftF2Rel,
    col_rel_out: *mut *const c_void,
    rowcxt_out: *mut *mut c_void,
    stage_out: *mut *mut c_void,
    row_source_out: *mut c_int,
    tid_in: *const c_void,
    tid_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.set_ptrs(&[index, f.cast_mut().cast(), tid_in.cast_mut()]);
    let st = unsafe { c.r(49, err) };
    unsafe {
        (*col_rel_out, *rowcxt_out, *stage_out) = (c.p[3], c.p[4], c.p[5]);
        *row_source_out = c.i[0] as c_int;
        *tid_out = c.u[0];
    }
    st
}

pub(super) unsafe fn sift_f2s3_rel_stage_add_try(
    index: *mut c_void,
    st_ptr: *mut c_void,
    key: *const u8,
    tid: u64,
    by: CSiftStageBy,
    cells: *const CSiftCell,
    elem: *const *const CSiftCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cby = crate::r3_f2_gp_ffi::l0_ffi::CStageBy {
        xid: by.xid,
        cid: by.cid,
        sub: by.subxid,
        provisional: by.provisional,
        unchanged: by.unchanged,
        _pad: [0; 2],
        row_bounds: by.row_bounds.cast(),
    };
    unsafe {
        crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::sift_r3_stage_add(
            index,
            st_ptr,
            key,
            tid,
            cby,
            cells.cast(),
            elem.cast(),
            err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_rel_holds_check_try(
    rel: *mut c_void,
    entry: *const c_void,
    holds_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if entry.is_null() {
            return crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::sift_r3_stage_holds_in(
                rel,
                0,
                u64::MAX,
                holds_out,
                err,
            );
        }
        crate::guard::run_ffi(err, || {
            let e = &*entry.cast::<sift_f2_manifest::wire::SiftPartitionEntry>();
            let mut tv = crate::f2_fsm_manifest_ffi::CSiftPartTailView::none(false);
            crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner(rel, e, &mut tv)?;
            *holds_out = tv.l0_head != sift_abi::pg::INVALID_BLOCK_NUMBER
                || tv.pd_head != sift_abi::pg::INVALID_BLOCK_NUMBER;
            Ok(())
        })
    }
}
