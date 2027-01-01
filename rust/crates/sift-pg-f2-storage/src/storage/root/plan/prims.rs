use crate::f2::storage::abi::base::{CGranuleDesc, CVariantExcSummary};

use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::compact::hybrid::ops::CSiftZone;
use crate::f2::storage::root::cache::CPlanPartStats;
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::plan::order::CAutoCandInfo;
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_f2_wire::cost_est::NativeOrderCol;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftColSample;
use sift_pg_base::guard::host_out;

pub(super) unsafe fn choices_rel_info(
    rel: &HostRel,
    is_index: bool,
) -> Result<(c_int, u32, u32, c_int, c_int), SiftError> {
    unsafe {
        let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
        let dir = sift_f2_manifest::tierdir::read_tier_dir(
            &crate::c::CAbiHost,
            sift_host::RelHandle::from_raw(rel.as_ptr()),
            &m,
        )?;
        let nt = dir.refs.len() as c_int;
        let only = dir.refs.iter().filter(|r| (r.flags & 1) != 0).count() as c_int;
        let c = host_out(leaf::RootIndexSize::default(), |output, eb| {
            leaf::f2r_index_size(rel.as_ptr(), is_index, output, eb)
        })?;
        Ok((c.ncols, c.blocks, m.state_flags, nt, only))
    }
}
pub(super) fn choices_l0_has(
    rel: &HostRel,
    entry: &sift_f2_manifest::wire::SiftPartitionEntry,
) -> Result<bool, SiftError> {
    let mut tv = crate::f2::manifest::common::CSiftPartTailView::none(false);
    crate::f2::manifest::mf::rt_tail::part_tail_read_inner(rel, entry, &mut tv)?;
    Ok(tv.l0_head != sift_abi::pg::INVALID_BLOCK_NUMBER)
}
pub(super) use leaf::f2r_column_name as sift_f2s3_choices_col_label_try;
pub(super) use leaf::f2r_emit_choice as sift_f2s3_choices_put_row_try;
pub(super) unsafe fn cluster_pin_zones(
    index: &HostRel,
    desc: &CSiftPartDesc,
    part_id: u32,
    col: c_int,
) -> Result<(*mut CSiftF2PartPin, *const CSiftZone, *const CVariantExcSummary, c_int, *const CGranuleDesc), SiftError> {
    unsafe {
        let pin = host_out(core::ptr::null_mut(), |output, eb| {
            leaf::f2r_pin_part(index.as_ptr(), desc, part_id, output, eb)
        })?;
        let zptr = crate::f2::storage::part::pin_scan::sift_rs_f2_pin_zones(index, &mut *pin, col)?
            .map_or(core::ptr::null(), |z| z.as_ptr().cast());
        let ex = crate::f2::storage::part::pin_scan::sift_rs_f2_pin_exc(index, &mut *pin)?;
        let (exc, nexc) = (if ex.is_empty() { core::ptr::null() } else { ex.as_ptr() }, ex.len() as c_int);
        Ok((pin, zptr, exc, nexc, (*pin).gdir))
    }
}
pub(super) unsafe fn connect_each_parent(heap: &HostRel, index: &HostRel, pass_kind: c_int) -> Result<(), SiftError> {
    unsafe {
        let mut tbls = [0u32; 32];
        let mut idxs = [0u32; 32];
        let mut atts = [0i16; 32];
        let lc = host_out(0, |output, eb| {
            leaf::f2r_parents(
                heap.as_ptr(),
                index.as_ptr().cast(),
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
                    &*parent.cast::<sift_abi::HostRel>(),
                    &*pindex.cast::<sift_abi::HostRel>(),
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
                    crate::f2::storage::root::journal::prims::rel_or_att_name(&*pindex.cast::<sift_abi::HostRel>(), 0)?;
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
                    let lk =
                        host_out(false, |output, eb| leaf::f2r_lock_parent(parent.cast(), pass_kind == 3, output, eb))?;
                    if !lk {
                        let tname = crate::f2::storage::root::journal::prims::rel_or_att_name(
                            &*parent.cast::<sift_abi::HostRel>(),
                            0,
                        )?;
                        return Err(crate::f2::storage::root::host::pg_sqlstate_err(
                            *b"55P03",
                            format!("could not lock table \"{tname}\" to make the key journal of its index"),
                            "Run the statement again.",
                        ));
                    }
                }
                if wanted && (pass_kind == 2 || pass_kind == 3) {
                    let pi = host_out(core::ptr::null_mut(), |output, eb| {
                        leaf::f2r_parent_index(parent.cast(), idxs[i], atts[i], pass_kind == 2, output, eb)
                    })?;
                    if pass_kind == 3 {
                        let r = (|| {
                            crate::f2::storage::root::dml::track_prims::trk_install(
                                &*parent.cast::<sift_abi::HostRel>(),
                                &*pi.cast::<sift_abi::HostRel>(),
                                false,
                            )?;
                            crate::f2::storage::root::journal::ops::journal_enable_inner(
                                &*parent.cast::<sift_abi::HostRel>(),
                                &*pi.cast::<sift_abi::HostRel>(),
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
pub(super) unsafe fn connect_resolve_prelude(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    host_out(false, |out, err| unsafe { leaf::f2r_route_parents(heap.as_ptr(), index.as_ptr().cast(), out, err) })
}
pub(super) unsafe fn connect_build_journal(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        let c = host_out(leaf::RootJournalInfo::default(), |output, eb| {
            leaf::f2r_journal_info(heap.as_ptr(), index.as_ptr().cast(), output, eb)
        })?;
        let mut origin = c.index_oid;
        let mut wanted = false;
        for pass in 0..2 {
            if pass == 1 {
                origin =
                    host_out(0, |output, eb| leaf::f2r_swap_origin(heap.as_ptr(), index.as_ptr().cast(), output, eb))?;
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
                let oc =
                    host_out(core::ptr::null_mut(), |output, eb| leaf::f2r_try_index_open(origin, true, output, eb))?;
                if !oc.is_null() {
                    let r =
                        crate::f2::storage::root::journal::identity::peek_bound_att(&*oc.cast::<sift_abi::HostRel>());
                    leaf::f2r_index_close(oc.cast(), true);
                    bound = r?;
                }
            }
            if bound == 0 {
                crate::f2::storage::root::journal::host::sift_f2s3_jrnl_consumer_key_try(origin, heap, &mut bound)?;
            }
            let _ = crate::f2::storage::root::journal::ops::make_journal_impl(heap, index, false, bound)?;
        }
        Ok(c.has_origin)
    }
}
pub(super) fn cost_count_parts<'a>(
    cx: sift_pg_base::pg::McxtRef<'a>,
    rel: &HostRel,
    fallback_stats: &mut CPlanPartStats,
) -> Result<Option<sift_pg_base::pg::PgSlice<'a, CSiftPartitionEntry>>, SiftError> {
    use crate::f2::consts::SIFT_PARTENTRY_TAIL_BACKED;
    use crate::f2::manifest::mf::io::free_opt;
    use crate::f2::manifest::mf::rt_read::{StructReadGuard, open_walk_from_read, walk_entries_inner};
    const SIFT_PARTENTRY_L1_SUMMARY: u32 = 1 << 9;
    const SIFT_PARTENTRY_L1_HIGH_MASK: u32 = 0xffff_0000;
    unsafe {
        let (_, entries) = crate::f2::storage::root::rel::meta_ops::read_meta_inline_inner(rel, cx)?;
        if entries.as_ref().is_none_or(|v| v.is_empty()) {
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
        Ok(entries)
    }
}
pub(super) use leaf::f2r_pages_fetched;
pub(super) fn cost_visit() {
    unsafe { leaf::f2r_cost_visit() };
}
pub(super) unsafe fn cost_native_order_cols(
    index: &HostRel,
    cols_out: &mut [NativeOrderCol; 3],
) -> Result<leaf::RootNativeOrder, SiftError> {
    host_out(leaf::RootNativeOrder::default(), |out, err| unsafe {
        leaf::f2r_native_order(index.as_ptr(), cols_out.as_mut_ptr(), out, err)
    })
}
pub(super) use leaf::f2r_visit_stored as sift_f2s3_order_visit_stored_try;

pub(super) unsafe fn order_scan_open(heap: &HostRel) -> Result<leaf::RootScanOpen, SiftError> {
    host_out(leaf::RootScanOpen::default(), |out, err| unsafe { leaf::f2r_scan_open(heap.as_ptr(), out, err) })
}
pub(super) use leaf::f2r_copy_sample as sift_f2s3_order_collect_try;
pub(super) unsafe fn order_auto_prelude(
    heap: &HostRel,
    index: &HostRel,
    sample: &CSiftColSample,
) -> Result<leaf::RootAutoPaths, SiftError> {
    host_out(leaf::RootAutoPaths::default(), |out, err| unsafe {
        leaf::f2r_auto_paths(heap.as_ptr(), index.as_ptr().cast(), sample, out, err)
    })
}
pub(super) unsafe fn order_cands(
    heap: &HostRel,
    index: &HostRel,
    out: &mut [CAutoCandInfo],
) -> Result<c_int, SiftError> {
    host_out(0, |n, err| unsafe {
        leaf::f2r_candidates(heap.as_ptr(), index.as_ptr().cast(), out.as_mut_ptr().cast(), out.len() as c_int, n, err)
    })
}
pub(super) use leaf::f2r_sample_values as sift_f2s3_order_sample_vals_try;
