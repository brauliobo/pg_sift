//! Direct C-ABI entrypoints replacing trampolines in `src/col/f2/build/p1_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_result_out;

use crate::f2::storage::abi::base::{CColIn, CColPromo, CPartBuf, CPendDelRec};
use crate::f2::storage::abi::granule::{CPartDicts, CStringInfoData};
use crate::f2::storage::abi::granule_gp::CR3DictEnc;
use crate::f2::storage::build::stage_slice::exports::{
    sift_r3_stage_append_slice_perm, sift_r3_stage_del_hash_build,
};
use crate::f2::storage::build::stage_slice::{CSliceStageDel, CStageDelHash};
use crate::f2::storage::build::stream_aux::point::{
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

/// # Safety
/// Caller upholds C-ABI invariants for `sift_part_codecs_train`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_codecs_train(
    rows: *const CRows,
    tier: c_int,
    dicts: *const *const CR3DictEnc,
    promos: *const CColPromo,
    adopt: *const CPartDicts,
) -> *mut CPartCodecs {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null_mut(), |pc| {
            sift_r3_part_codecs_train(rows, tier, dicts, promos, adopt, pc)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_p1_summary_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_p1_summary_begin(
    f: *const CF2Rel,
    budget: usize,
    seed: u64,
) -> *mut CP1WorkerSummary {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null_mut(), |sum| {
            sift_r3_p1_summary_begin(f, budget, seed, sum)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_p1_summary_observe_rowbuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_p1_summary_observe_rowbuf(
    sum: *mut CP1WorkerSummary,
    rb: *const CRowBuf,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_r3_p1_summary_observe_rowbuf(sum, rb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_p1_summary_serialize`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_p1_summary_serialize(
    sum: *const CP1WorkerSummary,
    out_len: *mut usize,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null_mut(), |p| {
            sift_r3_p1_summary_serialize(sum, p, out_len)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_p1_build_shared_codecs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_p1_build_shared_codecs(
    f: *const CF2Rel,
    tier: c_int,
    local_sums: *const *const CP1WorkerSummary,
    blobs: *const *const c_void,
    blob_lens: *const usize,
    n: c_int,
) -> *mut CBuildSharedCodecs {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null_mut(), |sc| {
            sift_r3_p1_build_shared_codecs(f, tier, local_sums, blobs, blob_lens, n, sc)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_shared_codecs_serialize`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shared_codecs_serialize(
    sc: *const CBuildSharedCodecs,
    out_len: *mut usize,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null_mut(), |p| {
            sift_r3_shared_codecs_serialize(sc, p, out_len)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_shared_codecs_deserialize`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shared_codecs_deserialize(
    f: *const CF2Rel,
    blob: *const c_void,
    len: usize,
) -> *mut CBuildSharedCodecs {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null_mut(), |sc| {
            sift_r3_shared_codecs_deserialize(f, blob, len, sc)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_shared_dict_code`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shared_dict_code(
    sc: *const CBuildSharedCodecs,
    col: c_int,
    s: *const c_char,
    len: u32,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_result_out(ptr::null_mut(), 0u32, |c| {
            sift_r3_shared_dict_code(sc, col, s, len, c)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_stage_append_slice_perm`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_append_slice_perm(
    rb: *const CRowBuf,
    perm: *const c_int,
    lo: c_int,
    hi: c_int,
    dels: *const CSliceStageDel,
    ndels: c_int,
    out: *mut CStringInfoData,
) -> usize {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_result_out(ptr::null_mut(), 0usize, |l| {
            sift_r3_stage_append_slice_perm(rb, perm, lo, hi, dels, ndels, out, l)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_del_hash_build`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_del_hash_build(
    ended: *const CPendDelRec,
    nended: c_int,
) -> CStageDelHash {
    // SAFETY: `CStageDelHash` is POD; `pg_rs_call_out` handles PG errors safely.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), zeroed(), |dh| {
            sift_r3_stage_del_hash_build(ended, nended, dh)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stream_skip_add`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stream_skip_add(
    w: *mut c_void,
    g: u32,
    gcols: *const CColIn,
    cnt: c_int,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_r3_stream_skip_add(w, g, gcols, cnt)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_stream_skip_finish`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stream_skip_finish(
    w: *mut c_void,
    aux: *const c_void,
    out: *mut CPartBuf,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_result_out(ptr::null_mut(), false, |ok| {
            sift_r3_stream_skip_finish(w, aux, out, ok)
        })
    }
}
