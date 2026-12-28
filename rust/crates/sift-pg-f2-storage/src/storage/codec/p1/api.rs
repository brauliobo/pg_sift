use crate::f2::storage::abi::base::{CColIn, CColPromo, CPartBuf};
use crate::f2::storage::abi::granule::CPartDicts;
use crate::f2::storage::abi::granule_gp::CR3DictEnc;
use crate::f2::storage::build::stream::point::{
    sift_r3_stream_skip_add, sift_r3_stream_skip_finish,
};
use crate::f2::storage::codec::p1::merge::sift_r3_p1_build_shared_codecs;
use crate::f2::storage::codec::p1::part_codecs::sift_r3_part_codecs_train;
use crate::f2::storage::codec::p1::summary::{
    sift_r3_p1_summary_begin, sift_r3_p1_summary_observe_rowbuf, sift_r3_p1_summary_serialize,
};
use crate::f2::storage::codec::p1::wire::{
    sift_r3_shared_codecs_deserialize, sift_r3_shared_codecs_serialize, sift_r3_shared_dict_code,
};
use crate::f2::storage::codec::p1::{CBuildSharedCodecs, CF2Rel, CP1WorkerSummary, CPartCodecs};
use crate::f2::storage::l0::rowbuf::{CRowBuf, CRows};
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
            sift_r3_part_codecs_train(rows, tier, dicts, promos, adopt, pc)
        })
    }
}
pub unsafe extern "C" fn sift_p1_summary_begin(
    f: *const CF2Rel,
    budget: usize,
    seed: u64,
) -> *mut CP1WorkerSummary {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |sum| {
            sift_r3_p1_summary_begin(&*f, budget, seed, sum)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_p1_summary_observe_rowbuf(
    sum: *mut CP1WorkerSummary,
    rb: *const CRowBuf,
) {
    unsafe {
        pg_global::result(|| sift_r3_p1_summary_observe_rowbuf(sum, rb));
    }
}
pub unsafe extern "C" fn sift_p1_summary_serialize(
    sum: *const CP1WorkerSummary,
    out_len: *mut usize,
) -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |p| {
            sift_r3_p1_summary_serialize(sum, p, out_len)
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
            sift_r3_p1_build_shared_codecs(&*f, tier, local_sums, blobs, blob_lens, n, sc)
        })
    }
}
pub unsafe extern "C" fn sift_shared_codecs_serialize(
    sc: *const CBuildSharedCodecs,
    out_len: *mut usize,
) -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |p| {
            sift_r3_shared_codecs_serialize(sc, p, out_len)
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
            sift_r3_shared_codecs_deserialize(&*f, blob.cast(), len, sc)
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
    unsafe { pg_global::result_out(0u32, |c| sift_r3_shared_dict_code(&*sc, col, s, len, c)) }
}
pub unsafe extern "C" fn sift_stream_skip_add(
    w: *mut SiftPartStreamWriter,
    g: u32,
    gcols: *const CColIn,
    cnt: c_int,
) {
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
            sift_r3_stream_skip_finish(w.cast(), aux.cast(), out, ok)
        })
    }
}
