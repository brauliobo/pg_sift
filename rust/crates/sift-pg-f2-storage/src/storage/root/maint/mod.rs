mod host;
pub mod inspect;
pub mod maint;
pub mod pack;
mod prims;
pub(crate) mod sql;
pub(crate) mod sql_ffi;
use crate::c::sift_host_free;
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::{pg_mcxt_delete, pg_mcxt_reset};
use crate::f2::storage::root::pg_prims::sift_f2_pg_mf_read_parts_try;
use crate::f2::storage::root::tail::prims::sift_f2s3_chk_mcxt_create_try;
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
pub(crate) unsafe fn walk_entry_parts(
    rel: &HostRel,
    ents: &[CSiftPartitionEntry],
    cx_name: &CStr,
    mut f: impl FnMut(&CSiftPartitionEntry, &CSiftPartDesc) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let mut cx = ptr::null_mut();
        sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(cx_name.as_ptr(), &mut cx))?;
        let res = (|| -> Result<(), SiftError> {
            for e in ents {
                let mut raw = ptr::null_mut();
                let mut np: c_int = 0;
                sift_pg_base::host_result!(sift_f2_pg_mf_read_parts_try(rel.as_ptr(), e, &mut raw, &mut np))?;
                let pd = raw.cast::<CSiftPartDesc>();
                for p in 0..usize::try_from(np).unwrap_or(0) {
                    let d = &*pd.add(p);
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                    let pr = f(e, d);
                    drop(_mcxt);
                    pg_mcxt_reset(cx);
                    if let Err(err) = pr {
                        sift_host_free(pd);
                        return Err(err);
                    }
                }
                sift_host_free(pd);
            }
            Ok(())
        })();
        pg_mcxt_delete(cx);
        res
    }
}
