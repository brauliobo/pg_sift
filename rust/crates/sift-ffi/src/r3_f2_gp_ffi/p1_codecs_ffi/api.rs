//! Direct C-ABI entrypoints replacing trampolines in `src/col/f2/build/p1_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use crate::f2d_storage_ffi::abi::{CColIn, CColPromo, CPartBuf, CPendDelRec};
use crate::f2d_storage_ffi::granule_abi::{CPartDicts, CStringInfoData};
use crate::r3_f2_gp_ffi::granule_abi::CR3DictEnc;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::merge::sift_r3_p1_build_shared_codecs;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::part_codecs::sift_r3_part_codecs_train;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::summary::{
    sift_r3_p1_summary_begin, sift_r3_p1_summary_observe_rowbuf, sift_r3_p1_summary_serialize,
};
use crate::r3_f2_gp_ffi::p1_codecs_ffi::wire::{
    sift_r3_shared_codecs_deserialize, sift_r3_shared_codecs_serialize, sift_r3_shared_dict_code,
};
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{
    CBuildSharedCodecs, CF2Rel, CP1WorkerSummary, CPartCodecs,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{CRowBuf, CRows};
use crate::r3_f2_gp_ffi::stage_slice_ffi::exports::{
    sift_r3_stage_append_slice_perm, sift_r3_stage_del_hash_build,
};
use crate::r3_f2_gp_ffi::stage_slice_ffi::{CStageDel, CStageDelHash};
use crate::r3_f2_gp_ffi::stream_aux_ffi::point::{
    sift_r3_stream_skip_add, sift_r3_stream_skip_finish,
};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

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
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |pc, eb| {
            sift_r3_part_codecs_train(rows, tier, dicts, promos, adopt, pc, eb)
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
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |sum, eb| {
            sift_r3_p1_summary_begin(f, budget, seed, sum, eb)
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_p1_summary_observe_rowbuf(sum, rb, eb)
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
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |p, eb| {
            sift_r3_p1_summary_serialize(sum, p, out_len, eb)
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
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |sc, eb| {
            sift_r3_p1_build_shared_codecs(f, tier, local_sums, blobs, blob_lens, n, sc, eb)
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
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |p, eb| {
            sift_r3_shared_codecs_serialize(sc, p, out_len, eb)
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
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |sc, eb| {
            sift_r3_shared_codecs_deserialize(f, blob, len, sc, eb)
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
        pg_rs_call_out(ptr::null_mut(), 0u32, |c, eb| {
            sift_r3_shared_dict_code(sc, col, s, len, c, eb)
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
    dels: *const CStageDel,
    ndels: c_int,
    out: *mut CStringInfoData,
) -> usize {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0usize, |l, eb| {
            sift_r3_stage_append_slice_perm(rb, perm, lo, hi, dels, ndels, out, l, eb)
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
        pg_rs_call_out(ptr::null_mut(), zeroed(), |dh, eb| {
            sift_r3_stage_del_hash_build(ended, nended, dh, eb)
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_stream_skip_add(w, g, gcols, cnt, eb)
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
        pg_rs_call_out(ptr::null_mut(), false, |ok, eb| {
            sift_r3_stream_skip_finish(w, aux, out, ok, eb)
        })
    }
}
