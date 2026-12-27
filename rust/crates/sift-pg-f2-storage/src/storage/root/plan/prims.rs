use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::cost_est::NativeOrderCol;

use crate::f2::storage::abi::base::{CGranuleDesc, CVariantExcSummary};
use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::abi::structs::{
    CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::compact::hybrid_ops::CSiftZone;
use crate::f2::storage::root::cache::CPlanPartStats;
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::plan::cluster::CClusterZone;
use crate::f2::storage::root::plan::cost::{CAmCostPgInput, CScatteredInArg};
use crate::f2::storage::root::plan::cost_host::cost_gather_rust;
use crate::f2::storage::root::plan::order::{CAutoCandInfo, CSiftColSample, SampleVisitFn};

pub(super) unsafe fn sift_f2s3_choices_rel_info_try(
    rel: *mut sift_abi::HostRel,
    is_index: bool,
    ncols_out: &mut c_int,
    nblocks_out: &mut u32,
    state_flags_out: &mut u32,
    ntier_out: &mut c_int,
    remote_only_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel.cast())?;
            let mut refs = core::ptr::null_mut();
            let mut nt: c_int = 0;
            crate::f2::manifest::aux::sift_rs_tierdir_read(rel.cast(), &m, &mut refs, &mut nt)?;
            let mut only: c_int = 0;
            for i in 0..(nt.max(0) as usize) {
                if ((*refs.add(i)).flags & 1) != 0 {
                    only += 1;
                }
            }
            let mut c = leaf::RootIndexSize::default();
            crate::guard::host_try(|eb| leaf::f2r_index_size(rel, is_index, &mut c, eb))?;
            *ncols_out = c.ncols;
            *nblocks_out = c.blocks;
            *state_flags_out = m.state_flags;
            *ntier_out = nt;
            *remote_only_out = only;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_choices_l0_has_try(
    rel: *mut sift_abi::HostRel,
    entry: *const c_void,
    has_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let e = &*entry.cast::<sift_f2_manifest::wire::SiftPartitionEntry>();
            let mut tv = crate::f2::manifest::common::CSiftPartTailView::none(false);
            crate::f2::manifest::mf_rt_tail::part_tail_read_inner(rel.cast(), e, &mut tv)?;
            *has_out = tv.l0_head != sift_abi::pg::INVALID_BLOCK_NUMBER;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_choices_read_gran_try(
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
    g: u32,
    gd: *mut CGranuleDesc,
    v: *mut CGranuleView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::root::check::prims::read_open_granule_inner(
                rel.cast(),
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
    rel: *mut sift_abi::HostRel,
    col: c_int,
    buf: *mut c_char,
    cap: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { leaf::f2r_column_name(rel, col, buf, cap, err) }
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
    unsafe { leaf::f2r_emit_choice(rsi, qname, choice, value, cost, why, off, err) }
}

pub(super) unsafe fn sift_f2s3_cluster_collect_try(
    index: *mut HostRel,
    cb: unsafe extern "C" fn(*mut HostRel, u64, *const CSiftPartDesc, c_int, *mut c_void) -> bool,
    arg: *mut c_void,
    ncols_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = leaf::RootIndexSize::default();
            crate::guard::host_try(|eb| leaf::f2r_index_size(index, true, &mut c, eb))?;
            *ncols_out = c.ncols;
            let _ = crate::f2::manifest::rt_inspect::inspect_partitions_with(
                index,
                true,
                |e, _tail, parts| {
                    Ok(cb(
                        index.cast(),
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

pub(super) unsafe fn sift_f2s3_cluster_pin_zones_try(
    index: *mut HostRel,
    desc: *const CSiftPartDesc,
    part_id: u32,
    col: c_int,
    pin_out: *mut *mut CSiftF2PartPin,
    zones_out: *mut *const CSiftZone,
    exc_out: *mut *const CVariantExcSummary,
    nexc_out: &mut c_int,
    gdir_out: *mut *const CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut pin = core::ptr::null_mut();
            crate::guard::host_try(|eb| leaf::f2r_pin_part(index, desc, part_id, &mut pin, eb))?;
            *pin_out = pin;
            let zptr = crate::f2::storage::part::pin_scan::pin_zones(index, pin.cast(), col)?;
            let mut exc = core::ptr::null();
            let mut nexc: c_int = 0;
            crate::f2::storage::part::pin_scan::sift_rs_f2_pin_exc(
                index,
                pin.cast(),
                &mut nexc,
                &mut exc,
            )?;
            *zones_out = zptr.cast();
            *exc_out = exc;
            *nexc_out = nexc;
            *gdir_out = (*pin).gdir;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_cluster_pin_unhold(pin: *mut CSiftF2PartPin) {
    unsafe { leaf::f2r_unhold(pin) };
}

pub(super) unsafe fn sift_f2s3_cluster_emit_row_try(
    rsi: *mut c_void,
    index: *mut HostRel,
    col: c_int,
    units: i64,
    za: *mut CClusterZone,
    n: i64,
    nbad: i64,
    width: f64,
    scored: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf::f2r_emit_cluster(
            rsi,
            index.cast(),
            col,
            units,
            za.cast(),
            n,
            nbad,
            width,
            scored,
            err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_connect_each_parent_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    pass_kind: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut tbls = [0u32; 32];
            let mut idxs = [0u32; 32];
            let mut atts = [0i16; 32];
            let mut lc = 0;
            crate::guard::host_try(|eb| {
                leaf::f2r_parents(
                    heap,
                    index.cast(),
                    tbls.as_mut_ptr(),
                    idxs.as_mut_ptr(),
                    atts.as_mut_ptr(),
                    &mut lc,
                    eb,
                )
            })?;
            let n = lc.max(0) as usize;
            for i in 0..n {
                let mut oc = leaf::RootOpenParent::default();
                crate::guard::host_try(|eb| leaf::f2r_open_parent(tbls[i], idxs[i], &mut oc, eb))?;
                let parent = oc.parent;
                let pindex = oc.idx;
                let track_on = oc.tracking;
                let wanted_res = if pass_kind == 2 {
                    Ok(!track_on)
                } else {
                    crate::f2::storage::root::journal::ops::journal_ready_inner(
                        parent.cast(),
                        pindex.cast(),
                    )
                    .map(|r| !r)
                };
                let wanted = match wanted_res {
                    Ok(w) => w,
                    Err(e) => {
                        leaf::f2r_close_parent(parent.cast(), pindex, true);
                        return Err(e);
                    }
                };
                if pass_kind == 1 && wanted {
                    let pname = crate::f2::storage::root::journal::prims::rel_or_att_name(
                        pindex.cast(),
                        0,
                    )?;

                    leaf::f2r_close_parent(parent.cast(), pindex, true);
                    return Err(crate::f2::storage::root::host::pg_sqlstate_err(
                        *b"55000",
                        format!("parent index \"{pname}\" has no current key journal"),
                        "Repair the parent journal before reindexing the connected index concurrently.",
                    ));
                }

                leaf::f2r_close_parent(core::ptr::null_mut(), pindex, true);
                let step_res: Result<(), sift_host::SiftError> = (|| {
                    if wanted && (pass_kind == 0 || pass_kind == 3) {
                        let mut lk = false;
                        crate::guard::host_try(|eb| {
                            leaf::f2r_lock_parent(parent.cast(), pass_kind == 3, &mut lk, eb)
                        })?;
                        if !lk {
                            let tname = crate::f2::storage::root::journal::prims::rel_or_att_name(
                                parent.cast(),
                                0,
                            )?;
                            return Err(crate::f2::storage::root::host::pg_sqlstate_err(
                                *b"55P03",
                                format!(
                                    "could not lock table \"{tname}\" to make the key journal of its index"
                                ),
                                "Run the statement again.",
                            ));
                        }
                    }
                    if wanted && (pass_kind == 2 || pass_kind == 3) {
                        let mut ac = core::ptr::null_mut();
                        crate::guard::host_try(|eb| {
                            leaf::f2r_parent_index(
                                parent.cast(),
                                idxs[i],
                                atts[i],
                                pass_kind == 2,
                                &mut ac,
                                eb,
                            )
                        })?;
                        if pass_kind == 3 {
                            let pi = ac;
                            let r = (|| {
                                crate::guard::host_try(|eb| {
                                    crate::f2::storage::root::dml::track_prims::sift_f2s3_trk_install_try(
                                        parent.cast(), pi.cast(), false, eb,
                                    )
                                })?;
                                crate::f2::storage::root::journal::ops::journal_enable_inner(
                                    parent.cast(),
                                    pi.cast(),
                                    atts[i],
                                )
                            })();

                            leaf::f2r_close_parent(core::ptr::null_mut(), pi, false);
                            r?;
                        }
                    }
                    Ok(())
                })();

                leaf::f2r_close_parent(parent.cast(), core::ptr::null_mut(), false);
                step_res?;
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_connect_resolve_prelude_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    is_ric_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = false;
    let st = unsafe { leaf::f2r_route_parents(heap, index.cast(), &mut c, err) };
    *is_ric_out = c;
    st
}

pub(super) unsafe fn sift_f2s3_connect_resolve_finish_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { leaf::f2r_resolve(heap, index.cast(), err) }
}

pub(super) unsafe fn sift_f2s3_connect_build_journal_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    is_ric_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = leaf::RootJournalInfo::default();
            crate::guard::host_try(|eb| leaf::f2r_journal_info(heap, index.cast(), &mut c, eb))?;
            let idx_oid = c.index_oid;
            let hoid = c.heap_oid;
            let track_on = c.tracking;
            *is_ric_out = c.has_origin;
            let mut origin = idx_oid;
            let mut wanted = false;
            for pass in 0..2 {
                if pass == 1 {
                    let mut sc = 0;
                    crate::guard::host_try(|eb| {
                        leaf::f2r_swap_origin(heap, index.cast(), &mut sc, eb)
                    })?;
                    origin = sc;
                    if origin == 0 {
                        break;
                    }
                }
                wanted = crate::f2::storage::root::journal::host_ops::has_consumer(origin, hoid)?;
                if wanted {
                    break;
                }
            }
            if wanted && track_on {
                let mut bound: i16 = 0;
                if origin != idx_oid {
                    let mut oc = core::ptr::null_mut();
                    crate::guard::host_try(|eb| {
                        leaf::f2r_try_index_open(origin, true, &mut oc, eb)
                    })?;
                    if !oc.is_null() {
                        let r =
                            crate::f2::storage::root::journal::identity::peek_bound_att(oc.cast());

                        leaf::f2r_index_close(oc.cast(), true);
                        bound = r?;
                    }
                }
                if bound == 0 {
                    crate::guard::host_try(|eb| {
                        crate::f2::storage::root::journal::host_ops::sift_f2s3_jrnl_consumer_key_try(
                            origin, heap, &mut bound, eb,
                        )
                    })?;
                }
                let _ = crate::f2::storage::root::journal::ops::make_journal_impl(
                    heap, index, false, bound,
                )?;
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_cost_gather_try(
    root: *mut c_void,
    path: *mut c_void,
    inp_out: *mut CAmCostPgInput,
    in_arg_out: *mut CScatteredInArg,
    rel_out: *mut *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { cost_gather_rust(root, path, inp_out, in_arg_out, rel_out, err) }
}

pub(super) unsafe fn sift_f2s3_cost_finish_close(rel: *mut sift_abi::HostRel) {
    crate::f2::storage::meta::plan::sift_meta_plan_cache_end_glob(true);
    if !rel.is_null() {
        unsafe { leaf::f2r_index_close(rel, false) };
    }
}

pub(super) unsafe fn sift_f2s3_cost_count_parts_try(
    rel: *mut sift_abi::HostRel,
    ents_out: *mut *mut CSiftPartitionEntry,
    nents_out: &mut c_int,
    fallback_stats: &mut CPlanPartStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2::manifest::mf_io::free_opt;
    use crate::f2::manifest::mf_rt_read::{
        StructReadGuard, open_walk_from_read, walk_entries_inner,
    };

    use crate::f2::consts::SIFT_PARTENTRY_TAIL_BACKED;
    const SIFT_PARTENTRY_L1_SUMMARY: u32 = 1 << 9;
    const SIFT_PARTENTRY_L1_HIGH_MASK: u32 = 0xffff_0000;
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut ents = core::ptr::null_mut();
            let mut nents: c_int = 0;
            let _ = crate::f2::storage::root::rel::meta_ops::read_meta_inline_inner(
                rel.cast(),
                &mut ents,
                &mut nents,
            )?;
            if nents <= 0 || ents.is_null() {
                let guard = StructReadGuard::begin(rel.cast())?;
                let walk = open_walk_from_read(rel.cast(), guard.as_ref())?;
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
    unsafe { leaf::f2r_pages_fetched(root, path, pages_total, index_pages) }
}

pub(super) unsafe fn sift_f2s3_cost_visit() {
    unsafe { leaf::f2r_cost_visit() };
}

pub(super) unsafe fn sift_f2s3_cost_native_order_cols_try(
    index: *mut HostRel,
    cols_out: *mut NativeOrderCol,
    n_out: &mut c_int,
    eligible_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = leaf::RootNativeOrder::default();
    let st = unsafe { leaf::f2r_native_order(index, cols_out, &mut c, err) };
    *n_out = c.nkeys;
    *eligible_out = c.eligible;
    st
}

pub(super) unsafe fn sift_f2s3_cost_def_fields(
    d: *const c_void,
    col_type: &mut u8,
    path_empty: &mut bool,
    lane: &mut u8,
    kind: &mut u8,
    flags: &mut u16,
) {
    let mut c = leaf::RootDefFields::default();
    unsafe {
        leaf::f2r_def_fields(d, &mut c);
        *col_type = c.col_type;
        *path_empty = c.path_empty;
        *lane = c.lane;
        *kind = c.kind;
        *flags = c.flags;
    }
}

pub(super) unsafe fn sift_f2s3_order_visit_stored_try(
    heap: *mut HostRel,
    sample: *const CSiftColSample,
    visit: SampleVisitFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { leaf::f2r_visit_stored(heap, sample, visit, arg, err) }
}

pub(super) unsafe fn sift_f2s3_order_visit_range_try(
    heap: *mut HostRel,
    snap: *mut c_void,
    slot: *mut c_void,
    start: u32,
    len: u32,
    range_idx: c_int,
    limit: c_int,
    seen_inout: &mut c_int,
    visit: SampleVisitFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = 0;
    let st = unsafe {
        leaf::f2r_scan_range(
            heap,
            snap,
            slot,
            start,
            len,
            range_idx,
            limit,
            *seen_inout,
            visit,
            arg,
            &mut c,
            err,
        )
    };
    *seen_inout = c;
    st
}

pub(super) unsafe fn sift_f2s3_order_scan_ctx_try(
    heap: *mut HostRel,
    open: bool,
    snap_inout: *mut *mut c_void,
    slot_inout: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !open {
            leaf::f2r_scan_close(*snap_inout, *slot_inout);
            return SiftStatus::Ok;
        }
        let mut scan = leaf::RootScanOpen::default();
        let st = leaf::f2r_scan_open(heap, &mut scan, err);
        *snap_inout = scan.snap;
        *slot_inout = scan.slot;
        st
    }
}

pub(super) unsafe fn sift_f2s3_order_collect_try(
    heap: *mut HostRel,
    sample: *mut CSiftColSample,
    budget: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { leaf::f2r_copy_sample(heap, sample, budget, err) }
}

pub(super) unsafe fn sift_f2s3_order_auto_prelude_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    sample: *const CSiftColSample,
    need_sample_out: &mut bool,
    paths_pending_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = leaf::RootAutoPaths::default();
    let st = unsafe { leaf::f2r_auto_paths(heap, index.cast(), sample, &mut c, err) };
    *need_sample_out = c.pending;
    *paths_pending_out = c.paths_pending;
    st
}

pub(super) unsafe fn sift_f2s3_order_cands_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    out: *mut CAutoCandInfo,
    max_out: c_int,
    n_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = 0;
    let st = unsafe { leaf::f2r_candidates(heap, index.cast(), out.cast(), max_out, &mut c, err) };
    *n_out = c;
    st
}

pub(super) unsafe fn sift_f2s3_order_sample_vals_try(
    heap: *mut HostRel,
    sample: *const CSiftColSample,
    hatts: *const i16,
    ncands: c_int,
    rows: u32,
    vals_out: *mut i64,
    nulls_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { leaf::f2r_sample_values(heap, sample, hatts, ncands, rows, vals_out, nulls_out, err) }
}

pub(super) unsafe fn sift_f2s3_order_set_picked_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    entity_hatt: i16,
    time_hatt: i16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { leaf::f2r_set_key_order(heap, index.cast(), entity_hatt, time_hatt, err) }
}
