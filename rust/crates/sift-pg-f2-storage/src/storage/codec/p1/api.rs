use crate::f2::storage::abi::base::{CColIn, CColPromo, CPartBuf};
use crate::f2::storage::abi::granule::CPartDicts;
use crate::f2::storage::abi::granule_gp::CR3DictEnc;
use crate::f2::storage::build::stream::point::{sift_r3_stream_skip_add, sift_r3_stream_skip_finish};
use crate::f2::storage::codec::p1::merge::sift_r3_p1_build_shared_codecs;
use crate::f2::storage::codec::p1::part_codecs::sift_r3_part_codecs_train;
use crate::f2::storage::codec::p1::summary::{
    sift_r3_p1_summary_begin, sift_r3_p1_summary_observe_rowbuf, sift_r3_p1_summary_serialize,
};
use crate::f2::storage::codec::p1::wire::{
    shared_dict_code_impl, sift_r3_shared_codecs_deserialize, sift_r3_shared_codecs_serialize,
};
use crate::f2::storage::codec::p1::{CBuildSharedCodecs, CF2Rel, CP1WorkerSummary, CPartCodecs};
use crate::f2::storage::l0::rowbuf::{CRowBuf, CRows};
use crate::storage::codec::p1::merge::WorkerSummary;
use core::ffi::{c_char, c_int, c_void};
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
                rows,
                tier,
                crate::guard::opt_slice(dicts, count),
                crate::guard::opt_slice(promos, count),
                adopt.as_ref(),
            )?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_p1_summary_begin(f: *const CF2Rel, budget: usize, seed: u64) -> *mut CP1WorkerSummary {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |sum| {
            *sum = sift_r3_p1_summary_begin(&*f, budget, seed)?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_p1_summary_observe_rowbuf(sum: *mut CP1WorkerSummary, rb: *const CRowBuf) {
    unsafe {
        if let (Some(summary), Some(rows)) = (sum.as_mut(), rb.as_ref()) {
            pg_global::result(|| sift_r3_p1_summary_observe_rowbuf(summary, rows));
        }
    }
}
pub unsafe extern "C" fn sift_p1_summary_serialize(sum: *const CP1WorkerSummary, out_len: *mut usize) -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |p| {
            let (data, len) = sift_r3_p1_summary_serialize(&*sum)?;
            *p = data.cast();
            *out_len = len;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_p1_build_shared_codecs(
    f: *const CF2Rel,
    tier: c_int,
    local_sums: *const *const CP1WorkerSummary,
    blobs: *const *const c_void,
    blob_lens: *const usize,
    n: c_int,
) -> *mut CBuildSharedCodecs {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |sc| {
            let workers = (0..n.max(0) as usize).filter_map(|i| {
                if !local_sums.is_null()
                    && let Some(summary) = (*local_sums.add(i)).as_ref()
                {
                    return Some(WorkerSummary::Local(summary));
                }
                if blobs.is_null() || (*blobs.add(i)).is_null() {
                    return None;
                }
                Some(WorkerSummary::Serialized(crate::guard::opt_slice((*blobs.add(i)).cast(), *blob_lens.add(i))))
            });
            *sc = sift_r3_p1_build_shared_codecs(&*f, tier, workers)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_shared_codecs_serialize(
    sc: *const CBuildSharedCodecs,
    out_len: *mut usize,
) -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |p| {
            let (data, len) = sift_r3_shared_codecs_serialize(&*sc)?;
            *p = data.cast();
            *out_len = len;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_shared_codecs_deserialize(
    f: *const CF2Rel,
    blob: *const c_void,
    len: usize,
) -> *mut CBuildSharedCodecs {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |sc| {
            *sc = sift_r3_shared_codecs_deserialize(&*f, crate::guard::opt_slice(blob.cast(), len))?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shared_dict_code(
    sc: *const CBuildSharedCodecs,
    col: c_int,
    s: *const c_char,
    len: u32,
) -> u32 {
    unsafe {
        pg_global::result_out(0u32, |c| {
            *c = shared_dict_code_impl(&*sc, col as usize, crate::guard::opt_slice(s.cast(), len as usize))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_stream_skip_add(w: *mut SiftPartStreamWriter, g: u32, gcols: *const CColIn, cnt: c_int) {
    unsafe {
        pg_global::result(|| sift_r3_stream_skip_add(w.cast(), g, gcols, cnt));
    }
}
pub unsafe extern "C" fn sift_stream_skip_finish(
    w: *mut SiftPartStreamWriter,
    aux: *const SiftAuxBudget,
    out: *mut CPartBuf,
) -> bool {
    unsafe {
        pg_global::result_out(false, |ok| {
            sift_r3_stream_skip_finish(
                w.cast(),
                aux.cast::<crate::f2::storage::meta::aux_budget::SiftAuxBudget>().as_ref(),
                out,
                ok,
            )
        })
    }
}
