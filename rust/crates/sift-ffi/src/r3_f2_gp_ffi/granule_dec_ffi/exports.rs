//! Submodule `exports` of `granule_dec_ffi`.

use super::*;

// ---- Non-throwing direct C exports (no trampoline needed) ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_close(c: *mut CChunk) {
    if !c.is_null() {
        // SAFETY: caller passes a valid `SiftChunk`.
        chunk_close_impl(unsafe { &mut *c });
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_release_strs(c: *mut CChunk) {
    if !c.is_null() {
        // SAFETY: caller passes a valid `SiftChunk`.
        chunk_release_strs_impl(unsafe { &mut *c });
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_rank_advance(
    c: *const CChunk,
    cur_word: *mut c_int,
    cur_rank: *mut c_int,
    target_row: c_int,
) -> c_int {
    // SAFETY: caller passes valid pointers to opened chunk and cursor state.
    chunk_rank_advance_impl(
        unsafe { &*c },
        unsafe { &mut *cur_word },
        unsafe { &mut *cur_rank },
        target_row,
    )
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_rank(c: *const CChunk, row: c_int) -> c_int {
    // SAFETY: caller passes a valid opened `SiftChunk`.
    chunk_rank_impl(unsafe { &*c }, row)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_str_own_free(own: *mut CStrOwn) {
    if own.is_null() {
        return;
    }
    // SAFETY: caller passes a valid `SiftStrOwn`.
    let o = unsafe { &mut *own };
    for slot in &mut o.a {
        // SAFETY: each non-null pointer in `own.a` was allocated by `sift_alloc`.
        unsafe { scope_free(*slot) };
        *slot = ptr::null_mut();
    }
}

// ---- Throwing entrypoints (invoked via thin C trampolines in r3_granule_pg.c) ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_open_str_inline(
    c: *const CChunk,
    offs: *mut *const u32,
    bytes: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let (o, b) = chunk_open_str_inline_impl(unsafe { &*c })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *offs = o;
            *bytes = b;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_open_str_view(
    c: *const CChunk,
    views: *mut *const c_char,
    heap: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let (vw, hp) = chunk_open_str_view_impl(unsafe { &*c })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *views = vw;
            *heap = hp;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_open(
    v: *const CGranuleView,
    idx: c_int,
    c: *mut CChunk,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid view and output chunk.
        chunk_open_impl(unsafe { &*v }, idx, unsafe { &mut *c })
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_validity_len(
    rf: *const CChunkRef,
    nrows: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid chunk ref and output pointer.
        let l = chunk_validity_len_impl(unsafe { &*rf }, nrows)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = l };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_nonnull_rows(
    rf: *const CChunkRef,
    p: *const c_char,
    len: u32,
    nrows: c_int,
    out: *mut u16,
    cap: u16,
    out_cnt: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let n = chunk_nonnull_rows_impl(unsafe { &*rf }, p, len, nrows, out, cap)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_cnt = n };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_granule_nonnull_rows(
    v: *const CGranuleView,
    col: c_int,
    out: *mut u16,
    cap: u16,
    out_cnt: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid view and output buffer.
        let n = granule_nonnull_rows_impl(unsafe { &*v }, col, out, cap)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_cnt = n };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_exc_mask(
    c: *const CChunk,
    out: *mut *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid chunk and output pointer.
        let m = chunk_exc_mask_impl(unsafe { &*c })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = m };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_cc_blob_open(
    p: *const c_char,
    avail: u32,
    nvals: u32,
    whole: *mut u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut w = 0u32;
        let cc = cc_blob_open_impl(p, avail, nvals, Some(&mut w))?;
        // SAFETY: `out` is valid; `whole` is optional.
        unsafe {
            if !whole.is_null() {
                *whole = w;
            }
            *out = cc;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_cc_blob_ints(
    p: *const c_char,
    avail: u32,
    nvals: u32,
    k0: c_int,
    k1: c_int,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, { cc_blob_ints_impl(p, avail, nvals, k0, k1, out) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_ints(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid chunk and output buffer.
        chunk_ints_impl(unsafe { &*c }, k0, k1, out)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_cc_open(
    c: *const CChunk,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid chunk and output pointer.
        let cc = chunk_cc_open_impl(unsafe { &*c })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = cc };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_ints_sel(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid chunk, indices, and output buffer.
        chunk_ints_sel_impl(unsafe { &*c }, idx, m, out)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_f8(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid chunk and output buffer.
        chunk_f8_impl(unsafe { &*c }, k0, k1, out)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_f8_sel(
    c: *const CChunk,
    idx: *const u32,
    m: c_int,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid chunk, indices, and output buffer.
        chunk_f8_sel_impl(unsafe { &*c }, idx, m, out)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_dict(
    c: *const CChunk,
    d: *mut CGranuleDict,
    codes: *mut *const c_char,
    codes_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid chunk and output pointers.
        chunk_dict_impl(
            unsafe { &*c },
            unsafe { &mut *d },
            unsafe { &mut *codes },
            unsafe { &mut *codes_len },
        )
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_strs_own(
    c: *const CChunk,
    k0: c_int,
    k1: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    own: *mut CStrOwn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid chunk and output pointers.
        chunk_strs_own_impl(unsafe { &*c }, k0, k1, p, len, own)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_block_strs_own(
    c: *const CChunk,
    offs: *mut *mut u32,
    bytes: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid chunk and output pointers.
        chunk_block_strs_own_impl(unsafe { &*c }, unsafe { &mut *offs }, unsafe {
            &mut *bytes
        })
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_fixed16_sel(
    c: *const CChunk,
    idx: *const u32,
    n: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid chunk, indices, and output pointers.
        chunk_fixed16_sel_impl(unsafe { &*c }, idx, n, p, len)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_chunk_str_one(
    c: *const CChunk,
    k: c_int,
    p: *mut *const c_char,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller passes valid chunk and output pointers.
        chunk_str_one_impl(unsafe { &*c }, k, p, len)
    })
}

// ---- Arena worker wrappers replacing `src/col/granule/dec_a.c` (zero setjmp/longjmp!) ----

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
    // SAFETY: `a` is a valid arena pointer.
    let mark = unsafe { (*a).used };
    let mut sc = CArenaScope {
        arena: ptr::null_mut(),
        err: ptr::null_mut(),
        prev: ptr::null_mut(),
        jmp: ptr::null_mut(),
    };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: enter/leave bracket the Rust call so `sift_arena_scoped()` is true.
    unsafe { sift_r3_arena_enter(&mut sc, a, err) };
    let st = f(&mut eb);
    if st == SiftStatus::Ok && rewind {
        // SAFETY: `a` is valid.
        unsafe { (*a).used = mark };
    }
    // SAFETY: balances `sift_r3_arena_enter`.
    unsafe { sift_r3_arena_leave(&mut sc) };
    if st != SiftStatus::Ok {
        // SAFETY: `err` is valid.
        unsafe { sift_r3_arena_fill_err(err, st, &eb) };
        return false;
    }
    true
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_open_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    idx: c_int,
    c: *mut CChunk,
) -> bool {
    // SAFETY: caller passes valid arena, err, view, and output chunk.
    unsafe { run_in_arena(a, err, false, |eb| sift_r3_chunk_open(v, idx, c, eb)) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_close_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    c: *mut CChunk,
) -> bool {
    // SAFETY: caller passes valid arena, err, and chunk.
    unsafe {
        run_in_arena(a, err, false, |_eb| {
            sift_chunk_close(c);
            SiftStatus::Ok
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_ints_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    out: *mut i64,
    isnull: *mut bool,
) -> bool {
    // SAFETY: delegates to pure Rust `sift_rs_granule_ints` inside arena scope.
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_rs_granule_ints(v, col, out, isnull, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_f8_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    out: *mut f64,
    isnull: *mut bool,
) -> bool {
    // SAFETY: delegates to pure Rust `sift_rs_granule_f8` inside arena scope.
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_rs_granule_f8(v, col, out, isnull, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_strs_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    out: *mut CStrCell,
) -> bool {
    // SAFETY: delegates to pure Rust `sift_rs_granule_strs_range` inside arena scope.
    unsafe {
        run_in_arena(a, err, false, |eb| {
            sift_rs_granule_strs_range(v, col, 0, 0, true, out, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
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
    // SAFETY: delegates to pure Rust `sift_rs_granule_str_codes_cap` inside arena scope.
    unsafe {
        run_in_arena(a, err, false, |eb| {
            sift_rs_granule_str_codes_cap(v, col, codes, 0, isnull, dict, coded, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_tags_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    tag: *mut u8,
) -> bool {
    let mut n = 0;
    // SAFETY: delegates to pure Rust `sift_rs_granule_tags` inside arena scope.
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_rs_granule_tags(v, col, tag, &mut n, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_chunk_len_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    len: *mut c_int,
) -> bool {
    // SAFETY: delegates to pure Rust `sift_rs_granule_chunk_len` inside arena scope.
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_rs_granule_chunk_len(v, col, len, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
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
    // SAFETY: delegates to pure Rust `sift_r3_granule_nonnull_rows` inside arena scope.
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_r3_granule_nonnull_rows(v, col, out, cap, count, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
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
    // SAFETY: delegates to pure Rust `sift_rs_granule_point_ints` inside arena scope.
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_rs_granule_point_ints(v, col, rows, nrows, out, isnull, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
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
    // SAFETY: delegates to pure Rust `sift_rs_granule_point_f8` inside arena scope.
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_rs_granule_point_f8(v, col, rows, nrows, out, isnull, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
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
    // SAFETY: delegates to pure Rust `sift_rs_granule_point_strs` inside arena scope.
    unsafe {
        run_in_arena(a, err, false, |eb| {
            sift_rs_granule_point_strs(v, col, rows, nrows, out, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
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
    // SAFETY: delegates to pure Rust `sift_rs_granule_point_str_codes` inside arena scope.
    unsafe {
        run_in_arena(a, err, false, |eb| {
            sift_rs_granule_point_str_codes(v, col, rows, nrows, codes, isnull, dict, coded, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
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
    // SAFETY: delegates to pure Rust `sift_rs_granule_point_str` inside arena scope.
    unsafe {
        run_in_arena(a, err, false, |eb| {
            sift_rs_granule_point_str(v, col, row, p, len, valid, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_point_tag_a(
    a: *mut CArena,
    err: *mut CArenaErr,
    v: *const CGranuleView,
    col: c_int,
    row: u16,
    tag: *mut u8,
) -> bool {
    // SAFETY: delegates to pure Rust `sift_rs_granule_point_tag` inside arena scope.
    unsafe {
        run_in_arena(a, err, true, |eb| {
            sift_rs_granule_point_tag(v, col, row, tag, eb)
        })
    }
}

// Keep unused slice import clean if needed elsewhere.
#[allow(dead_code)]
fn _check_slice(s: &[u8]) -> usize {
    slice::from_ref(&s[0]).len()
}
