use super::{CCdAnchor, CCdOps, CCdPrune, CXidCache};
use crate::f2::consts::SIFT_L0_MICRO_MIN;
use crate::f2::manifest::col_delta::CSiftColDeltaChain;
use crate::f2::manifest::col_delta_overlay::CSiftColDeltaCollector;
use crate::f2::manifest::col_delta_types::CSiftColDeltaTarget;
use crate::f2::storage::abi::structs::{
    CSiftF2PartPin, CSiftPartDesc, CSiftPartSpec, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::host::{PageVisit, ReverseVisitFn};

use crate::f2::storage::build::scan::types::CSiftLazyGranule;
use crate::f2::storage::l0::rows::SlabGranules;
use crate::host::CSiftColDeltaDiskReader;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::bytes::{u16_at, u32_at};
use sift_abi::{HostRel, HostSnap, SIFT_RS_BLCKSZ};
use sift_f2_l0::l0_wire::{L0SlabPageHeader, SIFT_L0_HEAPREF_CAP};
use sift_f2_l0::rows::batch::batch_tids;
use sift_f2_l0::slab_read::{SlabBatches, slab_refs};
use sift_host::SiftError;
use sift_pg_base::pg::pg_try_call;

use sift_pg_table::rows::layout_of;
use sift_pg_table::types::CTxnStage;
use std::rc::Rc;
#[repr(C)]
#[derive(Copy, Clone)]
struct CDeltaWriterOps {
    stage: unsafe extern "C" fn(*mut CTxnStage, u64, *const u8, u64, *const u8, u64),
    _rest: [*const c_void; 3],
}
use super::delta_reader::sift_f2_delta_ops;
use crate::f2::storage::abi::sift_granule_open_part as abi_granule_open_part;
use crate::f2::storage::root::stor::gbuf::{sift_f2_pin_hold, sift_f2_pin_unhold};
pub(crate) fn sift_cd_pg_part_tail_read_captured_try(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    ver: u64,
    tv: &mut CSiftPartTailView,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `rel` is an open relation and `e`/`tv` are live references for the call.
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            crate::f2::manifest::mf::rt_tail::sift_part_tail_read_captured(rel, &*ptr::from_ref(e).cast(), ver, tv);
        })
    }
}
pub(crate) fn sift_cd_pg_col_delta_point_try(
    rel: &HostRel,
    part_id: u64,
    tv: &CSiftPartTailView,
    ver: u64,
    target: &mut CSiftColDeltaTarget,
    ops: &CCdOps,
    collector: Option<&mut CSiftColDeltaCollector>,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `rel`, `tv`, `target`, `ops`, and `collector` are live references for the call.
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            crate::host::sift_col_delta_point(
                rel.as_ptr().cast(),
                part_id as u32,
                ptr::from_ref(tv).cast(),
                ver,
                target,
                ptr::from_ref(ops).cast(),
                collector.map_or(ptr::null_mut(), ptr::from_mut).cast(),
            );
        })
    }
}
pub(crate) fn sift_cd_pg_chain_load_try(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    prune: Option<&CCdPrune>,
    ver: u64,
    with_struct_read: bool,
    part_gen: u64,
    chain: &mut CSiftColDeltaChain,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: `rel` is an open relation and all referenced structs are live for the call.
    unsafe {
        let mut loaded = false;
        let mut recycled = false;
        let mut why = ptr::null();
        *chain = sift_pg_base::zero::FromZeros::new_zeroed();
        let _read = with_struct_read.then(|| sift_pg_table::types::StructReadGuard::begin(rel)).transpose()?;
        let moved = pg_try_call(|| {
            let mut captured = sift_pg_base::zero::FromZeros::new_zeroed();
            let tail = if with_struct_read {
                if !crate::f2::manifest::mf::rt_tail::sift_part_tail_read_chain(
                    rel,
                    &*ptr::from_ref(e).cast(),
                    ver,
                    part_gen,
                    &mut captured,
                ) {
                    return Ok(true);
                }
                Some(&captured)
            } else {
                tv
            };
            if let Some(tail) = tail {
                let mut disk = CSiftColDeltaDiskReader {
                    rel: rel.as_ptr(),
                    part_id: e.part_id as u32,
                    snap_manifest_ver: ver,
                    head_mask: ptr::null_mut(),
                };
                let reader = crate::host::sift_col_delta_disk_reader(&mut disk);
                use crate::host::ChainRead;
                loaded = match crate::host::read_chain_view(
                    rel,
                    e,
                    tail,
                    &reader,
                    prune
                        .map(|p| sift_pg_table::cd::dir_cov_pg::CSiftColDeltaPrune {
                            part_gen: p.part_gen,
                            by_granule: p.by_granule,
                            granule_lo: p.granule_lo,
                            granule_hi: p.granule_hi,
                            attnum_bloom: p.attnum_bloom,
                        })
                        .as_ref(),
                    ver,
                    &mut *chain,
                )? {
                    ChainRead::Empty => false,
                    ChainRead::Loaded => true,
                    ChainRead::Invalid { reason, recycled: was_recycled } => {
                        why = reason.as_ptr();
                        recycled = was_recycled;
                        true
                    }
                };
            } else {
                loaded = sift_pg_table::leaf::cd_exec::cdi_load_pruned_try(rel, e, ver, None, chain)?;
            }
            Ok::<_, SiftError>(false)
        })??;
        drop(_read);
        if moved || (loaded && !why.is_null() && recycled) {
            return Err(super::cd_serial_err(rel, !moved, e.part_id));
        }
        if loaded && !why.is_null() {
            return Err(super::cd_corrupt(rel, core::ffi::CStr::from_ptr(why), e.part_id, true));
        }
        Ok(loaded)
    }
}
pub(crate) unsafe fn sift_cd_pg_point_row_read_try(
    rel: &HostRel,
    pin: &CSiftF2PartPin,
    g: u32,
    leaf: c_int,
    vals: &mut [i64],
    nulls: &mut [bool],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            let mut lg: CSiftLazyGranule = sift_pg_base::zero::FromZeros::new_zeroed();
            let chunk = leaf + 1;
            let gd = ptr::from_ref(&pin.granules()[g as usize]);
            crate::host::sift_lazy_granule_open_desc(
                rel.as_ptr().cast(),
                pin.part_ptr().cast(),
                g,
                gd.cast(),
                (&raw mut lg).cast(),
            );
            crate::host::sift_lazy_granule_load(rel.as_ptr().cast(), (&raw mut lg).cast(), &chunk, 1);
            let v = abi_granule_open_part(
                rel,
                &*pin.part_ptr(),
                crate::guard::opt_slice(lg.rec.cast(), lg.gd.data_len as usize),
                &*ptr::from_ref(&lg.gd).cast(),
            );
            crate::host::sift_granule_ints(&v, leaf, vals.as_mut_ptr(), nulls.as_mut_ptr());
        })
    }
}
pub(crate) fn sift_cd_pg_xid_cache_init(xc: &mut CXidCache, snap: Option<&HostSnap>) {
    // SAFETY: `xc` is writable and `snap` is null or a live snapshot.
    unsafe { (crate::host::bindings().crt.sift_xid_cache_init)(xc, snap.map_or(ptr::null_mut(), HostSnap::as_ptr)) };
}
pub(crate) use crate::f2::storage::part::vis::sift_vis_inserted_cached as sift_cd_pg_vis_inserted;
pub(super) fn stage_record(
    st: &mut CTxnStage,
    entry: &CSiftPartitionEntry,
    record: &[u8],
    anchor_tid: u64,
) -> Result<(), SiftError> {
    // SAFETY: `st`, `entry`, and `record` are live for the call.
    unsafe {
        pg_try_call(move || {
            ((*sift_f2_delta_ops.writer.cast::<CDeltaWriterOps>()).stage)(
                st,
                entry.part_id,
                entry.key_lo.as_ptr(),
                entry.manifest_gen,
                record.as_ptr(),
                anchor_tid,
            );
        })
    }
}
pub(crate) fn sift_cd_pg_walk_reverse_try(
    rel: &HostRel,
    part_id: u32,
    ver: u64,
    anchor: &CCdAnchor,
    visit: PageVisit<'_, ReverseVisitFn>,
) -> Result<Option<&'static core::ffi::CStr>, sift_host::SiftError> {
    // SAFETY: `rel` is an open relation and `anchor` is live for the call.
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            let mut disk = CSiftColDeltaDiskReader {
                rel: rel.as_ptr(),
                part_id,
                snap_manifest_ver: ver,
                head_mask: ptr::null_mut(),
            };
            let reader = crate::host::sift_col_delta_disk_reader(&mut disk);
            let why = crate::host::sift_col_delta_walk_reverse(ptr::from_ref(anchor).cast(), &reader, visit);
            (!why.is_null()).then(|| core::ffi::CStr::from_ptr(why))
        })
    }
}
pub(crate) fn sift_cd_pg_move_deleted_try(
    index: &HostRel,
    part_id: u32,
    part: &CSiftPartDesc,
    g: u32,
    row: u16,
    xc: &mut CXidCache,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: `index` is open and `part`/`xc` are live references for the call.
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            let st = crate::f2::storage::store::sift_f2_store_open(index.as_ptr());
            let pin = sift_f2_pin_hold(
                &*crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_open(
                    index.as_ptr(),
                    st,
                    ptr::from_ref(part).cast(),
                    part_id,
                )
                .cast(),
            );
            let dg = crate::f2::storage::l0::gbuf::dv::sift_f2_pin_dv_granule(index.as_ptr(), pin, g);
            let deleted = !dg.is_null()
                && crate::f2::storage::l0::delvec::api::sift_dv_row_deleted(
                    &*dg,
                    row,
                    Some(&mut *ptr::from_mut(xc).cast()),
                );
            sift_f2_pin_unhold(pin);
            deleted
        })
    }
}
/// Gives `on_tid` the heap address of every row on a slab page which the snapshot of `xc` sees.
///
/// # Safety
/// `spec` must be the spec of the parts of `index`.
pub(crate) unsafe fn visit_slab_tids(
    index: &HostRel,
    blk: u32,
    page: &[u8; SIFT_RS_BLCKSZ],
    spec: &CSiftPartSpec,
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
    let layout = Rc::new(layout_of(spec));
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
            return Err(super::cd_corrupt(index, &msg, 0, false));
        }
        batch_tids(batch, &layout, &mut granules)?.into_iter().try_for_each(&mut on_tid)?;
    }
    Ok(())
}
pub(crate) fn sift_cd_pg_store_spec_try(rel: &HostRel) -> Result<&CSiftPartSpec, sift_host::SiftError> {
    // SAFETY: `rel` is an open relation; its store spec stays valid while open.
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            let st = crate::f2::storage::store::sift_f2_store_open(rel.as_ptr());
            &(*st).spec
        })
    }
}
