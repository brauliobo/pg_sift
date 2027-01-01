/// Planner key arrays for one lazy index-key match.
pub struct MatchIndexKeysPtrs<F> {
    pub indnkeyatts: usize,
    pub offset: usize,
    pub indkey: *const i16,
    pub indcollation: *const u32,
    pub key_attnum: *const i16,
    pub key_typid: *const u32,
    pub key_coll: *const u32,
    pub idx_col: *mut i16,
    pub eq_proc: *mut u32,
    pub nkeys: usize,
    pub resolve_eq: F,
}

impl<F> core::fmt::Debug for MatchIndexKeysPtrs<F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MatchIndexKeysPtrs").field("nkeys", &self.nkeys).finish_non_exhaustive()
    }
}

/// Matches join keys against index columns from the planner's key arrays.
///
/// # Safety
/// Each pointer covers the length its count names, or is null when that count is 0.
pub unsafe fn match_index_keys_ptrs<F>(args: MatchIndexKeysPtrs<F>) -> bool
where
    F: FnMut(usize, u32) -> u32,
{
    let MatchIndexKeysPtrs {
        indnkeyatts,
        offset,
        indkey,
        indcollation,
        key_attnum,
        key_typid,
        key_coll,
        idx_col,
        eq_proc,
        nkeys,
        resolve_eq,
        ..
    } = args;
    unsafe {
        sift_agg_exec::star_lazy_index::match_index_keys_at(
            indnkeyatts,
            offset,
            crate::guard::opt_slice(indkey, indnkeyatts),
            crate::guard::opt_slice(indcollation, indnkeyatts),
            crate::guard::opt_slice(key_attnum, nkeys),
            crate::guard::opt_slice(key_typid, nkeys),
            crate::guard::opt_slice(key_coll, nkeys),
            crate::guard::opt_slice_mut(idx_col, nkeys),
            crate::guard::opt_slice_mut(eq_proc, nkeys),
            resolve_eq,
        )
    }
}
