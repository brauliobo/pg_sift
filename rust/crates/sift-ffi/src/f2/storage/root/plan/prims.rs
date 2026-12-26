//! Thin `F2rCall` opcode wrappers for `f2_root_plan_ffi`
//! (`choices`, `cluster`, `connect`, `cost`, `order`).

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::cost_est::NativeOrderCol;

use crate::f2d_storage_ffi::abi::{CGranuleDesc, CVariantExcSummary};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_cache_ffi::CPlanPartStats;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_plan_ffi::cluster::CClusterZone;
use crate::f2d_storage_ffi::f2_root_plan_ffi::cost::{CAmCostPgInput, CScatteredInArg};
use crate::f2d_storage_ffi::f2_root_plan_ffi::cost_host::cost_gather_rust;
use crate::f2d_storage_ffi::f2_root_plan_ffi::order::{
    CAutoCandInfo, CSiftColSample, SampleVisitFn,
};
use crate::f2d_storage_ffi::granule_abi::CGranuleView;
use crate::f2d_storage_ffi::hybrid_ops_ffi::CSiftZone;

// ---- choices ops (60..64) ----

pub(super) unsafe fn sift_f2s3_choices_rel_info_try(
    rel: *mut c_void,
    is_index: bool,
    ncols_out: *mut c_int,
    nblocks_out: *mut u32,
    state_flags_out: *mut u32,
    ntier_out: *mut c_int,
    remote_only_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let m = crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::read_meta_inner(rel)?;
            let mut refs = core::ptr::null_mut();
            let mut nt: c_int = 0;
            crate::guard::host_try(|eb| {
                crate::f2_fsm_manifest_ffi::manifest_aux::sift_rs_tierdir_read(
                    rel.cast(),
                    &m,
                    &mut refs,
                    &mut nt,
                    eb,
                )
            })?;
            let mut only: c_int = 0;
            for i in 0..(nt.max(0) as usize) {
                if ((*refs.add(i)).flags & 1) != 0 {
                    only += 1;
                }
            }
            let mut c = F2rCall::new();
            c.p[0] = rel;
            c.b[0] = is_index;
            crate::guard::host_try(|eb| c.r(60, eb))?;
            *ncols_out = c.i[0] as c_int;
            *nblocks_out = c.u[0] as u32;
            *state_flags_out = m.state_flags;
            *ntier_out = nt;
            *remote_only_out = only;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_choices_l0_has_try(
    rel: *mut c_void,
    entry: *const c_void,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let e = &*entry.cast::<sift_f2_manifest::wire::SiftPartitionEntry>();
            let mut tv = crate::f2_fsm_manifest_ffi::CSiftPartTailView::none(false);
            crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner(rel, e, &mut tv)?;
            *has_out = tv.l0_head != sift_abi::pg::INVALID_BLOCK_NUMBER;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_choices_read_gran_try(
    rel: *mut c_void,
    part: *const CSiftPart,
    g: u32,
    gd: *mut CGranuleDesc,
    v: *mut CGranuleView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2d_storage_ffi::f2_check_ffi::prims::read_open_granule_inner(
                rel,
                part,
                g,
                core::ptr::null(),
                gd,
                v,
            )
        })
    }
}

pub(super) unsafe fn sift_f2s3_choices_col_label_try(
    rel: *mut c_void,
    col: c_int,
    buf: *mut c_char,
    cap: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.i[0] = i64::from(col);
    c.p[1] = buf.cast();
    c.u[0] = cap as u64;
    unsafe { c.r(63, err) }
}

pub(super) unsafe fn sift_f2s3_choices_put_row_try(
    rsi: *mut c_void,
    qname: *const c_char,
    choice: *const c_char,
    value: *const c_char,
    cost: *const c_char,
    why: *const c_char,
    off: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rsi;
    c.p[1] = qname.cast_mut().cast();
    c.p[2] = choice.cast_mut().cast();
    c.p[3] = value.cast_mut().cast();
    c.p[4] = cost.cast_mut().cast();
    c.p[5] = why.cast_mut().cast();
    c.p[6] = off.cast_mut().cast();
    unsafe { c.r(64, err) }
}

// ---- cluster ops (65..69) ----

pub(super) unsafe fn sift_f2s3_cluster_collect_try(
    index: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, u64, *const CSiftPartDesc, c_int, *mut c_void) -> bool,
    arg: *mut c_void,
    ncols_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = F2rCall::new();
            c.p[0] = index;
            c.b[0] = true;
            crate::guard::host_try(|eb| c.r(60, eb))?;
            *ncols_out = c.i[0] as c_int;
            let _ = crate::f2_fsm_manifest_ffi::f2_rt_inspect::inspect_partitions_with(
                index,
                true,
                |e, _tail, parts| {
                    Ok(cb(
                        index,
                        e.part_id,
                        parts.as_ptr().cast(),
                        parts.len() as c_int,
                        arg,
                    ))
                },
            )?;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_cluster_col_scored(index: *mut c_void, col: c_int) -> bool {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.i[0] = i64::from(col);
    unsafe { c.r_void(66) };
    c.b[0]
}

pub(super) unsafe fn sift_f2s3_cluster_pin_zones_try(
    index: *mut c_void,
    desc: *const CSiftPartDesc,
    part_id: u32,
    col: c_int,
    pin_out: *mut *mut CSiftF2PartPin,
    zones_out: *mut *const CSiftZone,
    exc_out: *mut *const CVariantExcSummary,
    nexc_out: *mut c_int,
    gdir_out: *mut *const CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = F2rCall::new();
            c.p[0] = index;
            c.p[1] = desc.cast_mut().cast();
            c.u[0] = u64::from(part_id);
            crate::guard::host_try(|eb| c.r(67, eb))?;
            let pin: *mut CSiftF2PartPin = c.p[2].cast();
            *pin_out = pin;
            let mut zptr = core::ptr::null();
            crate::guard::host_try(|eb| {
                crate::f2d_storage_ffi::part_pin_scan_ffi::sift_rs_f2_pin_zones(
                    index,
                    pin.cast(),
                    col,
                    &mut zptr,
                    eb,
                )
            })?;
            let mut exc = core::ptr::null();
            let mut nexc: c_int = 0;
            crate::guard::host_try(|eb| {
                crate::f2d_storage_ffi::part_pin_scan_ffi::sift_rs_f2_pin_exc(
                    index,
                    pin.cast(),
                    &mut nexc,
                    &mut exc,
                    eb,
                )
            })?;
            *zones_out = zptr.cast();
            *exc_out = exc;
            *nexc_out = nexc;
            *gdir_out = (*pin).gdir;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_cluster_pin_unhold(pin: *mut CSiftF2PartPin) {
    let mut c = F2rCall::new();
    c.p[0] = pin.cast();
    unsafe { c.r_void(68) };
}

pub(super) unsafe fn sift_f2s3_cluster_emit_row_try(
    rsi: *mut c_void,
    index: *mut c_void,
    col: c_int,
    units: i64,
    za: *mut CClusterZone,
    n: i64,
    nbad: i64,
    width: f64,
    scored: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rsi;
    c.p[1] = index;
    c.i[0] = i64::from(col);
    c.i[1] = units;
    c.p[2] = za.cast();
    c.i[2] = n;
    c.i[3] = nbad;
    c.u[0] = width.to_bits();
    c.b[0] = scored;
    unsafe { c.r(69, err) }
}

// ---- connect ops (70..73) ----

pub(super) unsafe fn sift_f2s3_connect_each_parent_try(
    heap: *mut c_void,
    index: *mut c_void,
    pass_kind: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut tbls = [0u32; 32];
            let mut idxs = [0u32; 32];
            let mut atts = [0i16; 32];
            let mut lc = F2rCall::new();
            lc.i[0] = 0;
            lc.p[0] = heap;
            lc.p[1] = index;
            lc.p[2] = tbls.as_mut_ptr().cast();
            lc.p[3] = idxs.as_mut_ptr().cast();
            lc.p[4] = atts.as_mut_ptr().cast();
            crate::guard::host_try(|eb| lc.r(70, eb))?;
            let n = lc.i[1].max(0) as usize;
            for i in 0..n {
                let mut oc = F2rCall::new();
                oc.i[0] = 1;
                oc.u[0] = u64::from(tbls[i]);
                oc.u[1] = u64::from(idxs[i]);
                crate::guard::host_try(|eb| oc.r(70, eb))?;
                let parent = oc.p[0];
                let pindex = oc.p[1];
                let track_on = oc.b[0];
                let wanted_res = if pass_kind == 2 {
                    Ok(!track_on)
                } else {
                    crate::f2d_storage_ffi::f2_journal_ffi::ops::journal_ready_inner(parent, pindex)
                        .map(|r| !r)
                };
                let wanted = match wanted_res {
                    Ok(w) => w,
                    Err(e) => {
                        let mut cc = F2rCall::new();
                        cc.i[0] = 3;
                        cc.p[0] = parent;
                        cc.p[1] = pindex;
                        cc.b[0] = true;
                        cc.r_void(70);
                        return Err(e);
                    }
                };
                if pass_kind == 1 && wanted {
                    let pname =
                        crate::f2d_storage_ffi::f2_journal_ffi::prims::rel_or_att_name(pindex, 0)?;
                    let mut cc = F2rCall::new();
                    cc.i[0] = 3;
                    cc.p[0] = parent;
                    cc.p[1] = pindex;
                    cc.b[0] = true;
                    cc.r_void(70);
                    return Err(crate::f2d_storage_ffi::f2_root_host::pg_sqlstate_err(
                        *b"55000",
                        format!("parent index \"{pname}\" has no current key journal"),
                        "Repair the parent journal before reindexing the connected index concurrently.",
                    ));
                }
                let mut cl = F2rCall::new();
                cl.i[0] = 3;
                cl.p[1] = pindex;
                cl.b[0] = true;
                cl.r_void(70);
                let step_res: Result<(), sift_host::SiftError> = (|| {
                    if wanted && (pass_kind == 0 || pass_kind == 3) {
                        let mut lk = F2rCall::new();
                        lk.i[0] = 2;
                        lk.p[0] = parent;
                        lk.b[0] = pass_kind == 3;
                        crate::guard::host_try(|eb| lk.r(70, eb))?;
                        if !lk.b[1] {
                            let tname =
                                crate::f2d_storage_ffi::f2_journal_ffi::prims::rel_or_att_name(
                                    parent, 0,
                                )?;
                            return Err(crate::f2d_storage_ffi::f2_root_host::pg_sqlstate_err(
                                *b"55P03",
                                format!(
                                    "could not lock table \"{tname}\" to make the key journal of its index"
                                ),
                                "Run the statement again.",
                            ));
                        }
                    }
                    if wanted && (pass_kind == 2 || pass_kind == 3) {
                        let mut ac = F2rCall::new();
                        ac.i[0] = 4;
                        ac.p[0] = parent;
                        ac.u[0] = u64::from(idxs[i]);
                        ac.i[1] = i64::from(atts[i]);
                        ac.b[0] = pass_kind == 2;
                        crate::guard::host_try(|eb| ac.r(70, eb))?;
                        if pass_kind == 3 {
                            let pi = ac.p[1];
                            let r = (|| {
                                crate::guard::host_try(|eb| {
                                    crate::f2d_storage_ffi::f2_root_dml_ffi::track_prims::sift_f2s3_trk_install_try(
                                        parent, pi, false, eb,
                                    )
                                })?;
                                crate::f2d_storage_ffi::f2_journal_ffi::ops::journal_enable_inner(
                                    parent, pi, atts[i],
                                )
                            })();
                            let mut cp = F2rCall::new();
                            cp.i[0] = 3;
                            cp.p[1] = pi;
                            cp.b[0] = false;
                            cp.r_void(70);
                            r?;
                        }
                    }
                    Ok(())
                })();
                let mut cp = F2rCall::new();
                cp.i[0] = 3;
                cp.p[0] = parent;
                cp.r_void(70);
                step_res?;
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_connect_resolve_prelude_try(
    heap: *mut c_void,
    index: *mut c_void,
    is_ric_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = index;
    let st = unsafe { c.r(71, err) };
    unsafe { *is_ric_out = c.b[0] };
    st
}

pub(super) unsafe fn sift_f2s3_connect_resolve_finish_try(
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = index;
    unsafe { c.r(72, err) }
}

pub(super) unsafe fn sift_f2s3_connect_build_journal_try(
    heap: *mut c_void,
    index: *mut c_void,
    is_ric_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = F2rCall::new();
            c.i[0] = 0;
            c.p[0] = heap;
            c.p[1] = index;
            crate::guard::host_try(|eb| c.r(73, eb))?;
            let idx_oid = c.u[0] as u32;
            let hoid = c.u[1] as u32;
            let track_on = c.b[0];
            *is_ric_out = c.b[1];
            let mut origin = idx_oid;
            let mut wanted = false;
            for pass in 0..2 {
                if pass == 1 {
                    let mut sc = F2rCall::new();
                    sc.i[0] = 1;
                    sc.p[0] = heap;
                    sc.p[1] = index;
                    crate::guard::host_try(|eb| sc.r(73, eb))?;
                    origin = sc.u[0] as u32;
                    if origin == 0 {
                        break;
                    }
                }
                let mut dc = F2rCall::new();
                dc.u[0] = u64::from(origin);
                dc.b[0] = true;
                crate::guard::host_try(|eb| dc.jt(63, eb))?;
                let edges = dc.p[0];
                let nedges = dc.i[0].max(0) as usize;
                for ei in 0..nedges {
                    let mut ec = F2rCall::new();
                    ec.i[0] = 7;
                    ec.p[0] = edges.cast::<u8>().add(ei * 16).cast();
                    ec.u[0] = u64::from(hoid);
                    let st = ec.jt(65, err);
                    if st != SiftStatus::Ok {
                        if !edges.is_null() {
                            crate::f2d_storage_ffi::abi::pg_free(edges);
                        }
                        return Err(crate::f2d_storage_ffi::err_from_buf(st, &*err));
                    }
                    if ec.b[0] {
                        wanted = true;
                        break;
                    }
                }
                if !edges.is_null() {
                    crate::f2d_storage_ffi::abi::pg_free(edges);
                }
                if wanted {
                    break;
                }
            }
            if wanted && track_on {
                let mut bound: i16 = 0;
                if origin != idx_oid {
                    let mut oc = F2rCall::new();
                    oc.i[0] = 2;
                    oc.u[0] = u64::from(origin);
                    crate::guard::host_try(|eb| oc.r(19, eb))?;
                    if !oc.p[0].is_null() {
                        let r = crate::f2d_storage_ffi::f2_journal_ffi::identity::peek_bound_att(
                            oc.p[0],
                        );
                        let mut cc = F2rCall::new();
                        cc.i[0] = 3;
                        cc.p[0] = oc.p[0];
                        cc.r_void(19);
                        bound = r?;
                    }
                }
                if bound == 0 {
                    crate::guard::host_try(|eb| {
                        crate::f2d_storage_ffi::f2_journal_ffi::host_ops::sift_f2s3_jrnl_consumer_key_try(
                            origin, heap, &mut bound, eb,
                        )
                    })?;
                }
                let _ = crate::f2d_storage_ffi::f2_journal_ffi::ops::make_journal_impl(
                    heap, index, false, bound,
                )?;
            }
            Ok(())
        })
    }
}

// ---- cost ops (75..81) ----

pub(super) unsafe fn sift_f2s3_cost_gather_try(
    root: *mut c_void,
    path: *mut c_void,
    inp_out: *mut CAmCostPgInput,
    in_arg_out: *mut CScatteredInArg,
    rel_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { cost_gather_rust(root, path, inp_out, in_arg_out, rel_out, err) }
}

pub(super) unsafe fn sift_f2s3_cost_finish_close(rel: *mut c_void) {
    crate::f2d_storage_ffi::f2_meta_plan_ffi::sift_meta_plan_cache_end_glob(true);
    if !rel.is_null() {
        let mut c = F2rCall::new();
        c.i[0] = 1;
        c.p[0] = rel;
        unsafe { c.r_void(19) };
    }
}

pub(super) unsafe fn sift_f2s3_cost_count_parts_try(
    rel: *mut c_void,
    ents_out: *mut *mut CSiftPartitionEntry,
    nents_out: *mut c_int,
    fallback_stats: *mut CPlanPartStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2_fsm_manifest_ffi::mf_io::free_opt;
    use crate::f2_fsm_manifest_ffi::mf_rt_read::{
        StructReadGuard, open_walk_from_read, walk_entries_inner,
    };
    const SIFT_PARTENTRY_TAIL_BACKED: u32 = 1 << 8;
    const SIFT_PARTENTRY_L1_SUMMARY: u32 = 1 << 9;
    const SIFT_PARTENTRY_L1_HIGH_MASK: u32 = 0xffff_0000;
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut ents = core::ptr::null_mut();
            let mut nents: c_int = 0;
            let _ = crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::read_meta_inline_inner(
                rel, &mut ents, &mut nents,
            )?;
            if nents <= 0 || ents.is_null() {
                let guard = StructReadGuard::begin(rel)?;
                let walk = open_walk_from_read(rel, guard.as_ref())?;
                let st = &mut *fallback_stats;
                let r = walk_entries_inner(&walk, |e| {
                    let l1 = if (e.flags & SIFT_PARTENTRY_L1_SUMMARY) != 0 {
                        u64::from(
                            (e.flags & SIFT_PARTENTRY_L1_HIGH_MASK) | u32::from(e.l1_count_low),
                        )
                    } else {
                        0
                    };
                    let uncomp = u64::from(e.l0_count) + l1;
                    st.nparts += u64::from(e.nparts);
                    st.uncompacted += uncomp.min(u64::from(e.nparts));
                    let has_tail = if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
                        e.pend_del_blk != sift_abi::pg::INVALID_BLOCK_NUMBER
                    } else {
                        e.l0_slab_blk != sift_abi::pg::INVALID_BLOCK_NUMBER
                    };
                    if has_tail {
                        st.tails += 1;
                    }
                    Ok(false)
                });
                free_opt(walk.inl);
                r?;
            }
            *ents_out = ents;
            *nents_out = nents;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_cost_pages_fetched(
    root: *mut c_void,
    path: *mut c_void,
    pages_total: f64,
    index_pages: f64,
) -> f64 {
    let mut c = F2rCall::new();
    c.p[0] = root;
    c.p[1] = path;
    c.u[0] = pages_total.to_bits();
    c.u[1] = index_pages.to_bits();
    unsafe { c.r_void(78) };
    f64::from_bits(c.u[2])
}

pub(super) unsafe fn sift_f2s3_cost_visit() {
    let mut c = F2rCall::new();
    unsafe { c.r_void(79) };
}

pub(super) unsafe fn sift_f2s3_cost_native_order_cols_try(
    index: *mut c_void,
    cols_out: *mut NativeOrderCol,
    n_out: *mut c_int,
    eligible_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.p[1] = cols_out.cast();
    let st = unsafe { c.r(80, err) };
    unsafe {
        *n_out = c.i[0] as c_int;
        *eligible_out = c.b[0];
    }
    st
}

pub(super) unsafe fn sift_f2s3_cost_def_fields(
    d: *const c_void,
    col_type: *mut u8,
    path_empty: *mut bool,
    lane: *mut u8,
    kind: *mut u8,
    flags: *mut u16,
) {
    let mut c = F2rCall::new();
    c.p[0] = d.cast_mut();
    unsafe {
        c.r_void(81);
        *col_type = c.u[0] as u8;
        *path_empty = c.b[0];
        *lane = c.u[1] as u8;
        *kind = c.u[2] as u8;
        *flags = c.u[3] as u16;
    }
}

// ---- order ops (82..89) ----

pub(super) unsafe fn sift_f2s3_order_visit_stored_try(
    heap: *mut c_void,
    sample: *const CSiftColSample,
    visit: SampleVisitFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = sample.cast_mut().cast();
    c.p[2] = visit as *mut c_void;
    c.p[3] = arg;
    unsafe { c.r(82, err) }
}

pub(super) unsafe fn sift_f2s3_order_visit_range_try(
    heap: *mut c_void,
    snap: *mut c_void,
    slot: *mut c_void,
    start: u32,
    len: u32,
    range_idx: c_int,
    limit: c_int,
    seen_inout: *mut c_int,
    visit: SampleVisitFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = snap;
    c.p[2] = slot;
    c.u[0] = u64::from(start);
    c.u[1] = u64::from(len);
    c.i[0] = i64::from(range_idx);
    c.i[1] = i64::from(limit);
    c.i[2] = i64::from(unsafe { *seen_inout });
    c.p[3] = visit as *mut c_void;
    c.p[4] = arg;
    let st = unsafe { c.r(83, err) };
    unsafe { *seen_inout = c.i[2] as c_int };
    st
}

pub(super) unsafe fn sift_f2s3_order_scan_ctx_try(
    heap: *mut c_void,
    open: bool,
    snap_inout: *mut *mut c_void,
    slot_inout: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.b[0] = open;
    c.p[1] = unsafe { *snap_inout };
    c.p[2] = unsafe { *slot_inout };
    let st = unsafe { c.r(84, err) };
    unsafe {
        *snap_inout = c.p[1];
        *slot_inout = c.p[2];
    }
    st
}

pub(super) unsafe fn sift_f2s3_order_collect_try(
    heap: *mut c_void,
    sample: *mut CSiftColSample,
    budget: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = sample.cast();
    c.u[0] = budget as u64;
    unsafe { c.r(85, err) }
}

pub(super) unsafe fn sift_f2s3_order_auto_prelude_try(
    heap: *mut c_void,
    index: *mut c_void,
    sample: *const CSiftColSample,
    need_sample_out: *mut bool,
    paths_pending_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = index;
    c.p[2] = sample.cast_mut().cast();
    let st = unsafe { c.r(86, err) };
    unsafe {
        *need_sample_out = c.b[0];
        *paths_pending_out = c.b[1];
    }
    st
}

pub(super) unsafe fn sift_f2s3_order_cands_try(
    heap: *mut c_void,
    index: *mut c_void,
    out: *mut CAutoCandInfo,
    max_out: c_int,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = index;
    c.p[2] = out.cast();
    c.i[0] = i64::from(max_out);
    let st = unsafe { c.r(87, err) };
    unsafe { *n_out = c.i[1] as c_int };
    st
}

pub(super) unsafe fn sift_f2s3_order_sample_vals_try(
    heap: *mut c_void,
    sample: *const CSiftColSample,
    hatts: *const i16,
    ncands: c_int,
    rows: u32,
    vals_out: *mut i64,
    nulls_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = sample.cast_mut().cast();
    c.p[2] = hatts.cast_mut().cast();
    c.i[0] = i64::from(ncands);
    c.u[0] = u64::from(rows);
    c.p[3] = vals_out.cast();
    c.p[4] = nulls_out.cast();
    unsafe { c.r(88, err) }
}

pub(super) unsafe fn sift_f2s3_order_set_picked_try(
    heap: *mut c_void,
    index: *mut c_void,
    entity_hatt: i16,
    time_hatt: i16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = index;
    c.i[0] = i64::from(entity_hatt);
    c.i[1] = i64::from(time_hatt);
    unsafe { c.r(89, err) }
}
