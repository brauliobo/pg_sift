use crate::bm25::pg_b::exports_plan::CSiftIndexStats;
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{RELATION_RELATION_ID, sift_catalog};
use crate::crt::progress::CBoundValue;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::rel::OpenRel;
use sift_pg_base::pg::types::LockMode;
pub(crate) unsafe fn scan_pg_class(
    mut on_row: impl FnMut(&[u8; 144]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let pg_class = crate::crt::host::open_table(RELATION_RELATION_ID, LockMode::ACCESS_SHARE)?;
        let scan = pg::sift_crt_pg_scan_begin(pg_class.as_ptr().cast())?;
        let mut row_buf = [0u8; 144];
        let res = (|| -> Result<(), SiftError> {
            loop {
                let has = pg::sift_crt_pg_scan_next(scan.cast(), row_buf.as_mut_ptr().cast())?;
                if has == 0 {
                    break;
                }
                on_row(&row_buf)?;
            }
            Ok(())
        })();
        let end_res = pg::sift_crt_pg_scan_end(scan.cast());
        drop(pg_class);
        res?;
        end_res
    }
}
pub(crate) fn open_index_lock(indexoid: u32, lock: LockMode) -> Result<OpenRel, SiftError> {
    // SAFETY: it takes any object id, raises for a relation that is no index, and gives one open with `lock`.
    let rel = unsafe { pg::sift_crt_pg_open_index(u64::from(indexoid), i64::from(lock.as_raw()))?.cast() };
    // SAFETY: as above.
    unsafe { OpenRel::from_raw(rel, lock) }.ok_or_else(|| SiftError::invariant("an opened index"))
}
pub(crate) unsafe fn palloc(a_u0: u64) -> Result<*mut u8, SiftError> {
    unsafe { pg::sift_crt_pg_alloc(ptr::null_mut(), a_u0) }
}
pub(crate) unsafe fn palloc0(a_u0: u64) -> Result<*mut u8, SiftError> {
    unsafe { pg::sift_crt_pg_alloc_zero(ptr::null_mut(), a_u0) }
}
/// The words C takes for the inputs of the phase budgets.
pub(crate) type PhaseInputs = [u64; 128];
/// Reads the inputs of the running settings into `inputs`, and their first part into `defaults`.
pub(crate) fn prog_phase_inputs(inputs: &mut PhaseInputs, defaults: &mut PhaseInputs) -> Result<(), SiftError> {
    // SAFETY: C writes at most the record it is given.
    unsafe { pg::sift_crt_pg_phase_inputs(inputs.as_mut_ptr().cast())? };
    defaults[..656 / 8].copy_from_slice(&inputs[..656 / 8]);
    Ok(())
}
pub(crate) fn prog_res_bound(
    inputs: &sift_abi::handles::SiftPhaseInputs,
    bound: &mut CBoundValue,
    resource: i64,
) -> Result<(), SiftError> {
    let inputs = ptr::from_ref(inputs).cast_mut().cast();
    // SAFETY: the inputs are those of a phase, and the record is writable.
    unsafe { pg::sift_crt_pg_resource_bound(inputs, ptr::from_mut(bound).cast(), resource) }
}
pub(crate) unsafe fn explain_index_stats(stats: &mut CSiftIndexStats, a_u0: u64) -> Result<bool, SiftError> {
    unsafe {
        let a_p0 = ptr::from_mut(stats).cast::<u8>();
        let open = open_index_lock(a_u0 as u32, LockMode::ACCESS_SHARE)?;
        let idx = open.as_ptr().cast::<u8>();
        let am = crate::crt::host::leaf::q_sql::sql_rel_am(&open);
        let cat = &*sift_catalog();
        let res = if am == cat.am {
            pg::sift_crt_pg_bm25_stats(idx.cast(), a_p0.cast())
        } else if am == cat.col_am {
            if crate::crt::host::io_meta::sift_meta_is_f2(idx.cast()) {
                pg::sift_crt_pg_f2_stats(idx.cast(), a_p0.cast())
            } else {
                pg::sift_crt_pg_col_stats(idx.cast(), a_p0.cast())
            }
        } else {
            return Ok(false);
        };
        res?;
        Ok(true)
    }
}
