use crate::f2::storage::abi::base::{CColIn, CColPromo, CPartBuf};
use crate::f2::storage::abi::granule::CPartDicts;
use crate::f2::storage::abi::granule_gp::CR3DictEnc;
use crate::f2::storage::build::core::StreamWriter;
use crate::f2::storage::build::stream::{sift_r3_stream_skip_add, sift_r3_stream_skip_finish};
use crate::f2::storage::codec::p1::CPartCodecs;
use crate::f2::storage::codec::p1::part_codecs::sift_r3_part_codecs_train;
use crate::f2::storage::l0::rowbuf::CRows;
use core::ffi::c_int;
use core::ptr;
use sift_abi::handles::{SiftAuxBudget, SiftPartStreamWriter};
use sift_pg_base::pg::frame::global as pg_global;
pub unsafe extern "C" fn sift_part_codecs_train(
    rows: *const CRows,
    tier: c_int,
    dicts: *const *const CR3DictEnc,
    promos: *const CColPromo,
    adopt: *const CPartDicts,
) -> *mut CPartCodecs {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |pc| {
            let rows = &*rows;
            let count = rows.ncols.max(0) as usize;
            *pc = sift_r3_part_codecs_train(
                &*crate::storage::abi::granule_gp::sift_r3_mcxt_current(),
                rows,
                tier,
                |c| !dicts.is_null() && !(*dicts.add(c)).is_null(),
                crate::guard::opt_slice(promos, count),
                adopt.as_ref(),
            )?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_stream_skip_add(w: *mut SiftPartStreamWriter, g: u32, gcols: *const CColIn, cnt: c_int) {
    unsafe {
        pg_global::result(|| {
            let w = &mut *w.cast::<StreamWriter<'_>>();
            let cols = crate::guard::opt_slice(gcols, (*w.rel_info).ncols.max(0) as usize);
            sift_r3_stream_skip_add(w, g, cols, cnt)
        });
    }
}
pub unsafe extern "C" fn sift_stream_skip_finish(
    w: *mut SiftPartStreamWriter,
    aux: *const SiftAuxBudget,
    out: *mut CPartBuf,
) -> bool {
    unsafe {
        pg_global::result_out(false, |ok| {
            *ok = sift_r3_stream_skip_finish(
                &mut *w.cast::<StreamWriter<'_>>(),
                aux.cast::<crate::f2::storage::meta::aux_budget::SiftAuxBudget>().as_ref(),
                &mut *out,
            )?;
            Ok(())
        })
    }
}
