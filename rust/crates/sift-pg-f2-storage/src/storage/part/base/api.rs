use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};
use crate::f2::storage::l0::gbuf::CByteRange;
use crate::f2::storage::part::base::CSecDirEntry;
use crate::f2::storage::part::base::read::{
    sift_r3_part_blocks, sift_r3_part_read_bytes, sift_r3_part_read_ranges,
    sift_r3_part_read_section, sift_r3_part_read_section_bytes, sift_r3_part_read_section_prefix,
    sift_r3_part_section_length, sift_r3_part_view_section,
};
use crate::f2::storage::part::base::wide::sift_r3_wide_read_bytes;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
pub unsafe extern "C" fn sift_part_read_bytes(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_r3_part_read_bytes(rel, part, off, len, dst)
        });
    }
}
pub unsafe extern "C" fn sift_part_read_ranges(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    ranges: *const CByteRange,
    n: c_int,
    dst_base: *mut c_char,
    mode: c_int,
) {
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_part_read_ranges(rel, part, ranges, n, dst_base, mode, eb)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_section_length(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
) -> u64 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, 0u64, |l| {
            sift_r3_part_section_length(rel, part, sec, l)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_read_section(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
    len: *mut u64,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |p, eb| {
            sift_r3_part_read_section(rel, part, tag, len, p, eb)
        })
    }
}
pub unsafe extern "C" fn sift_part_view_section(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
) -> *const c_void {
    unsafe {
        pg_result_out(rel, ptr::null(), |p| {
            sift_r3_part_view_section(rel, part, sec, p)
        })
    }
}
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_read_section_prefix`.
pub unsafe fn sift_part_read_section_prefix(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    len: u64,
    dst: *mut c_void,
) {
    unsafe {
        pg_result(rel, || {
            sift_r3_part_read_section_prefix(rel, part, sec, len, dst)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_read_section_bytes(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_r3_part_read_section_bytes(rel, part, sec, off, len, dst, eb)
        });
    }
}
pub unsafe extern "C" fn sift_part_blocks(
    part: *const sift_pg_col::host::types::CSiftPart,
    n: *mut c_int,
) -> *mut CExtent {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), ptr::null_mut(), |e| {
            sift_r3_part_blocks(part, n, e)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wide_read_bytes(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_r3_wide_read_bytes(rel, part, off, len, dst)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_write(
    rel: *mut sift_abi::HostRel,
    input: *const crate::f2::storage::granule::part::write_abi::CPartIn,
) -> crate::f2::storage::abi::base::CPartDesc {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, core::mem::zeroed(), |d| {
            super::format_exports::sift_r3_part_write(rel, input, d)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_in_memory(
    rel: *mut sift_abi::HostRel,
    input: *const crate::f2::storage::granule::part::write_abi::CPartIn,
    d: *mut crate::f2::storage::abi::base::CPartDesc,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, ptr::null_mut(), |p| {
            super::sift_r3_part_in_memory(rel, input, d, p)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_open_desc(
    rel: *mut sift_abi::HostRel,
    d: *const crate::f2::storage::abi::base::CPartDesc,
    part_id: u32,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |p, eb| {
            super::sift_r3_part_open_desc(rel, d, part_id, p, eb)
        })
    }
}
pub unsafe fn sift_part_move_tail_guarded(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
    guard: *mut sift_abi::HostBuildGuard,
) -> super::format_abi::CPartMove {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, core::mem::zeroed(), |mv| {
            super::sift_r3_part_move_tail_guarded(rel, part, cut, to, nto, guard, mv)
        })
    }
}
pub unsafe fn sift_part_move_tail(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
) -> super::format_abi::CPartMove {
    unsafe { sift_part_move_tail_guarded(rel, part, cut, to, nto, ptr::null_mut()) }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_part_base_api: sift_pg_base::FnTable<3> =
    sift_pg_base::FnTable([
        sift_part_blocks as *const ::core::ffi::c_void,
        sift_part_read_bytes as *const ::core::ffi::c_void,
        sift_part_read_ranges as *const ::core::ffi::c_void,
    ]);
