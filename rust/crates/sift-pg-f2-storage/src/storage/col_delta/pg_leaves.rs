use super::{
    CCdAnchor, CCdOps, CCdPrune, CD_PARTENTRY_HAS_COL_DELTA, CF2KeyRange, CSiftF2Loc, CXidCache, LocateRemapFn,
    RowAcceptFn,
};
use crate::f2::consts::SIFT_L0_MICRO_MIN;
use crate::f2::manifest::col_delta::CSiftColDeltaChain;
use crate::f2::manifest::col_delta_diff::CSiftF2DiffResult;
use crate::f2::manifest::col_delta_overlay::{CSiftColDeltaCollector, CSiftColDeltaGranMap};
use crate::f2::manifest::col_delta_types::CSiftColDeltaTarget;
use crate::f2::storage::abi::structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::sparse_part::CTidIndexEntry;
use crate::f2::storage::build::scan::types::CSiftLazyGranule;
use crate::f2::storage::l0::rows::SlabGranules;
use crate::f2::storage::store::types::CSiftGranuleView;
use crate::host::{CSiftColDeltaDiskReader, CSiftColDeltaPageReader};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::bytes::{u16_at, u32_at};
use sift_abi::{HostRel, HostSnap, SIFT_RS_BLCKSZ};
use sift_f2_l0::l0_wire::{L0SlabPageHeader, SIFT_L0_HEAPREF_CAP};
use sift_f2_l0::rows::batch::batch_tids;
use sift_f2_l0::slab_read::{SlabBatches, slab_refs};
use sift_host::SiftError;
use sift_pg_base::pg::pg_try_call;
pub use sift_pg_table::leaf::CColHostVis;
use sift_pg_table::rows::layout_of;
use sift_pg_table::types::CTxnStage;
use std::rc::Rc;
#[repr(C)]
#[derive(Copy, Clone)]
struct CDeltaWriterOps {
    stage: unsafe extern "C" fn(*mut CTxnStage, u64, *const u8, u64, *const u8, u64),
    _rest: [*const c_void; 3],
}
#[repr(C)]
#[derive(Copy, Clone)]
struct CDeltaReader {
    snapshot: *mut HostSnap,
    source: *mut c_void,
    position: u32,
    _pad: u32,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct CDeltaPart {
    rel: *mut HostRel,
    entry: *const CSiftPartitionEntry,
    tail: *const CSiftPartTailView,
    version: u64,
    part: *const CSiftPart,
    xc: *mut c_void,
    observer: *const c_void,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct CDeltaOps {
    open: unsafe extern "C" fn(*mut CDeltaReader, *const c_void),
    _next: *const c_void,
    changes: unsafe extern "C" fn(*const c_void, u32) -> *const CSiftColDeltaGranMap,
    _close: *const c_void,
    writer: *const CDeltaWriterOps,
}
use crate::f2::storage::abi::sift_granule_open_part as abi_granule_open_part;
use crate::f2::storage::root::stor::gbuf::{sift_f2_pin_hold, sift_f2_pin_unhold};
#[inline]
unsafe fn sift_col_delta_disk_reader(d: *mut CSiftColDeltaDiskReader) -> CSiftColDeltaPageReader {
    unsafe {
        let r = crate::host::sift_col_delta_disk_reader(d);
        ptr::read((&raw const r))
    }
}

#[inline]
unsafe fn sift_col_delta_load_chain_view(
    rel: *mut HostRel,
    e: &CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    reader: *const CSiftColDeltaPageReader,
    prune: *const CCdPrune,
    ver: u64,
    chain: *mut CSiftColDeltaChain,
    why_out: *mut *const c_char,
    recycled: *mut bool,
) -> bool {
    unsafe {
        crate::host::sift_col_delta_load_chain_view(sift_pg_table::leaf::cd_disk::SiftColDeltaLoadChainViewArgs {
            rel,
            e,
            tv_p: tv,
            r: reader,
            pr: prune.cast(),
            smv: ver,
            c: chain,
            wo: why_out,
            ro: recycled,
        })
    }
}
#[inline]
unsafe fn sift_granule_open_part(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    rec: *const c_char,
    len: u32,
    desc: *const sift_abi::PgTupleDesc,
) -> CSiftGranuleView {
    unsafe { abi_granule_open_part(rel, part, rec, len, desc.cast()) }
}
unsafe extern "C" {
    static sift_f2_delta_ops: CDeltaOps;
}
#[inline]
unsafe fn sift_lazy_granule_open_desc(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    gd: *const c_void,
    lg: *mut sift_abi::handles::SiftLazyGranule,
) {
    unsafe { crate::host::sift_lazy_granule_open_desc(rel.cast(), part.cast(), g, gd.cast(), lg.cast()) };
}
#[inline]
unsafe fn sift_lazy_granule_load(
    rel: *mut HostRel,
    lg: *mut sift_abi::handles::SiftLazyGranule,
    chunks: *const c_int,
    n: c_int,
) -> u64 {
    unsafe { crate::host::sift_lazy_granule_load(rel.cast(), lg.cast(), chunks, n) }
}
#[inline]
unsafe fn sift_granule_ints(v: *const CSiftGranuleView, col: c_int, vals: *mut i64, nulls: *mut bool) {
    unsafe { crate::host::sift_granule_ints(v, col, vals, nulls) };
}
use super::pg_op::{sift_cd_pg_stage_peek_route, sift_cd_pg_upd_tuple_info};
pub(crate) unsafe fn sift_cd_pg_part_spec_clone_try(
    src: *const CSiftPartSpec,
    cx: *mut sift_abi::HostMemCtx,
    dst: *mut CSiftPartSpec,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            *dst = crate::f2::storage::root::rel::rel::sift_part_spec_clone_options(src, cx);
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_vis_filter(
    c: *const CColHostVis,
    tidx: *const CTidIndexEntry,
    tids: *const u64,
    nrows: u16,
    sel_mask: *mut u64,
) -> u16 {
    unsafe {
        let hv = &*c.cast::<CColHostVis>();
        let t = &*tidx.cast::<CTidIndexEntry>();
        crate::f2::manifest::fm_entry::sift_vis_f2_granule_filter(
            hv.vis.cast(),
            hv.guard.cast(),
            t.tid_min,
            t.tid_max,
            tids,
            nrows,
            sel_mask,
        )
    }
}
pub(crate) unsafe fn sift_cd_pg_part_tail_read_captured_try(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    ver: u64,
    tv: *mut CSiftPartTailView,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            crate::f2::manifest::mf::rt_tail::sift_part_tail_read_captured(rel, e.cast(), ver, tv);
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_col_delta_point_try(
    rel: *mut HostRel,
    part_id: u64,
    tv: *const CSiftPartTailView,
    ver: u64,
    target: *mut CSiftColDeltaTarget,
    ops: *const CCdOps,
    collector: *mut CSiftColDeltaCollector,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            crate::host::sift_col_delta_point(
                rel.cast(),
                part_id as u32,
                tv.cast(),
                ver,
                target,
                ops.cast(),
                collector.cast(),
            );
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_chain_load_try(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    prune: *const CCdPrune,
    ver: u64,
    with_struct_read: bool,
    part_gen: u64,
    chain: *mut CSiftColDeltaChain,
    loaded: *mut bool,
    recycled: *mut bool,
    why_out: *mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *loaded = false;
        *recycled = false;
        *why_out = ptr::null();
        *chain = sift_pg_base::zero::FromZeros::new_zeroed();
        if with_struct_read {
            let mut read: crate::f2::manifest::mf::io::CSiftStructRead = sift_pg_base::zero::FromZeros::new_zeroed();
            let rp = &raw mut read;
            sift_pg_base::pg::pg_try_call(move || {
                crate::f2::manifest::mf::rt_read::sift_struct_read_begin(rel, rp);
            })?;
            let mut moved = false;
            let moved_p = &raw mut moved;
            let res = sift_pg_base::pg::pg_try_call(move || {
                let mut disk = CSiftColDeltaDiskReader {
                    rel,
                    part_id: (*e).part_id as u32,
                    snap_manifest_ver: ver,
                    head_mask: ptr::null_mut(),
                };
                let reader = sift_col_delta_disk_reader(&mut disk);
                let mut local_tv: CSiftPartTailView = sift_pg_base::zero::FromZeros::new_zeroed();
                if !crate::f2::manifest::mf::rt_tail::sift_part_tail_read_chain(
                    rel,
                    e.cast(),
                    ver,
                    part_gen,
                    &raw mut local_tv,
                ) {
                    *moved_p = true;
                    return;
                }
                *loaded =
                    sift_col_delta_load_chain_view(rel, &*e, &local_tv, &reader, prune, ver, chain, why_out, recycled);
            });
            crate::f2::manifest::mf::rt_read::sift_struct_read_end(&mut read);
            res?;
            if moved {
                return sift_pg_base::host_result!(super::sift_cd_pg_serial_err_try(rel, false, (*e).part_id));
            }
            return Ok(());
        }
        sift_pg_base::pg::pg_try_call(move || {
            if tv.is_null() {
                *loaded = ((*e).flags & CD_PARTENTRY_HAS_COL_DELTA) != 0
                    && crate::host::sift_col_delta_load_chain(rel.cast(), e.cast(), ver, chain);
            } else {
                let mut disk = CSiftColDeltaDiskReader {
                    rel,
                    part_id: (*e).part_id as u32,
                    snap_manifest_ver: ver,
                    head_mask: ptr::null_mut(),
                };
                let reader = sift_col_delta_disk_reader(&mut disk);
                *loaded = sift_col_delta_load_chain_view(rel, &*e, tv, &reader, prune, ver, chain, why_out, recycled);
            }
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_point_row_read_try(
    rel: *mut HostRel,
    pin: *const CSiftF2PartPin,
    g: u32,
    leaf: c_int,
    vals: *mut i64,
    nulls: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            let mut lg: CSiftLazyGranule = sift_pg_base::zero::FromZeros::new_zeroed();
            let chunk = leaf + 1;
            let gd = (*pin).gdir.add(g as usize);
            sift_lazy_granule_open_desc(rel, (*pin).part, g, gd.cast(), (&raw mut lg).cast());
            let _ = sift_lazy_granule_load(rel, (&raw mut lg).cast(), &chunk, 1);
            let v = sift_granule_open_part(rel, (*pin).part, lg.rec, lg.gd.data_len, (&raw const lg.gd).cast());
            sift_granule_ints(&v, leaf, vals, nulls);
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_xid_cache_init(xc: *mut c_void, snap: *mut HostSnap) {
    unsafe { crate::host::sift_xid_cache_init(xc.cast(), snap) };
}
pub(crate) use crate::f2::storage::part::vis::sift_vis_inserted_cached as sift_cd_pg_vis_inserted;
pub(crate) unsafe fn sift_cd_pg_snapshot_map_try(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    part: *const CSiftPart,
    xc: *mut CXidCache,
) -> Result<*const c_void, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            let dp = CDeltaPart { rel, entry: e, tail: tv, version: ver, part, xc: xc.cast(), observer: ptr::null() };
            let mut reader = CDeltaReader {
                snapshot: (*xc.cast::<CXidCache>()).snap,
                source: ptr::null_mut(),
                position: 0,
                _pad: 0,
            };
            (sift_f2_delta_ops.open)(&mut reader, (&raw const dp).cast());
            reader.source as *const c_void
        })
    }
}
pub unsafe fn sift_cd_pg_delta_changes(map: *const c_void, g: u32) -> *const CSiftColDeltaGranMap {
    unsafe { (sift_f2_delta_ops.changes)(map, g) }
}
pub(crate) unsafe fn sift_cd_pg_stage_action_try(
    rel: *mut HostRel,
    st_arg: *mut CTxnStage,
    action: c_int,
    key_lo: *const u8,
    part_id: u64,
    manifest_gen: u64,
    rec: *const u8,
    anchor_tid: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if action == 0 {
            return sift_pg_base::host_result!(sift_cd_pg_stage_peek_route(rel, st_arg, key_lo));
        }
        sift_pg_base::pg::pg_try_call(move || {
            if action == 1 {
                crate::host::sift_col_delta_stage_event(rel.cast(), st_arg, part_id as c_int, 0, 0);
            } else {
                ((*sift_f2_delta_ops.writer).stage)(st_arg, part_id, key_lo, manifest_gen, rec, anchor_tid);
            }
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_locate_pub_if_try(
    index: *mut HostRel,
    store: *mut CSiftF2Store,
    tid: u64,
    range: *const CF2KeyRange,
    accept: RowAcceptFn,
    remap: LocateRemapFn,
    arg: *mut c_void,
    loc: *mut CSiftF2Loc,
    pins: *mut sift_abi::HostMemCtx,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            let args = crate::storage::root::scan::locate_ops::SiftF2LocatePublishedIfArgs {
                rel: index,
                store,
                tid,
                live_only: true,
                range: range.cast(),
                accept: (accept as *const u8).cast(),
                remap: (remap as *const u8).cast(),
                arg,
                loc,
            };
            if pins.is_null() {
                crate::f2::storage::root::scan::locate_ops::sift_f2_locate_published_if(args)
            } else {
                crate::f2::storage::root::scan::locate_ops::sift_f2_locate_published_if_in(pins, args)
            }
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_locate_ord_try(
    index: *mut HostRel,
    store: *mut CSiftF2Store,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    g: u32,
    row: u16,
    loc: *mut CSiftF2Loc,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            *ok_out =
                crate::f2::storage::root::scan::locate_ops::sift_f2_locate_ordinal(index, store, e, d, g, row, loc);
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_stage_upd_prep_try(
    env: *const c_void,
    oldt: *mut c_void,
    newt: *mut c_void,
    queued: bool,
    index_unchanged: bool,
    new_tid_out: *mut u64,
    xid_out: *mut u32,
    cmax_out: *mut u32,
    is_sub_out: *mut bool,
    skip_out: *mut bool,
    res_out: *mut CSiftF2DiffResult,
    store_out: *mut *mut CSiftF2Store,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *skip_out = false;
        let mut index = ptr::null_mut();
        let mut all_keys = false;
        sift_pg_base::host_result!(sift_cd_pg_upd_tuple_info(
            env,
            oldt.cast(),
            newt.cast(),
            &mut index,
            new_tid_out,
            &mut all_keys,
            xid_out,
            cmax_out,
            is_sub_out
        ))?;
        let ntid = *new_tid_out;
        sift_pg_base::pg::pg_try_call(move || {
            *store_out = crate::f2::storage::store::sift_f2_store_open(index.cast());
            if !queued {
                let mut staged = false;
                crate::f2::storage::l0::ops::stage::api::sift_stage_rows_among(index.cast(), &ntid, 1, &mut staged);
                if !staged {
                    *skip_out = true;
                    return;
                }
            }
            if index_unchanged && all_keys {
                *res_out = sift_pg_base::zero::FromZeros::new_zeroed();
                (*res_out).pred = 3;
            } else {
                crate::f2::manifest::col_delta_diff::sift_f2_diff_update(env, oldt.cast(), newt.cast(), res_out);
            }
            if (*res_out).pred == 3
                && !(*res_out).key_changed
                && !(*res_out).leaves.rejected
                && crate::host::sift_f2_scope_reads_any(
                    index.cast(),
                    (*res_out).leaves.leaf.as_ptr(),
                    (*res_out).leaves.nchanged,
                )
            {
                *skip_out = true;
            }
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_walk_reverse_try(
    rel: *mut HostRel,
    part_id: u32,
    ver: u64,
    anchor: *const CCdAnchor,
    cb: unsafe extern "C" fn(*mut c_void, *const c_char, c_int),
    arg: *mut c_void,
) -> Result<*const c_char, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            let mut disk = CSiftColDeltaDiskReader { rel, part_id, snap_manifest_ver: ver, head_mask: ptr::null_mut() };
            let reader = sift_col_delta_disk_reader(&mut disk);
            crate::host::sift_col_delta_walk_reverse(anchor.cast(), &reader, (cb as *mut u8).cast(), arg)
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_move_deleted_try(
    index: *mut HostRel,
    part_id: u32,
    part: *const CSiftPartDesc,
    g: u32,
    row: u16,
    xc: *mut c_void,
    del_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            let st = crate::f2::storage::store::sift_f2_store_open(index);
            let pin = sift_f2_pin_hold(
                crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_open(index, st, part.cast(), part_id).cast(),
            );
            let dg = crate::f2::storage::l0::gbuf::dv::sift_f2_pin_dv_granule(index, pin, g);
            *del_out = !dg.is_null() && crate::f2::storage::l0::delvec::api::sift_dv_row_deleted(dg, row, xc.cast());
            sift_f2_pin_unhold(pin);
        })
    }
}
/// Gives `on_tid` the heap address of every row on a slab page which the snapshot of `xc` sees.
///
/// # Safety
/// `spec` must be the spec of the parts of `index`.
pub(crate) unsafe fn visit_slab_tids(
    index: *mut HostRel,
    blk: u32,
    page: &[u8; SIFT_RS_BLCKSZ],
    spec: *const CSiftPartSpec,
    xc: &mut CXidCache,
    mut on_tid: impl FnMut(u64) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let xc = ptr::from_mut(xc).cast();
    let inserted = |xmin, cmin| unsafe { crate::f2::storage::part::vis::sift_vis_inserted_cached(xc, xmin, cmin) };
    if L0SlabPageHeader::of(page).is_heapref() {
        let (refs, mut seen) = (slab_refs(page)?, [false; SIFT_L0_HEAPREF_CAP]);
        // SAFETY: nothing in the closure has to be dropped.
        unsafe { pg_try_call(|| seen.iter_mut().zip(refs.clone()).for_each(|(seen, r)| *seen = inserted(r.xmin, 0))) }?;
        return refs.zip(seen).filter(|&(_, seen)| seen).try_for_each(|(r, _)| on_tid(r.tid()));
    }
    // SAFETY: the caller promises the spec.
    let layout = Rc::new(layout_of(unsafe { &*spec }));
    let mut granules = SlabGranules::new(&layout);
    for batch in SlabBatches::of(page)? {
        let batch = batch?;
        let (nrows, xmin, cmin) = (usize::from(u16_at(batch, 0)), u32_at(batch, 8), u32_at(batch, 12));
        // SAFETY: nothing in the closure has to be dropped.
        if !unsafe { pg_try_call(|| inserted(xmin, cmin)) }? {
            continue;
        }
        if nrows > SIFT_L0_MICRO_MIN {
            let msg = format!("Block {blk}: slab batch exceeds the micro-batch size.");
            let msg = std::ffi::CString::new(msg).unwrap_or_default();
            return Err(super::cd_corrupt(index, msg.as_ptr(), 0, false));
        }
        batch_tids(batch, &layout, &mut granules)?.into_iter().try_for_each(&mut on_tid)?;
    }
    Ok(())
}
pub(crate) unsafe fn sift_cd_pg_validate_locate_try(
    visit: *mut c_void,
    index: *mut HostRel,
    tid: u64,
    xc: *mut c_void,
    cb: LocateRemapFn,
    arg: *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            let store = crate::f2::storage::store::sift_f2_store_open(index);
            let mut loc: CSiftF2Loc = sift_pg_base::zero::FromZeros::new_zeroed();
            let found = crate::f2::storage::root::scan::locate_ops::sift_f2_locate_read_in(
                visit.cast(),
                index,
                store,
                tid,
                xc,
                (cb as *const u8).cast(),
                arg,
                &raw mut loc,
            );
            if found && !loc.gb.is_null() {
                crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref(loc.gb);
            }
            found
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_store_spec_try(
    rel: *mut HostRel,
) -> Result<*const CSiftPartSpec, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            let st = crate::f2::storage::store::sift_f2_store_open(rel);
            &raw const (*st).spec
        })
    }
}
