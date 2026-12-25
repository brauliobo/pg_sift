//! C-ABI FFI exports for `col/api/ident.h`, `col/api/schema.h`, and `col/arr_img.h`,
//! replacing `src/col/api/ident.c`, `src/col/schema.c`, and `src/col/arr_img.c`.
//! Backed by `sift-col-api`.

use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::align::align8_u64;
use sift_abi::bytes::u32_at;
pub use sift_abi::col::SIFT_COLK_GROUP;
pub use sift_abi::col::SIFT_COLK_SCALAR;
pub use sift_abi::col::SIFT_COLS_F4;
pub use sift_abi::col::SIFT_COLS_F8;
pub use sift_abi::col::SIFT_COLS_INT;
pub use sift_abi::col::SIFT_COLS_STR;
pub use sift_abi::col::SIFT_COLS_VAR;
use sift_abi::col::SIFT_COLT_BYTEA;
pub use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::col::SIFT_COLT_ENUM;
pub use sift_abi::col::SIFT_COLT_INT2;
pub use sift_abi::col::SIFT_COLT_INT4;
pub use sift_abi::col::SIFT_COLT_INT8;
use sift_abi::col::SIFT_COLT_INTERVAL;
use sift_abi::col::SIFT_COLT_MACADDR;
use sift_abi::col::SIFT_COLT_MACADDR8;
use sift_abi::col::SIFT_COLT_MONEY;
pub use sift_abi::col::SIFT_COLT_NUMERIC;
pub use sift_abi::col::SIFT_COLT_TEXT;
use sift_abi::col::SIFT_COLT_TIME;
pub use sift_abi::col::SIFT_COLT_TIMESTAMP;
pub use sift_abi::col::SIFT_COLT_TIMESTAMPTZ;
use sift_abi::col::SIFT_COLT_TIMETZ;
use sift_abi::col::SIFT_COLT_UUID;
use sift_abi::col::SIFT_COLT_VARLENA;
use sift_bm25::varint::align4;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_col_api::format::{SIFT_COL_MAX_LANES, SIFT_COL_MAX_SCALE};
use sift_col_api::ident::ident_take;
use sift_col_api::schema::{
    SCHEMA_MAGIC, SIFT_COL_SHAPE_INET, SIFT_COL_SHAPE_RANGE, SIFT_COLD_CODED, SIFT_COLD_DERIVED,
    SIFT_COLD_FOUND, SIFT_COLD_NET, SIFT_COLD_SCOPE, SIFT_COLD_SHAPE,
};

use crate::am_table_ffi::host_helpers::{
    cstr_bytes, host_alloc, host_limit, host_strdup_bytes, si_append, write_err,
};
use crate::c_host::sift_host_hash_bytes;

// ============================================================================
// 1. C-ABI mirrors of `SiftColDef`, `SiftColSchema`, `SiftArrImg`
// ============================================================================

/// C-ABI mirror of `SiftColDef` in `src/col/api/leaf.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub col_type: u8,
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub name: *const c_char,
}

/// C-ABI mirror of `SiftColSchema` in `src/col/api/schema.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColSchema {
    pub ncols: c_int,
    pub ngroups: c_int,
    pub contain: bool,
    pub wide: bool,
    pub kinds: bool,
    pub connected: bool,
    pub coded: bool,
    pub scoped: bool,
    pub cols: *mut SiftColDef,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub hash: u32,
}

/// C-ABI mirror of `SiftArrImg` in `src/col/arr_img.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftArrImg {
    pub p: *const u8,
    pub len: u64,
    pub pos: u64,
    pub idx: u32,
    pub nitems: u32,
    pub nullmap: *const u8,
    pub kind: u32,
}

/// C-ABI mirror of `SiftArrStep` in `src/col/arr_img.h`.
#[repr(i32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftArrStep {
    Bad = -1,
    End = 0,
    Null = 1,
    Value = 2,
}

pub const SIFT_COLT_END: u8 = 23;

const SIFT_TBL_F2_MAX_COLS: i64 = 1600;
const SIFT_CONN_MAX_CONNECTIONS: usize = 8;
const SIFT_SCOPE_MAX: i64 = 4;
const SIFT_COL_MAX_WIDE_SCALE: u8 = 38;

// ============================================================================
// 2. `col/api/ident.c` -> `sift_rs_ident_take`
// ============================================================================

/// Non-longjmping Rust backing for `sift_ident_take` (`src/col/api/ident.h`).
///
/// Advances `*pp` to the stop delimiter (or NUL) and returns a `palloc`'d
/// NUL-terminated identifier. On syntax error (unclosed quote or trailing tokens),
/// populates `err` with `ERR_INVALID_PARAM` and returns null.
///
/// # Safety
/// `pp` must point to a valid NUL-terminated C string pointer; `stops` must be a
/// valid NUL-terminated C string; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ident_take(
    pp: *mut *const c_char,
    stops: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_char {
    if pp.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `pp` points to a readable `*const c_char`.
    let start_ptr = unsafe { *pp };
    if start_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `*pp` and `stops` are valid NUL-terminated C strings.
    let raw = unsafe { cstr_bytes(start_ptr) };
    // SAFETY: caller guarantees `stops` is a valid NUL-terminated C string.
    let stop_bytes = unsafe { cstr_bytes(stops) };

    if let (Ok(input_str), Ok(stops_str)) =
        (core::str::from_utf8(raw), core::str::from_utf8(stop_bytes))
    {
        match ident_take(input_str, stops_str) {
            Ok((name, rest)) => {
                let consumed = input_str.len() - rest.len();
                // SAFETY: `consumed <= raw.len()`, stays inside the input string.
                unsafe { *pp = start_ptr.add(consumed) };
                // SAFETY: allocates in `CurrentMemoryContext` (null).
                return unsafe { host_strdup_bytes(ptr::null_mut(), name.as_bytes()) };
            }
            Err(e) => {
                let msg = e.to_string();
                // SAFETY: `err` is null or writable per caller contract.
                unsafe { write_err(err, SiftStatus::ErrInvalidParam, &msg, "", "") };
                return ptr::null_mut();
            }
        }
    }

    // Raw-byte fallback for non-UTF8 database encodings (matches `ident.c` byte-for-byte).
    let mut pos = 0usize;
    while pos < raw.len() && raw[pos].is_ascii_whitespace() {
        pos += 1;
    }
    let mut out = Vec::new();
    if pos < raw.len() && raw[pos] == b'"' {
        let open = pos;
        pos += 1;
        let mut closed = false;
        while let Some(&b) = raw.get(pos) {
            pos += 1;
            if b != b'"' {
                out.push(b);
                continue;
            }
            if raw.get(pos) == Some(&b'"') {
                out.push(b'"');
                pos += 1;
                continue;
            }
            closed = true;
            break;
        }
        if !closed {
            let s = String::from_utf8_lossy(&raw[open..]);
            let msg = format!(
                "invalid list of column names: the quote that opens at \"{s}\" is not closed"
            );
            // SAFETY: `err` is null or writable.
            unsafe { write_err(err, SiftStatus::ErrInvalidParam, &msg, "", "") };
            return ptr::null_mut();
        }
        while pos < raw.len() && raw[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < raw.len() && !stop_bytes.contains(&raw[pos]) {
            let s = String::from_utf8_lossy(&raw[pos..]);
            let msg = format!("invalid list of column names: \"{s}\" follows a quoted name");
            // SAFETY: `err` is null or writable.
            unsafe { write_err(err, SiftStatus::ErrInvalidParam, &msg, "", "") };
            return ptr::null_mut();
        }
    } else {
        let mut end = pos;
        while end < raw.len() && !stop_bytes.contains(&raw[end]) {
            end += 1;
        }
        let mut trimmed = end;
        while trimmed > pos && raw[trimmed - 1].is_ascii_whitespace() {
            trimmed -= 1;
        }
        out.extend_from_slice(&raw[pos..trimmed]);
        pos = end;
    }
    // SAFETY: `pos <= raw.len()`, within input C string.
    unsafe { *pp = start_ptr.add(pos) };
    // SAFETY: allocates in `CurrentMemoryContext`.
    unsafe { host_strdup_bytes(ptr::null_mut(), &out) }
}

// ============================================================================
// 3. `col/schema.c` -> `sift_cschema_*`
// ============================================================================

#[inline]
pub(crate) unsafe fn def_has_path(d: &SiftColDef) -> bool {
    // SAFETY: caller guarantees valid `d.path`.
    !unsafe { cstr_bytes(d.path) }.is_empty()
}

#[inline]
pub(crate) unsafe fn def_has_kinds(d: &SiftColDef) -> bool {
    // SAFETY: caller guarantees valid `d.path`.
    d.store != SIFT_COLS_VAR
        && unsafe { def_has_path(d) }
        && d.lane == 0
        && (d.flags & SIFT_COLD_DERIVED) == 0
}

#[inline]
pub(crate) fn def_is_image(d: &SiftColDef) -> bool {
    d.col_type == SIFT_COLT_VARLENA
        || d.col_type == SIFT_COLT_MACADDR
        || d.col_type == SIFT_COLT_MACADDR8
        || d.col_type == SIFT_COLT_TIMETZ
        || (d.store == SIFT_COLS_STR
            && (d.col_type == SIFT_COLT_UUID || d.col_type == SIFT_COLT_BYTEA))
}

#[inline]
pub(crate) fn def_needs_wide(d: &SiftColDef) -> bool {
    d.lanes > 0
        || d.lane > 0
        || d.col_type == SIFT_COLT_MONEY
        || d.col_type == SIFT_COLT_INTERVAL
        || d.col_type == SIFT_COLT_TIME
        || d.col_type == SIFT_COLT_ENUM
        || def_is_image(d)
}

#[inline]
pub(crate) const fn col_shape_of(lane: u8, col_type: u8, flags: u16, lanes: u8) -> u8 {
    if lane != 0 || col_type != SIFT_COLT_VARLENA || (flags & SIFT_COLD_SHAPE) == 0 {
        return 0;
    }
    if (flags & SIFT_COLD_NET) != 0 {
        SIFT_COL_SHAPE_INET
    } else if lanes == 3 {
        SIFT_COL_SHAPE_RANGE
    } else {
        0
    }
}

#[inline]
pub(crate) fn def_shape(d: &SiftColDef) -> u8 {
    col_shape_of(d.lane, d.col_type, d.flags, d.lanes)
}

unsafe fn schema_check_c(defs: &[SiftColDef]) -> Option<&'static str> {
    let max_cols = host_limit(c"tbl_f2_columns", SIFT_TBL_F2_MAX_COLS);
    let max_wide = host_limit(c"wide_digits", i64::from(SIFT_COL_MAX_WIDE_SCALE));
    let max_int = host_limit(c"int_digits", i64::from(SIFT_COL_MAX_SCALE));
    let max_scope = host_limit(c"scope_max", SIFT_SCOPE_MAX);

    let n = defs.len();
    if n < 1 || (n as i64) > max_cols {
        return Some("the number of leaves is out of range");
    }
    let mut nconn = 0usize;
    let mut nscope = 0usize;

    for (i, d) in defs.iter().enumerate() {
        if (d.flags & SIFT_COLD_FOUND) != 0 {
            nconn += 1;
        }
        if (d.flags & SIFT_COLD_SCOPE) != 0 {
            nscope += 1;
        }
        if i32::from(d.id) != i as i32 {
            return Some("leaf ids must be 0..n-1 in order");
        }
        if d.kind != SIFT_COLK_SCALAR && d.kind != SIFT_COLK_GROUP {
            return Some("unknown leaf kind");
        }
        if d.store < SIFT_COLS_INT || d.store > SIFT_COLS_VAR {
            return Some("unknown storage class");
        }
        if d.col_type >= SIFT_COLT_END {
            return Some("unknown leaf type");
        }
        if d.store == SIFT_COLS_VAR && (d.kind != SIFT_COLK_SCALAR || d.parent != -1) {
            return Some("a variable-length leaf is a top level scalar");
        }
        // SAFETY: caller guarantees `d.path` is a valid NUL-terminated C string.
        let path_len = unsafe { cstr_bytes(d.path) }.len();
        if path_len > usize::from(u16::MAX) {
            return Some("leaf path too long");
        }
        let scale_lim = if d.lanes > 1 || d.lane > 0 {
            max_wide
        } else {
            max_int
        };
        if i64::from(d.scale) > scale_lim || (d.scale > 0 && d.store != SIFT_COLS_INT) {
            return Some(
                "a scale belongs to an integer leaf and is at most 18 (38 for a wide one)",
            );
        }
        if d.lanes > SIFT_COL_MAX_LANES
            || d.lanes == 1
            || (d.lanes > 1 && (d.lane != 0 || i + usize::from(d.lanes) > n))
        {
            return Some("a wide leaf has 2 or 3 lanes, all inside the leaf list");
        }
        if d.lanes > 1 || d.lane > 0 {
            if d.kind != SIFT_COLK_SCALAR
                || d.parent != -1
                || d.store == SIFT_COLS_VAR
                || (d.lane > 0 && d.store != SIFT_COLS_INT)
            {
                return Some(
                    "a wide leaf is a top level scalar of storage class INT or STR, its other lanes INT",
                );
            }
            for k in 1..usize::from(d.lanes) {
                if defs[i + k].lane != k as u8 {
                    return Some("the leaves after a wide head are its lanes");
                }
            }
            if d.lane > 0 {
                let lane_idx = usize::from(d.lane);
                if d.lane >= SIFT_COL_MAX_LANES
                    || i < lane_idx
                    || defs[i - lane_idx].lanes <= d.lane
                    || defs[i - lane_idx].attno != d.attno
                    || defs[i - lane_idx].col_type != d.col_type
                    || defs[i - lane_idx].scale != d.scale
                {
                    return Some("a lane must follow its head and agree with it");
                }
            }
        }
        if d.kind == SIFT_COLK_GROUP && (d.parent != -1 || d.store != SIFT_COLS_INT) {
            return Some("a group is a top level leaf of storage class INT");
        }
        if d.kind == SIFT_COLK_SCALAR && d.parent != -1 {
            let p = d.parent;
            if p < 0 || (p as usize) >= i || defs[p as usize].kind != SIFT_COLK_GROUP {
                return Some("the parent of a child must be an earlier group");
            }
        }
    }
    if nconn > SIFT_CONN_MAX_CONNECTIONS || (nscope as i64) > max_scope {
        return Some("more connection or scope leaves than an index holds");
    }
    None
}

unsafe fn push_disk_def(out: &mut Vec<u8>, d: &SiftColDef, with_flags: bool) {
    // SAFETY: caller guarantees `d.path` is a valid C string.
    let path = unsafe { cstr_bytes(d.path) };
    let flags = if with_flags { d.flags } else { 0 };
    out.extend_from_slice(&d.id.to_le_bytes());
    out.extend_from_slice(&d.parent.to_le_bytes());
    out.push(d.kind);
    out.push(d.store);
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&d.attno.to_le_bytes());
    out.extend_from_slice(&(path.len() as u16).to_le_bytes());
    out.push(d.col_type);
    out.push(d.scale);
    out.push(d.lanes);
    out.push(d.lane);
    out.extend_from_slice(path);
}

unsafe fn schema_hash_c(defs: &[SiftColDef]) -> u32 {
    let mut buf = Vec::with_capacity(defs.len() * 24);
    for d in defs {
        // SAFETY: `d.path` is a valid C string.
        unsafe { push_disk_def(&mut buf, d, false) };
    }
    // SAFETY: `buf` is readable for `buf.len()` bytes; host hash is infallible.
    unsafe { sift_host_hash_bytes(buf.as_ptr(), buf.len()) }
}

unsafe fn schema_build_c(mcxt: *mut HostMemCtx, defs: &[SiftColDef]) -> *mut SiftColSchema {
    let n = defs.len();
    // SAFETY: allocates `SiftColSchema` zero-initialized in `mcxt`.
    let s = unsafe { host_alloc(mcxt, core::mem::size_of::<SiftColSchema>(), 8, true) }
        .cast::<SiftColSchema>();
    if s.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: allocates `n` `SiftColDef` entries in `mcxt`.
    let cols =
        unsafe { host_alloc(mcxt, core::mem::size_of_val(defs), 8, true) }.cast::<SiftColDef>();
    if cols.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `s` is newly allocated and valid.
    let sr = unsafe { &mut *s };
    sr.ncols = n as c_int;
    sr.cols = cols;

    for (i, d) in defs.iter().enumerate() {
        let mut copy = *d;
        // SAFETY: `d.path` is valid C string; duplicates into `mcxt`.
        copy.path = unsafe { host_strdup_bytes(mcxt, cstr_bytes(d.path)) };
        copy.name = if d.name.is_null() {
            ptr::null()
        } else {
            // SAFETY: `d.name` is non-null valid C string.
            unsafe { host_strdup_bytes(mcxt, cstr_bytes(d.name)) }
        };
        // SAFETY: `i < n` within `cols`.
        unsafe { *cols.add(i) = copy };
        if d.kind == SIFT_COLK_GROUP {
            sr.ngroups += 1;
        }
        sr.wide |= def_needs_wide(d);
        sr.contain |= def_shape(d) != 0;
        // SAFETY: `d.path` is valid.
        sr.kinds |= unsafe { def_has_kinds(d) };
        sr.connected |= (d.flags & SIFT_COLD_FOUND) != 0;
        sr.scoped |= (d.flags & SIFT_COLD_SCOPE) != 0;
        sr.coded |= (d.flags & SIFT_COLD_CODED) != 0;
    }
    // SAFETY: all `defs` paths are valid.
    sr.hash = unsafe { schema_hash_c(defs) };

    if sr.ngroups > 0 {
        let mut child_off = vec![0i16; n + 1];
        let mut nchild = 0usize;
        for d in defs {
            if d.parent >= 0 {
                child_off[d.parent as usize + 1] += 1;
                nchild += 1;
            }
        }
        for g in 0..n {
            child_off[g + 1] += child_off[g];
        }
        let mut fill = vec![0i16; n];
        let mut children = vec![0i16; nchild.max(1)];
        for (i, d) in defs.iter().enumerate() {
            if d.parent >= 0 {
                let g = d.parent as usize;
                let pos = (child_off[g] + fill[g]) as usize;
                fill[g] += 1;
                children[pos] = i as i16;
            }
        }
        // SAFETY: allocates `child_off` and `children` arrays in `mcxt`.
        let c_off = unsafe { host_alloc(mcxt, (n + 1) * core::mem::size_of::<i16>(), 2, false) }
            .cast::<i16>();
        // SAFETY: allocates `children` in `mcxt`.
        let c_ch =
            unsafe { host_alloc(mcxt, children.len() * core::mem::size_of::<i16>(), 2, false) }
                .cast::<i16>();
        if !c_off.is_null() && !c_ch.is_null() {
            // SAFETY: destination buffers have exact lengths allocated above.
            unsafe {
                ptr::copy_nonoverlapping(child_off.as_ptr(), c_off, n + 1);
                ptr::copy_nonoverlapping(children.as_ptr(), c_ch, children.len());
            }
            sr.child_off = c_off;
            sr.children = c_ch;
        }
    }
    s
}

/// Non-longjmping Rust backing for `sift_cschema_create` (`src/col/api/schema.h`).
///
/// # Safety
/// `mcxt` must be null or a valid host `MemoryContext`; when `n > 0`, `defs` must
/// point to `n` valid `SiftColDef` entries; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cschema_create(
    mcxt: *mut HostMemCtx,
    defs: *const SiftColDef,
    n: c_int,
    err: *mut SiftErrBuf,
) -> *mut SiftColSchema {
    // SAFETY: caller guarantees `defs` has `n` readable entries.
    let slice = unsafe { opt_slice(defs, n.max(0) as usize) };
    // SAFETY: `slice` entries have valid `path` pointers.
    if let Some(why) = unsafe { schema_check_c(slice) } {
        let msg = format!("invalid sift_col leaf list: {why}");
        // SAFETY: `err` is null or writable.
        unsafe { write_err(err, SiftStatus::ErrInvalidParam, &msg, "", "") };
        return ptr::null_mut();
    }
    // SAFETY: validated `slice` and valid `mcxt`.
    unsafe { schema_build_c(mcxt, slice) }
}

unsafe fn schema_count_flag(s: *const SiftColSchema, flag: u16) -> c_int {
    if s.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `s` and `s.cols` of length `s.ncols`.
    let sr = unsafe { &*s };
    if sr.ncols <= 0 || sr.cols.is_null() {
        return 0;
    }
    // SAFETY: `sr.cols` has `sr.ncols` elements.
    let cols = unsafe { core::slice::from_raw_parts(sr.cols, sr.ncols as usize) };
    cols.iter().filter(|d| (d.flags & flag) != 0).count() as c_int
}

/// # Safety
/// `s` must point to a valid `SiftColSchema`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cschema_nconn(s: *const SiftColSchema) -> c_int {
    // SAFETY: caller guarantees valid `s`.
    unsafe { schema_count_flag(s, SIFT_COLD_FOUND) }
}

/// # Safety
/// `s` must point to a valid `SiftColSchema`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cschema_nscope(s: *const SiftColSchema) -> c_int {
    // SAFETY: caller guarantees valid `s`.
    unsafe { schema_count_flag(s, SIFT_COLD_SCOPE) }
}

/// # Safety
/// `s` must point to a valid `SiftColSchema`; `out` must be a valid `StringInfo`.
/// Serializes `SiftColSchema` into a newly allocated byte vector (for Rust callers).
///
/// # Safety
/// `s` must be null or a valid `SiftColSchema` pointer.
pub(crate) unsafe fn cschema_serialize_vec(s: *const SiftColSchema) -> Vec<u8> {
    if s.is_null() {
        return Vec::new();
    }
    // SAFETY: caller guarantees valid `s`.
    let sr = unsafe { &*s };
    if sr.ncols < 0 || (sr.ncols > 0 && sr.cols.is_null()) {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity(12 + (sr.ncols as usize) * 24);
    buf.extend_from_slice(&SCHEMA_MAGIC.to_le_bytes());
    buf.extend_from_slice(&(sr.ncols as u32).to_le_bytes());
    buf.extend_from_slice(&sr.hash.to_le_bytes());
    if sr.ncols > 0 {
        // SAFETY: `sr.cols` has `sr.ncols` elements.
        let cols = unsafe { core::slice::from_raw_parts(sr.cols, sr.ncols as usize) };
        for d in cols {
            // SAFETY: each `d.path` is valid.
            unsafe { push_disk_def(&mut buf, d, true) };
        }
    }
    buf
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cschema_serialize(s: *const SiftColSchema, out: *mut c_void) {
    if s.is_null() || out.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `s`.
    let buf = unsafe { cschema_serialize_vec(s) };
    if buf.is_empty() {
        return;
    }
    // SAFETY: `out` is a valid `StringInfo`.
    let _ = unsafe { si_append(out, &buf) };
}

/// # Safety
/// `mcxt` must be null or a valid host `MemoryContext`; `data` must be readable
/// for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cschema_parse(
    mcxt: *mut HostMemCtx,
    data: *const c_void,
    len: usize,
) -> *mut SiftColSchema {
    if data.is_null() || len < 12 {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `data` is readable for `len` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(data.cast::<u8>(), len) };
    let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let ncols = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let stored_hash = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if magic != SCHEMA_MAGIC || ncols < 1 || i64::from(ncols) > SIFT_TBL_F2_MAX_COLS {
        return ptr::null_mut();
    }
    let mut pos = 12usize;
    let mut path_bufs: Vec<Vec<u8>> = Vec::with_capacity(ncols as usize);
    let mut defs: Vec<SiftColDef> = Vec::with_capacity(ncols as usize);
    for _ in 0..ncols {
        if len - pos < 16 {
            return ptr::null_mut();
        }
        let d = &bytes[pos..pos + 16];
        pos += 16;
        let id = i16::from_le_bytes([d[0], d[1]]);
        let parent = i16::from_le_bytes([d[2], d[3]]);
        let kind = d[4];
        let store = d[5];
        let flags = u16::from_le_bytes([d[6], d[7]]);
        let attno = i16::from_le_bytes([d[8], d[9]]);
        let pathlen = usize::from(u16::from_le_bytes([d[10], d[11]]));
        let col_type = d[12];
        let scale = d[13];
        let lanes = d[14];
        let lane = d[15];
        if len - pos < pathlen {
            return ptr::null_mut();
        }
        let mut p = Vec::with_capacity(pathlen + 1);
        p.extend_from_slice(&bytes[pos..pos + pathlen]);
        p.push(0);
        pos += pathlen;
        path_bufs.push(p);
        defs.push(SiftColDef {
            id,
            parent,
            kind,
            store,
            flags,
            attno,
            col_type,
            path: ptr::null(),
            scale,
            lanes,
            lane,
            name: ptr::null(),
        });
    }
    for (def, pbuf) in defs.iter_mut().zip(path_bufs.iter()) {
        def.path = pbuf.as_ptr().cast::<c_char>();
    }
    // SAFETY: `defs` paths point into live `path_bufs` NUL-terminated vectors.
    let valid = unsafe { schema_check_c(&defs).is_none() && schema_hash_c(&defs) == stored_hash };
    if !valid {
        return ptr::null_mut();
    }
    // SAFETY: `defs` validated and `mcxt` valid.
    unsafe { schema_build_c(mcxt, &defs) }
}

// ============================================================================
// 4. `col/arr_img.c` -> `sift_arr_img_open`, `sift_arr_img_next`
// ============================================================================

const ARR_HDR: u64 = 16;
const ARR_MAXDIM: i32 = 6;
const ARR_OID_TEXT: u32 = 25;
const ARR_OID_VARCHAR: u32 = 1043;
const ARR_OID_INT4: u32 = 23;
const ARR_OID_INT8: u32 = 20;
const SIFT_ARR_TEXT: u32 = 1;
const SIFT_ARR_INT4: u32 = 2;

#[inline]
fn elem_type_ok(kind: u32, oid: u32) -> bool {
    if kind == SIFT_ARR_TEXT {
        oid == ARR_OID_TEXT || oid == ARR_OID_VARCHAR
    } else if kind == SIFT_ARR_INT4 {
        oid == ARR_OID_INT4
    } else {
        oid == ARR_OID_INT8
    }
}

/// # Safety
/// `a` must be valid writable; `img` must be readable for `img_len` bytes.
pub unsafe extern "C" fn sift_arr_img_open(
    a: *mut SiftArrImg,
    kind: u32,
    img: *const u8,
    img_len: u32,
) -> bool {
    if cfg!(target_endian = "big") || a.is_null() || img.is_null() || u64::from(img_len) < ARR_HDR {
        return false;
    }
    // SAFETY: caller guarantees `img` is readable for `img_len` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(img, img_len as usize) };
    if (bytes[0] & 3) != 0 {
        return false;
    }
    let vl = u64::from(u32_at(bytes, 0) >> 2);
    if vl < ARR_HDR || vl > u64::from(img_len) {
        return false;
    }
    let ndim = u32_at(bytes, 4) as i32;
    let dataoff = u32_at(bytes, 8) as i32;
    let elemtype = u32_at(bytes, 12);
    if !(0..=ARR_MAXDIM).contains(&ndim) || !elem_type_ok(kind, elemtype) {
        return false;
    }
    // SAFETY: `a` is valid writable.
    let out = unsafe { &mut *a };
    *out = SiftArrImg {
        p: img,
        len: vl,
        pos: 0,
        idx: 0,
        nitems: 0,
        nullmap: ptr::null(),
        kind,
    };
    if ndim == 0 {
        return true;
    }
    let hdr = ARR_HDR + 8 * (ndim as u64);
    if hdr > vl {
        return false;
    }
    let mut nitems = 1u64;
    for d in 0..(ndim as usize) {
        let dim = u32_at(bytes, ARR_HDR as usize + 4 * d) as i32;
        if dim < 0 {
            return false;
        }
        let Some(prod) = nitems.checked_mul(dim as u64) else {
            return false;
        };
        if prod > i32::MAX as u64 {
            return false;
        }
        nitems = prod;
    }
    out.nitems = nitems as u32;
    if dataoff != 0 {
        if dataoff < 0 || (dataoff as u64) < hdr + nitems.div_ceil(8) || (dataoff as u64) > vl {
            return false;
        }
        // SAFETY: `hdr <= vl <= img_len`.
        out.nullmap = unsafe { img.add(hdr as usize) };
        out.pos = dataoff as u64;
    } else {
        out.pos = align8_u64(hdr);
    }
    true
}

/// # Safety
/// `a` must be initialized by `sift_arr_img_open`; output pointers (`p`, `len`, `v`)
/// must be valid writable pointers for the respective element kind.
pub unsafe extern "C" fn sift_arr_img_next(
    a: *mut SiftArrImg,
    p: *mut *const u8,
    len: *mut u32,
    v: *mut i64,
) -> SiftArrStep {
    if a.is_null() {
        return SiftArrStep::Bad;
    }
    // SAFETY: `a` is valid writable.
    let st = unsafe { &mut *a };
    if st.idx >= st.nitems {
        return SiftArrStep::End;
    }
    if !st.nullmap.is_null() {
        let byte_idx = (st.idx >> 3) as usize;
        // SAFETY: `nullmap` spans `ceil(nitems / 8)` bytes within the opened image.
        let b = unsafe { *st.nullmap.add(byte_idx) };
        if ((b >> (st.idx & 7)) & 1) == 0 {
            st.idx += 1;
            return SiftArrStep::Null;
        }
    }
    st.idx += 1;
    // SAFETY: `st.p` is readable for `st.len` bytes per `sift_arr_img_open`.
    let bytes = unsafe { core::slice::from_raw_parts(st.p, st.len as usize) };

    if st.kind == SIFT_ARR_TEXT {
        if st.pos < st.len && bytes[st.pos as usize] == 0 {
            st.pos = align4(st.pos);
        }
        if st.pos >= st.len {
            return SiftArrStep::Bad;
        }
        let pos = st.pos as usize;
        let (total, hdr_len) = if (bytes[pos] & 1) != 0 {
            let t = u64::from(bytes[pos] >> 1);
            if t < 1 {
                return SiftArrStep::Bad;
            }
            (t, 1usize)
        } else {
            if st.pos + 4 > st.len {
                return SiftArrStep::Bad;
            }
            let hdr = u32_at(bytes, pos);
            if (hdr & 3) != 0 {
                return SiftArrStep::Bad;
            }
            let t = u64::from(hdr >> 2);
            if t < 4 {
                return SiftArrStep::Bad;
            }
            (t, 4usize)
        };
        if st.pos + total > st.len {
            return SiftArrStep::Bad;
        }
        // SAFETY: `p` and `len` are valid writable pointers for text arrays.
        unsafe {
            *p = st.p.add(pos + hdr_len);
            *len = (total as u32) - (hdr_len as u32);
        }
        st.pos += total;
        return SiftArrStep::Value;
    }

    let w: u64 = if st.kind == SIFT_ARR_INT4 { 4 } else { 8 };
    if st.pos + w > st.len {
        return SiftArrStep::Bad;
    }
    let pos = st.pos as usize;
    let val = if st.kind == SIFT_ARR_INT4 {
        i64::from(i32::from_le_bytes([
            bytes[pos],
            bytes[pos + 1],
            bytes[pos + 2],
            bytes[pos + 3],
        ]))
    } else {
        i64::from_le_bytes([
            bytes[pos],
            bytes[pos + 1],
            bytes[pos + 2],
            bytes[pos + 3],
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ])
    };
    // SAFETY: `v` is valid writable for integer arrays.
    unsafe { *v = val };
    st.pos += w;
    SiftArrStep::Value
}
