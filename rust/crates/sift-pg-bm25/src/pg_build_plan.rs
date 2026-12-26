//! Thin PG-only C-ABI shims for merge range sizing and index field-name derivation
//! (`src/host_pg/bm25_maint.c`, `pg_misc_api.rs`, `index_access::build`).

use core::ffi::{CStr, c_char, c_int};

use sift_bm25::build_plan::{ParallelBuildLayout, count_explicit_fields, derive_key_field_names};

use crate::guard::{opt_slice, opt_slice_mut};

/// C-ABI layout struct passed from `index_access::build` to `bm25a_build_par_enter_setup_try`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftBuildParLayoutC {
    pub participants: usize,
    pub partitions: usize,
    pub unique_offset: usize,
    pub parts_offset: usize,
    pub spool_offset: usize,
    pub spool_budget: usize,
    pub queue_offset: usize,
    pub shared_size: usize,
    pub budget: usize,
    pub resident_budget: usize,
}

impl From<ParallelBuildLayout> for SiftBuildParLayoutC {
    fn from(r: ParallelBuildLayout) -> Self {
        Self {
            participants: r.participants,
            partitions: r.partitions,
            unique_offset: r.unique_offset,
            parts_offset: r.parts_offset,
            spool_offset: r.spool_offset,
            spool_budget: r.spool_budget,
            queue_offset: r.queue_offset,
            shared_size: r.shared_size,
            budget: r.budget,
            resident_budget: r.resident_budget,
        }
    }
}

/// # Safety
/// `explicit` must be null or a valid NUL-terminated C string.
pub unsafe extern "C" fn sift_rs_bm25_count_fields(explicit: *const c_char) -> c_int {
    if explicit.is_null() {
        return 0;
    }
    // SAFETY: `explicit` is a valid NUL-terminated string.
    let bytes = unsafe { CStr::from_ptr(explicit).to_bytes() };
    count_explicit_fields(bytes) as c_int
}

/// # Safety
/// `attnames[..nkey]` must be valid NUL-terminated C strings; `out[..cap]` writable.
pub unsafe extern "C" fn sift_rs_bm25_derive_key_fields(
    attnames: *const *const c_char,
    nkey: c_int,
    out: *mut c_char,
    cap: usize,
) -> c_int {
    if out.is_null() || cap == 0 {
        return 0;
    }
    let n = nkey.max(0) as usize;
    // SAFETY: caller provides `n` valid C-string pointers.
    let ptrs = unsafe { opt_slice(attnames, n) };
    let mut slices: Vec<&[u8]> = Vec::with_capacity(n);
    for &p in ptrs {
        if p.is_null() {
            slices.push(b"");
        } else {
            // SAFETY: non-null entry is a valid NUL-terminated column name.
            slices.push(unsafe { CStr::from_ptr(p).to_bytes() });
        }
    }
    let derived = derive_key_field_names(&slices, cap);
    let write_len = derived.len().min(cap - 1);
    // SAFETY: `out[..cap]` is writable.
    let dst = unsafe { opt_slice_mut(out.cast::<u8>(), cap) };
    dst[..write_len].copy_from_slice(&derived[..write_len]);
    dst[write_len] = 0;
    write_len as c_int
}
