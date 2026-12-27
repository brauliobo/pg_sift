//! Format 2 root maintenance, size inspection, and small-part packing
//! (replaces `src/host_pg/f2_root_pg_{pack,inspect,maint}.c`).

pub mod inspect;
pub mod maint;
mod maint_host;
pub(crate) mod maint_sql;
pub mod pack;
mod prims;
pub(crate) mod sql_ffi;

use core::ffi::{CStr, c_int};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::{check_eb, pg_mcxt_delete, pg_mcxt_reset};
use crate::f2::storage::root::pg_prims::sift_f2_pg_mf_read_parts_try;
use crate::f2::storage::root::tail::prims::{
    sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch, sift_f2s3_tail_mcxt_current,
};

/// Walks every part descriptor in `ents[0..nents)`, running `f` inside a fresh
/// per-part scratch memory context and freeing each partlist cleanly on exit.
pub(crate) unsafe fn walk_entry_parts(
    rel: *mut HostRel,
    ents: *const CSiftPartitionEntry,
    nents: c_int,
    cx_name: &CStr,
    mut f: impl FnMut(&CSiftPartitionEntry, &CSiftPartDesc) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let caller = unsafe { sift_f2s3_tail_mcxt_current() };
    let mut cx = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    check_eb(
        unsafe { sift_f2s3_chk_mcxt_create_try(cx_name.as_ptr(), &mut cx, &mut eb) },
        &eb,
    )?;
    let res = (|| -> Result<(), SiftError> {
        let nu = usize::try_from(nents).unwrap_or(0);
        for e in unsafe { sift_pg_base::guard::opt_slice(ents, nu) } {
            let mut raw = ptr::null_mut();
            let mut np: c_int = 0;
            check_eb(
                unsafe { sift_f2_pg_mf_read_parts_try(rel, e, &mut raw, &mut np, &mut eb) },
                &eb,
            )?;
            let pd = raw.cast::<CSiftPartDesc>();
            for p in 0..usize::try_from(np).unwrap_or(0) {
                let d = unsafe { &*pd.add(p) };
                let prev = unsafe { sift_f2s3_chk_mcxt_switch(cx) };
                let pr = f(e, d);
                unsafe {
                    sift_f2s3_chk_mcxt_switch(prev);
                    pg_mcxt_reset(cx);
                }
                if let Err(err) = pr {
                    unsafe { sift_host_free(pd) };
                    return Err(err);
                }
            }
            unsafe { sift_host_free(pd) };
        }
        Ok(())
    })();
    unsafe {
        sift_f2s3_chk_mcxt_switch(caller);
        pg_mcxt_delete(cx);
    }
    res
}
