#![cfg(feature = "host-pg")]

#[macro_use]
#[path = "../../sift-ffi/tests/common/no_files.rs"]
mod no_files;
#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;
#[path = "../../sift-ffi/tests/common/try_call.rs"]
mod try_call;

use sift_pg_f2_scope_maint::cube::abi::Section;

#[unsafe(export_name = "temp_file_limit")]
static TEMP_FILE_LIMIT: i32 = 0;

#[link(name = "lz4")]
#[link(name = "zstd")]
unsafe extern "C" {}

unreachable_functions! {
    MemoryContextMemAllocated
    enlargeStringInfo
    sift_host_check_interrupts
    sift_host_interrupt_pending
    sift_host_alloc
    sift_host_free
    sift_host_realloc
}

#[unsafe(no_mangle)]
extern "C" fn sift_pg_cube_read_f2a_phase_visit(_phase: u32) {}

#[unsafe(no_mangle)]
extern "C" fn sift_host_codec_context() -> *mut sift_abi::HostMemCtx {
    core::ptr::null_mut()
}

#[test]
fn untimed_contribution_preserves_excluded_rows_without_day_blocks() {
    use sift_pg_f2_scope_maint::cube::abi::{SiftScopeCubeAccC, SiftScopeMonthTableC, SiftScopePartContribBlobHdrC};
    use sift_pg_f2_scope_maint::cube::part_contrib_codec::sift_rs_f2a_pcontrib_encode;

    let all = SiftScopeCubeAccC { row_count: 3, ..Default::default() };
    let excluded = SiftScopeCubeAccC { row_count: 1, ..Default::default() };
    let mut months = SiftScopeMonthTableC::default();
    for include in [false, true] {
        let mut bytes = Vec::new();
        let excl = include.then_some((&excluded, &mut months, None));
        unsafe { sift_rs_f2a_pcontrib_encode(&all, None, None, excl, &mut bytes) }.unwrap();
        let hdr: SiftScopePartContribBlobHdrC = Section::from(bytes.as_slice()).read(0).unwrap();
        assert!(hdr.all_len > 0);
        assert_eq!((hdr.nmonths, hdr.months_len, hdr.days_len, hdr.flags), (0, 0, 0, 0));
        assert_eq!(hdr.excl_len > 0, include);
        assert_eq!(bytes.len(), size_of_val(&hdr) + (hdr.all_len + hdr.excl_len) as usize);
    }
}
