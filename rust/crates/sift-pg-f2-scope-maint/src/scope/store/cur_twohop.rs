use super::abi::{CDerivedLinkHeader, CDerivedRecord};
use core::cell::RefCell;
use sift_abi::ffi::CRelFileLocator;
use sift_f2_scope_store::cur_twohop_exec::{
    JournalStamps, RangeResumeState, ScopeRootRingCache, WatermarkState, journal_stamps_from_meta,
};

type RootCache = ScopeRootRingCache<CDerivedLinkHeader, CDerivedRecord>;

sift_pg_base::pg_backend_local! {
    pub(super) static WATERMARK: RefCell<WatermarkState> = RefCell::new(WatermarkState::default());
    pub(super) static RANGE_RESUME: RefCell<RangeResumeState> = RefCell::new(RangeResumeState::default());
    pub(super) static SCOPE_ROOT_CACHE: RefCell<RootCache> = RefCell::new(RootCache::default());
}

pub(super) fn resolve_stamps(
    loc: CRelFileLocator,
    gen_id: u64,
    meta: &[[u8; 24]],
) -> JournalStamps {
    let stamps = journal_stamps_from_meta(meta);
    WATERMARK.with(|w| w.borrow().resolve_stamps(loc, gen_id, &stamps, meta.len()))
}
