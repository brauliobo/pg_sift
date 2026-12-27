use super::*;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_close(c: *mut CChunk) {
    if !c.is_null() {
        chunk_close_impl(unsafe { &mut *c });
    }
}
pub unsafe fn sift_chunk_release_strs(c: *mut CChunk) {
    if !c.is_null() {
        chunk_release_strs_impl(unsafe { &mut *c });
    }
}
pub unsafe fn sift_chunk_rank_advance(
    c: *const CChunk,
    cur_word: &mut c_int,
    cur_rank: &mut c_int,
    target_row: c_int,
) -> c_int {
    chunk_rank_advance_impl(unsafe { &*c }, &mut *cur_word, &mut *cur_rank, target_row)
}
pub unsafe fn sift_chunk_rank(c: *const CChunk, row: c_int) -> c_int {
    chunk_rank_impl(unsafe { &*c }, row)
}
pub unsafe fn sift_str_own_free(own: *mut CStrOwn) {
    unsafe {
        if own.is_null() {
            return;
        }
        let o = &mut *own;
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
pub unsafe fn sift_r3_chunk_validity_len(
    rf: *const CChunkRef,
    nrows: c_int,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let l = chunk_validity_len_impl(&*rf, nrows)?;
        *out = l;
        Ok(())
    }
}
pub unsafe fn sift_r3_chunk_nonnull_rows(
    rf: *const CChunkRef,
    p: *const c_char,
    len: u32,
    nrows: c_int,
    out: *mut u16,
    cap: u16,
    out_cnt: *mut u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = chunk_nonnull_rows_impl(&*rf, p, len, nrows, out, cap)?;
        *out_cnt = n;
        Ok(())
    }
}
pub unsafe fn sift_r3_granule_nonnull_rows(
    v: *const CGranuleView,
    col: c_int,
    out: *mut u16,
    cap: u16,
    out_cnt: *mut u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = granule_nonnull_rows_impl(&*v, col, out, cap)?;
        *out_cnt = n;
        Ok(())
    }
}
pub unsafe fn sift_r3_chunk_exc_mask(
    c: *const CChunk,
    out: *mut *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let m = chunk_exc_mask_impl(&*c)?;
                *out = m;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub(crate) unsafe fn sift_r3_cc_blob_open(
    p: *const c_char,
    avail: u32,
    nvals: u32,
    whole: *mut u32,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut w = 0u32;
    let cc = cc_blob_open_impl(p, avail, nvals, Some(&mut w))?;
    unsafe {
        sift_pg_base::guard::write_opt(whole, w);
        *out = cc;
    }
    Ok(())
}
pub unsafe fn sift_r3_cc_blob_ints(
    p: *const c_char,
    avail: u32,
    nvals: u32,
    k0: c_int,
    k1: c_int,
    out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    cc_blob_ints_impl(p, avail, nvals, k0, k1, out)
}
pub unsafe fn sift_r3_chunk_ints(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    chunk_ints_impl(unsafe { &*c }, k0, k1, out)
}
pub(crate) unsafe fn sift_r3_chunk_ints_sel(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    chunk_ints_sel_impl(unsafe { &*c }, idx, m, out)
}
pub unsafe fn sift_r3_chunk_f8(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut f64,
) -> Result<(), sift_host::SiftError> {
    chunk_f8_impl(unsafe { &*c }, k0, k1, out)
}
pub unsafe fn sift_r3_chunk_f8_sel(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || chunk_f8_sel_impl(&*c, idx, m, out);
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe fn sift_r3_chunk_dict(
    c: *const CChunk,
    d: *mut CGranuleDict,
    codes: *mut *const c_char,
    codes_len: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { chunk_dict_impl(&*c, &mut *d, &mut *codes, &mut *codes_len) }
}
pub unsafe fn sift_r3_chunk_strs_own(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    own: *mut CStrOwn,
) -> Result<(), sift_host::SiftError> {
    chunk_strs_own_impl(unsafe { &*c }, k0, k1, p, len, own)
}
pub(crate) unsafe fn sift_r3_chunk_fixed16_sel(
    c: *const CChunk,
    idx: *const u32,
    n: c_int,
    p: *mut *const c_char,
    len: *mut u32,
) -> Result<(), sift_host::SiftError> {
    chunk_fixed16_sel_impl(unsafe { &*c }, idx, n, p, len)
}
pub(crate) unsafe fn sift_r3_chunk_str_one(
    c: *const CChunk,
    k: c_int,
    p: *mut *const c_char,
    len: *mut u32,
) -> Result<(), sift_host::SiftError> {
    chunk_str_one_impl(unsafe { &*c }, k, p, len)
}
#[inline]
pub(crate) unsafe fn run_in_arena<F>(
    a: *mut CArena,
    err: *mut CArenaErr,
    rewind: bool,
    f: F,
) -> bool
where
    F: FnOnce(&mut SiftErrBuf) -> SiftStatus,
{
    unsafe {
        let mark = (*a).used;
        let mut sc = CArenaScope {
            arena: ptr::null_mut(),
            err: ptr::null_mut(),
            prev: ptr::null_mut(),
            jmp: ptr::null_mut(),
        };
        let mut eb = SiftErrBuf::default();
        sift_r3_arena_enter(&mut sc, a, err);
        let st = f(&mut eb);
        if st == SiftStatus::Ok && rewind {
            (*a).used = mark;
        }
        sift_r3_arena_leave(&mut sc);
        if st != SiftStatus::Ok {
            sift_r3_arena_fill_err(err, st, &eb);
            return false;
        }
        true
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_open_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    idx: c_int,
    c: *mut CChunk,
) -> bool {
    unsafe {
        run_in_arena(a, err, false, |eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_r3_chunk_open(v, idx, c))
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_close_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    c: *mut CChunk,
) -> bool {
    unsafe {
        run_in_arena(a, err, false, |_eb| {
            sift_chunk_close(c);
            SiftStatus::Ok
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_ints_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    out: *mut i64,
    isnull: *mut bool,
) -> bool {
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_granule_ints(v, col, out, isnull))
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_f8_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    out: *mut f64,
    isnull: *mut bool,
) -> bool {
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_granule_f8(v, col, out, isnull))
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_strs_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    out: *mut CStrCell,
) -> bool {
    unsafe {
        run_in_arena(a, err, false, |eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_granule_strs_range(v, col, 0, 0, true, out))
        })
    }
}
#[unsafe(no_mangle)]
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
    unsafe {
        run_in_arena(a, err, false, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_granule_str_codes_cap(v, col, codes, 0, isnull, dict, coded)
            })
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_tags_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    tag: *mut u8,
) -> bool {
    let mut n = 0;
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_granule_tags(v, col, tag, &mut n))
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_chunk_len_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    len: *mut c_int,
) -> bool {
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_granule_chunk_len(v, col, len))
        })
    }
}
#[unsafe(no_mangle)]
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
        run_in_arena(a, err, true, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_r3_granule_nonnull_rows(v, col, out, cap, count)
            })
        })
    }
}
#[unsafe(no_mangle)]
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
        run_in_arena(a, err, true, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_granule_point_ints(v, col, rows, nrows, out, isnull)
            })
        })
    }
}
#[unsafe(no_mangle)]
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
        run_in_arena(a, err, true, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_granule_point_f8(v, col, rows, nrows, out, isnull)
            })
        })
    }
}
#[unsafe(no_mangle)]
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
        run_in_arena(a, err, false, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_granule_point_strs(v, col, rows, nrows, out)
            })
        })
    }
}
#[unsafe(no_mangle)]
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
        run_in_arena(a, err, false, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_granule_point_str_codes(v, col, rows, nrows, codes, isnull, dict, coded)
            })
        })
    }
}
#[unsafe(no_mangle)]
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
    unsafe {
        run_in_arena(a, err, false, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_granule_point_str(v, col, row, p, len, valid)
            })
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_point_tag_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    tag: *mut u8,
) -> bool {
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_granule_point_tag(v, col, row, tag))
        })
    }
}
