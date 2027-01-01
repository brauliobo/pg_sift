use super::rt::inspect_directory;
use crate::cube::abi::SectionRead;
use crate::scope::store::chunk::cow_plan::{cow_dir_dead_bytes_slice, cow_dir_select_slice};
use crate::scope::store::chunk::tree_opt::sift_rs_f2b_ctree_read;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::pack_open::CSiftManifestScopeRef;
use crate::scope::store::spill_handoff::{
    CSiftHandoffLen, CSiftHandoffReader, CSiftHandoffWriter, sift_rs_f2b_handoff_finish,
    sift_rs_f2b_handoff_reader_close, sift_rs_f2b_handoff_reader_open,
};
use crate::shared::SiftPartDesc;
use core::ffi::c_char;
use sift_abi::HostRel;
use sift_abi::handles::SiftScopeMeta;
use sift_pg_base::pg::frame::global as pg_global;
pub(crate) unsafe fn sift_scope_cow_needs_repack(rel: &HostRel, root: &SiftPartDesc) -> bool {
    unsafe {
        crate::pg_result_val(Some(rel), || {
            inspect_directory(rel, root, |spans| !spans.is_empty() && cow_dir_select_slice(spans, None))
        })
    }
}
pub unsafe extern "C" fn sift_scope_cow_dead_bytes(
    rel: *mut HostRel,
    root: *const sift_pg_base::abi::CSiftPartDesc,
    dead_bytes: *mut u64,
    total_bytes: *mut u64,
) {
    unsafe {
        (*dead_bytes, *total_bytes) =
            crate::pg_result_val(Some(&*rel), || inspect_directory(&*rel, &*root.cast(), cow_dir_dead_bytes_slice));
    }
}
pub unsafe extern "C" fn sift_f2_scope_open_part(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    m: *mut SiftScopeMeta,
    flags: u32,
) -> bool {
    unsafe {
        crate::pg_result_val(Some(&*rel), || {
            super::super::ctree_open_rt::open_summary_part(
                Some(&*rel),
                crate::scope::store::ctree_open_rt::SummaryPart::Borrowed(&*part),
                &mut *m.cast(),
                flags,
            )
        })
    }
}
pub(crate) unsafe fn sift_f2_scope_open_ref(
    rel: &HostRel,
    sref: &CSiftManifestScopeRef,
    m: &mut crate::cube::abi::SiftScopeMetaC,
    flags: u32,
) {
    unsafe {
        crate::pg_try_fn(rel.as_ptr(), || super::super::ctree_open_rt::open_summary_ref(Some(rel), sref, m, flags))
    };
}
impl SectionRead for CScopeChunkReader {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
        unsafe { sift_rs_f2b_ctree_read(self, off, dst) }
    }
}
pub unsafe fn sift_handoff_finish(w: &mut CSiftHandoffWriter) -> CSiftHandoffLen {
    let mut out = CSiftHandoffLen::default();
    unsafe {
        pg_global::result(|| sift_rs_f2b_handoff_finish(&mut *w, &raw mut out));
        out
    }
}
pub unsafe fn sift_handoff_reader_open(
    r: &mut CSiftHandoffReader,
    shm: *mut c_char,
    len: CSiftHandoffLen,
    fs: &mut sift_abi::PgSharedFileSet,
    name: *const c_char,
) {
    unsafe {
        pg_global::result(|| sift_rs_f2b_handoff_reader_open(r, shm.cast(), len, fs, name));
    }
}
pub(crate) unsafe fn sift_handoff_reader_close(r: &mut CSiftHandoffReader) {
    unsafe { pg_global::result(|| sift_rs_f2b_handoff_reader_close(&mut *r)) };
}
