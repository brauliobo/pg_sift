//! Direct C-ABI entrypoints replacing `src/col/f2/view.c`.

use crate::f2d_storage_ffi::granule_core_ffi::sift_exc_reader_close;
use crate::flip7_core_root::col_types::sift_col_numeric_exception;
use crate::r3_f2_gp_ffi::granule_vec_ffi::layout::sift_vec_cursor_close;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_JSONB,
    SIFT_COLT_NUMERIC, SIFT_COLTAG_ARRAY, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING,
};
use sift_abi::format::SIFT_GRANULE_ROWS;

use crate::f2d_storage_ffi::abi_structs::CSiftRowBuf;
use crate::f2d_storage_ffi::granule_abi::{
    CChunkRef, CExcReader, CGranuleDict, CGranuleView, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_HAS_KINDS,
    SIFT_CHUNK_HAS_OVERFLOW, SIFT_COL_PAD,
};
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::flip3_f2_storage::rel_view_ffi::{
    sift_f2rs_collect_exc_rows, sift_f2rs_expand_keyp_mask, sift_f2rs_scatter_bool,
    sift_f2rs_scatter_f64, sift_f2rs_scatter_i64, sift_f2rs_scatter_u32,
};
use crate::r3_f2_gp_ffi::granule_abi::{
    CGranVecCursor, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR,
};

use crate::f2::storage::abi::consts::SIFT_VEC_PAD;

static SIFT_ALL_VALID_ZEROES: [bool; SIFT_GRANULE_ROWS] = [false; SIFT_GRANULE_ROWS];
static SIFT_ZERO_TAGS: [u8; SIFT_GRANULE_ROWS] = [0u8; SIFT_GRANULE_ROWS];

use crate::f2::storage::abi::granule::CStrCell;

/// C-ABI mirror of `SiftColDef` (`src/col/api/leaf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDefView {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub col_type: u8,
    pub _pad0: [u8; 5],
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub _pad1: [u8; 5],
    pub name: *const c_char,
}

#[cfg(feature = "testing")]
#[repr(C)]
struct CSiftExecDictStats {
    code_u32_decodes: u64,
    code_i64_temps: u64,
    str_view_allocs: u64,
    group_batches: u64,
    dist_batches: u64,
    shared_batches: u64,
}

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_exec_dict_stats: CSiftExecDictStats;

    fn sift_cfstr_memo_active() -> *const c_void;

    fn sift_f2d_arena_try_call(
        a: *mut c_void,
        err: *mut c_void,
        cb: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
    ) -> bool;
    fn sift_f2d_view_fail_numeric_exc();
}

#[inline]
unsafe fn sift_granule_chunk_len(v: *const c_void, c: c_int) -> c_int {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_granule_chunk_len(v, c) }
}

#[inline]
unsafe fn sift_granule_exc_payload_in(
    v: *const c_void,
    c: c_int,
    r: c_int,
    er: *mut CExcReader,
    len_out: *mut u32,
) -> *const c_char {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_granule_exc_payload_in(v, c, r, er.cast(), len_out)
    }
}

#[inline]
unsafe fn sift_granule_str_codes_cap(
    v: *const c_void,
    c: c_int,
    dc: *mut u32,
    cap: u32,
    nl: *mut bool,
    d: *mut CGranuleDict,
) -> bool {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_granule_str_codes_cap(v, c, dc, cap, nl, d.cast())
    }
}

#[inline]
unsafe fn sift_granule_strs(v: *const c_void, c: c_int, sc: *mut CStrCell) {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_granule_strs(v, c, sc.cast()) };
}

#[inline]
unsafe fn sift_granule_point_str_codes(
    v: *const c_void,
    c: c_int,
    rows: *const u16,
    nrows: u16,
    sc: *mut u32,
    sn: *mut bool,
    d: *mut CGranuleDict,
) -> bool {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_granule_point_str_codes(
            v,
            c,
            rows,
            nrows,
            sc,
            sn,
            d.cast(),
        )
    }
}

#[inline]
unsafe extern "C" fn sift_granule_point_ints(
    v: *const c_void,
    c: c_int,
    rows: *const u16,
    nrows: u16,
    sv: *mut i64,
    sn: *mut bool,
) {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_granule_point_ints(v, c, rows, nrows, sv, sn) };
}

#[inline]
unsafe extern "C" fn sift_granule_point_f8(
    v: *const c_void,
    c: c_int,
    rows: *const u16,
    nrows: u16,
    sv: *mut f64,
    sn: *mut bool,
) {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_granule_point_f8(v, c, rows, nrows, sv, sn) };
}

#[inline]
unsafe fn sift_granule_point_strs(
    v: *const c_void,
    c: c_int,
    rows: *const u16,
    nrows: u16,
    sv: *mut CStrCell,
) {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_granule_point_strs(v, c, rows, nrows, sv.cast())
    };
}

#[inline]
unsafe fn sift_granule_ints(v: *const c_void, c: c_int, iv: *mut i64, nl: *mut bool) {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_granule_ints(v, c, iv, nl) };
}

#[inline]
unsafe fn sift_granule_f8(v: *const c_void, c: c_int, fv: *mut f64, nl: *mut bool) {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_granule_f8(v, c, fv, nl) };
}

#[inline]
unsafe fn sift_granule_tags(v: *const c_void, c: c_int, tg: *mut u8) -> c_int {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_granule_tags(v, c, tg) }
}

#[inline]
unsafe fn sift_cfstr_memo_strs_in(
    memo: *const c_void,
    v: *const c_void,
    c: c_int,
    rows: *const u16,
    nrows: u16,
    sc: *mut CStrCell,
) -> bool {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_cfstr_memo_strs_in(
            memo,
            v,
            c,
            rows,
            nrows,
            sc.cast(),
        )
    }
}

#[inline]
unsafe fn sift_vec_cursor_open_key_present(v: *const c_void, c: c_int, cur: *mut CGranVecCursor) {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_vec_cursor_open_key_present(v, c, cur.cast()) };
}

#[inline]
unsafe fn sift_vec_cursor_key_present(
    cur: *mut CGranVecCursor,
    off: u16,
    cnt: u16,
    mask: *mut u64,
) -> c_int {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_vec_cursor_key_present(cur.cast(), off, cnt, mask)
    }
}

use crate::core_runtime::arena_ffi::{sift_alloc, sift_alloc0, sift_free};

#[inline]
fn cc_cap32(n: c_int) -> usize {
    let u = n.max(0) as usize;
    u.div_ceil(32) * 32 + SIFT_COL_PAD / 4
}

#[inline]
unsafe fn col_def_has_path(d: &CSiftColDefView) -> bool {
    // SAFETY: `d.path` is null or a valid NUL-terminated C string.
    !d.path.is_null() && unsafe { *d.path != 0 }
}

#[inline]
fn cell_kind_of(store: u8) -> u32 {
    if store == SIFT_COLS_INT {
        SIFT_CELL_INT
    } else if store == SIFT_COLS_STR || store == SIFT_COLS_VAR {
        SIFT_CELL_STR
    } else {
        SIFT_CELL_F8
    }
}

/// Decodes exception payloads for a column view (`sift_f2_decode_payloads`).
///
/// # Safety
/// `v` and `cv` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_decode_payloads(v: *const c_void, c: c_int, cv: *mut CColView) {
    // SAFETY: zero live `Drop` locals; uses arena-safe `sift_alloc`/`sift_alloc0`/`sift_free`.
    unsafe {
        let n = sift_granule_chunk_len(v, c);
        let rows = if n > 0 {
            sift_alloc((n as usize) * size_of::<u32>()).cast::<u32>()
        } else {
            ptr::null_mut()
        };
        let nexc = if n > 0 {
            sift_f2rs_collect_exc_rows((*cv).isnull, (*cv).tag, n, rows)
        } else {
            0
        };
        let mut xp: *mut *const c_char = ptr::null_mut();
        let mut xl: *mut u32 = ptr::null_mut();
        if nexc > 0 {
            let mut er: CExcReader = MaybeUninit::zeroed().assume_init();
            xp = sift_alloc0((n as usize) * size_of::<*const c_char>()).cast::<*const c_char>();
            xl = sift_alloc0((n as usize) * size_of::<u32>()).cast::<u32>();
            for i in 0..nexc as usize {
                let row = *rows.add(i) as usize;
                *xp.add(row) =
                    sift_granule_exc_payload_in(v, c, row as c_int, &mut er, xl.add(row));
            }
            sift_exc_reader_close(&mut er);
        }
        if !rows.is_null() {
            sift_free(rows.cast::<c_void>());
        }
        (*cv).xpay = xp.cast_const();
        (*cv).xplen = xl.cast_const();
    }
}

unsafe fn strs_view(
    memo: *const c_void,
    v: *const c_void,
    c: c_int,
    n: c_int,
    nl: *mut bool,
    codes: bool,
    cv: *mut CColView,
) {
    let nu = n.max(0) as usize;
    if codes {
        let cap = cc_cap32(n);
        let dc_bytes = (cap * size_of::<u32>()).max(nu * size_of::<u32>() + SIFT_VEC_PAD);
        // SAFETY: arena-safe allocation; zero live `Drop` locals.
        unsafe {
            let dc = sift_alloc(dc_bytes).cast::<u32>();
            let d = sift_alloc(size_of::<CGranuleDict>()).cast::<CGranuleDict>();
            if sift_granule_str_codes_cap(v, c, dc, cap as u32, nl, d) {
                ptr::write_bytes(dc.add(nu).cast::<u8>(), 0, SIFT_VEC_PAD);
                (*cv).dcode = dc.cast_const();
                (*cv).dict = d.cast();
                return;
            }
            sift_free(dc.cast::<c_void>());
            sift_free(d.cast::<c_void>());
        }
    }
    #[cfg(feature = "testing")]
    // SAFETY: test counter increment.
    unsafe {
        sift_exec_dict_stats.str_view_allocs = sift_exec_dict_stats.str_view_allocs.wrapping_add(1);
    }
    // SAFETY: arena-safe allocations and string decode; zero live `Drop` locals.
    unsafe {
        let sp = sift_alloc(nu * size_of::<*const c_char>()).cast::<*const c_char>();
        let sl = sift_alloc(nu * size_of::<u32>()).cast::<u32>();
        let sc = sift_alloc(nu * size_of::<CStrCell>()).cast::<CStrCell>();
        if memo.is_null() || !sift_cfstr_memo_strs_in(memo, v, c, ptr::null(), n as u16, sc) {
            sift_granule_strs(v, c, sc);
        }
        for r in 0..nu {
            let cell = *sc.add(r);
            *sp.add(r) = cell.p;
            *sl.add(r) = cell.len;
            *nl.add(r) = cell.isnull;
        }
        (*cv).s = sp.cast_const();
        (*cv).slen = sl.cast_const();
    }
}

unsafe fn sparse_codes(
    v: *const c_void,
    c: c_int,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
    sn: *mut bool,
    cv: *mut CColView,
) -> bool {
    let nu = n.max(0) as usize;
    let nru = nrows.max(0) as usize;
    // SAFETY: arena-safe allocations; zero live `Drop` locals.
    unsafe {
        let sc = sift_alloc(nru * size_of::<u32>()).cast::<u32>();
        let dc = sift_alloc0(nu * size_of::<u32>() + SIFT_VEC_PAD).cast::<u32>();
        let d = sift_alloc(size_of::<CGranuleDict>()).cast::<CGranuleDict>();
        if !sift_granule_point_str_codes(v, c, rows, nrows as u16, sc, sn, d) {
            return false;
        }
        sift_f2rs_scatter_u32(rows, sc, nrows, dc, n);
        (*cv).dcode = dc.cast_const();
        (*cv).dict = d.cast();
        true
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn sparse_scalar_view<T: Copy>(
    v: *const c_void,
    c: c_int,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
    sn: *mut bool,
    point_fn: unsafe extern "C" fn(*const c_void, c_int, *const u16, u16, *mut T, *mut bool),
    scatter_fn: unsafe extern "C" fn(*const u16, *const T, c_int, *mut T, c_int),
) -> *const T {
    let nu = n.max(0) as usize;
    let nru = nrows.max(0) as usize;
    let mut sv_stack = [MaybeUninit::<T>::uninit(); SIFT_VEC_LEN];
    // SAFETY: arena-safe allocation + point decode + scatter; zero live `Drop` locals.
    unsafe {
        let sv = if nru <= SIFT_VEC_LEN {
            sv_stack.as_mut_ptr().cast::<T>()
        } else {
            sift_alloc(nru * size_of::<T>()).cast::<T>()
        };
        let dst = sift_alloc(nu * size_of::<T>() + SIFT_VEC_PAD).cast::<T>();
        ptr::write_bytes(dst.add(nu).cast::<u8>(), 0, SIFT_VEC_PAD);
        point_fn(v, c, rows, nrows as u16, sv, sn);
        scatter_fn(rows, sv, nrows, dst, n);
        dst.cast_const()
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn sparse_view(
    memo: *const c_void,
    v: *const c_void,
    c: c_int,
    n: c_int,
    codes: bool,
    rows: *const u16,
    nrows: c_int,
    nl: *mut bool,
    cv: *mut CColView,
) {
    let nu = n.max(0) as usize;
    let nru = nrows.max(0) as usize;
    let mut sn_stack = [MaybeUninit::<bool>::uninit(); SIFT_VEC_LEN];
    // SAFETY: arena-safe allocations and point decode; zero live `Drop` locals.
    unsafe {
        let sn = if nru <= SIFT_VEC_LEN {
            sn_stack.as_mut_ptr().cast::<bool>()
        } else {
            sift_alloc(nru * size_of::<bool>()).cast::<bool>()
        };
        let kind = (*cv).kind;
        if kind == SIFT_CELL_INT {
            (*cv).i = sparse_scalar_view(
                v,
                c,
                n,
                rows,
                nrows,
                sn,
                sift_granule_point_ints,
                sift_f2rs_scatter_i64,
            );
        } else if kind == SIFT_CELL_F8 {
            (*cv).f = sparse_scalar_view(
                v,
                c,
                n,
                rows,
                nrows,
                sn,
                sift_granule_point_f8,
                sift_f2rs_scatter_f64,
            );
        } else if !codes || !sparse_codes(v, c, n, rows, nrows, sn, cv) {
            #[cfg(feature = "testing")]
            {
                sift_exec_dict_stats.str_view_allocs =
                    sift_exec_dict_stats.str_view_allocs.wrapping_add(1);
            }
            let sv = sift_alloc(nru * size_of::<CStrCell>()).cast::<CStrCell>();
            let sp = sift_alloc0(nu * size_of::<*const c_char>()).cast::<*const c_char>();
            let sl = sift_alloc0(nu * size_of::<u32>()).cast::<u32>();
            if memo.is_null() || !sift_cfstr_memo_strs_in(memo, v, c, rows, nrows as u16, sv) {
                sift_granule_point_strs(v, c, rows, nrows as u16, sv);
            }
            for j in 0..nru {
                let r = usize::from(*rows.add(j));
                let cell = *sv.add(j);
                *sp.add(r) = cell.p;
                *sl.add(r) = cell.len;
                *sn.add(j) = cell.isnull;
            }
            (*cv).s = sp.cast_const();
            (*cv).slen = sl.cast_const();
        }
        if !nl.is_null() {
            sift_f2rs_scatter_bool(rows, sn, nrows, nl, n);
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn decode_view(
    memo: *const c_void,
    d: *const CSiftColDefView,
    v: *const c_void,
    c: c_int,
    mut n: c_int,
    codes: bool,
    mut rows: *const u16,
    nrows: c_int,
) -> CColView {
    // SAFETY: zero live `Drop` locals; arena-safe allocations and granule decode.
    unsafe {
        let mut cv: CColView = MaybeUninit::zeroed().assume_init();
        let def = &*d;
        if def.parent >= 0 || def.kind == SIFT_COLK_GROUP {
            n = sift_granule_chunk_len(v, c);
            rows = ptr::null();
        }
        let nu = n.max(0) as usize;
        let hdr = (*v.cast::<CGranuleView>()).hdr;
        let has_chunk = !hdr.is_null() && c >= 0 && (c + 1) < c_int::from((*hdr).nchunks);
        let chunk_flags = if has_chunk {
            (*hdr.add(1).cast::<CChunkRef>().add((c + 1) as usize)).flags
        } else {
            0
        };
        let all_valid = !rows.is_null()
            && def.store != SIFT_COLS_STR
            && def.store != SIFT_COLS_VAR
            && has_chunk
            && (chunk_flags & SIFT_CHUNK_ALL_VALID) != 0
            && n <= SIFT_ALL_VALID_ZEROES.len() as c_int;
        let nl = if all_valid {
            ptr::null_mut()
        } else {
            sift_alloc0(nu).cast::<bool>()
        };
        let has_tags = def.parent >= 0
            || def.kind == SIFT_COLK_GROUP
            || col_def_has_path(def)
            || def.col_type == SIFT_COLT_JSONB
            || def.col_type == SIFT_COLT_NUMERIC
            || !has_chunk
            || (chunk_flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) != 0;
        cv.kind = cell_kind_of(def.store);
        if !rows.is_null() {
            sparse_view(memo, v, c, n, codes, rows, nrows, nl, &mut cv);
        } else if cv.kind == SIFT_CELL_INT {
            let iv = sift_alloc(nu * size_of::<i64>() + SIFT_VEC_PAD).cast::<i64>();
            ptr::write_bytes(iv.add(nu).cast::<u8>(), 0, SIFT_VEC_PAD);
            sift_granule_ints(v, c, iv, nl);
            cv.i = iv.cast_const();
        } else if cv.kind == SIFT_CELL_F8 {
            let fv = sift_alloc(nu * size_of::<f64>() + SIFT_VEC_PAD).cast::<f64>();
            ptr::write_bytes(fv.add(nu).cast::<u8>(), 0, SIFT_VEC_PAD);
            sift_granule_f8(v, c, fv, nl);
            cv.f = fv.cast_const();
        } else {
            strs_view(memo, v, c, n, nl, codes, &mut cv);
        }
        cv.tag = if has_tags {
            let tg = sift_alloc(nu).cast::<u8>();
            sift_granule_tags(v, c, tg);
            tg.cast_const()
        } else if nu <= SIFT_ZERO_TAGS.len() {
            SIFT_ZERO_TAGS.as_ptr()
        } else {
            sift_alloc0(nu).cast::<u8>().cast_const()
        };
        cv.isnull = if all_valid {
            SIFT_ALL_VALID_ZEROES.as_ptr()
        } else {
            nl.cast_const()
        };
        if def.col_type == SIFT_COLT_NUMERIC || col_def_has_path(def) {
            sift_f2_decode_payloads(v, c, &mut cv);
        }
        cv
    }
}

/// Decodes a numeric exception datum from `cv` at row `r` (`sift_f2_view_numeric_exception`).
///
/// # Safety
/// `cv` must be valid and `r` in bounds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_view_numeric_exception(cv: *const CColView, r: c_int) -> usize {
    // SAFETY: `cv` is valid and `r` is in bounds; zero live `Drop` locals.
    unsafe {
        let ru = r as usize;
        let len = if (*cv).xpay.is_null() {
            0
        } else {
            *(*cv).xplen.add(ru)
        };
        if len == 0 && !(*cv).tag.is_null() && *(*cv).tag.add(ru) == SIFT_COLTAG_NUMBER {
            sift_f2d_view_fail_numeric_exc();
        }
        let pay = if len > 0 {
            *(*cv).xpay.add(ru)
        } else {
            ptr::null()
        };
        sift_col_numeric_exception(pay, len)
    }
}

/// Decodes a granule column into a `ColView` (`sift_f2_decode_view`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_decode_view(
    d: *const CSiftColDefView,
    v: *const c_void,
    c: c_int,
    n: c_int,
    codes: bool,
    rows: *const u16,
    nrows: c_int,
) -> CColView {
    // SAFETY: zero live `Drop` locals.
    unsafe { decode_view(sift_cfstr_memo_active(), d, v, c, n, codes, rows, nrows) }
}

/// Decodes selected elements of an element leaf into `*cv` (`sift_f2_decode_elem_view`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_decode_elem_view(
    d: *const CSiftColDefView,
    v: *const c_void,
    c: c_int,
    elems: *const u16,
    nelems: c_int,
    cv: *mut CColView,
) {
    // SAFETY: zero live `Drop` locals; arena-safe allocations and point decode.
    unsafe {
        let n = sift_granule_chunk_len(v, c);
        if n <= 0 || nelems <= 0 {
            return;
        }
        let nu = n as usize;
        let neu = nelems as usize;
        let def = &*d;
        let nl = if (*cv).isnull.is_null() {
            let tg = sift_alloc(nu).cast::<u8>();
            let nl_p = sift_alloc(nu).cast::<bool>();
            ptr::write_bytes(nl_p, 1, nu);
            (*cv).kind = cell_kind_of(def.store);
            if (*cv).kind == SIFT_CELL_INT {
                (*cv).i = sift_alloc0(nu * size_of::<i64>() + SIFT_VEC_PAD).cast::<i64>();
            } else if (*cv).kind == SIFT_CELL_F8 {
                (*cv).f = sift_alloc0(nu * size_of::<f64>() + SIFT_VEC_PAD).cast::<f64>();
            } else {
                (*cv).s = sift_alloc0(nu * size_of::<*const c_char>()).cast::<*const c_char>();
                (*cv).slen = sift_alloc0(nu * size_of::<u32>()).cast::<u32>();
            }
            sift_granule_tags(v, c, tg);
            (*cv).isnull = nl_p.cast_const();
            (*cv).tag = tg.cast_const();
            nl_p
        } else {
            (*cv).isnull.cast_mut()
        };
        let sn = sift_alloc(neu * size_of::<bool>()).cast::<bool>();
        if (*cv).kind == SIFT_CELL_INT {
            let sv = sift_alloc(neu * size_of::<i64>()).cast::<i64>();
            sift_granule_point_ints(v, c, elems, nelems as u16, sv, sn);
            sift_f2rs_scatter_i64(elems, sv, nelems, (*cv).i.cast_mut(), n);
        } else if (*cv).kind == SIFT_CELL_F8 {
            let sv = sift_alloc(neu * size_of::<f64>()).cast::<f64>();
            sift_granule_point_f8(v, c, elems, nelems as u16, sv, sn);
            sift_f2rs_scatter_f64(elems, sv, nelems, (*cv).f.cast_mut(), n);
        } else {
            let sv = sift_alloc(neu * size_of::<CStrCell>()).cast::<CStrCell>();
            let sp = (*cv).s.cast_mut();
            let sl = (*cv).slen.cast_mut();
            sift_granule_point_strs(v, c, elems, nelems as u16, sv);
            for j in 0..neu {
                let e = usize::from(*elems.add(j));
                let cell = *sv.add(j);
                *sp.add(e) = cell.p;
                *sl.add(e) = cell.len;
                *sn.add(j) = cell.isnull;
            }
        }
        sift_f2rs_scatter_bool(elems, sn, nelems, nl, n);
        if col_def_has_path(def) {
            let mut er: CExcReader = MaybeUninit::zeroed().assume_init();
            let mut xp = (*cv).xpay.cast_mut();
            let mut xl = (*cv).xplen.cast_mut();
            for j in 0..neu {
                let r = usize::from(*elems.add(j));
                let tag = *(*cv).tag.add(r);
                if !*nl.add(r) || !(SIFT_COLTAG_STRING..=SIFT_COLTAG_ARRAY).contains(&tag) {
                    continue;
                }
                if xp.is_null() {
                    xp = sift_alloc0(nu * size_of::<*const c_char>()).cast::<*const c_char>();
                    xl = sift_alloc0(nu * size_of::<u32>()).cast::<u32>();
                    (*cv).xpay = xp.cast_const();
                    (*cv).xplen = xl.cast_const();
                }
                if (*xp.add(r)).is_null() {
                    *xp.add(r) = sift_granule_exc_payload_in(v, c, r as c_int, &mut er, xl.add(r));
                }
            }
            sift_exc_reader_close(&mut er);
        }
    }
}

struct DecodeViewArgs {
    memo: *const c_void,
    d: *const CSiftColDefView,
    v: *const c_void,
    c: c_int,
    n: c_int,
    codes: bool,
    rows: *const u16,
    nrows: c_int,
    out: *mut CColView,
}

unsafe extern "C" fn decode_view_a_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to stack `DecodeViewArgs`; zero live `Drop` locals.
    unsafe {
        let a = &*arg.cast::<DecodeViewArgs>();
        *a.out = decode_view(a.memo, a.d, a.v, a.c, a.n, a.codes, a.rows, a.nrows);
    }
}

/// Worker-arena variant of `sift_f2_decode_view` (`sift_f2_decode_view_a`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_decode_view_a(
    a: *mut c_void,
    err: *mut c_void,
    memo: *const c_void,
    d: *const CSiftColDefView,
    v: *const c_void,
    c: c_int,
    n: c_int,
    codes: bool,
    rows: *const u16,
    nrows: c_int,
    out: *mut CColView,
) -> bool {
    let mut args = DecodeViewArgs {
        memo,
        d,
        v,
        c,
        n,
        codes,
        rows,
        nrows,
        out,
    };
    // SAFETY: executes `decode_view_a_cb` inside C `SIFT_ARENA_TRY(a, err)`.
    unsafe { sift_f2d_arena_try_call(a, err, decode_view_a_cb, (&raw mut args).cast::<c_void>()) }
}

/// Decodes key-present boolean mask for `n` rows (`sift_f2_decode_keyp`).
///
/// # Safety
/// `v` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_decode_keyp(v: *const c_void, c: c_int, n: c_int) -> *mut bool {
    // SAFETY: zero live `Drop` locals; arena-safe allocation.
    unsafe {
        let kp = sift_alloc0(n.max(0) as usize).cast::<bool>();
        let mut cur: CGranVecCursor = MaybeUninit::zeroed().assume_init();
        sift_vec_cursor_open_key_present(v, c, &mut cur);
        let mut off = 0;
        while off < n {
            let mut mask = [0u64; SIFT_VEC_WORDS];
            let cnt = (SIFT_VEC_LEN as c_int).min(n - off) as u16;
            let st = sift_vec_cursor_key_present(&mut cur, off as u16, cnt, mask.as_mut_ptr());
            sift_f2rs_expand_keyp_mask(st, mask.as_ptr(), cnt, kp.add(off as usize));
            off += SIFT_VEC_LEN as c_int;
        }
        sift_vec_cursor_close(&mut cur);
        kp
    }
}

/// Builds a `ColView` borrowing column `col` of `rb` (`sift_f2_rowbuf_view`).
///
/// # Safety
/// `rb` must be valid and `col` in bounds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_rowbuf_view(rb: *const CSiftRowBuf, col: c_int) -> CColView {
    // SAFETY: `rb` is valid and `col` is within `rb.ncols`.
    unsafe {
        let cu = col as usize;
        CColView {
            kind: *(*rb).kinds.add(cu) as u32,
            i: (*(*rb).i.add(cu)).cast_const(),
            f: (*(*rb).f.add(cu)).cast_const(),
            s: (*(*rb).s.add(cu)).cast_const(),
            slen: (*(*rb).slen.add(cu)).cast_const(),
            isnull: (*(*rb).isnull.add(cu)).cast_const(),
            tag: (*(*rb).tag.add(cu)).cast_const(),
            keyp: ptr::null(),
            xpay: (*(*rb).xpay.add(cu)).cast_const(),
            xplen: (*(*rb).xplen.add(cu)).cast_const(),
            dcode: ptr::null(),
            dict: ptr::null(),
        }
    }
}
