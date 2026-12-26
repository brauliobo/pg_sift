//! Rust implementations of `sift_cd_pg_*` leaves replacing ~650 LOC of
//! `src/host_pg/f2_coldelta_pg.c` using `pg_try_into_err` and direct crate calls.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2_fsm_manifest_ffi::col_delta_types::CSiftColDeltaTarget;
use crate::f2_store::store::types::CSiftGranuleView;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartTailView,
    CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::pg_try_into_err;
use crate::r3_f2_fm_ffi::col_delta_core::CSiftColDeltaChain;
use crate::r3_f2_fm_ffi::col_delta_diff::CSiftF2DiffResult;
use crate::r3_f2_fm_ffi::col_delta_overlay::{CSiftColDeltaCollector, CSiftColDeltaGranMap};
use crate::r3_f2_gp_ffi::l0_ffi::SIFT_PT_L0_SLAB;
use crate::r3_f2_gp_ffi::scan_ffi::types::CSiftLazyGranule;
use crate::r3_tbl2_ffi::cd_api_io::CSiftColDeltaDiskReader;
use crate::r3_tbl2_ffi::cd_dir_cov::CSiftColDeltaPageReader;

use super::{
    CCdAnchor, CCdOps, CCdPrune, CD_PARTENTRY_HAS_COL_DELTA, CF2KeyRange, CSiftF2Loc, CXidCache,
    LocateRemapFn, RowAcceptFn,
};

use crate::f2::storage::abi::consts::SIFT_L0_SLAB_HEAPREF;
use crate::f2::storage::abi::consts::SIFT_L0_SLAB_MAGIC;
const SIFT_L0_MICRO_MIN: usize = 256;

#[repr(C)]
#[derive(Copy, Clone)]
struct CColHostVis {
    vis: *mut c_void,
    guard: *mut c_void,
}

use crate::f2::storage::build::scan::sparse_part::CTidIndexEntry;

#[repr(C)]
#[derive(Copy, Clone)]
struct CDeltaWriterOps {
    stage: unsafe extern "C" fn(*mut c_void, u64, *const u8, u64, *const u8, u64),
    _rest: [*const c_void; 3],
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CDeltaReader {
    snapshot: *mut c_void,
    source: *mut c_void,
    position: u32,
    _pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CDeltaPart {
    rel: *mut c_void,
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

#[repr(C)]
#[derive(Copy, Clone)]
struct CL0HeapRef {
    bi_hi: u16,
    bi_lo: u16,
    ip_posid: u16,
    flags: u16,
    xmin: u32,
}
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

use crate::f2_store::abi::sift_granule_open_part as abi_granule_open_part;
use crate::f2d_storage_ffi::stor_pg::gbuf_pg::{sift_f2_pin_hold, sift_f2_pin_unhold};

#[inline]
unsafe fn sift_col_delta_disk_reader(d: *mut CSiftColDeltaDiskReader) -> CSiftColDeltaPageReader {
    let r = unsafe { crate::r3_tbl2_ffi::pg_leaf::cd_exec::sift_col_delta_disk_reader(d.cast()) };
    // SAFETY: layout-identical `#[repr(C)]` mirrors of `SiftColDeltaPageReader`.
    unsafe { ptr::read((&raw const r).cast()) }
}

#[allow(clippy::too_many_arguments)]
#[inline]
unsafe fn sift_col_delta_load_chain_view(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    reader: *const CSiftColDeltaPageReader,
    prune: *const CCdPrune,
    ver: u64,
    chain: *mut CSiftColDeltaChain,
    why_out: *mut *const c_char,
    recycled: *mut bool,
) -> bool {
    unsafe {
        crate::r3_tbl2_ffi::pg_leaf::cd_disk::sift_col_delta_load_chain_view(
            rel,
            e.cast(),
            tv.cast(),
            reader.cast(),
            prune.cast(),
            ver,
            chain.cast(),
            why_out,
            recycled,
        )
    }
}

#[inline]
unsafe fn sift_granule_open_part(
    rel: *mut c_void,
    part: *const c_void,
    rec: *const c_char,
    len: u32,
    desc: *const c_void,
) -> CSiftGranuleView {
    unsafe { abi_granule_open_part(rel, part, rec, len, desc.cast()) }
}

unsafe extern "C" {
    static sift_f2_delta_ops: CDeltaOps;

}

#[inline]
unsafe fn sift_lazy_granule_open_desc(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
    gd: *const c_void,
    lg: *mut c_void,
) {
    unsafe {
        crate::r3_col_ffi::gran_tramps::sift_lazy_granule_open_desc(rel, part, g, gd.cast(), lg)
    };
}

#[inline]
unsafe fn sift_lazy_granule_load(
    rel: *mut c_void,
    lg: *mut c_void,
    chunks: *const c_int,
    n: c_int,
) -> u64 {
    unsafe { crate::r3_col_ffi::gran_tramps::sift_lazy_granule_load(rel, lg, chunks, n) }
}

#[inline]
unsafe fn sift_granule_ints(
    v: *const CSiftGranuleView,
    col: c_int,
    vals: *mut i64,
    nulls: *mut bool,
) {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_granule_ints(v.cast(), col, vals, nulls) };
}

use super::pg_op::{sift_cd_pg_stage_peek_route, sift_cd_pg_upd_tuple_info};

pub(crate) unsafe fn sift_cd_pg_part_spec_clone_try(
    src: *const CSiftPartSpec,
    cx: *mut c_void,
    dst: *mut CSiftPartSpec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            *dst =
                crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_part_spec_clone_options(src, cx);
        })
    }
}

pub(crate) unsafe fn sift_cd_pg_vis_filter(
    c: *const c_void,
    tidx: *const c_void,
    tids: *const u64,
    nrows: u16,
    sel_mask: *mut u64,
) -> u16 {
    // SAFETY: caller ensures `c` and `tidx` are valid.
    unsafe {
        let hv = &*c.cast::<CColHostVis>();
        let t = &*tidx.cast::<CTidIndexEntry>();
        crate::r3_f2_fm_ffi::fm_entry_ffi::sift_vis_f2_granule_filter(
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
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    ver: u64,
    tv: *mut CSiftPartTailView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_part_tail_read_captured(
                rel,
                e.cast(),
                ver,
                tv.cast(),
            );
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_col_delta_point_try(
    rel: *mut c_void,
    part_id: u64,
    tv: *const CSiftPartTailView,
    ver: u64,
    target: *mut CSiftColDeltaTarget,
    ops: *const CCdOps,
    collector: *mut CSiftColDeltaCollector,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            crate::r3_tbl2_ffi::cd_api_io::sift_col_delta_point(
                rel,
                part_id as u32,
                tv.cast(),
                ver,
                target.cast(),
                ops.cast(),
                collector.cast(),
            );
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_chain_load_try(
    rel: *mut c_void,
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *loaded = false;
        *recycled = false;
        *why_out = ptr::null();
        ptr::write_bytes(chain, 0, 1);
    }
    if with_struct_read {
        let mut read: crate::f2_fsm_manifest_ffi::mf_io::CSiftStructRead = unsafe { zeroed() };
        let rp = &raw mut read;
        let st_beg = unsafe {
            pg_try_into_err(err, move || {
                crate::f2_fsm_manifest_ffi::mf_rt_read::sift_struct_read_begin(rel, rp);
            })
        };
        if st_beg != SiftStatus::Ok {
            return st_beg;
        }
        let mut moved = false;
        let moved_p = &raw mut moved;
        let st = unsafe {
            pg_try_into_err(err, move || {
                let mut disk = CSiftColDeltaDiskReader {
                    rel,
                    part_id: (*e).part_id as u32,
                    snap_manifest_ver: ver,
                    head_mask: ptr::null_mut(),
                };
                let reader = sift_col_delta_disk_reader(&mut disk);
                let mut local_tv: CSiftPartTailView = zeroed();
                if !crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_part_tail_read_chain(
                    rel,
                    e.cast(),
                    ver,
                    part_gen,
                    (&raw mut local_tv).cast(),
                ) {
                    *moved_p = true;
                    return;
                }
                *loaded = sift_col_delta_load_chain_view(
                    rel, e, &local_tv, &reader, prune, ver, chain, why_out, recycled,
                );
            })
        };
        unsafe {
            crate::f2_fsm_manifest_ffi::mf_rt_read::sift_struct_read_end(&mut read);
        }
        if st != SiftStatus::Ok {
            return st;
        }
        if moved {
            return unsafe { super::sift_cd_pg_serial_err_try(rel, false, (*e).part_id, err) };
        }
        return SiftStatus::Ok;
    }
    unsafe {
        pg_try_into_err(err, move || {
            if tv.is_null() {
                *loaded = ((*e).flags & CD_PARTENTRY_HAS_COL_DELTA) != 0
                    && crate::r3_tbl2_ffi::cd_api_io::sift_col_delta_load_chain(
                        rel,
                        e.cast(),
                        ver,
                        chain.cast(),
                    );
            } else {
                let mut disk = CSiftColDeltaDiskReader {
                    rel,
                    part_id: (*e).part_id as u32,
                    snap_manifest_ver: ver,
                    head_mask: ptr::null_mut(),
                };
                let reader = sift_col_delta_disk_reader(&mut disk);
                *loaded = sift_col_delta_load_chain_view(
                    rel, e, tv, &reader, prune, ver, chain, why_out, recycled,
                );
            }
        })
    }
}

pub(crate) unsafe fn sift_cd_pg_point_row_read_try(
    rel: *mut c_void,
    pin: *const CSiftF2PartPin,
    g: u32,
    leaf: c_int,
    vals: *mut i64,
    nulls: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            let mut lg: CSiftLazyGranule = zeroed();
            let chunk = leaf + 1;
            let gd = (*pin).gdir.add(g as usize);
            sift_lazy_granule_open_desc(
                rel,
                (*pin).part.cast(),
                g,
                gd.cast(),
                (&raw mut lg).cast(),
            );
            let _ = sift_lazy_granule_load(rel, (&raw mut lg).cast(), &chunk, 1);
            let v = sift_granule_open_part(
                rel,
                (*pin).part.cast(),
                lg.rec.cast(),
                lg.gd.data_len,
                (&raw const lg.gd).cast(),
            );
            sift_granule_ints(&v, leaf, vals, nulls);
        })
    }
}

pub(crate) unsafe fn sift_cd_pg_xid_cache_init(xc: *mut c_void, snap: *mut c_void) {
    unsafe { crate::r3_core_ffi::xid_cache::sift_xid_cache_init(xc.cast(), snap) };
}

pub(crate) unsafe fn sift_cd_pg_vis_inserted(xc: *mut c_void, xmin: u32, cid: u32) -> bool {
    unsafe { crate::f2d_storage_ffi::part_vis_ffi::sift_vis_inserted_cached(xc, xmin, cid) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_snapshot_map_try(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    part: *const CSiftPart,
    xc: *mut c_void,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            let dp = CDeltaPart {
                rel,
                entry: e,
                tail: tv,
                version: ver,
                part,
                xc,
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

pub(crate) unsafe fn sift_cd_pg_delta_changes(
    map: *const c_void,
    g: u32,
) -> *const CSiftColDeltaGranMap {
    unsafe { (sift_f2_delta_ops.changes)(map, g) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_stage_action_try(
    rel: *mut c_void,
    st_arg: *mut c_void,
    action: c_int,
    key_lo: *const u8,
    part_id: u64,
    manifest_gen: u64,
    rec: *const u8,
    anchor_tid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if action == 0 {
        return unsafe { sift_cd_pg_stage_peek_route(rel, st_arg, key_lo, err) };
    }
    unsafe {
        pg_try_into_err(err, move || {
            if action == 1 {
                crate::r3_tbl2_ffi::cd_api_io::sift_col_delta_stage_event(
                    rel,
                    st_arg,
                    part_id as c_int,
                    0,
                    0,
                );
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_locate_pub_if_try(
    index: *mut c_void,
    store: *mut CSiftF2Store,
    tid: u64,
    range: *const CF2KeyRange,
    accept: RowAcceptFn,
    remap: LocateRemapFn,
    arg: *mut c_void,
    loc: *mut CSiftF2Loc,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            *ok_out =
                crate::f2d_storage_ffi::f2_root_scan_ffi::locate_ops::sift_f2_locate_published_if(
                    index,
                    store.cast(),
                    tid,
                    true,
                    range.cast(),
                    accept as *const c_void,
                    remap as *const c_void,
                    arg,
                    loc.cast(),
                );
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_locate_ord_try(
    index: *mut c_void,
    store: *mut CSiftF2Store,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    g: u32,
    row: u16,
    loc: *mut CSiftF2Loc,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            *ok_out = crate::f2d_storage_ffi::f2_root_scan_ffi::locate_ops::sift_f2_locate_ordinal(
                index,
                store.cast(),
                e,
                d,
                g,
                row,
                loc.cast(),
            );
        })
    }
}

#[allow(clippy::too_many_arguments)]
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *skip_out = false };
    let mut index = ptr::null_mut();
    let mut all_keys = false;
    let st = unsafe {
        sift_cd_pg_upd_tuple_info(
            env,
            oldt,
            newt,
            &mut index,
            new_tid_out,
            &mut all_keys,
            xid_out,
            cmax_out,
            is_sub_out,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let ntid = unsafe { *new_tid_out };
    unsafe {
        pg_try_into_err(err, move || {
            *store_out = crate::f2_store::store::sift_f2_store_open(index);
            if !queued {
                let mut staged = false;
                crate::r3_f2_gp_ffi::l0_ffi::stage_api::sift_stage_rows_among(
                    index,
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
                crate::r3_f2_fm_ffi::col_delta_diff::sift_f2_diff_update(env, oldt, newt, res_out);
            }
            if (*res_out).pred == 3
                && !(*res_out).key_changed
                && !(*res_out).leaves.rejected
                && crate::f2b_scope_ffi::scope_open_rt::sift_f2_scope_reads_any(
                    index,
                    (*res_out).leaves.leaf.as_ptr(),
                    (*res_out).leaves.nchanged,
                )
            {
                *skip_out = true;
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_walk_reverse_try(
    rel: *mut c_void,
    part_id: u32,
    ver: u64,
    anchor: *const CCdAnchor,
    cb: unsafe extern "C" fn(*mut c_void, *const c_char, c_int),
    arg: *mut c_void,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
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
            *why_out = crate::r3_tbl2_ffi::cd_api_ext::sift_col_delta_walk_reverse(
                anchor.cast(),
                &reader,
                cb as *mut c_void,
                arg,
            );
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_move_deleted_try(
    index: *mut c_void,
    part_id: u32,
    part: *const CSiftPartDesc,
    g: u32,
    row: u16,
    xc: *mut c_void,
    del_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            let st = crate::f2_store::store::sift_f2_store_open(index);
            let pin = sift_f2_pin_hold(crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_open(
                index,
                st.cast(),
                part.cast(),
                part_id,
            ));
            let dg = crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_f2_pin_dv_granule(index, pin, g);
            *del_out = !dg.is_null()
                && crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_row_deleted(dg, row, xc.cast());
            sift_f2_pin_unhold(pin);
        })
    }
}

pub(crate) unsafe fn sift_cd_pg_slab_page_check(pg: *const c_char, is_data: *mut bool) -> bool {
    unsafe {
        let data = crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_opaque_type(pg)
            == SIFT_PT_L0_SLAB
            && !crate::r3_f2_gp_ffi::l0_ffi::shard_dir::sift_l0_page_is_dir(pg);
        *is_data = data;
        if !data {
            return true;
        }
        let sl =
            &*crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_data(pg.cast_mut())
                .cast::<CL0SlabPageData>();
        sl.magic == SIFT_L0_SLAB_MAGIC
            && crate::f2_store::l0::delvec_wire::sift_l0_slab_sum_ok(pg.cast(), false)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_slab_visit_try(
    index: *mut c_void,
    blk: u32,
    pg: *const c_char,
    spec: *const CSiftPartSpec,
    xc: *mut c_void,
    on_tid: unsafe extern "C" fn(*mut c_void, u64),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut bad_batch = false;
    let bad_p = &raw mut bad_batch;
    let st = unsafe {
        pg_try_into_err(err, move || {
            let data =
                crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_data(pg.cast_mut());
            let sl = &*data.cast::<CL0SlabPageData>();
            if (sl.flags & SIFT_L0_SLAB_HEAPREF) != 0 {
                let refs = data.add(size_of::<CL0SlabPageData>()).cast::<CL0HeapRef>();
                for r in 0..usize::from(sl.page_rows) {
                    let hr = &*refs.add(r);
                    if crate::f2d_storage_ffi::part_vis_ffi::sift_vis_inserted_cached(
                        xc, hr.xmin, 0,
                    ) {
                        let bno = (u64::from(hr.bi_hi) << 16) | u64::from(hr.bi_lo);
                        on_tid(arg, (bno << 16) | u64::from(hr.ip_posid));
                    }
                }
            } else {
                let used =
                    crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_get_used(pg);
                let mut off = size_of::<CL0SlabPageData>() as u32;
                for i in 0..c_int::from(sl.nbatches) {
                    let bp = crate::r3_f2_gp_ffi::l0_ffi::slab::sift_l0_page_batch_at(
                        index, blk, i, data, used, off,
                    );
                    let b = &*bp.cast::<CL0BatchHeaderPrefix>();
                    off = off.wrapping_add(b.bytes);
                    if crate::f2d_storage_ffi::part_vis_ffi::sift_vis_inserted_cached(
                        xc, b.xmin, b.cmin,
                    ) {
                        let nrows = usize::from(b.nrows);
                        if nrows > SIFT_L0_MICRO_MIN {
                            *bad_p = true;
                            return;
                        }
                        let mut tids = [0u64; SIFT_L0_MICRO_MIN];
                        crate::f2d_storage_ffi::l0_batch_codec_ffi::sift_l0_batch_tids(
                            index,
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
        })
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if bad_batch {
        let msg = std::ffi::CString::new(format!(
            "Block {blk}: slab batch exceeds the micro-batch size."
        ))
        .unwrap_or_default();
        return unsafe { super::sift_cd_pg_corrupt_try(index, msg.as_ptr(), 0, false, err) };
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_validate_locate_try(
    visit: *mut c_void,
    index: *mut c_void,
    tid: u64,
    xc: *mut c_void,
    cb: LocateRemapFn,
    arg: *mut c_void,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            let store = crate::f2_store::store::sift_f2_store_open(index);
            let mut loc: CSiftF2Loc = zeroed();
            let found =
                crate::f2d_storage_ffi::f2_root_scan_ffi::locate_ops::sift_f2_locate_read_in(
                    visit,
                    index,
                    store.cast(),
                    tid,
                    xc,
                    cb as *const c_void,
                    arg,
                    (&raw mut loc).cast(),
                );
            *found_out = found;
            if found && !loc.gb.is_null() {
                crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_unref(loc.gb);
            }
        })
    }
}

pub(crate) unsafe fn sift_cd_pg_store_spec_try(
    rel: *mut c_void,
    spec_out: *mut *const CSiftPartSpec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            let st = crate::f2_store::store::sift_f2_store_open(rel);
            *spec_out = &raw const (*st).spec;
        })
    }
}
