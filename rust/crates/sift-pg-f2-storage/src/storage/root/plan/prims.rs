use crate::f2::storage::abi::base::{CGranuleDesc, CVariantExcSummary};
use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::abi::structs::{
    CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::compact::hybrid::ops::CSiftZone;
use crate::f2::storage::root::cache::CPlanPartStats;
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::plan::order::{CAutoCandInfo, CSiftColSample, SampleVisitFn};
use core::ffi::{c_int, c_void};
use sift_abi::{HostPlannerInfo, HostRel};
use sift_f2_wire::cost_est::NativeOrderCol;
use sift_host::SiftError;
use sift_pg_base::guard::host_out;

pub(super) unsafe fn choices_rel_info(
    rel: *mut HostRel,
    is_index: bool,
) -> Result<(c_int, u32, u32, c_int, c_int), SiftError> {
    unsafe {
        let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
        let mut refs = core::ptr::null_mut();
        let mut nt: c_int = 0;
        crate::f2::manifest::aux::sift_rs_tierdir_read(rel, &m, &mut refs, &mut nt)?;
        let only = sift_pg_base::guard::opt_slice(refs, nt.max(0) as usize)
            .iter()
            .filter(|r| (r.flags & 1) != 0)
            .count() as c_int;
        let c = host_out(leaf::RootIndexSize::default(), |output, eb| {
            leaf::f2r_index_size(rel, is_index, output, eb)
        })?;
        Ok((c.ncols, c.blocks, m.state_flags, nt, only))
    }
}
pub(super) unsafe fn choices_l0_has(
    rel: *mut HostRel,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
) -> Result<bool, SiftError> {
    unsafe {
        let mut tv = crate::f2::manifest::common::CSiftPartTailView::none(false);
        crate::f2::manifest::mf::rt_tail::part_tail_read_inner(rel, &*entry, &mut tv)?;
        Ok(tv.l0_head != sift_abi::pg::INVALID_BLOCK_NUMBER)
    }
}
pub(super) unsafe fn choices_read_gran(
    rel: *mut HostRel,
    part: *const CSiftPart,
    g: u32,
    gd: &mut CGranuleDesc,
    v: &mut CGranuleView,
) -> Result<(), SiftError> {
    unsafe {
        crate::f2::storage::root::check::prims::read_open_granule_inner(
            rel,
            part,
            g,
            core::ptr::null(),
            gd,
            v,
        )
    }
}
pub(super) use leaf::f2r_column_name as sift_f2s3_choices_col_label_try;
pub(super) use leaf::f2r_emit_choice as sift_f2s3_choices_put_row_try;
pub(super) unsafe fn cluster_collect(
    index: *mut HostRel,
    cb: unsafe extern "C" fn(*mut HostRel, u64, *const CSiftPartDesc, c_int, *mut c_void) -> bool,
    arg: *mut c_void,
) -> Result<c_int, SiftError> {
    unsafe {
        let c = host_out(leaf::RootIndexSize::default(), |output, eb| {
            leaf::f2r_index_size(index, true, output, eb)
        })?;
        let _ = crate::f2::manifest::rt::inspect::inspect_partitions_with(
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
        Ok(c.ncols)
    }
}

pub(super) unsafe fn cluster_pin_zones(
    index: *mut HostRel,
    desc: &CSiftPartDesc,
    part_id: u32,
    col: c_int,
) -> Result<
    (
        *mut CSiftF2PartPin,
        *const CSiftZone,
        *const CVariantExcSummary,
        c_int,
        *const CGranuleDesc,
    ),
    SiftError,
> {
    unsafe {
        let pin = host_out(core::ptr::null_mut(), |output, eb| {
            leaf::f2r_pin_part(index, desc, part_id, output, eb)
        })?;
        let zptr = crate::f2::storage::part::pin_scan::pin_zones(index, pin.cast(), col)?;
        let mut exc = core::ptr::null();
        let mut nexc: c_int = 0;
        crate::f2::storage::part::pin_scan::sift_rs_f2_pin_exc(
            index,
            pin.cast(),
            &mut nexc,
            &mut exc,
        )?;
        Ok((pin, zptr.cast(), exc, nexc, (*pin).gdir))
    }
}
pub(super) unsafe fn cluster_pin_unhold(pin: *mut CSiftF2PartPin) {
    unsafe { leaf::f2r_unhold(pin) };
}
pub(super) unsafe fn connect_each_parent(
    heap: *mut HostRel,
    index: *mut HostRel,
    pass_kind: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let mut tbls = [0u32; 32];
        let mut idxs = [0u32; 32];
        let mut atts = [0i16; 32];
        let lc = host_out(0, |output, eb| {
            leaf::f2r_parents(
                heap,
                index.cast(),
                tbls.as_mut_ptr(),
                idxs.as_mut_ptr(),
                atts.as_mut_ptr(),
                output,
                eb,
            )
        })?;
        let n = lc.max(0) as usize;
        for i in 0..n {
            let oc = host_out(leaf::RootOpenParent::default(), |output, eb| {
                leaf::f2r_open_parent(tbls[i], idxs[i], output, eb)
            })?;
            let (parent, pindex, track_on) = (oc.parent, oc.idx, oc.tracking);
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
                    leaf::f2r_close_parent(parent.cast(), pindex.cast(), true);
                    return Err(e);
                }
            };
            if pass_kind == 1 && wanted {
                let pname =
                    crate::f2::storage::root::journal::prims::rel_or_att_name(pindex.cast(), 0)?;
                leaf::f2r_close_parent(parent.cast(), pindex.cast(), true);
                return Err(crate::f2::storage::root::host::pg_sqlstate_err(
                    *b"55000",
                    format!("parent index \"{pname}\" has no current key journal"),
                    "Repair the parent journal before reindexing the connected index concurrently.",
                ));
            }
            leaf::f2r_close_parent(core::ptr::null_mut(), pindex.cast(), true);
            let step_res: Result<(), SiftError> = (|| {
                if wanted && (pass_kind == 0 || pass_kind == 3) {
                    let lk = host_out(false, |output, eb| {
                        leaf::f2r_lock_parent(parent.cast(), pass_kind == 3, output, eb)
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
                    let pi = host_out(core::ptr::null_mut(), |output, eb| {
                        leaf::f2r_parent_index(
                            parent.cast(),
                            idxs[i],
                            atts[i],
                            pass_kind == 2,
                            output,
                            eb,
                        )
                    })?;
                    if pass_kind == 3 {
                        let r = (|| {
                            crate::f2::storage::root::dml::track_prims::trk_install(
                                parent.cast(),
                                pi.cast(),
                                false,
                            )?;
                            crate::f2::storage::root::journal::ops::journal_enable_inner(
                                parent.cast(),
                                pi.cast(),
                                atts[i],
                            )
                        })();
                        leaf::f2r_close_parent(core::ptr::null_mut(), pi.cast(), false);
                        r?;
                    }
                }
                Ok(())
            })();
            leaf::f2r_close_parent(parent.cast(), core::ptr::null_mut(), false);
            step_res?;
        }
        Ok(())
    }
}
pub(super) unsafe fn connect_resolve_prelude(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<bool, SiftError> {
    host_out(false, |out, err| unsafe {
        leaf::f2r_route_parents(heap, index.cast(), out, err)
    })
}
pub(super) unsafe fn connect_build_journal(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<bool, SiftError> {
    unsafe {
        let c = host_out(leaf::RootJournalInfo::default(), |output, eb| {
            leaf::f2r_journal_info(heap, index.cast(), output, eb)
        })?;
        let mut origin = c.index_oid;
        let mut wanted = false;
        for pass in 0..2 {
            if pass == 1 {
                origin = host_out(0, |output, eb| {
                    leaf::f2r_swap_origin(heap, index.cast(), output, eb)
                })?;
                if origin == 0 {
                    break;
                }
            }
            wanted = crate::f2::storage::root::journal::host::has_consumer(origin, c.heap_oid)?;
            if wanted {
                break;
            }
        }
        if wanted && c.tracking {
            let mut bound: i16 = 0;
            if origin != c.index_oid {
                let oc = host_out(core::ptr::null_mut(), |output, eb| {
                    leaf::f2r_try_index_open(origin, true, output, eb)
                })?;
                if !oc.is_null() {
                    let r = crate::f2::storage::root::journal::identity::peek_bound_att(oc.cast());
                    leaf::f2r_index_close(oc.cast(), true);
                    bound = r?;
                }
            }
            if bound == 0 {
                crate::f2::storage::root::journal::host::sift_f2s3_jrnl_consumer_key_try(
                    origin, heap, &mut bound,
                )?;
            }
            let _ = crate::f2::storage::root::journal::ops::make_journal_impl(
                heap, index, false, bound,
            )?;
        }
        Ok(c.has_origin)
    }
}
pub(super) unsafe fn cost_finish_close(rel: *mut HostRel) {
    crate::f2::storage::meta::plan::sift_meta_plan_cache_end_glob(true);
    if !rel.is_null() {
        unsafe { leaf::f2r_index_close(rel, false) };
    }
}
pub(super) unsafe fn cost_count_parts(
    rel: *mut HostRel,
    fallback_stats: &mut CPlanPartStats,
) -> Result<(*mut CSiftPartitionEntry, c_int), SiftError> {
    use crate::f2::consts::SIFT_PARTENTRY_TAIL_BACKED;
    use crate::f2::manifest::mf::io::free_opt;
    use crate::f2::manifest::mf::rt_read::{
        StructReadGuard, open_walk_from_read, walk_entries_inner,
    };
    const SIFT_PARTENTRY_L1_SUMMARY: u32 = 1 << 9;
    const SIFT_PARTENTRY_L1_HIGH_MASK: u32 = 0xffff_0000;
    unsafe {
        let mut ents = core::ptr::null_mut();
        let mut nents: c_int = 0;
        let _ = crate::f2::storage::root::rel::meta_ops::read_meta_inline_inner(
            rel, &mut ents, &mut nents,
        )?;
        if nents <= 0 || ents.is_null() {
            let guard = StructReadGuard::begin(rel)?;
            let walk = open_walk_from_read(rel, guard.as_ref())?;
            let r = walk_entries_inner(&walk, |e| {
                let l1 = if (e.flags & SIFT_PARTENTRY_L1_SUMMARY) != 0 {
                    u64::from((e.flags & SIFT_PARTENTRY_L1_HIGH_MASK) | u32::from(e.l1_count_low))
                } else {
                    0
                };
                let uncomp = u64::from(e.l0_count) + l1;
                fallback_stats.nparts += u64::from(e.nparts);
                fallback_stats.uncompacted += uncomp.min(u64::from(e.nparts));
                let has_tail = if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
                    e.pend_del_blk != sift_abi::pg::INVALID_BLOCK_NUMBER
                } else {
                    e.l0_slab_blk != sift_abi::pg::INVALID_BLOCK_NUMBER
                };
                if has_tail {
                    fallback_stats.tails += 1;
                }
                Ok(false)
            });
            free_opt(walk.inl);
            r?;
        }
        Ok((ents, nents))
    }
}
pub(super) unsafe fn cost_pages_fetched(
    root: *mut HostPlannerInfo,
    path: *mut sift_abi::PgNode,
    pages_total: f64,
    index_pages: f64,
) -> f64 {
    unsafe { leaf::f2r_pages_fetched(root.cast(), path.cast(), pages_total, index_pages) }
}
pub(super) fn cost_visit() {
    unsafe { leaf::f2r_cost_visit() };
}
pub(super) unsafe fn cost_native_order_cols(
    index: *mut HostRel,
    cols_out: *mut NativeOrderCol,
) -> Result<leaf::RootNativeOrder, SiftError> {
    host_out(leaf::RootNativeOrder::default(), |out, err| unsafe {
        leaf::f2r_native_order(index, cols_out, out, err)
    })
}
pub(super) unsafe fn cost_def_fields(d: *const c_void) -> leaf::RootDefFields {
    let mut c = leaf::RootDefFields::default();
    unsafe { leaf::f2r_def_fields(d, &mut c) };
    c
}
pub(super) use leaf::f2r_visit_stored as sift_f2s3_order_visit_stored_try;

pub(super) unsafe fn order_visit_range(
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    slot: *mut sift_abi::HostSlot,
    start: u32,
    len: u32,
    range_idx: c_int,
    limit: c_int,
    seen: c_int,
    visit: SampleVisitFn,
    arg: *mut c_void,
) -> Result<c_int, SiftError> {
    host_out(0, |out, err| unsafe {
        leaf::f2r_scan_range(
            heap,
            snap,
            slot.cast(),
            start,
            len,
            range_idx,
            limit,
            seen,
            visit,
            arg,
            out,
            err,
        )
    })
}
pub(super) unsafe fn order_scan_open(heap: *mut HostRel) -> Result<leaf::RootScanOpen, SiftError> {
    host_out(leaf::RootScanOpen::default(), |out, err| unsafe {
        leaf::f2r_scan_open(heap, out, err)
    })
}
pub(super) unsafe fn order_scan_close(scan: leaf::RootScanOpen) {
    unsafe { leaf::f2r_scan_close(scan.snap, scan.slot) };
}
pub(super) use leaf::f2r_copy_sample as sift_f2s3_order_collect_try;
pub(super) unsafe fn order_auto_prelude(
    heap: *mut HostRel,
    index: *mut HostRel,
    sample: *const CSiftColSample,
) -> Result<leaf::RootAutoPaths, SiftError> {
    host_out(leaf::RootAutoPaths::default(), |out, err| unsafe {
        leaf::f2r_auto_paths(heap, index.cast(), sample, out, err)
    })
}
pub(super) unsafe fn order_cands(
    heap: *mut HostRel,
    index: *mut HostRel,
    out: *mut CAutoCandInfo,
    max_out: c_int,
) -> Result<c_int, SiftError> {
    host_out(0, |n, err| unsafe {
        leaf::f2r_candidates(heap, index.cast(), out.cast(), max_out, n, err)
    })
}
pub(super) use leaf::f2r_sample_values as sift_f2s3_order_sample_vals_try;
