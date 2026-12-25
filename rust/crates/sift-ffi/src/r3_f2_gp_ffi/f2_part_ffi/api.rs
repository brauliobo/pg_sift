//! Direct C-ABI entrypoints replacing trampolines in `src/col/f2/part/pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::f2d_storage_ffi::abi::CExtent;
use crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::{
    sift_r3_part_blocks, sift_r3_part_read_bytes, sift_r3_part_read_phys_bytes,
    sift_r3_part_read_ranges, sift_r3_part_read_section, sift_r3_part_read_section_bytes,
    sift_r3_part_read_section_kept, sift_r3_part_read_section_prefix, sift_r3_part_section_length,
    sift_r3_part_view_section,
};
use crate::r3_f2_gp_ffi::f2_part_ffi::wide::{
    sift_r3_wide_check, sift_r3_wide_prefetch_pages, sift_r3_wide_read_bytes,
};
use crate::r3_f2_gp_ffi::gbuf_ffi::CByteRange;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_read_phys_bytes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_read_phys_bytes(
    rel: *mut c_void,
    part: *const c_void,
    phys_off: u64,
    len: u64,
    dst: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_part_read_phys_bytes(rel, part, phys_off, len, dst, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_read_bytes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_read_bytes(
    rel: *mut c_void,
    part: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_part_read_bytes(rel, part, off, len, dst, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_read_ranges`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_read_ranges(
    rel: *mut c_void,
    part: *const c_void,
    ranges: *const CByteRange,
    n: c_int,
    dst_base: *mut c_char,
    mode: c_int,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_part_read_ranges(rel, part, ranges, n, dst_base, mode, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_section_length`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_section_length(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
) -> u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0u64, |l, eb| {
            sift_r3_part_section_length(rel, part, sec, l, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_read_section`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_read_section(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    len: *mut u64,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |p, eb| {
            sift_r3_part_read_section(rel, part, tag, len, p, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_view_section`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_view_section(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
) -> *const c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null(), |p, eb| {
            sift_r3_part_view_section(rel, part, sec, p, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_read_section_prefix`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_read_section_prefix(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    len: u64,
    dst: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_part_read_section_prefix(rel, part, sec, len, dst, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_read_section_bytes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_read_section_bytes(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_part_read_section_bytes(rel, part, sec, off, len, dst, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_read_section_kept`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_read_section_kept(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    cx: *mut c_void,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |p, eb| {
            sift_r3_part_read_section_kept(rel, part, sec, off, len, cx, p, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_part_blocks`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_blocks(part: *const c_void, n: *mut c_int) -> *mut CExtent {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |e, eb| {
            sift_r3_part_blocks(part, n, e, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_wide_read_bytes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wide_read_bytes(
    rel: *mut c_void,
    part: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_wide_read_bytes(rel, part, off, len, dst, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_wide_prefetch_pages`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wide_prefetch_pages(
    rel: *mut c_void,
    part: *const c_void,
    spans: *const [u32; 2],
    nspans: c_int,
    want: *const bool,
    want_tids: bool,
    pages_out: *mut u64,
    max_pages: u32,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0u32, |r, eb| {
            sift_r3_wide_prefetch_pages(
                rel, part, spans, nspans, want, want_tids, pages_out, max_pages, r, eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_wide_check`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wide_check(rel: *mut c_void, part: *const c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(rel, |eb| sift_r3_wide_check(rel, part, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_write`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_write(
    rel: *mut c_void,
    input: *const crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CPartIn,
) -> crate::f2d_storage_ffi::abi::CPartDesc {
    // SAFETY: `CPartDesc` is POD; `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, core::mem::zeroed(), |d, eb| {
            super::format_exports::sift_r3_part_write(rel, input, d, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_in_memory`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_in_memory(
    rel: *mut c_void,
    input: *const crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CPartIn,
    d: *mut crate::f2d_storage_ffi::abi::CPartDesc,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |p, eb| {
            super::sift_r3_part_in_memory(rel, input, d, p, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_open_desc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_open_desc(
    rel: *mut c_void,
    d: *const crate::f2d_storage_ffi::abi::CPartDesc,
    part_id: u32,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |p, eb| {
            super::sift_r3_part_open_desc(rel, d, part_id, p, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_move_tail_guarded`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_move_tail_guarded(
    rel: *mut c_void,
    part: *const c_void,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
    guard: *mut c_void,
) -> super::format_abi::CPartMove {
    // SAFETY: `CPartMove` is POD; `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, core::mem::zeroed(), |mv, eb| {
            super::sift_r3_part_move_tail_guarded(rel, part, cut, to, nto, guard, mv, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_move_tail`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_move_tail(
    rel: *mut c_void,
    part: *const c_void,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
) -> super::format_abi::CPartMove {
    // SAFETY: delegates to `sift_part_move_tail_guarded` with null `guard`.
    unsafe { sift_part_move_tail_guarded(rel, part, cut, to, nto, ptr::null_mut()) }
}
