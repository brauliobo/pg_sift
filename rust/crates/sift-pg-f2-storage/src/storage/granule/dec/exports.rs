use super::*;
pub unsafe extern "C" fn sift_chunk_close(c: *mut CChunk) {
    if !c.is_null() {
        chunk_close_impl(unsafe { &mut *c });
    }
}
pub fn sift_chunk_release_strs(c: &mut CChunk) {
    chunk_release_strs_impl(c);
}
pub fn sift_chunk_rank_advance(c: &CChunk, cur_word: &mut c_int, cur_rank: &mut c_int, target_row: c_int) -> c_int {
    chunk_rank_advance_impl(c, &mut *cur_word, &mut *cur_rank, target_row)
}
pub fn sift_chunk_rank(c: &CChunk, row: c_int) -> c_int {
    chunk_rank_impl(c, row)
}
pub fn sift_str_own_free(o: &mut CStrOwn) {
    unsafe {
        for slot in &mut o.a {
            scope_free(*slot);
            *slot = ptr::null_mut();
        }
    }
}
pub unsafe fn sift_r3_chunk_open(
    v: *const CGranuleView,
    idx: c_int,
    c: *mut CChunk,
) -> Result<(), sift_host::SiftError> {
    unsafe { chunk_open_impl(&*v, idx, &mut *c) }
}
pub unsafe fn sift_r3_chunk_strs_own(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    own: *mut CStrOwn,
) -> Result<(), sift_host::SiftError> {
    let n = (k1 - k0).max(0) as usize;
    let ptrs = p.cast::<core::mem::MaybeUninit<*const c_char>>();
    let lens = len.cast::<core::mem::MaybeUninit<u32>>();
    unsafe {
        chunk_strs_own_impl(
            &*c,
            k0,
            k1,
            sift_pg_base::guard::opt_slice_mut(ptrs, n),
            sift_pg_base::guard::opt_slice_mut(lens, n),
            own.as_mut(),
        )
    }
}
#[inline]
pub(crate) unsafe fn run_in_arena<F>(a: *mut CArena, err: *mut CArenaErr, rewind: bool, f: F) -> bool
where
    F: FnOnce() -> Result<(), sift_host::SiftError>,
{
    unsafe {
        let mark = (&*a).used;
        let mut sc =
            CArenaScope { arena: ptr::null_mut(), err: ptr::null_mut(), prev: ptr::null_mut(), jmp: ptr::null_mut() };
        let mut eb = SiftErrBuf::default();
        sift_r3_arena_enter(&mut sc, a, err);
        let st = sift_pg_base::guard::run_ffi(&mut eb, f);
        if st == SiftStatus::Ok && rewind {
            let arena = &mut *a;
            arena.used = mark;
        }
        sift_r3_arena_leave(&mut sc);
        if st != SiftStatus::Ok {
            sift_r3_arena_fill_err(err, st, &eb);
            return false;
        }
        true
    }
}
/// The rows of the column in this granule, or its elements.
unsafe fn chunk_values(v: &CGranuleView, col: c_int) -> Result<usize, sift_host::SiftError> {
    let mut len = 0;
    unsafe { sift_rs_granule_chunk_len(v, col, &mut len) }?;
    Ok(len.max(0) as usize)
}
pub unsafe extern "C" fn sift_chunk_open_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    idx: c_int,
    c: *mut CChunk,
) -> bool {
    unsafe { run_in_arena(a, err, false, || sift_r3_chunk_open(v, idx, c)) }
}
pub unsafe extern "C" fn sift_chunk_close_a(a: *mut CArena, err: *mut CArenaErr, c: *mut CChunk) -> bool {
    unsafe {
        run_in_arena(a, err, false, || {
            sift_chunk_close(c);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_granule_ints_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    out: *mut i64,
    isnull: *mut bool,
) -> bool {
    unsafe {
        run_in_arena(a, err, true, || {
            let mut len = 0;
            sift_rs_granule_chunk_len(&*v, col, &mut len)?;
            let len = len.max(0) as usize;
            let (out, isnull) =
                (sift_pg_base::guard::opt_slice_mut(out, len), sift_pg_base::guard::opt_slice_mut(isnull, len));
            sift_rs_granule_ints(&*v, col, out, isnull)
        })
    }
}
pub unsafe extern "C" fn sift_granule_f8_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    out: *mut f64,
    isnull: *mut bool,
) -> bool {
    unsafe {
        run_in_arena(a, err, true, || {
            let mut len = 0;
            sift_rs_granule_chunk_len(&*v, col, &mut len)?;
            let len = len.max(0) as usize;
            let (out, isnull) =
                (sift_pg_base::guard::opt_slice_mut(out, len), sift_pg_base::guard::opt_slice_mut(isnull, len));
            sift_rs_granule_f8(&*v, col, out, isnull)
        })
    }
}
pub unsafe extern "C" fn sift_granule_strs_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    out: *mut CStrCell,
) -> bool {
    unsafe {
        run_in_arena(a, err, false, || {
            let out = sift_pg_base::guard::opt_slice_mut(out, chunk_values(&*v, col)?);
            sift_rs_granule_strs_range(&*v, col, 0, 0, true, out)
        })
    }
}
pub unsafe extern "C" fn sift_granule_str_codes_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    codes: *mut u32,
    isnull: *mut bool,
    dict: *mut CGranuleDict,
    coded: *mut bool,
) -> bool {
    unsafe { run_in_arena(a, err, false, || sift_rs_granule_str_codes_cap(v, col, codes, 0, isnull, dict, coded)) }
}
pub unsafe extern "C" fn sift_granule_tags_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    tag: *mut u8,
) -> bool {
    unsafe {
        run_in_arena(a, err, true, || {
            let tag = sift_pg_base::guard::opt_slice_mut(tag, chunk_values(&*v, col)?);
            sift_rs_granule_tags(&*v, col, tag).map(drop)
        })
    }
}
pub unsafe extern "C" fn sift_granule_chunk_len_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    len: *mut c_int,
) -> bool {
    unsafe { run_in_arena(a, err, true, || sift_rs_granule_chunk_len(&*v, col, &mut *len)) }
}
pub unsafe extern "C" fn sift_granule_nonnull_rows_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    out: *mut u16,
    cap: u16,
    count: *mut u16,
) -> bool {
    unsafe {
        run_in_arena(a, err, true, || {
            *count = granule_nonnull_rows_impl(&*v, col, sift_pg_base::guard::opt_slice_mut(out, usize::from(cap)))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_granule_point_ints_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut i64,
    isnull: *mut bool,
) -> bool {
    unsafe {
        run_in_arena(a, err, true, || {
            sift_rs_granule_point_ints(
                &*v,
                col,
                sift_pg_base::guard::opt_slice(rows, usize::from(nrows)),
                sift_pg_base::guard::opt_slice_mut(out, usize::from(nrows)),
                sift_pg_base::guard::opt_slice_mut(isnull, usize::from(nrows)),
            )
        })
    }
}
pub unsafe extern "C" fn sift_granule_point_f8_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut f64,
    isnull: *mut bool,
) -> bool {
    unsafe {
        run_in_arena(a, err, true, || {
            sift_rs_granule_point_f8(
                &*v,
                col,
                sift_pg_base::guard::opt_slice(rows, usize::from(nrows)),
                sift_pg_base::guard::opt_slice_mut(out, usize::from(nrows)),
                sift_pg_base::guard::opt_slice_mut(isnull, usize::from(nrows)),
            )
        })
    }
}
pub unsafe extern "C" fn sift_granule_point_strs_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    out: *mut CStrCell,
) -> bool {
    unsafe {
        run_in_arena(a, err, false, || {
            sift_rs_granule_point_strs(
                &*v,
                col,
                sift_pg_base::guard::opt_slice(rows, usize::from(nrows)),
                sift_pg_base::guard::opt_slice_mut(out, usize::from(nrows)),
            )
        })
    }
}
pub unsafe extern "C" fn sift_granule_point_str_codes_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    rows: *const u16,
    nrows: u16,
    codes: *mut u32,
    isnull: *mut bool,
    dict: *mut CGranuleDict,
    coded: *mut bool,
) -> bool {
    unsafe {
        run_in_arena(a, err, false, || {
            sift_rs_granule_point_str_codes(SiftRsGranulePointStrCodesArgs {
                v,
                col,
                rows,
                nrows,
                codes,
                isnull,
                dict,
                coded_out: coded,
            })
        })
    }
}
pub unsafe extern "C" fn sift_granule_point_str_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    p: *mut *const c_char,
    len: *mut u32,
    valid: *mut bool,
) -> bool {
    unsafe { run_in_arena(a, err, false, || sift_rs_granule_point_str(v, col, row, p, len, valid)) }
}
pub unsafe extern "C" fn sift_granule_point_tag_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    tag: *mut u8,
) -> bool {
    unsafe { run_in_arena(a, err, true, || sift_rs_granule_point_tag(&*v, col, row, &mut *tag)) }
}
