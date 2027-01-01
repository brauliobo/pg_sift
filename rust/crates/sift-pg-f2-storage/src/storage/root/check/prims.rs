use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::granule::{CChunk, CFsstChunk, CGranuleView};
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartSpec};
use crate::f2::storage::meta::key_enc::SiftKeyValC;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::handles::{ChkKeyCounts, SiftCdiValidation};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) unsafe fn sift_f2s3_chk_part_open_try(
    rel: &HostRel,
    d: &CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftPart, SiftError> {
    sift_pg_base::guard::host_out(ptr::null_mut(), |p, err| unsafe {
        crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc(
            rel.as_ptr(),
            ptr::from_ref(d).cast(),
            part_id,
            p,
            err,
        )
    })
}
pub(crate) unsafe fn read_open_granule_inner(
    rel: &HostRel,
    part: PartViewRef<'_>,
    g: u32,
    want: Option<&[bool]>,
    gd: &mut CGranuleDesc,
    v: &mut CGranuleView,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut raw = ptr::null_mut();
        crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_cols(
            rel.as_ptr(),
            part.as_ptr(),
            g,
            want.map_or(ptr::null(), <[bool]>::as_ptr),
            gd,
            &mut raw,
        )?;
        crate::f2::storage::granule::core::sift_rs_granule_open_part(
            rel.as_ptr(),
            part.as_ptr(),
            raw,
            gd.data_len,
            gd,
            v,
        )
    }
}
pub(crate) use crate::f2::storage::granule::dec::exports::sift_r3_chunk_open as sift_f2s3_chk_chunk_open_try;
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
    use crate::f2::storage::granule::dec::{chunk_f8_impl, chunk_ints_impl, exports};
    let nn = ck.nnonnull;
    let n = nn.max(0) as usize;
    unsafe {
        Ok(match vclass {
            1 => DecodedChunk::Ints(decode_numeric(n, |v| chunk_ints_impl(ck, 0, nn, v))?),
            2 => DecodedChunk::Floats(decode_numeric(n, |v| chunk_f8_impl(ck, 0, nn, v))?),
            3 => {
                let mut strings = vec![ptr::null(); n.max(1)];
                let mut lengths = vec![0; n.max(1)];
                exports::sift_r3_chunk_strs_own(
                    ck,
                    0,
                    nn,
                    strings.as_mut_ptr(),
                    lengths.as_mut_ptr(),
                    ptr::null_mut(),
                )?;
                lengths.truncate(n);
                DecodedChunk::Lengths(lengths)
            }
            _ => DecodedChunk::Other,
        })
    }
}
pub(crate) unsafe fn sift_f2s3_chk_fsst_open_try(
    ck: &CChunk,
    f: &mut CFsstChunk,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut ok = false;
        let res =
            sift_pg_base::host_result!(crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_open(ck, f, &mut ok));
        *ok_out = ok;
        res?;
        if ok {
            let nn = ck.nnonnull as u32;
            crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_offsets(f, nn)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2s3_chk_array_layout_try(
    v: &CGranuleView,
    col: c_int,
    l: &mut CSiftArrayLayout,
) -> Result<(), sift_host::SiftError> {
    let mut ok = false;
    unsafe {
        crate::f2::storage::granule::vec::layout::sift_r3_granule_array_layout_valid(
            v,
            col,
            ptr::from_mut(l).cast(),
            ptr::null_mut(),
            &mut ok,
        )
    }
}
pub(crate) unsafe fn sift_f2s3_chk_key_val_try(
    v: &CGranuleView,
    col: c_int,
    kind: c_int,
    row: u16,
    kv: &mut SiftKeyValC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *kv = sift_pg_base::zero::FromZeros::new_zeroed();

        if kind == SIFT_CELL_INT as i32 {
            crate::f2::storage::granule::core::sift_rs_granule_point_ints(v, col, &row, 1, &mut kv.i, &mut kv.isnull)
        } else if kind == SIFT_CELL_F8 as i32 {
            crate::f2::storage::granule::core::sift_rs_granule_point_f8(v, col, &row, 1, &mut kv.f, &mut kv.isnull)
        } else {
            let (mut p, mut valid) = (ptr::null(), false);
            let res = crate::f2::storage::granule::codes::sift_rs_granule_point_str(
                v,
                col,
                row,
                &mut p,
                &mut kv.len,
                &mut valid,
            );
            kv.isnull = !valid;
            kv.p = p.cast();
            res
        }
    }
}
pub(crate) unsafe fn sift_f2s3_chk_part_aux_try(
    rel: &HostRel,
    part: PartViewRef<'_>,
    verify_dicts: bool,
) -> Result<(*const CGranuleDesc, *const u32), SiftError> {
    use crate::f2::storage::granule::part::read_exports;
    unsafe {
        let mut dir = ptr::null_mut();
        if part.hdr().ngranules > 0 {
            crate::guard::call_host(|eb| {
                read_exports::sift_r3_part_granule_dir(rel.as_ptr(), part.as_ptr(), &mut dir, eb)
            })?;
        }

        let dn = read_exports::part_dict_strings(rel, part)?;
        if verify_dicts {
            read_exports::part_dicts_verify(rel, part)?;
        }
        Ok((dir, dn))
    }
}
pub(crate) unsafe fn sift_f2s3_chk_blocks_fsm_prep_try(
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
    pub(crate) fn sift_f2s3_chk_heap_close(heap: *mut HostRel, snap: *mut sift_abi::HostSnap, moves: *mut SiftCdiValidation);
    pub(crate) fn sift_f2s3_chk_blocks_notice(rel: *mut HostRel, what: *const c_char, why: *const c_char);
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
