use crate::f2::storage::abi::consts::SIFT_VEC_PAD;
use crate::f2::storage::abi::granule::{
    CChunkRef, CExcReader, CGranuleDict, COLUMN_PADDING_BYTES, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_HAS_KINDS,
    SIFT_CHUNK_HAS_OVERFLOW,
};
use crate::f2::storage::abi::granule_gp::{CGranVecCursor, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use crate::f2::storage::abi::structs::{CColView, CSiftRowBuf};
use crate::f2::storage::granule::core::sift_exc_reader_close;
use crate::f2::storage::granule::vec::layout::sift_vec_cursor_close;
use crate::f2::storage::meta::rel_view::{expand_keyp_mask, scatter, sift_f2rs_collect_exc_rows};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_JSONB, SIFT_COLT_NUMERIC,
    SIFT_COLTAG_ARRAY, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING,
};
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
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
use core::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "testing")]
use sift_pg_base::abi::agg_types::CSiftExecDictStats;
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
use crate::host::sift_cfstr_memo_strs_in;
use crate::host::sift_granule_chunk_len;
use crate::host::sift_granule_exc_payload_in;
use crate::host::sift_granule_tags;
use crate::host::sift_vec_cursor_key_present;
use crate::host::{
    sift_granule_f8, sift_granule_ints, sift_granule_point_f8, sift_granule_point_ints, sift_granule_point_str_codes,
    sift_granule_point_strs, sift_granule_strs,
};
use sift_abi::handles::SiftStrMemo;
use sift_pg_col::host::types::CGranuleView;
use sift_pg_core::sys::runtime::arena::{sift_alloc, sift_alloc0, sift_free};
#[inline]
fn cc_cap32(n: c_int) -> usize {
    let u = n.max(0) as usize;
    u.div_ceil(32) * 32 + COLUMN_PADDING_BYTES / 4
}
#[inline]
fn col_def_has_path(d: &CSiftColDefView) -> bool {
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
pub fn sift_f2_decode_payloads(v: &CGranuleView, c: c_int, cv: &mut CColView) {
    unsafe {
        let n = sift_granule_chunk_len(v, c);
        let rows = if n > 0 { sift_alloc((n as usize) * size_of::<u32>()).cast::<u32>() } else { ptr::null_mut() };

        let len = n.max(0) as usize;
        let nexc = sift_f2rs_collect_exc_rows(
            opt_slice(cv.isnull, len),
            opt_slice(cv.tag, len),
            opt_slice_mut(rows.cast(), len),
        );
        let mut xp: *mut *const c_char = ptr::null_mut();
        let mut xl: *mut u32 = ptr::null_mut();
        if nexc > 0 {
            let mut er = CExcReader::default();
            xp = sift_alloc0((n as usize) * size_of::<*const c_char>()).cast::<*const c_char>();
            xl = sift_alloc0((n as usize) * size_of::<u32>()).cast::<u32>();
            let payloads = opt_slice_mut(xp, n as usize);
            let lengths = opt_slice_mut(xl, n as usize);
            for &row in opt_slice(rows, nexc as usize) {
                let row = row as usize;
                if let Some(bytes) = sift_granule_exc_payload_in(&*v, c, row as i32, &mut er) {
                    payloads[row] = bytes.as_ptr().cast();
                    lengths[row] = bytes.len() as u32;
                }
            }
            sift_exc_reader_close(&mut er);
        }
        if !rows.is_null() {
            sift_free(rows.cast());
        }
        cv.xpay = xp.cast_const();
        cv.xplen = xl.cast_const();
    }
}
#[cfg(feature = "testing")]
fn note_str_view_alloc() {
    let n = unsafe { AtomicU64::from_ptr(&raw mut sift_exec_dict_stats.str_view_allocs) };
    n.fetch_add(1, Ordering::Relaxed);
}
fn strs_view(
    memo: Option<&SiftStrMemo>,
    v: &CGranuleView,
    c: c_int,
    n: c_int,
    nl: &mut [bool],
    codes: bool,
    cv: &mut CColView,
) {
    unsafe {
        let nu = n.max(0) as usize;
        if codes {
            let cap = cc_cap32(n);
            let dc_bytes = (cap * size_of::<u32>()).max(nu * size_of::<u32>() + SIFT_VEC_PAD);
            let dc = sift_alloc(dc_bytes).cast::<u32>();
            let d = sift_alloc(size_of::<CGranuleDict>()).cast::<CGranuleDict>();
            if sift_pg_col::gran::tramps::gran_result_out(None, false, |out| {
                *out = crate::storage::granule::codes::sift_rs_granule_str_codes_cap(
                    &*v,
                    c,
                    opt_slice_mut(dc, cap),
                    nl,
                    &mut *d.cast(),
                )?;
                Ok(())
            }) {
                opt_slice_mut(dc.cast::<u8>(), nu * size_of::<u32>() + SIFT_VEC_PAD)[nu * size_of::<u32>()..].fill(0);
                cv.dcode = dc.cast_const();
                cv.dict = d;
                return;
            }
            sift_free(dc.cast());
            sift_free(d.cast());
        }
        #[cfg(feature = "testing")]
        note_str_view_alloc();
        let sp = sift_alloc(nu * size_of::<*const c_char>()).cast::<*const c_char>();
        let sl = sift_alloc(nu * size_of::<u32>()).cast::<u32>();
        let sc = sift_alloc(nu * size_of::<CStrCell>()).cast::<CStrCell>();
        if !memo.is_some_and(|m| sift_cfstr_memo_strs_in(m, v, c, ptr::null(), n as u16, sc)) {
            sift_granule_strs(v, c, sc.cast());
        }
        let (sp_sl, sl_sl) = (opt_slice_mut(sp, nu), opt_slice_mut(sl, nu));
        for (r, &cell) in opt_slice(sc, nu).iter().enumerate() {
            (sp_sl[r], sl_sl[r], nl[r]) = (cell.p, cell.len, cell.isnull);
        }
        cv.s = sp.cast_const();
        cv.slen = sl.cast_const();
    }
}
fn sparse_codes(
    v: &CGranuleView,
    c: c_int,
    n: c_int,
    rows: &[u16],
    sn: &mut [MaybeUninit<bool>],
    cv: &mut CColView,
) -> bool {
    let nu = n.max(0) as usize;
    let nru = rows.len();
    unsafe {
        let sc = sift_alloc(nru * size_of::<u32>()).cast::<u32>();
        let dc = sift_alloc0(nu * size_of::<u32>() + SIFT_VEC_PAD).cast::<u32>();
        let d = sift_alloc(size_of::<CGranuleDict>()).cast::<CGranuleDict>();
        if !sift_granule_point_str_codes(v, c, rows.as_ptr(), nru as u16, sc, sn.as_mut_ptr().cast(), d) {
            return false;
        }
        scatter(rows, opt_slice(sc.cast::<MaybeUninit<u32>>(), nru), opt_slice_mut(dc.cast(), nu));
        cv.dcode = dc.cast_const();
        cv.dict = d;
        true
    }
}
#[inline]
fn sparse_scalar_view<'a, T: Copy>(
    n: c_int,
    rows: &[u16],
    read: impl FnOnce(&mut [MaybeUninit<T>]),
) -> &'a mut [MaybeUninit<T>] {
    let nu = n.max(0) as usize;
    let nru = rows.len();
    let mut sv_stack = [MaybeUninit::<T>::uninit(); SIFT_VEC_LEN];
    unsafe {
        let sv = if nru <= SIFT_VEC_LEN {
            sv_stack.as_mut_ptr().cast::<T>()
        } else {
            sift_alloc(nru * size_of::<T>()).cast::<T>()
        };
        let dst = sift_alloc(nu * size_of::<T>() + SIFT_VEC_PAD).cast::<T>();
        opt_slice_mut(dst.cast::<u8>(), nu * size_of::<T>() + SIFT_VEC_PAD)[nu * size_of::<T>()..].fill(0);
        let values = opt_slice_mut(sv.cast::<MaybeUninit<T>>(), nru);
        read(values);
        let output = opt_slice_mut(dst.cast(), nu);
        scatter(rows, values, output);
        output
    }
}

fn scatter_strings(
    rows: &[u16],
    cells: &[CStrCell],
    strings: crate::storage::granule::StringSlots<'_>,
    nulls: &mut [MaybeUninit<bool>],
) {
    for ((&row, cell), null) in rows.iter().zip(cells).zip(nulls) {
        let r = usize::from(row);
        strings.pointers[r].write(cell.p);
        strings.lengths[r].write(cell.len);
        null.write(cell.isnull);
    }
}

fn sparse_view(
    memo: Option<&SiftStrMemo>,
    v: &CGranuleView,
    c: c_int,
    n: c_int,
    codes: bool,
    rows: &[u16],
    nl: Option<&mut [bool]>,
    cv: &mut CColView,
) {
    let nu = n.max(0) as usize;
    let nru = rows.len();
    let mut sn_stack = [MaybeUninit::<bool>::uninit(); SIFT_VEC_LEN];
    unsafe {
        let sn = if nru <= SIFT_VEC_LEN {
            sn_stack.as_mut_ptr().cast::<bool>()
        } else {
            sift_alloc(nru * size_of::<bool>()).cast::<bool>()
        };
        let sn = opt_slice_mut(sn.cast::<MaybeUninit<bool>>(), nru);
        let kind = cv.kind;
        let nulls = sn.as_mut_ptr().cast();
        if kind == SIFT_CELL_INT {
            cv.i = sparse_scalar_view::<i64>(n, rows, |values| {
                sift_granule_point_ints(v, c, rows.as_ptr(), nru as u16, values.as_mut_ptr().cast(), nulls);
            })
            .as_ptr()
            .cast();
        } else if kind == SIFT_CELL_F8 {
            cv.f = sparse_scalar_view::<f64>(n, rows, |values| {
                sift_granule_point_f8(v, c, rows.as_ptr(), nru as u16, values.as_mut_ptr().cast(), nulls);
            })
            .as_ptr()
            .cast();
        } else if !codes || !sparse_codes(v, c, n, rows, sn, cv) {
            #[cfg(feature = "testing")]
            note_str_view_alloc();
            let sv = sift_alloc(nru * size_of::<CStrCell>()).cast::<CStrCell>();
            let sp = sift_alloc0(nu * size_of::<*const c_char>()).cast::<*const c_char>();
            let sl = sift_alloc0(nu * size_of::<u32>()).cast::<u32>();
            if !memo.is_some_and(|m| sift_cfstr_memo_strs_in(m, v, c, rows.as_ptr(), nru as u16, sv)) {
                sift_granule_point_strs(v, c, rows.as_ptr(), nru as u16, sv.cast());
            }
            scatter_strings(
                rows,
                opt_slice(sv, nru),
                crate::storage::granule::StringSlots {
                    pointers: opt_slice_mut(sp.cast(), nu),
                    lengths: opt_slice_mut(sl.cast(), nu),
                },
                sn,
            );
            cv.s = sp.cast_const();
            cv.slen = sl.cast_const();
        }
        if let Some(nl) = nl {
            scatter(rows, sn, opt_slice_mut(nl.as_mut_ptr().cast(), nu));
        }
    }
}

fn decode_view(
    memo: Option<&SiftStrMemo>,
    def: &CSiftColDefView,
    v: &CGranuleView,
    c: c_int,
    mut n: c_int,
    codes: bool,
    mut rows: Option<&[u16]>,
) -> CColView {
    unsafe {
        let mut cv: CColView = FromZeros::new_zeroed();

        if def.parent >= 0 || def.kind == SIFT_COLK_GROUP {
            n = sift_granule_chunk_len(v, c);
            rows = None;
        }
        let nu = n.max(0) as usize;
        let hdr = v.hdr;
        let has_chunk = !hdr.is_null() && c >= 0 && (c + 1) < c_int::from((*hdr).nchunks);
        let chunk_flags = if has_chunk {
            opt_slice(hdr.add(1).cast::<CChunkRef>(), usize::from((*hdr).nchunks))[(c + 1) as usize].flags
        } else {
            0
        };
        let all_valid = rows.is_some()
            && def.store != SIFT_COLS_STR
            && def.store != SIFT_COLS_VAR
            && has_chunk
            && (chunk_flags & SIFT_CHUNK_ALL_VALID) != 0
            && n <= SIFT_ALL_VALID_ZEROES.len() as i32;
        let nl = if all_valid { ptr::null_mut() } else { sift_alloc0(nu).cast::<bool>() };
        let has_tags = def.parent >= 0
            || def.kind == SIFT_COLK_GROUP
            || col_def_has_path(def)
            || def.col_type == SIFT_COLT_JSONB
            || def.col_type == SIFT_COLT_NUMERIC
            || !has_chunk
            || (chunk_flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) != 0;
        cv.kind = cell_kind_of(def.store);
        if let Some(rows) = rows {
            sparse_view(memo, v, c, n, codes, rows, (!all_valid).then(|| opt_slice_mut(nl, nu)), &mut cv);
        } else if cv.kind == SIFT_CELL_INT {
            let iv = sift_alloc(nu * size_of::<i64>() + SIFT_VEC_PAD).cast::<i64>();
            opt_slice_mut(iv.cast::<u8>(), nu * size_of::<i64>() + SIFT_VEC_PAD)[nu * size_of::<i64>()..].fill(0);
            sift_granule_ints(v, c, iv, nl);
            cv.i = iv.cast_const();
        } else if cv.kind == SIFT_CELL_F8 {
            let fv = sift_alloc(nu * size_of::<f64>() + SIFT_VEC_PAD).cast::<f64>();
            opt_slice_mut(fv.cast::<u8>(), nu * size_of::<f64>() + SIFT_VEC_PAD)[nu * size_of::<f64>()..].fill(0);
            sift_granule_f8(v, c, fv, nl);
            cv.f = fv.cast_const();
        } else {
            strs_view(memo, v, c, n, opt_slice_mut(nl, nu), codes, &mut cv);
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
        cv.isnull = if all_valid { SIFT_ALL_VALID_ZEROES.as_ptr() } else { nl.cast_const() };
        if def.col_type == SIFT_COLT_NUMERIC || col_def_has_path(def) {
            sift_f2_decode_payloads(v, c, &mut cv);
        }
        cv
    }
}
pub unsafe extern "C" fn sift_f2_view_numeric_exception(cv: *const CColView, r: c_int) -> usize {
    unsafe {
        let cv = &*cv;
        let ru = r as usize;
        let len = if cv.xpay.is_null() { 0 } else { *cv.xplen.add(ru) };
        if len == 0 && !cv.tag.is_null() && *cv.tag.add(ru) == SIFT_COLTAG_NUMBER {
            sift_f2d_view_fail_numeric_exc();
        }
        let pay = if len > 0 { *cv.xpay.add(ru) } else { ptr::null() };
        (crate::host::bindings().root.sift_col_numeric_exception)(pay, len)
    }
}
pub fn decode_column(
    def: &CSiftColDefView,
    view: &CGranuleView,
    column: c_int,
    count: c_int,
    codes: bool,
    rows: Option<&[u16]>,
) -> CColView {
    unsafe {
        decode_view(sift_cfstr_memo_active().cast::<SiftStrMemo>().as_ref(), def, view, column, count, codes, rows)
    }
}
pub unsafe extern "C" fn sift_f2_decode_view(
    d: *const CSiftColDefView,
    v: *const CGranuleView,
    c: c_int,
    n: c_int,
    codes: bool,
    rows: *const u16,
    nrows: c_int,
) -> CColView {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(CColView::new_zeroed(), |out| {
            let def = sift_pg_base::view::require_ref(d, "column definition")?;
            let view = sift_pg_base::view::require_ref(v, "granule view")?;
            *out = decode_column(
                def,
                view,
                c,
                n,
                codes,
                (!rows.is_null()).then(|| opt_slice(rows, nrows.max(0) as usize)),
            );
            Ok(())
        })
    }
}
pub fn sift_f2_decode_elem_view(def: &CSiftColDefView, v: &CGranuleView, c: c_int, elems: &[u16], cv: &mut CColView) {
    unsafe {
        let n = sift_granule_chunk_len(v, c);
        if n <= 0 || elems.is_empty() {
            return;
        }
        let (nu, neu) = (n as usize, elems.len());

        let nl = if cv.isnull.is_null() {
            let tg = sift_alloc(nu).cast::<u8>();
            let nl_p = sift_alloc(nu).cast::<bool>();
            opt_slice_mut(nl_p, nu).fill(true);
            cv.kind = cell_kind_of(def.store);
            if cv.kind == SIFT_CELL_INT {
                cv.i = sift_alloc0(nu * size_of::<i64>() + SIFT_VEC_PAD).cast::<i64>();
            } else if cv.kind == SIFT_CELL_F8 {
                cv.f = sift_alloc0(nu * size_of::<f64>() + SIFT_VEC_PAD).cast::<f64>();
            } else {
                cv.s = sift_alloc0(nu * size_of::<*const c_char>()).cast::<*const c_char>();
                cv.slen = sift_alloc0(nu * size_of::<u32>()).cast::<u32>();
            }
            sift_granule_tags(v, c, tg);
            cv.isnull = nl_p.cast_const();
            cv.tag = tg.cast_const();
            nl_p
        } else {
            cv.isnull.cast_mut()
        };
        let sn = sift_alloc(neu * size_of::<bool>()).cast::<bool>();
        if cv.kind == SIFT_CELL_INT {
            let sv = sift_alloc(neu * size_of::<i64>()).cast::<i64>();
            sift_granule_point_ints(v, c, elems.as_ptr(), neu as u16, sv, sn);
            scatter(elems, opt_slice(sv.cast::<MaybeUninit<i64>>(), neu), opt_slice_mut(cv.i.cast_mut().cast(), nu));
        } else if cv.kind == SIFT_CELL_F8 {
            let sv = sift_alloc(neu * size_of::<f64>()).cast::<f64>();
            sift_granule_point_f8(v, c, elems.as_ptr(), neu as u16, sv, sn);
            scatter(elems, opt_slice(sv.cast::<MaybeUninit<f64>>(), neu), opt_slice_mut(cv.f.cast_mut().cast(), nu));
        } else {
            let sv = sift_alloc(neu * size_of::<CStrCell>()).cast::<CStrCell>();
            let sp = cv.s.cast_mut();
            let sl = cv.slen.cast_mut();
            sift_granule_point_strs(v, c, elems.as_ptr(), neu as u16, sv.cast());
            scatter_strings(
                elems,
                opt_slice(sv, neu),
                crate::storage::granule::StringSlots {
                    pointers: opt_slice_mut(sp.cast(), nu),
                    lengths: opt_slice_mut(sl.cast(), nu),
                },
                opt_slice_mut(sn.cast::<MaybeUninit<bool>>(), neu),
            );
        }
        scatter(elems, opt_slice(sn.cast::<MaybeUninit<bool>>(), neu), opt_slice_mut(nl.cast(), nu));
        if col_def_has_path(def) {
            let mut er = CExcReader::default();
            let mut xp = cv.xpay.cast_mut();
            let mut xl = cv.xplen.cast_mut();
            let tags = opt_slice(cv.tag, nu);
            let nulls = opt_slice(nl, nu);
            for &elem in elems {
                let r = usize::from(elem);
                let tag = tags[r];
                if !nulls[r] || !(SIFT_COLTAG_STRING..=SIFT_COLTAG_ARRAY).contains(&tag) {
                    continue;
                }
                if xp.is_null() {
                    xp = sift_alloc0(nu * size_of::<*const c_char>()).cast::<*const c_char>();
                    xl = sift_alloc0(nu * size_of::<u32>()).cast::<u32>();
                    cv.xpay = xp.cast_const();
                    cv.xplen = xl.cast_const();
                }
                let payload = &mut opt_slice_mut(xp, nu)[r];
                if payload.is_null()
                    && let Some(bytes) = sift_granule_exc_payload_in(&*v, c, r as i32, &mut er)
                {
                    *payload = bytes.as_ptr().cast();
                    opt_slice_mut(xl, nu)[r] = bytes.len() as u32;
                }
            }
            sift_exc_reader_close(&mut er);
        }
    }
}
struct DecodeViewArgs<'a> {
    memo: Option<&'a SiftStrMemo>,
    d: &'a CSiftColDefView,
    v: &'a CGranuleView,
    c: c_int,
    n: c_int,
    codes: bool,
    rows: Option<&'a [u16]>,
    out: &'a mut MaybeUninit<CColView>,
}
unsafe extern "C" fn decode_view_a_cb(arg: *mut c_void) {
    unsafe {
        let a = &mut *arg.cast::<DecodeViewArgs<'_>>();
        a.out.write(decode_view(a.memo, a.d, a.v, a.c, a.n, a.codes, a.rows));
    }
}
pub unsafe extern "C" fn sift_f2_decode_view_a(
    a: *mut sift_abi::handles::SiftArena,
    err: *mut sift_abi::handles::SiftErr,
    memo: *const sift_abi::handles::SiftStrMemo,
    d: *const CSiftColDefView,
    v: *const CGranuleView,
    c: c_int,
    n: c_int,
    codes: bool,
    rows: *const u16,
    nrows: c_int,
    out: *mut CColView,
) -> bool {
    let mut args = unsafe {
        DecodeViewArgs {
            memo: memo.as_ref(),
            d: &*d,
            v: &*v,
            c,
            n,
            codes,
            rows: (!rows.is_null()).then(|| opt_slice(rows, nrows.max(0) as usize)),
            out: &mut *out.cast(),
        }
    };
    unsafe { sift_f2d_arena_try_call(a.cast(), err.cast(), decode_view_a_cb, (&raw mut args).cast()) }
}
pub fn sift_f2_decode_keyp(v: &CGranuleView, c: c_int, n: c_int) -> &mut [bool] {
    unsafe {
        let len = n.max(0) as usize;
        let kp = opt_slice_mut(sift_alloc0(len).cast::<bool>(), len);
        let mut cur: CGranVecCursor = FromZeros::new_zeroed();
        crate::host::sift_vec_cursor_open_key_present(ptr::from_ref(v).cast(), c, (&raw mut cur).cast());
        for off in (0..n).step_by(SIFT_VEC_LEN) {
            let mut mask = [0u64; SIFT_VEC_WORDS];
            let cnt = (SIFT_VEC_LEN as i32).min(n - off) as u16;
            let st = sift_vec_cursor_key_present((&raw mut cur).cast(), off as u16, cnt, mask.as_mut_ptr());
            expand_keyp_mask(st, &mask, cnt as usize, &mut kp[off as usize..off as usize + cnt as usize]);
        }
        sift_vec_cursor_close(&mut cur);
        kp
    }
}
pub fn sift_f2_rowbuf_view(rb: &CSiftRowBuf, col: c_int) -> CColView {
    unsafe {
        let ncols = rb.ncols as usize;
        let cu = col as usize;
        CColView {
            kind: opt_slice(rb.kinds, ncols)[cu] as u32,
            i: opt_slice(rb.i, ncols)[cu].cast_const(),
            f: opt_slice(rb.f, ncols)[cu].cast_const(),
            s: opt_slice(rb.s, ncols)[cu].cast_const(),
            slen: opt_slice(rb.slen, ncols)[cu].cast_const(),
            isnull: opt_slice(rb.isnull, ncols)[cu].cast_const(),
            tag: opt_slice(rb.tag, ncols)[cu].cast_const(),
            keyp: ptr::null(),
            xpay: opt_slice(rb.xpay, ncols)[cu].cast_const(),
            xplen: opt_slice(rb.xplen, ncols)[cu].cast_const(),
            dcode: ptr::null(),
            dict: ptr::null(),
        }
    }
}
