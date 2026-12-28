use super::{
    CCdAnchor, CCdOps, CCdPrune, CD_PARTENTRY_HAS_COL_DELTA, CF2KeyRange, CSiftF2Loc, CXidCache,
    LocateRemapFn, RowAcceptFn,
};
use crate::f2::consts::SIFT_L0_MICRO_MIN;
use crate::f2::manifest::col_delta::CSiftColDeltaChain;
use crate::f2::manifest::col_delta_diff::CSiftF2DiffResult;
use crate::f2::manifest::col_delta_overlay::{CSiftColDeltaCollector, CSiftColDeltaGranMap};
use crate::f2::manifest::col_delta_types::CSiftColDeltaTarget;
use crate::f2::storage::abi::consts::{SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC};
use crate::f2::storage::abi::structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartTailView,
    CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::sparse_part::CTidIndexEntry;
use crate::f2::storage::build::scan::types::CSiftLazyGranule;
use crate::f2::storage::compact::runner::pg_try::pg_try_into_err;
use crate::f2::storage::l0::ops::SIFT_PT_L0_SLAB;
use crate::f2::storage::store::types::CSiftGranuleView;
use crate::host::{CSiftColDeltaDiskReader, CSiftColDeltaPageReader};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use sift_abi::{HostRel, HostSnap, HostTransactionStage, SiftErrBuf, SiftStatus};
pub use sift_pg_table::leaf::CColHostVis;
#[repr(C)]
#[derive(Copy, Clone)]
struct CDeltaWriterOps {
    stage: unsafe extern "C" fn(*mut HostTransactionStage, u64, *const u8, u64, *const u8, u64),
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
#[repr(C)]
#[derive(Copy, Clone)]
struct CL0SlabPageData {
    magic: u32,
    flags: u16,
    nbatches: u16,
    crc32c: u32,
    next_blk: u32,
    page_rows: u16,
    chain_pages: u16,
    chain_rows: u32,
    min_xid: u64,
    max_xid: u64,
}
const _: () = assert!(size_of::<CL0SlabPageData>() == 40);
use crate::storage::l0::uniq::CL0HeapRef;
const _: () = assert!(size_of::<CL0HeapRef>() == 12);
#[repr(C)]
#[derive(Copy, Clone)]
struct CL0BatchHeaderPrefix {
    nrows: u16,
    flags: u16,
    bytes: u32,
    xmin: u32,
    cmin: u32,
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
struct PgLoadChainViewArgs<'a0> {
    rel: *mut HostRel,
    e: &'a0 CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    reader: *const CSiftColDeltaPageReader,
    prune: *const CCdPrune,
    ver: u64,
    chain: *mut CSiftColDeltaChain,
    why_out: *mut *const c_char,
    recycled: *mut bool,
}
#[inline]
unsafe fn sift_col_delta_load_chain_view(
    PgLoadChainViewArgs {
        rel,
        e,
        tv,
        reader,
        prune,
        ver,
        chain,
        why_out,
        recycled,
    }: PgLoadChainViewArgs<'_>,
) -> bool {
    unsafe {
        crate::host::sift_col_delta_load_chain_view(
            sift_pg_table::leaf::cd_disk::SiftColDeltaLoadChainViewArgs {
                rel,
                e,
                tv_p: tv,
                r: reader,
                pr: prune.cast(),
                smv: ver,
                c: chain,
                wo: why_out,
                ro: recycled,
            },
        )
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
    unsafe {
        crate::host::sift_lazy_granule_open_desc(rel.cast(), part.cast(), g, gd.cast(), lg.cast())
    };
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
unsafe fn sift_granule_ints(
    v: *const CSiftGranuleView,
    col: c_int,
    vals: *mut i64,
    nulls: *mut bool,
) {
    unsafe { crate::host::sift_granule_ints(v, col, vals, nulls) };
}
use super::pg_op::{sift_cd_pg_stage_peek_route, sift_cd_pg_upd_tuple_info};
pub(crate) unsafe fn sift_cd_pg_part_spec_clone_try(
    src: *const CSiftPartSpec,
    cx: *mut sift_abi::HostMemCtx,
    dst: *mut CSiftPartSpec,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            crate::f2::manifest::mf::rt_tail::sift_part_tail_read_captured(rel, e.cast(), ver, tv);
        })
    }
}
pub(crate) struct SiftCdPgColDeltaPointTryArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part_id: u64,
    pub(crate) tv: *const CSiftPartTailView,
    pub(crate) ver: u64,
    pub(crate) target: *mut CSiftColDeltaTarget,
    pub(crate) ops: *const CCdOps,
    pub(crate) collector: *mut CSiftColDeltaCollector,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cd_pg_col_delta_point_try(
    SiftCdPgColDeltaPointTryArgs {
        rel,
        part_id,
        tv,
        ver,
        target,
        ops,
        collector,
        err,
    }: SiftCdPgColDeltaPointTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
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
pub(crate) struct SiftCdPgChainLoadTryArgs<'a0> {
    pub(crate) part_gen: u64,
    pub(crate) chain: *mut CSiftColDeltaChain,
    pub(crate) loaded: *mut bool,
    pub(crate) recycled: *mut bool,
    pub(crate) why_out: *mut *const c_char,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
impl<'a0> SiftCdPgChainLoadTryArgs<'a0> {
    #[inline(always)]
    pub(crate) fn new(
        part_gen: u64,
        chain: *mut CSiftColDeltaChain,
        loaded: *mut bool,
        recycled: *mut bool,
        why_out: *mut *const c_char,
        err: &'a0 mut SiftErrBuf,
    ) -> Self {
        Self {
            part_gen,
            chain,
            loaded,
            recycled,
            why_out,
            err,
        }
    }
}
pub(crate) unsafe fn sift_cd_pg_chain_load_try(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    prune: *const CCdPrune,
    ver: u64,
    with_struct_read: bool,
    SiftCdPgChainLoadTryArgs {
        part_gen,
        chain,
        loaded,
        recycled,
        why_out,
        err,
    }: SiftCdPgChainLoadTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        *loaded = false;
        *recycled = false;
        *why_out = ptr::null();
        ptr::write_bytes(chain, 0, 1);
        if with_struct_read {
            let mut read: crate::f2::manifest::mf::io::CSiftStructRead = zeroed();
            let rp = &raw mut read;
            let st_beg = pg_try_into_err(err, move || {
                crate::f2::manifest::mf::rt_read::sift_struct_read_begin(rel, rp);
            });
            sift_pg_base::try_status!(st_beg);
            let mut moved = false;
            let moved_p = &raw mut moved;
            let st = pg_try_into_err(err, move || {
                let mut disk = CSiftColDeltaDiskReader {
                    rel,
                    part_id: (*e).part_id as u32,
                    snap_manifest_ver: ver,
                    head_mask: ptr::null_mut(),
                };
                let reader = sift_col_delta_disk_reader(&mut disk);
                let mut local_tv: CSiftPartTailView = zeroed();
                if !crate::f2::manifest::mf::rt_tail::sift_part_tail_read_chain(
                    rel,
                    e.cast(),
                    ver,
                    part_gen,
                    (&raw mut local_tv),
                ) {
                    *moved_p = true;
                    return;
                }
                *loaded = sift_col_delta_load_chain_view(PgLoadChainViewArgs {
                    rel,
                    e: &*e,
                    tv: &local_tv,
                    reader: &reader,
                    prune,
                    ver,
                    chain,
                    why_out,
                    recycled,
                });
            });
            crate::f2::manifest::mf::rt_read::sift_struct_read_end(&mut read);
            sift_pg_base::try_status!(st);
            if moved {
                return super::sift_cd_pg_serial_err_try(rel, false, (*e).part_id, err);
            }
            return SiftStatus::Ok;
        }
        pg_try_into_err(err, move || {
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
                *loaded = sift_col_delta_load_chain_view(PgLoadChainViewArgs {
                    rel,
                    e: &*e,
                    tv,
                    reader: &reader,
                    prune,
                    ver,
                    chain,
                    why_out,
                    recycled,
                });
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            let mut lg: CSiftLazyGranule = zeroed();
            let chunk = leaf + 1;
            let gd = (*pin).gdir.add(g as usize);
            sift_lazy_granule_open_desc(rel, (*pin).part, g, gd.cast(), (&raw mut lg).cast());
            let _ = sift_lazy_granule_load(rel, (&raw mut lg).cast(), &chunk, 1);
            let v = sift_granule_open_part(
                rel,
                (*pin).part,
                lg.rec,
                lg.gd.data_len,
                (&raw const lg.gd).cast(),
            );
            sift_granule_ints(&v, leaf, vals, nulls);
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_xid_cache_init(xc: *mut c_void, snap: *mut HostSnap) {
    unsafe { crate::host::sift_xid_cache_init(xc.cast(), snap) };
}
pub(crate) use crate::f2::storage::part::vis::sift_vis_inserted_cached as sift_cd_pg_vis_inserted;
pub(crate) struct SiftCdPgSnapshotMapTryArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) e: *const CSiftPartitionEntry,
    pub(crate) tv: *const CSiftPartTailView,
    pub(crate) ver: u64,
    pub(crate) part: *const CSiftPart,
    pub(crate) xc: *mut CXidCache,
    pub(crate) out: *mut *const c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cd_pg_snapshot_map_try(
    SiftCdPgSnapshotMapTryArgs {
        rel,
        e,
        tv,
        ver,
        part,
        xc,
        out,
        err,
    }: SiftCdPgSnapshotMapTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            let dp = CDeltaPart {
                rel,
                entry: e,
                tail: tv,
                version: ver,
                part,
                xc: xc.cast(),
                observer: ptr::null(),
            };
            let mut reader = CDeltaReader {
                snapshot: (*xc.cast::<CXidCache>()).snap,
                source: ptr::null_mut(),
                position: 0,
                _pad: 0,
            };
            (sift_f2_delta_ops.open)(&mut reader, (&raw const dp).cast());
            *out = reader.source;
        })
    }
}
pub unsafe fn sift_cd_pg_delta_changes(map: *const c_void, g: u32) -> *const CSiftColDeltaGranMap {
    unsafe { (sift_f2_delta_ops.changes)(map, g) }
}
pub(crate) struct SiftCdPgStageActionTryArgs<'a0> {
    pub(crate) rec: *const u8,
    pub(crate) anchor_tid: u64,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cd_pg_stage_action_try(
    rel: *mut HostRel,
    st_arg: *mut HostTransactionStage,
    action: c_int,
    key_lo: *const u8,
    part_id: u64,
    manifest_gen: u64,
    SiftCdPgStageActionTryArgs {
        rec,
        anchor_tid,
        err,
    }: SiftCdPgStageActionTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        if action == 0 {
            return sift_cd_pg_stage_peek_route(rel, st_arg, key_lo, err);
        }
        pg_try_into_err(err, move || {
            if action == 1 {
                crate::host::sift_col_delta_stage_event(rel.cast(), st_arg, part_id as c_int, 0, 0);
            } else {
                ((*sift_f2_delta_ops.writer).stage)(
                    st_arg,
                    part_id,
                    key_lo,
                    manifest_gen,
                    rec,
                    anchor_tid,
                );
            }
        })
    }
}
pub(crate) struct SiftCdPgLocatePubIfTryArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) store: *mut CSiftF2Store,
    pub(crate) tid: u64,
    pub(crate) range: *const CF2KeyRange,
    pub(crate) accept: RowAcceptFn,
    pub(crate) remap: LocateRemapFn,
    pub(crate) arg: *mut c_void,
    pub(crate) loc: *mut CSiftF2Loc,
    pub(crate) pins: *mut sift_abi::HostMemCtx,
    pub(crate) ok_out: *mut bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cd_pg_locate_pub_if_try(
    SiftCdPgLocatePubIfTryArgs {
        index,
        store,
        tid,
        range,
        accept,
        remap,
        arg,
        loc,
        pins,
        ok_out,
        err,
    }: SiftCdPgLocatePubIfTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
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
            *ok_out = if pins.is_null() {
                crate::f2::storage::root::scan::locate_ops::sift_f2_locate_published_if(args)
            } else {
                crate::f2::storage::root::scan::locate_ops::sift_f2_locate_published_if_in(
                    pins, args,
                )
            };
        })
    }
}
pub(crate) struct SiftCdPgLocateOrdTryArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) store: *mut CSiftF2Store,
    pub(crate) e: *const CSiftPartitionEntry,
    pub(crate) d: *const CSiftPartDesc,
    pub(crate) g: u32,
    pub(crate) row: u16,
    pub(crate) loc: *mut CSiftF2Loc,
    pub(crate) ok_out: *mut bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cd_pg_locate_ord_try(
    SiftCdPgLocateOrdTryArgs {
        index,
        store,
        e,
        d,
        g,
        row,
        loc,
        ok_out,
        err,
    }: SiftCdPgLocateOrdTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            *ok_out = crate::f2::storage::root::scan::locate_ops::sift_f2_locate_ordinal(
                index, store, e, d, g, row, loc,
            );
        })
    }
}
pub(crate) struct SiftCdPgStageUpdPrepTryArgs<'a0> {
    pub(crate) env: *const c_void,
    pub(crate) oldt: *mut c_void,
    pub(crate) newt: *mut c_void,
    pub(crate) queued: bool,
    pub(crate) index_unchanged: bool,
    pub(crate) new_tid_out: *mut u64,
    pub(crate) xid_out: *mut u32,
    pub(crate) cmax_out: *mut u32,
    pub(crate) is_sub_out: *mut bool,
    pub(crate) skip_out: *mut bool,
    pub(crate) res_out: *mut CSiftF2DiffResult,
    pub(crate) store_out: *mut *mut CSiftF2Store,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cd_pg_stage_upd_prep_try(
    SiftCdPgStageUpdPrepTryArgs {
        env,
        oldt,
        newt,
        queued,
        index_unchanged,
        new_tid_out,
        xid_out,
        cmax_out,
        is_sub_out,
        skip_out,
        res_out,
        store_out,
        err,
    }: SiftCdPgStageUpdPrepTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        *skip_out = false;
        let mut index = ptr::null_mut();
        let mut all_keys = false;
        let st = sift_cd_pg_upd_tuple_info(
            env,
            oldt.cast(),
            newt.cast(),
            &mut index,
            new_tid_out,
            &mut all_keys,
            xid_out,
            cmax_out,
            is_sub_out,
            err,
        );
        sift_pg_base::try_status!(st);
        let ntid = *new_tid_out;
        pg_try_into_err(err, move || {
            *store_out = crate::f2::storage::store::sift_f2_store_open(index.cast());
            if !queued {
                let mut staged = false;
                crate::f2::storage::l0::ops::stage::api::sift_stage_rows_among(
                    index.cast(),
                    &ntid,
                    1,
                    &mut staged,
                );
                if !staged {
                    *skip_out = true;
                    return;
                }
            }
            if index_unchanged && all_keys {
                *res_out = zeroed();
                (*res_out).pred = 3; // SIFT_PRED_BOTH
            } else {
                crate::f2::manifest::col_delta_diff::sift_f2_diff_update(
                    env,
                    oldt.cast(),
                    newt.cast(),
                    res_out,
                );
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
pub(crate) struct SiftCdPgWalkReverseTryArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part_id: u32,
    pub(crate) ver: u64,
    pub(crate) anchor: *const CCdAnchor,
    pub(crate) cb: unsafe extern "C" fn(*mut c_void, *const c_char, c_int),
    pub(crate) arg: *mut c_void,
    pub(crate) why_out: *mut *const c_char,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cd_pg_walk_reverse_try(
    SiftCdPgWalkReverseTryArgs {
        rel,
        part_id,
        ver,
        anchor,
        cb,
        arg,
        why_out,
        err,
    }: SiftCdPgWalkReverseTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            let mut disk = CSiftColDeltaDiskReader {
                rel,
                part_id,
                snap_manifest_ver: ver,
                head_mask: ptr::null_mut(),
            };
            let reader = sift_col_delta_disk_reader(&mut disk);
            *why_out = crate::host::sift_col_delta_walk_reverse(
                anchor.cast(),
                &reader,
                (cb as *mut u8).cast(),
                arg,
            );
        })
    }
}
pub(crate) struct SiftCdPgMoveDeletedTryArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) part_id: u32,
    pub(crate) part: *const CSiftPartDesc,
    pub(crate) g: u32,
    pub(crate) row: u16,
    pub(crate) xc: *mut c_void,
    pub(crate) del_out: *mut bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cd_pg_move_deleted_try(
    SiftCdPgMoveDeletedTryArgs {
        index,
        part_id,
        part,
        g,
        row,
        xc,
        del_out,
        err,
    }: SiftCdPgMoveDeletedTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            let st = crate::f2::storage::store::sift_f2_store_open(index);
            let pin = sift_f2_pin_hold(
                crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_open(
                    index,
                    st,
                    part.cast(),
                    part_id,
                )
                .cast(),
            );
            let dg = crate::f2::storage::l0::gbuf::dv::sift_f2_pin_dv_granule(index, pin, g);
            *del_out = !dg.is_null()
                && crate::f2::storage::l0::delvec::api::sift_dv_row_deleted(dg, row, xc.cast());
            sift_f2_pin_unhold(pin);
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_slab_page_check(pg: *const c_char, is_data: &mut bool) -> bool {
    unsafe {
        let data = crate::f2::storage::part::base::format_abi::sift_r3_pf_page_opaque_type(pg)
            == SIFT_PT_L0_SLAB
            && !crate::f2::storage::l0::ops::shard_dir::sift_l0_page_is_dir(pg);
        *is_data = data;
        if !data {
            return true;
        }
        let sl = &*crate::f2::storage::part::base::format_abi::sift_r3_pf_page_data(pg.cast_mut())
            .cast::<CL0SlabPageData>();
        sl.magic == SIFT_L0_SLAB_MAGIC
            && crate::f2::storage::l0::delvec_wire::sift_l0_slab_sum_ok(pg.cast(), false)
    }
}
pub(crate) struct SiftCdPgSlabVisitTryArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) blk: u32,
    pub(crate) pg: *const c_char,
    pub(crate) spec: *const CSiftPartSpec,
    pub(crate) xc: *mut c_void,
    pub(crate) on_tid: unsafe fn(*mut c_void, u64),
    pub(crate) arg: *mut c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cd_pg_slab_visit_try(
    SiftCdPgSlabVisitTryArgs {
        index,
        blk,
        pg,
        spec,
        xc,
        on_tid,
        arg,
        err,
    }: SiftCdPgSlabVisitTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut bad_batch = false;
        let bad_p = &raw mut bad_batch;
        let st = pg_try_into_err(err, move || {
            let data =
                crate::f2::storage::part::base::format_abi::sift_r3_pf_page_data(pg.cast_mut());
            let sl = &*data.cast::<CL0SlabPageData>();
            if (sl.flags & SIFT_L0_SLAB_HEAPREF) != 0 {
                let refs = data.add(size_of::<CL0SlabPageData>()).cast::<CL0HeapRef>();
                for hr in sift_pg_base::guard::opt_slice(refs, usize::from(sl.page_rows)) {
                    if crate::f2::storage::part::vis::sift_vis_inserted_cached(
                        xc.cast(),
                        hr.xmin,
                        0,
                    ) {
                        let bno = u64::from(hr.ctid.block());
                        on_tid(arg, (bno << 16) | u64::from(hr.ctid.ip_posid));
                    }
                }
            } else {
                let used = crate::f2::storage::part::base::format_abi::sift_r3_pf_page_get_used(pg);
                let mut off = size_of::<CL0SlabPageData>() as u32;
                for i in 0..c_int::from(sl.nbatches) {
                    let bp = crate::f2::storage::l0::ops::slab::sift_l0_page_batch_at(
                        index, blk, i, data, used, off,
                    );
                    let b = &*bp.cast::<CL0BatchHeaderPrefix>();
                    off = off.wrapping_add(b.bytes);
                    if crate::f2::storage::part::vis::sift_vis_inserted_cached(
                        xc.cast(),
                        b.xmin,
                        b.cmin,
                    ) {
                        let nrows = usize::from(b.nrows);
                        if nrows > SIFT_L0_MICRO_MIN {
                            *bad_p = true;
                            return;
                        }
                        let mut tids = [0u64; SIFT_L0_MICRO_MIN];
                        crate::f2::storage::l0::batch_codec::sift_l0_batch_tids(
                            index.cast(),
                            bp.cast(),
                            spec.cast(),
                            tids.as_mut_ptr(),
                        );
                        for &t in tids.iter().take(nrows) {
                            on_tid(arg, t);
                        }
                    }
                }
            }
        });
        sift_pg_base::try_status!(st);
        if bad_batch {
            let msg = std::ffi::CString::new(format!(
                "Block {blk}: slab batch exceeds the micro-batch size."
            ))
            .unwrap_or_default();
            return super::sift_cd_pg_corrupt_try(index, msg.as_ptr(), 0, false, err);
        }
        SiftStatus::Ok
    }
}
pub(crate) struct SiftCdPgValidateLocateTryArgs<'a0> {
    pub(crate) visit: *mut c_void,
    pub(crate) index: *mut HostRel,
    pub(crate) tid: u64,
    pub(crate) xc: *mut c_void,
    pub(crate) cb: LocateRemapFn,
    pub(crate) arg: *mut c_void,
    pub(crate) found_out: *mut bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_cd_pg_validate_locate_try(
    SiftCdPgValidateLocateTryArgs {
        visit,
        index,
        tid,
        xc,
        cb,
        arg,
        found_out,
        err,
    }: SiftCdPgValidateLocateTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            let store = crate::f2::storage::store::sift_f2_store_open(index);
            let mut loc: CSiftF2Loc = zeroed();
            let found = crate::f2::storage::root::scan::locate_ops::sift_f2_locate_read_in(
                crate::f2::storage::root::scan::locate_ops::SiftF2LocateReadInArgs {
                    pins: visit.cast(),
                    rel: index,
                    store,
                    tid,
                    live: xc,
                    remap: (cb as *const u8).cast(),
                    arg,
                    loc: (&raw mut loc),
                },
            );
            *found_out = found;
            if found && !loc.gb.is_null() {
                crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref(loc.gb);
            }
        })
    }
}
pub(crate) unsafe fn sift_cd_pg_store_spec_try(
    rel: *mut HostRel,
    spec_out: *mut *const CSiftPartSpec,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            let st = crate::f2::storage::store::sift_f2_store_open(rel);
            *spec_out = &raw const (*st).spec;
        })
    }
}
