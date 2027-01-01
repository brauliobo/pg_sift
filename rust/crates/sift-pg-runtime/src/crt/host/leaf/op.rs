use crate::crt::host::pg;
use crate::crt::host::pg_syms::{ACCESS_SHARE_LOCK, RELATION_RELATION_ID, index_close, sift_catalog, table_close};
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
pub(crate) unsafe fn scan_pg_class(
    mut on_row: impl FnMut(&[u8; 144]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let pg_class = crate::crt::host::open_table(RELATION_RELATION_ID, ACCESS_SHARE_LOCK)?;
        let scan = pg::sift_crt_pg_scan_begin(pg_class.cast())?;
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
        table_close(pg_class.cast(), ACCESS_SHARE_LOCK);
        res?;
        end_res
    }
}
pub(crate) unsafe fn open_index_lock(indexoid: u32, lock: c_int) -> Result<*mut u8, SiftError> {
    Ok(unsafe { pg::sift_crt_pg_open_index(u64::from(indexoid), i64::from(lock))? }.cast())
}
pub(crate) unsafe fn palloc(a_u0: u64) -> Result<*mut u8, SiftError> {
    unsafe { pg::sift_crt_pg_alloc(ptr::null_mut(), a_u0) }
}
pub(crate) unsafe fn palloc0(a_u0: u64) -> Result<*mut u8, SiftError> {
    unsafe { pg::sift_crt_pg_alloc_zero(ptr::null_mut(), a_u0) }
}
pub(crate) unsafe fn mcxt_create_slab(a_u0: u64) -> Result<(*mut sift_abi::HostMemCtx, u64), SiftError> {
    let mut u1 = 0u64;
    let ret = unsafe { pg::sift_crt_pg_create_slab(a_u0, &mut u1)? };
    Ok((ret, u1))
}
pub(crate) unsafe fn prog_phase_inputs(a_p0: *mut u8, a_p1: *mut u8) -> Result<(), SiftError> {
    unsafe {
        pg::sift_crt_pg_phase_inputs(a_p0.cast())?;
        if !a_p1.is_null() {
            sift_pg_base::guard::copy_opt(a_p0.cast::<u8>(), a_p1.cast::<u8>(), 656);
        }
        Ok(())
    }
}
pub(crate) unsafe fn prog_res_bound(a_p0: *mut u8, a_p1: *mut u8, a_i0: i64) -> Result<(), SiftError> {
    unsafe { pg::sift_crt_pg_resource_bound(a_p0.cast(), a_p1.cast(), a_i0) }
}
pub(crate) unsafe fn explain_index_stats(a_p0: *mut u8, a_u0: u64) -> Result<bool, SiftError> {
    unsafe {
        let idx = open_index_lock(a_u0 as u32, ACCESS_SHARE_LOCK)?;
        let am = crate::crt::host::leaf::q_sql::sql_rel_am(sift_pg_base::pg::held(idx.cast::<sift_abi::HostRel>()));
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
            index_close(idx.cast(), ACCESS_SHARE_LOCK);
            return Ok(false);
        };
        index_close(idx.cast(), ACCESS_SHARE_LOCK);
        res?;
        Ok(true)
    }
}
