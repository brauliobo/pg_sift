//! C-ABI FFI bridge for scope option parsing (`src/col/scope/parse.c`) and
//! scope leg / pair utilities (`src/col/scope/legs.c`), backed by `sift_scope_plan`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_scope_plan::decl::{ScopeDecl, ScopeRelDecl, parse_scope_option_strict};
use sift_scope_plan::legs::{ScopePair, pairs_distinct};

use crate::ffi_guard;

#[derive(Debug)]
struct CScopeRel {
    schema: Option<CString>,
    name: CString,
    a: CString,
    b: CString,
    index_name: Option<CString>,
}

impl CScopeRel {
    fn from_decl(d: &ScopeRelDecl) -> Self {
        let to_cs = |s: &str| CString::new(s).unwrap_or_default();
        Self {
            schema: d.schema.as_deref().map(to_cs),
            name: to_cs(&d.name),
            a: to_cs(&d.col_a),
            b: to_cs(&d.col_b),
            index_name: d.index_name.as_deref().map(to_cs),
        }
    }

    fn as_view(&self) -> SiftRsScopeRelView {
        SiftRsScopeRelView {
            schema: self.schema.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            name: self.name.as_ptr(),
            a: self.a.as_ptr(),
            b: self.b.as_ptr(),
            index_name: self.index_name.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
        }
    }
}

#[derive(Debug)]
struct CScopeSpec {
    key_name: CString,
    fk: CString,
    rel: CScopeRel,
    joined: Option<CScopeRel>,
    via: Option<CScopeRel>,
    cols: Vec<CString>,
    max_multiplicity: f64,
    raw_text: CString,
}

impl CScopeSpec {
    fn from_decl(d: &ScopeDecl) -> Self {
        let to_cs = |s: &str| CString::new(s).unwrap_or_default();
        Self {
            key_name: to_cs(&d.key_name),
            fk: to_cs(&d.fk),
            rel: CScopeRel::from_decl(&d.rel),
            joined: d.joined.as_ref().map(CScopeRel::from_decl),
            via: d.via.as_ref().map(CScopeRel::from_decl),
            cols: d.cols.iter().map(|c| to_cs(c)).collect(),
            max_multiplicity: d.max_multiplicity.unwrap_or(0.0),
            raw_text: to_cs(&d.raw_text),
        }
    }
}

/// Opaque parsed scope list owned by Rust until materialized in PG `MemoryContext`.
#[derive(Debug)]
pub struct SiftRsScopeParsed {
    specs: Vec<CScopeSpec>,
}

/// Borrowed C-ABI view of one `SiftScopeRel` (`src/col/scope/scope.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsScopeRelView {
    pub schema: *const c_char,
    pub name: *const c_char,
    pub a: *const c_char,
    pub b: *const c_char,
    pub index_name: *const c_char,
}

/// Borrowed C-ABI view of one `SiftScopeSpec` (`src/col/scope/scope.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsScopeSpecView {
    pub key_name: *const c_char,
    pub fk: *const c_char,
    pub rel: SiftRsScopeRelView,
    pub has_joined: bool,
    pub joined: SiftRsScopeRelView,
    pub has_via: bool,
    pub via: SiftRsScopeRelView,
    pub ncols: u32,
    pub max_multiplicity: f64,
    pub raw_text: *const c_char,
}

impl Default for SiftRsScopeRelView {
    fn default() -> Self {
        Self {
            schema: ptr::null(),
            name: ptr::null(),
            a: ptr::null(),
            b: ptr::null(),
            index_name: ptr::null(),
        }
    }
}

/// Strictly parses a scope option string via `sift_scope_plan::decl::parse_scope_option_strict`.
///
/// On parse failure, writes the exact error message into `err` and returns
/// `SiftStatus::ErrInvalidParam`.
///
/// # Safety
/// `text` must be a valid NUL-terminated UTF-8 string; `out` must be writable;
/// `err` must be null or a valid writable `SiftErrBuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_parse(
    text: *const c_char,
    out: *mut *mut SiftRsScopeParsed,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid `out`.
        let out_slot = unsafe { out.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_scope_parse: null out".to_owned(),
        })?;
        *out_slot = ptr::null_mut();
        if text.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "a name is expected here".to_owned(),
            });
        }
        // SAFETY: caller passes valid NUL-terminated C string.
        let s = unsafe { CStr::from_ptr(text) }
            .to_str()
            .map_err(|_| SiftError::InvalidParam {
                msg: "invalid UTF-8 in scope option".to_owned(),
            })?;
        let decls = parse_scope_option_strict(s)
            .map_err(|pe| SiftError::InvalidParam { msg: pe.message })?;
        let parsed = SiftRsScopeParsed {
            specs: decls.iter().map(CScopeSpec::from_decl).collect(),
        };
        *out_slot = Box::into_raw(Box::new(parsed));
        Ok(())
    })
}

/// Drops a `SiftRsScopeParsed` handle.
///
/// # Safety
/// `p` must be null or returned by `sift_rs_scope_parse` and not yet dropped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_parsed_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was allocated via `Box::into_raw`.
        unsafe { drop(Box::from_raw(p.cast::<SiftRsScopeParsed>())) };
    }
}

/// Returns the number of parsed scope declarations.
///
/// # Safety
/// `p` must be a valid readable `SiftRsScopeParsed`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_parsed_len(p: *const SiftRsScopeParsed) -> c_int {
    // SAFETY: caller passes valid handle.
    unsafe { p.as_ref() }.map_or(0, |s| s.specs.len() as c_int)
}

/// Reads the `idx`-th parsed scope declaration into `out`.
///
/// # Safety
/// `p` and `out` must be valid pointers; borrowed pointers in `out` remain valid
/// until `sift_rs_scope_parsed_drop(p)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_parsed_get(
    p: *const SiftRsScopeParsed,
    idx: c_int,
    out: *mut SiftRsScopeSpecView,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(parsed), Some(slot)) = (unsafe { p.as_ref() }, unsafe { out.as_mut() }) else {
        return false;
    };
    let Some(sp) = usize::try_from(idx).ok().and_then(|i| parsed.specs.get(i)) else {
        return false;
    };
    *slot = SiftRsScopeSpecView {
        key_name: sp.key_name.as_ptr(),
        fk: sp.fk.as_ptr(),
        rel: sp.rel.as_view(),
        has_joined: sp.joined.is_some(),
        joined: sp
            .joined
            .as_ref()
            .map_or_else(SiftRsScopeRelView::default, CScopeRel::as_view),
        has_via: sp.via.is_some(),
        via: sp
            .via
            .as_ref()
            .map_or_else(SiftRsScopeRelView::default, CScopeRel::as_view),
        ncols: sp.cols.len() as u32,
        max_multiplicity: sp.max_multiplicity,
        raw_text: sp.raw_text.as_ptr(),
    };
    true
}

/// Returns the `col_idx`-th column name in `cols(...)` of the `spec_idx`-th scope.
///
/// # Safety
/// `p` must be a valid readable `SiftRsScopeParsed`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_parsed_col(
    p: *const SiftRsScopeParsed,
    spec_idx: c_int,
    col_idx: u32,
) -> *const c_char {
    // SAFETY: caller passes valid handle.
    let Some(parsed) = (unsafe { p.as_ref() }) else {
        return ptr::null();
    };
    usize::try_from(spec_idx)
        .ok()
        .and_then(|i| parsed.specs.get(i))
        .and_then(|sp| sp.cols.get(col_idx as usize))
        .map_or(ptr::null(), |c| c.as_ptr())
}

/// C-ABI mirror of `(member, key)` pair for `sift_scope_plan::legs::pairs_distinct`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftRsScopePair {
    pub member: i64,
    pub key: i64,
}

/// Sorts and deduplicates `(member, key)` pairs in place via `sift_scope_plan::legs::pairs_distinct`.
///
/// # Safety
/// `pairs` must hold `n` writable `SiftRsScopePair`s when `n > 0`.
pub unsafe extern "C" fn sift_rs_scope_pairs_distinct(
    pairs: *mut SiftRsScopePair,
    n: usize,
) -> usize {
    if n <= 1 || pairs.is_null() {
        return n;
    }
    // SAFETY: caller guarantees `pairs` holds `n` writable elements.
    let sl = unsafe { slice::from_raw_parts_mut(pairs, n) };
    let mut vec: Vec<ScopePair> = sl
        .iter()
        .map(|p| ScopePair {
            member: p.member,
            key: p.key,
        })
        .collect();
    let kept = pairs_distinct(&mut vec);
    for (dst, src) in sl.iter_mut().zip(vec.iter()) {
        *dst = SiftRsScopePair {
            member: src.member,
            key: src.key,
        };
    }
    kept
}

use core::cell::RefCell;
use sift_scope_plan::route_plan::{
    RouteMemoCaches, RouteMemoKey, RouteShareMemoEntry, RouteWhyCode,
};

thread_local! {
    static ROUTE_MEMO_TLS: RefCell<RouteMemoCaches> = RefCell::new(RouteMemoCaches::new());
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn route_share_cache_get_rs(
    cache_epoch: u64,
    max_entries: usize,
    inval: u64,
    cid: u32,
    relid: u32,
    summary_oid: u32,
    ord: c_int,
    member_col: c_int,
    keys: &[i64],
    jsbp: c_int,
) -> Option<(f64, u8, bool)> {
    let key = RouteMemoKey {
        relid,
        summary_oid,
        ord,
        member_col,
        keys: keys.to_vec(),
    };
    ROUTE_MEMO_TLS
        .with(|c| {
            c.borrow_mut()
                .get_share(cache_epoch, max_entries, inval, cid, &key, jsbp)
        })
        .map(|e| (e.share, e.why as u8, e.used_join_share))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn route_share_cache_put_rs(
    cache_epoch: u64,
    max_entries: usize,
    inval: u64,
    cid: u32,
    relid: u32,
    summary_oid: u32,
    ord: c_int,
    member_col: c_int,
    keys: &[i64],
    jsbp: c_int,
    share: f64,
    why_code: u8,
    used_join_share: bool,
) {
    let key = RouteMemoKey {
        relid,
        summary_oid,
        ord,
        member_col,
        keys: keys.to_vec(),
    };
    let entry = RouteShareMemoEntry {
        inval,
        cid,
        join_share_bp: jsbp,
        used_join_share,
        share,
        why: RouteWhyCode::from_u8(why_code),
    };
    ROUTE_MEMO_TLS.with(|c| {
        c.borrow_mut()
            .put_share(cache_epoch, max_entries, key, entry)
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn route_exact_cache_get_rs(
    cache_epoch: u64,
    max_entries: usize,
    inval: u64,
    cid: u32,
    relid: u32,
    summary_oid: u32,
    ord: c_int,
    keys: &[i64],
) -> Option<f64> {
    let key = RouteMemoKey {
        relid,
        summary_oid,
        ord,
        member_col: 0,
        keys: keys.to_vec(),
    };
    ROUTE_MEMO_TLS.with(|c| {
        c.borrow_mut()
            .get_exact(cache_epoch, max_entries, inval, cid, &key)
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn route_exact_cache_put_rs(
    cache_epoch: u64,
    max_entries: usize,
    inval: u64,
    cid: u32,
    relid: u32,
    summary_oid: u32,
    ord: c_int,
    keys: &[i64],
    exact: f64,
) {
    let key = RouteMemoKey {
        relid,
        summary_oid,
        ord,
        member_col: 0,
        keys: keys.to_vec(),
    };
    ROUTE_MEMO_TLS.with(|c| {
        c.borrow_mut()
            .put_exact(cache_epoch, max_entries, key, inval, cid, exact);
    });
}
