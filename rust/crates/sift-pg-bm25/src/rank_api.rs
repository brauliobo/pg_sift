use crate::eval_abi::CSiftPlan;
use crate::host::{own_box, unwrap_or_raise};
use crate::parallel::CSiftPar;
use crate::rank::rank_end;
use crate::rank_abi::RankHandle;
use crate::rank_bounds::{rank_begin, rank_parallel};
use crate::rank_search::{rank_dead_tid, rank_feedback, rank_max_score, rank_next, rank_reopen};
use crate::seg_abi::CItemPointerData;
use core::ffi::c_void;
use sift_host::SiftError;
crate::bm25_c_api! {
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_rank_begin<'a>(
        plan: *mut CSiftPlan,
        k: i64,
        verify: Option<
            unsafe extern "C" fn(*mut c_void, *mut CItemPointerData, bool, *mut *mut sift_abi::handles::Varlena) -> bool,
        >,
        arg: *mut c_void,
    ) -> *mut RankHandle<'a> {
        unwrap_or_raise((|| -> Result<_, SiftError> {
            let rank = rank_begin(&mut *plan, k, crate::count::Verifier { callback: verify, arg })?;
            let verification = rank.verification.clone();
            own_box((*plan).mcxt.as_ref(), RankHandle { search: Some(rank), verification })
        })()) as *mut RankHandle<'a>
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_rank_end(r: *mut RankHandle<'_>) {
        if let Some(rank) = (*r).search.take() {
            rank_end(rank);
        }
    }
    pub unsafe extern "C" fn sift_rank_parallel(r: *mut RankHandle<'_>, par: *const CSiftPar) {
        unwrap_or_raise(rank_parallel(active(&mut (*r).search), &*par));
    }
    pub unsafe extern "C" fn sift_rank_dead_tid(r: *mut RankHandle<'_>, tid: *mut CItemPointerData) {
        unwrap_or_raise(rank_dead_tid(&(*r).verification, *tid));
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_rank_next(r: *mut RankHandle<'_>, tid: *mut CItemPointerData, score: *mut f32) -> bool {
        let Some((next, value)) = unwrap_or_raise(rank_next(active(&mut (*r).search))) else {
            return false;
        };
        *tid = next;
        *score = value;
        true
    }
}
fn ended() -> SiftError {
    SiftError::invariant("sift: ranked search has ended")
}
fn active<'c, 'p>(
    search: &'c mut Option<crate::host::ContextBox<crate::rank_abi::Ranker<'p>>>,
) -> &'c mut crate::rank_abi::Ranker<'p> {
    unwrap_or_raise(search.as_deref_mut().ok_or_else(ended))
}
pub fn sift_rank_ties(r: &mut RankHandle<'_>) {
    active(&mut r.search).ties = true;
}
pub fn sift_rank_tied(r: &RankHandle<'_>) -> bool {
    unwrap_or_raise(r.search.as_deref().ok_or_else(ended)).ties
}
pub fn sift_rank_group_floor(r: &mut RankHandle<'_>, cell: &mut f32) {
    active(&mut r.search).group_floor = core::ptr::from_mut(cell);
}
pub fn sift_rank_reopen(r: &mut RankHandle<'_>) {
    rank_reopen(active(&mut r.search));
}
pub fn sift_rank_feedback(r: &mut RankHandle<'_>, read: i64, kept: i64, want: i64) {
    rank_feedback(active(&mut r.search), read, kept, want);
}
pub fn sift_rank_max_score(r: &mut RankHandle<'_>) -> f32 {
    unwrap_or_raise(rank_max_score(active(&mut r.search)))
}
