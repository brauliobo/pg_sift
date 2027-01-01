use super::seg_abi::{
    CSiftFieldDlTrailer, CSiftScoreRef, CSiftSegHeaderData, CSiftSpoolPool, SIFT_ATTR_MAXCOLS, SIFT_MAX_TERM_BYTES,
    SIFT_SB_PAGES,
};
use crate::runs::RunSpool;
use crate::seg_abi::PageMask;
use core::ptr::NonNull;
use sift_abi::handles::SiftSpoolArena;

use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
mod attrs;
mod docs;
pub(crate) use docs::{add_docs, configure_columns};
mod sb;
mod terms;
pub use docs::{sift_rs_r3_segw_begin, sift_rs_r3_segw_fields, sift_rs_r3_segw_finish_docs};
use sb::score_ref_of;
#[cfg(feature = "host-pg")]
pub(crate) use terms::receive_term;
pub use terms::{
    RangeSink, sift_rs_r3_segw_finish, sift_segw_adopt_fst, sift_segw_adopt_range, sift_segw_begin_range,
    sift_segw_range_entry,
};
pub(crate) use terms::{begin_term, end_term};
pub(super) const OFFMASK_BYTES: usize = SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * size_of::<u64>();
#[repr(C)]
#[derive(Debug)]
pub(super) struct CSiftAttrInput {
    pub(super) rows: Option<RunSpool>,
    pub(super) lo: i64,
    pub(super) hi: i64,
    pub(super) unknown: bool,
}
/// The slots of the superblock that takes documents; `fdl` is empty without field lengths.
#[repr(C)]
#[derive(Debug)]
pub(super) struct DocSlots<'cx> {
    pub(super) offmask: &'cx mut [u64],
    pub(super) dl: &'cx mut [u16],
    pub(super) fdl: &'cx mut [u16],
}
pub(super) fn docs_finished() -> SiftError {
    SiftError::invariant("sift: segment docs are finished")
}
/// The spool of a writer field, which is open until its contents are written.
pub(super) fn opened(spool: &Option<RunSpool>) -> Result<&RunSpool, SiftError> {
    spool.as_ref().ok_or_else(|| SiftError::invariant("sift: segment writer spool is closed"))
}
/// The spool of a writer field, for the step that consumes it.
pub(super) fn taken(spool: &mut Option<RunSpool>) -> Result<RunSpool, SiftError> {
    spool.take().ok_or_else(|| SiftError::invariant("sift: segment writer spool is closed"))
}
#[derive(Debug)]
pub struct CSiftSegmentWriter<'cx> {
    pub(super) wt: *mut sift_abi::HostWriteTarget,
    pub(super) seg_gen: u64,
    pub(super) mcxt: Option<&'cx sift_abi::HostMemCtx>,
    pub(super) sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    pub(super) rf: CSiftScoreRef,
    #[cfg(feature = "host-pg")]
    pub(crate) progress: Option<crate::index_access::build::WriteProgress>,
    pub(super) reported_docs: u64,
    pub(super) ndocs: u64,
    pub(super) sum_dl: u64,
    pub(super) last: u64,
    pub(super) positions: bool,
    pub(super) spool_bytes: usize,
    pub(super) sb: u32,
    pub(super) sb_ndocs: u32,
    pub(super) sb_maxdl: u16,
    pub(super) pagemask: PageMask,
    pub(super) maxoff: [u16; SIFT_SB_PAGES],
    pub(super) rowstart: [u32; SIFT_SB_PAGES],
    pub(super) nslots: u32,
    pub(super) slotcap: u32,
    pub(super) slots: Option<DocSlots<'cx>>,
    pub(super) sbdir: Option<RunSpool>,
    pub(super) nsb: u32,
    pub(crate) fmt: u8,
    pub(super) liverows: Option<RunSpool>,
    pub(super) reg: Option<RunSpool>,
    pub(super) attr: sift_bm25::segment::attributes::AttributeLayout,
    #[cfg(feature = "host-pg")]
    pub(super) columns: Option<Box<crate::write::TableColumns<'cx>>>,
    pub(super) pool: CSiftSpoolPool,
    pub(super) arena: Option<NonNull<SiftSpoolArena>>,
    pub(super) ain: [CSiftAttrInput; SIFT_ATTR_MAXCOLS],
    pub(super) arecs: [Option<RunSpool>; SIFT_ATTR_MAXCOLS],
    pub(super) adir: Option<RunSpool>,
    pub(super) nf: c_int,
    pub(super) frecs: Option<RunSpool>,
    pub(super) frec_len: u64,
    pub(super) fdir: Option<RunSpool>,
    pub(super) ft: CSiftFieldDlTrailer,
    pub(super) postings_writer: Option<crate::host::ContextBox<crate::postw_api::CSiftPostingWriter>>,
    pub(super) dictionary: Option<crate::dict_api::TermDictionaryWriter>,
    pub(super) term: [u8; SIFT_MAX_TERM_BYTES],
    pub(super) termlen: c_int,
    pub(super) range: Option<&'cx dyn RangeSink>,
    pub(super) postings: u64,
    pub(super) nterms: u64,
    pub(crate) external_fst: bool,
    pub(super) hdr: CSiftSegHeaderData,
}
impl<'cx> CSiftSegmentWriter<'cx> {
    unsafe fn allocate(mcxt: Option<&'cx sift_abi::HostMemCtx>) -> Result<&'cx mut Self, SiftError> {
        unsafe {
            let raw = crate::host::alloc_typed::<Self>(mcxt, 1, true, false)?.as_mut_ptr().cast::<Self>();
            (&raw mut (*raw).postings_writer).write(None);
            (&raw mut (*raw).dictionary).write(None);
            Ok(&mut *raw)
        }
    }
}
pub fn sift_segw_spool(w: &mut CSiftSegmentWriter<'_>, term_bytes: usize) {
    w.spool_bytes = term_bytes;
}
pub unsafe fn sift_segw_use_arena(w: &mut CSiftSegmentWriter<'_>, arena: Option<NonNull<SiftSpoolArena>>) {
    w.arena = arena;
}
pub fn sift_segw_score_ref(w: &CSiftSegmentWriter<'_>) -> CSiftScoreRef {
    score_ref_of(w)
}
pub fn sift_segw_range_terms(w: &CSiftSegmentWriter<'_>) -> u64 {
    w.nterms
}
pub fn sift_segw_range_postings(w: &CSiftSegmentWriter<'_>) -> u64 {
    w.postings
}
