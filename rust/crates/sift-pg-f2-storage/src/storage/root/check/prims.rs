use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::granule::{CChunk, CFsstChunk, CGranuleView};
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartSpec};
use crate::f2::storage::meta::key_enc::SiftKeyValC;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::handles::{ChkKeyCounts, SiftCdiValidation};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) fn sift_f2s3_chk_part_open_try<'a>(
    rel: &'a HostRel,
    d: &CSiftPartDesc,
    part_id: u32,
) -> Result<PartViewRef<'a>, SiftError> {
    unsafe {
        let part = crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc(
            rel,
            &*ptr::from_ref(d).cast(),
            part_id,
        )?;
        sift_pg_col::host::types::OpenPart::borrow(part.into_raw().cast()).map(crate::storage::abi::PartViewRef::from)
    }
}
pub(crate) fn with_granule<T>(
    rel: &HostRel,
    part: PartViewRef<'_>,
    g: u32,
    want: Option<&[bool]>,
    inspect: impl FnOnce(CGranuleDesc, crate::storage::abi::GranuleViewRef<'_>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let reader = sift_pg_col::host::types::PartReader { rel, part: part.open() };
    let (desc, raw) = crate::storage::granule::part::read_exports::sift_r3_part_read_granule_cols(reader, g, want)?;
    let view = crate::storage::granule::core::sift_rs_granule_open_part(reader, &raw, Some(&desc))?;
    inspect(desc, crate::storage::abi::GranuleViewRef::from_ref(&view))
}
pub(crate) use crate::f2::storage::granule::dec::chunk_open_impl as sift_f2s3_chk_chunk_open_try;
pub(super) enum DecodedChunk {
    Ints(Vec<i64>),
    Floats(Vec<f64>),
    Lengths(Vec<u32>),
    Other,
}
fn decode_numeric<T: Copy + Default>(
    n: usize,
    decode: impl FnOnce(&mut [T]) -> Result<(), SiftError>,
) -> Result<Vec<T>, SiftError> {
    let mut values = vec![T::default(); n + 8];
    decode(&mut values)?;
    values.truncate(n);
    Ok(values)
}
pub(super) fn decode_chunk(ck: &CChunk, vclass: c_int) -> Result<DecodedChunk, SiftError> {
    use crate::f2::storage::granule::dec::{chunk_f8_impl, chunk_ints_impl, chunk_strs_own_impl};
    let nn = ck.nnonnull;
    let n = nn.max(0) as usize;

    Ok(match vclass {
        1 => DecodedChunk::Ints(decode_numeric(n, |v| chunk_ints_impl(ck, 0, nn, v))?),
        2 => DecodedChunk::Floats(decode_numeric(n, |v| chunk_f8_impl(ck, 0, nn, v))?),
        3 => {
            let mut strings = vec![core::mem::MaybeUninit::new(ptr::null()); n.max(1)];
            let mut lengths = vec![0u32; n.max(1)];
            chunk_strs_own_impl(
                ck,
                0,
                nn,
                crate::storage::granule::StringSlots {
                    pointers: &mut strings,
                    lengths: crate::storage::granule::slots(&mut lengths),
                },
                None,
            )?;
            lengths.truncate(n);
            DecodedChunk::Lengths(lengths)
        }
        _ => DecodedChunk::Other,
    })
}
pub(crate) fn sift_f2s3_chk_fsst_open_try(
    ck: &CChunk,
    f: &mut CFsstChunk,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let ok = crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_open(&*ck, f)?;
    *ok_out = ok;
    if ok {
        let nn = ck.nnonnull as u32;
        crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_offsets(f, nn)?;
    }
    Ok(())
}
pub(crate) fn sift_f2s3_chk_array_layout_try(
    v: &CGranuleView,
    col: c_int,
    l: &mut CSiftArrayLayout,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::granule::vec::layout::granule_array_layout_valid_impl(
            v,
            col,
            &mut *ptr::from_mut(l).cast(),
            None,
        )
        .map(drop)
    }
}
pub(crate) fn sift_f2s3_chk_key_val_try(
    v: &CGranuleView,
    col: c_int,
    kind: c_int,
    row: u16,
    kv: &mut SiftKeyValC,
) -> Result<(), sift_host::SiftError> {
    *kv = sift_pg_base::zero::FromZeros::new_zeroed();

    if kind == SIFT_CELL_INT as i32 {
        crate::f2::storage::granule::core::sift_rs_granule_point_ints(
            &*v,
            col,
            &[row],
            core::slice::from_mut(&mut kv.i),
            core::slice::from_mut(&mut kv.isnull),
        )
    } else if kind == SIFT_CELL_F8 as i32 {
        crate::f2::storage::granule::core::sift_rs_granule_point_f8(
            &*v,
            col,
            &[row],
            core::slice::from_mut(&mut kv.f),
            core::slice::from_mut(&mut kv.isnull),
        )
    } else {
        let cell = crate::f2::storage::granule::codes::sift_rs_granule_point_str(&*v, col, row)?;
        kv.isnull = cell.is_none();
        (kv.p, kv.len) = cell.map_or((ptr::null(), 0), |cell| (cell.p.cast(), cell.len));
        Ok(())
    }
}
pub(crate) fn sift_f2s3_chk_blocks_fsm_prep_try(
    rel: &HostRel,
    ro_out: &mut bool,
    leaks_out: &mut bool,
    complete_out: &mut bool,
    hw_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    use crate::f2::manifest::fsm::rt_release::meta_pool_drain;
    use crate::f2::manifest::fsm::rt_sweep::{sweep_due, sweep_orphans};
    unsafe {
        let xid_unass = sift_pg_base::pg::externs::sift_xid_unassignable();
        let ro = XactReadOnly;
        let mut leaks = false;
        if !ro {
            meta_pool_drain(rel)?;
            if !xid_unass && sweep_due(rel)? {
                let _ = sweep_orphans(rel)?;
            }
            leaks = !sweep_due(rel)?;
        }
        let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
        *ro_out = ro;
        *leaks_out = leaks;
        *complete_out = leaks;
        *hw_out = m.high_water;
        Ok(())
    }
}
pub(super) type ReadWideBlob = unsafe extern "C" fn(*mut c_void, *const c_char, u32, u32, i16, *mut c_void) -> usize;
sift_pg_base::pg_extern! {
    pub(crate) fn sift_f2s3_chk_test_bump(tag: c_int, delta: c_int);
    pub(crate) fn sift_f2s3_chk_par_env(rel: *mut HostRel, max_workers: *mut c_int, can_par: *mut bool, limit_out: *mut u32);
    pub(crate) fn sift_f2s3_chk_blocks_notice(rel: *mut HostRel, what: *const c_char, why: *const c_char);
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_f2s3_chk_heap_close(heap: *mut HostRel, snap: *mut sift_abi::HostSnap, moves: *mut SiftCdiValidation) -> () => {
        if !moves.is_null() { crate::storage::col_delta::validate::sift_cdi_validation_end(moves.cast()); }
        if !snap.is_null() { sift_pg_sys::pg::UnregisterSnapshot(snap.cast()); }
        if !heap.is_null() { sift_pg_base::pg::externs::table_close(heap, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK); }
    };
}
use sift_pg_sys::pg::XactReadOnly;
#[inline]
pub(crate) fn sift_f2s3_chk_blocks_unlock(rel: &HostRel, held: bool) {
    unsafe {
        crate::manifest::core_f2::sift_f2_maint_lock_release(rel);
        if !held {
            sift_pg_base::pg::externs::UnlockRelation(rel.as_ptr(), sift_pg_base::abi::consts::SHARE_LOCK);
        }
    }
}
pub unsafe extern "C" fn sift_f2s3_chk_mcxt_create_try(
    name: *const c_char,
    out: *mut *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_pg_base::pg::pg_try_call(|| {
                *out = (crate::host::bindings().crt.sift_mem_allocset_create)(sift_pg_base::pg::mcxt_current(), name);
            })
        })
    }
}
sift_pg_base::pg_status! {
    pub(crate) fn sift_f2s3_chk_store_info_try(rel: *mut HostRel, spec_out: *mut *const CSiftPartSpec, read_wide_out: *mut Option<ReadWideBlob>);
    pub(crate) fn sift_f2s3_chk_visit_wide_try(rel: *mut HostRel, read_wide_fn: ReadWideBlob, v: *const CGranuleView, col: c_int, nrows: c_int);
    pub(crate) fn sift_f2s3_chk_par_run_try(rel: *mut HostRel, units: *const c_void, nunits: u32, unit_sz: usize, nworkers: c_int, counts_out: *mut ChkKeyCounts, ran_out: *mut bool);
    pub(crate) fn sift_f2s3_chk_heap_open_try(index: *mut HostRel, heap_out: *mut *mut sift_abi::HostRel, snap_out: *mut *mut sift_abi::HostSnap, cap_out: *mut i64, moves_out: *mut *mut SiftCdiValidation);
    pub(crate) fn sift_f2s3_chk_index_scan_try(heap: *mut HostRel, index: *mut HostRel, snap: *mut sift_abi::HostSnap, tracker: *mut c_void);
    pub(crate) fn sift_f2s3_chk_heap_range_scan_try(heap: *mut HostRel, index: *mut HostRel, snap: *mut sift_abi::HostSnap, tracker: *mut c_void, moves: *mut SiftCdiValidation);
    pub(crate) fn sift_f2s3_chk_blocks_lock_try(rel: *mut HostRel, held_out: *mut bool, skip_out: *mut c_int);
}
