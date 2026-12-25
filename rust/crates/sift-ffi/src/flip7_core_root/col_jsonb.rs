//! JSONB / native-array shredding adapter replacing `src/col/jsonb.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::HostMemCtx;

use super::col_abi::{
    SIFT_COLD_ASTEXT, SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT,
    SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2,
    SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_TEXT, SiftColDef, SiftColRow, SiftColValue,
};
use super::host_alloc_in;

const SIFT_SHRED_BOOL: c_int = 0;
const SIFT_SHRED_INT2: c_int = 1;
const SIFT_SHRED_INT4: c_int = 2;
const SIFT_SHRED_FLOAT4: c_int = 4;
const SIFT_SHRED_FLOAT8: c_int = 5;
const SIFT_SHRED_TEXT: c_int = 6;
const SIFT_SHRED_ASTEXT: c_int = 7;

const SIFT_SHRED_ABSENT: u8 = 0;
const SIFT_SHRED_NULL: u8 = 1;
const SIFT_SHRED_VALUE: u8 = 2;
const SIFT_SHRED_OVERFLOW: u8 = 3;

const SIFT_SHRED_MAP: c_int = 2;
const SIFT_SHRED_NO_KEY: u32 = u32::MAX;

/// Testing toggle (`src/col/pg.h` `sift_test_col_no_present`).
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_no_present: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum LeafKind {
    RootCol = 0,
    Group = 1,
    ChildCol = 2,
    MapKey = 3,
    Present = 4,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ShredLeaf {
    def: SiftColDef,
    kind: LeafKind,
    col: c_int,
    group: c_int,
}

#[repr(C)]
struct ShredAttr {
    name: *mut c_char,
    attno: c_int,
    n: c_int,
    leaf: *mut ShredLeaf,
    array: bool,
    base: c_int,
    image: bool,
}

/// Opaque JSONB/array shredding adapter (`src/col/pg.h` `SiftColShredAdapter`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftColShredAdapter {
    spec: *mut c_void,
    sh: *mut c_void,
    mcxt: *mut HostMemCtx,
    keep_payloads: bool,
    natts: c_int,
    attr: *mut ShredAttr,
}

#[repr(C)]
#[derive(Default)]
struct SpecColInfo {
    name: *const c_char,
    shred_type: c_int,
    group: c_int,
}

#[repr(C)]
#[derive(Default)]
struct SpecGroupInfo {
    name: *const c_char,
    kind: c_int,
    ncols: c_int,
    cols: *const c_int,
}

#[repr(C)]
#[derive(Default)]
struct SlotData {
    state: u8,
    tag: u8,
    val_i: i64,
    val_f: f64,
    str_off: u32,
    str_len: u32,
}

unsafe fn sift_shred_reset_keys(sh: *mut c_void) {
    unsafe { crate::r3_col_ffi::shred_exports::sift_shred_reset_keys(sh.cast()) }
}

unsafe extern "C" {
    fn sift_flip7_jsonb_desc_attr_info(
        desc: *const c_void,
        attno: c_int,
        is_jsonb: *mut bool,
        is_array: *mut bool,
    ) -> *const c_char;
    fn sift_flip7_jsonb_spec_parse(
        mcxt: *mut HostMemCtx,
        cleaned: *const c_char,
        ncols_out: *mut c_int,
        ngroups_out: *mut c_int,
    ) -> *mut c_void;
    fn sift_flip7_jsonb_spec_col(spec: *const c_void, c: c_int, out: *mut SpecColInfo);
    fn sift_flip7_jsonb_spec_group(spec: *const c_void, g: c_int, out: *mut SpecGroupInfo);
    fn sift_col_options_paths(index: *const c_void) -> *const c_char;
    fn sift_flip7_jsonb_index_desc(index: *const c_void, natts_out: *mut c_int) -> *const c_void;
    fn sift_flip7_jsonb_present_mask(index: *const c_void, which: c_int, no_present: bool) -> u32;
    fn sift_flip7_jsonb_shred_ensure(
        mcxt: *mut HostMemCtx,
        spec: *mut c_void,
        keep_payloads: bool,
    ) -> *mut c_void;
    fn sift_flip7_jsonb_shred_set_pay_fn(sh: *mut c_void);
    fn sift_flip7_jsonb_shred_row_fill(
        sh: *mut c_void,
        mcxt: *mut HostMemCtx,
        natts: c_int,
        names: *const *const c_char,
        has_leaves: *const bool,
        is_array: *const bool,
        values: *const usize,
        isnull: *const bool,
        rc: *mut c_void,
        text_out: *mut *const c_char,
    ) -> bool;
    fn sift_flip7_jsonb_doc_slot(sh: *const c_void, col: c_int, idx: u32, out: *mut SlotData);
    fn sift_flip7_jsonb_doc_group_info(
        sh: *const c_void,
        grp: c_int,
        n_out: *mut u32,
        lstate_out: *mut u8,
        ltag_out: *mut u8,
    );
    fn sift_flip7_jsonb_doc_group_key(
        sh: *const c_void,
        grp: c_int,
        idx: u32,
        len_out: *mut u32,
    ) -> *const c_char;
    fn sift_flip7_jsonb_doc_pay(
        sh: *const c_void,
        key: i32,
        slot: u32,
        len_out: *mut u32,
        tag_out: *mut u8,
    ) -> *const c_char;
}

unsafe fn alloc_cstr(cx: *mut HostMemCtx, bytes: &[u8]) -> *mut c_char {
    // SAFETY: allocates NUL-terminated buffer in `cx`.
    let p = unsafe { host_alloc_in(cx, bytes.len() + 1, 1, false) }.cast::<u8>();
    if p.is_null() {
        return ptr::null_mut();
    }
    if !bytes.is_empty() {
        // SAFETY: `p` has `bytes.len() + 1` writable bytes.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len()) };
    }
    // SAFETY: writes trailing NUL byte.
    unsafe { *p.add(bytes.len()) = 0 };
    p.cast::<c_char>()
}

fn leading_key(path: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if path.first() == Some(&b'"') {
        let mut i = 1usize;
        while i < path.len() {
            if path[i] == b'"' {
                if i + 1 < path.len() && path[i + 1] == b'"' {
                    out.push(b'"');
                    i += 2;
                    continue;
                }
                break;
            }
            out.push(path[i]);
            i += 1;
        }
    } else {
        for &b in path {
            if b == b'.' || b == b'[' {
                break;
            }
            out.push(b);
        }
    }
    out
}

fn leaf_type(t: c_int) -> (u8, u8) {
    match t {
        SIFT_SHRED_BOOL => (SIFT_COLS_INT, SIFT_COLT_BOOL),
        SIFT_SHRED_INT2 => (SIFT_COLS_INT, SIFT_COLT_INT2),
        SIFT_SHRED_INT4 => (SIFT_COLS_INT, SIFT_COLT_INT4),
        SIFT_SHRED_FLOAT4 => (SIFT_COLS_F4, SIFT_COLT_FLOAT4),
        SIFT_SHRED_FLOAT8 => (SIFT_COLS_F8, SIFT_COLT_FLOAT8),
        SIFT_SHRED_TEXT | SIFT_SHRED_ASTEXT => (SIFT_COLS_STR, SIFT_COLT_TEXT),
        _ => (SIFT_COLS_INT, SIFT_COLT_INT8),
    }
}

unsafe fn take_image_marks(
    cx: *mut HostMemCtx,
    paths: *const c_char,
    attr: *mut ShredAttr,
    natts: c_int,
) -> *mut c_char {
    // SAFETY: caller passes a valid NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(paths) }.to_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut depth = 0i32;
    let mut start = true;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
        }
        if start && depth == 0 && b == b'+' {
            let rest = &bytes[idx + 1..];
            let ws = rest.iter().take_while(|&&c| c == b' ').count();
            let name_slice = &rest[ws..];
            let name_len = name_slice
                .iter()
                .take_while(|&&c| c != b'[' && c != b' ')
                .count();
            let cand = &name_slice[..name_len];
            if !attr.is_null() {
                for i in 1..=(natts as usize) {
                    // SAFETY: `attr` has `natts + 1` elements.
                    let at = unsafe { &mut *attr.add(i) };
                    if at.array && !at.name.is_null() {
                        // SAFETY: `at.name` is NUL-terminated.
                        let an = unsafe { CStr::from_ptr(at.name) }.to_bytes();
                        if an == cand {
                            at.image = true;
                        }
                    }
                }
            }
            continue;
        }
        if b != b' ' {
            start = (b == b',' && depth == 0) || (start && b == b'+');
        }
        out.push(b);
    }
    // SAFETY: allocates NUL-terminated string in `cx`.
    unsafe { alloc_cstr(cx, &out) }
}

/// Strips leading `+` array-image marks from a `paths` option string.
///
/// # Safety
/// `paths` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shred_strip_image_marks(paths: *const c_char) -> *mut c_char {
    if paths.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: allocates in `CurrentMemoryContext`.
    unsafe { take_image_marks(ptr::null_mut(), paths, ptr::null_mut(), 0) }
}

unsafe fn attr_of(a: &SiftColShredAdapter, path: *const c_char) -> Result<usize, Vec<u8>> {
    // SAFETY: `path` is NUL-terminated.
    let key = leading_key(unsafe { CStr::from_ptr(path) }.to_bytes());
    for i in 1..=(a.natts as usize) {
        // SAFETY: `a.attr` has `a.natts + 1` elements.
        let at = unsafe { &*a.attr.add(i) };
        if !at.name.is_null() {
            // SAFETY: `at.name` is NUL-terminated.
            if unsafe { CStr::from_ptr(at.name) }.to_bytes() == key.as_slice() {
                return Ok(i);
            }
        }
    }
    Err(key)
}

unsafe fn add_leaf(
    at: &mut ShredAttr,
    kind: LeafKind,
    parent: i16,
    kind_def: u8,
    path: *const c_char,
    col: c_int,
    group: c_int,
) -> *mut ShredLeaf {
    let idx = at.n as usize;
    at.n += 1;
    // SAFETY: `at.leaf` was pre-sized for `ncols + ngroups * 2 + 2` leaves.
    let l = unsafe { &mut *at.leaf.add(idx) };
    l.kind = kind;
    l.col = col;
    l.group = group;
    l.def = SiftColDef {
        id: 0,
        parent,
        kind: kind_def,
        store: 0,
        flags: 0,
        attno: 0,
        col_type: 0,
        path,
        scale: 0,
        lanes: 0,
        lane: 0,
        name: ptr::null(),
    };
    l
}

/// Core implementation of `sift_col_shred_create_for`; returns null and writes unknown key to `bad_key_out` on error.
///
/// # Safety
/// `mcxt`, `desc`, and `paths` must be valid pointers; `bad_key_out` may be null or writable for `bad_key_cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_shred_create_for(
    mcxt: *mut HostMemCtx,
    desc: *const c_void,
    natts: c_int,
    paths: *const c_char,
    bad_key_out: *mut c_char,
    bad_key_cap: usize,
) -> *mut SiftColShredAdapter {
    // SAFETY: allocates zeroed `SiftColShredAdapter` in `mcxt`.
    let a_ptr = unsafe { super::filter::host_alloc_typed::<SiftColShredAdapter>(mcxt, 1, true) };
    if a_ptr.is_null() {
        return ptr::null_mut();
    }
    let natts_u = natts.max(0) as usize;
    // SAFETY: allocates `attr[natts + 1]` in `mcxt`.
    let attr_ptr = unsafe { super::filter::host_alloc_typed::<ShredAttr>(mcxt, natts_u + 1, true) };
    if attr_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: initializes adapter fields.
    let a = unsafe { &mut *a_ptr };
    a.natts = natts;
    a.mcxt = mcxt;
    a.attr = attr_ptr;

    for i in 1..=natts_u {
        let mut is_jsonb = false;
        let mut is_array = false;
        // SAFETY: reads attribute info from `desc`.
        let name_ptr = unsafe {
            sift_flip7_jsonb_desc_attr_info(desc, i as c_int, &mut is_jsonb, &mut is_array)
        };
        if (is_jsonb || is_array) && !name_ptr.is_null() {
            // SAFETY: `name_ptr` is NUL-terminated.
            let name_bytes = unsafe { CStr::from_ptr(name_ptr) }.to_bytes();
            // SAFETY: `i <= natts_u`.
            let at = unsafe { &mut *a.attr.add(i) };
            // SAFETY: duplicates attribute name in `mcxt`.
            at.name = unsafe { alloc_cstr(mcxt, name_bytes) };
            at.attno = i as c_int;
            at.array = is_array;
        }
    }

    // SAFETY: strips image marks and sets `attr[i].image`.
    let cleaned = unsafe { take_image_marks(mcxt, paths, a.attr, natts) };
    let mut ncols = 0i32;
    let mut ngroups = 0i32;
    // SAFETY: parses one-level shred spec in `mcxt` inside `PG_TRY`.
    a.spec = unsafe { sift_flip7_jsonb_spec_parse(mcxt, cleaned, &mut ncols, &mut ngroups) };
    if a.spec.is_null() || ngroups < 1 {
        return ptr::null_mut();
    }

    let per_attr = (ncols as usize) + (ngroups as usize) * 2 + 2;
    for i in 1..=natts_u {
        // SAFETY: allocates `leaf` array in `mcxt`.
        let lp = unsafe {
            host_alloc_in(
                mcxt,
                per_attr * size_of::<ShredLeaf>(),
                align_of::<ShredLeaf>(),
                true,
            )
        }
        .cast::<ShredLeaf>();
        // SAFETY: `i <= natts_u`.
        unsafe { (*a.attr.add(i)).leaf = lp };
    }

    let write_bad_key = |bad: &[u8]| {
        if !bad_key_out.is_null() && bad_key_cap > 0 {
            let n = bad.len().min(bad_key_cap - 1);
            // SAFETY: `bad_key_out` has `bad_key_cap` writable bytes.
            unsafe {
                ptr::copy_nonoverlapping(bad.as_ptr(), bad_key_out.cast::<u8>(), n);
                *bad_key_out.add(n) = 0;
            }
        }
    };

    for c in 0..ncols {
        let mut ci = SpecColInfo::default();
        // SAFETY: reads column `c` from spec.
        unsafe { sift_flip7_jsonb_spec_col(a.spec, c, &mut ci) };
        if ci.group == 0 {
            // SAFETY: finds owning attribute.
            let idx = match unsafe { attr_of(a, ci.name) } {
                Ok(i) => i,
                Err(bad) => {
                    write_bad_key(&bad);
                    return ptr::null_mut();
                }
            };
            // SAFETY: duplicates column path in `mcxt`.
            let path = unsafe { alloc_cstr(mcxt, CStr::from_ptr(ci.name).to_bytes()) };
            // SAFETY: `idx <= natts_u`.
            let l = unsafe {
                add_leaf(
                    &mut *a.attr.add(idx),
                    LeafKind::RootCol,
                    -1,
                    SIFT_COLK_SCALAR,
                    path,
                    c,
                    0,
                )
            };
            let (store, ctype) = leaf_type(ci.shred_type);
            // SAFETY: `l` is valid.
            unsafe {
                (*l).def.store = store;
                (*l).def.col_type = ctype;
                if ci.shred_type == SIFT_SHRED_ASTEXT {
                    (*l).def.flags |= SIFT_COLD_ASTEXT;
                }
            }
        }
    }

    for g in 1..ngroups {
        let mut gi = SpecGroupInfo::default();
        // SAFETY: reads group `g` from spec.
        unsafe { sift_flip7_jsonb_spec_group(a.spec, g, &mut gi) };
        // SAFETY: finds owning attribute.
        let idx = match unsafe { attr_of(a, gi.name) } {
            Ok(i) => i,
            Err(bad) => {
                write_bad_key(&bad);
                return ptr::null_mut();
            }
        };
        // SAFETY: `idx <= natts_u`.
        let at = unsafe { &mut *a.attr.add(idx) };
        let gid = at.n as i16;
        // SAFETY: `gi.name` is NUL-terminated.
        let gname_bytes = unsafe { CStr::from_ptr(gi.name) }.to_bytes();
        // SAFETY: allocates group path in `mcxt`.
        let gpath = unsafe { alloc_cstr(mcxt, gname_bytes) };
        // SAFETY: appends group leaf.
        let gl = unsafe { add_leaf(at, LeafKind::Group, -1, SIFT_COLK_GROUP, gpath, -1, g) };
        // SAFETY: `gl` is valid.
        unsafe {
            (*gl).def.store = SIFT_COLS_INT;
            (*gl).def.col_type = SIFT_COLT_INT8;
        }
        if gi.kind == SIFT_SHRED_MAP {
            let mut kbuf = Vec::with_capacity(gname_bytes.len() + 4);
            kbuf.extend_from_slice(gname_bytes);
            kbuf.extend_from_slice(b"#key");
            // SAFETY: allocates map key path in `mcxt`.
            let kpath = unsafe { alloc_cstr(mcxt, &kbuf) };
            // SAFETY: appends map key leaf.
            let kl = unsafe { add_leaf(at, LeafKind::MapKey, gid, SIFT_COLK_SCALAR, kpath, -1, g) };
            // SAFETY: `kl` is valid.
            unsafe {
                (*kl).def.store = SIFT_COLS_STR;
                (*kl).def.col_type = SIFT_COLT_TEXT;
            }
        }
        for i in 0..(gi.ncols as usize) {
            // SAFETY: `gi.cols` holds `gi.ncols` column indices.
            let c = unsafe { *gi.cols.add(i) };
            let mut ci = SpecColInfo::default();
            // SAFETY: reads child column `c`.
            unsafe { sift_flip7_jsonb_spec_col(a.spec, c, &mut ci) };
            // SAFETY: allocates child path in `mcxt`.
            let cpath = unsafe { alloc_cstr(mcxt, CStr::from_ptr(ci.name).to_bytes()) };
            // SAFETY: appends child leaf.
            let cl =
                unsafe { add_leaf(at, LeafKind::ChildCol, gid, SIFT_COLK_SCALAR, cpath, c, g) };
            let (store, ctype) = leaf_type(ci.shred_type);
            // SAFETY: `cl` is valid.
            unsafe {
                (*cl).def.store = store;
                (*cl).def.col_type = ctype;
                if ci.shred_type == SIFT_SHRED_ASTEXT {
                    (*cl).def.flags |= SIFT_COLD_ASTEXT;
                }
            }
        }
    }

    a_ptr
}

/// Appends `#present` leaves to `a` according to bitmask `present`.
///
/// # Safety
/// `a` must be a valid `SiftColShredAdapter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_shred_add_present(a: *mut SiftColShredAdapter, present: u32) {
    // SAFETY: caller guarantees `a` is valid.
    let Some(a) = (unsafe { a.as_mut() }) else {
        return;
    };
    for i in 1..=(a.natts as usize) {
        // SAFETY: `i <= a.natts`.
        let at = unsafe { &mut *a.attr.add(i) };
        if at.n > 0 && !at.array && i < 32 && ((present >> i) & 1) != 0 && !at.name.is_null() {
            // SAFETY: `at.name` is NUL-terminated.
            let nbytes = unsafe { CStr::from_ptr(at.name) }.to_bytes();
            let mut pbuf = Vec::with_capacity(nbytes.len() + 8);
            pbuf.extend_from_slice(nbytes);
            pbuf.extend_from_slice(b"#present");
            // SAFETY: allocates presence path in `a.mcxt`.
            let path = unsafe { alloc_cstr(a.mcxt, &pbuf) };
            // SAFETY: appends presence leaf.
            let l = unsafe { add_leaf(at, LeafKind::Present, -1, SIFT_COLK_SCALAR, path, -1, -1) };
            // SAFETY: `l` is valid.
            unsafe {
                (*l).def.store = SIFT_COLS_INT;
                (*l).def.col_type = SIFT_COLT_BOOL;
            }
        }
    }
}

/// Drops the trailing `#present` leaf of `attno` if present.
///
/// # Safety
/// `a` must be a valid `SiftColShredAdapter` and `1 <= attno <= a.natts`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shred_drop_present(
    a: *mut SiftColShredAdapter,
    attno: c_int,
) -> bool {
    // SAFETY: caller guarantees `a` and `attno` are valid.
    let Some(a) = (unsafe { a.as_mut() }) else {
        return false;
    };
    // SAFETY: `attno <= a.natts`.
    let at = unsafe { &mut *a.attr.add(attno as usize) };
    if at.n == 0 {
        return false;
    }
    // SAFETY: `at.n - 1 < cap`.
    if unsafe { (*at.leaf.add((at.n - 1) as usize)).kind } != LeafKind::Present {
        return false;
    }
    at.n -= 1;
    true
}

/// Returns the bitmask of 1-based jsonb attributes of `index` that carry a `#present` leaf.
///
/// # Safety
/// `index` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_present_attrs(index: *const c_void, which: c_int) -> u32 {
    #[cfg(feature = "testing")]
    let no_present = sift_test_col_no_present.load(Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let no_present = false;
    // SAFETY: inspects PG relation syscache inside `PG_TRY`.
    unsafe { sift_flip7_jsonb_present_mask(index, which, no_present) }
}

/// Returns the number of shredded leaves for attribute `attno`.
///
/// # Safety
/// `a` must be valid and `1 <= attno <= a.natts`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shred_nleaves(
    a: *const SiftColShredAdapter,
    attno: c_int,
) -> c_int {
    // SAFETY: caller guarantees `a` and `attno` are valid.
    unsafe { (*(*a).attr.add(attno as usize)).n }
}

/// Copies the `i`-th leaf definition of attribute `attno` into `*def`.
///
/// # Safety
/// `a` and `def` must be valid pointers and `i < sift_col_shred_nleaves(a, attno)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shred_leaf(
    a: *const SiftColShredAdapter,
    attno: c_int,
    i: c_int,
    def: *mut SiftColDef,
) {
    // SAFETY: caller guarantees `a`, `attno`, `i`, and `def` are valid.
    unsafe {
        let at = &*(*a).attr.add(attno as usize);
        *def = (*at.leaf.add(i as usize)).def;
        if (*def).parent >= 0 {
            (*def).parent += at.base as i16;
        }
    }
}

/// Resets map key dictionary on `a`'s lazy shredder if created.
///
/// # Safety
/// `a` may be null or a valid `SiftColShredAdapter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shred_reset_keys(a: *mut SiftColShredAdapter) {
    // SAFETY: caller guarantees `a` is null or valid.
    if let Some(a) = unsafe { a.as_ref() }
        && !a.sh.is_null()
    {
        // SAFETY: resets shredder keys.
        unsafe { sift_shred_reset_keys(a.sh) };
    }
}

/// Enables overflow payload retention on `a`.
///
/// # Safety
/// `a` must be a valid `SiftColShredAdapter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shred_keep_payloads(a: *mut SiftColShredAdapter) {
    // SAFETY: caller guarantees `a` is valid.
    if let Some(a) = unsafe { a.as_mut() } {
        a.keep_payloads = true;
        if !a.sh.is_null() {
            // SAFETY: installs jsonb payload serializer on `a.sh`.
            unsafe { sift_flip7_jsonb_shred_set_pay_fn(a.sh) };
        }
    }
}

/// Returns whether array attribute `attno` retains its whole image beside elements.
///
/// # Safety
/// `a` must be valid and `1 <= attno <= a.natts`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shred_keeps_image(
    a: *const SiftColShredAdapter,
    attno: c_int,
) -> bool {
    // SAFETY: caller guarantees `a` and `attno` are valid.
    unsafe { (*(*a).attr.add(attno as usize)).image }
}

/// Sets the base leaf offset for array attribute `attno`.
///
/// # Safety
/// `a` must be valid and `1 <= attno <= a.natts`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_shred_set_base(
    a: *mut SiftColShredAdapter,
    attno: c_int,
    base: c_int,
) {
    // SAFETY: caller guarantees `a` and `attno` are valid.
    unsafe { (*(*a).attr.add(attno as usize)).base = base };
}

unsafe fn keep_payload(
    v: &mut SiftColValue,
    sh: *const c_void,
    mcxt: *mut HostMemCtx,
    key: i32,
    slot: u32,
) {
    let mut len = 0u32;
    let mut tag = 0u8;
    // SAFETY: looks up overflow payload in shredder doc.
    let p = unsafe { sift_flip7_jsonb_doc_pay(sh, key, slot, &mut len, &mut tag) };
    if p.is_null() {
        return;
    }
    // SAFETY: copies payload into `mcxt`.
    let dst = unsafe { host_alloc_in(mcxt, len as usize, 8, false) }.cast::<u8>();
    if dst.is_null() {
        return;
    }
    if len > 0 {
        // SAFETY: `p` has `len` bytes and `dst` is disjoint.
        unsafe { ptr::copy_nonoverlapping(p.cast::<u8>(), dst, len as usize) };
    }
    v.xp = dst.cast::<c_char>();
    v.xplen = len;
    v.tag = tag;
}

unsafe fn set_value(
    v: &mut SiftColValue,
    sh: *const c_void,
    mcxt: *mut HostMemCtx,
    text: *const c_char,
    col: c_int,
    shred_type: c_int,
    slot: u32,
) {
    *v = SiftColValue::zeroed();
    let mut sd = SlotData::default();
    // SAFETY: reads slot from `sh->doc.col[col]`.
    unsafe { sift_flip7_jsonb_doc_slot(sh, col, slot, &mut sd) };
    v.tag = sd.tag;
    match sd.state {
        SIFT_SHRED_ABSENT | SIFT_SHRED_NULL => {
            v.isnull = true;
            return;
        }
        SIFT_SHRED_OVERFLOW => {
            v.isnull = true;
            v.overflow = true;
            // SAFETY: copies optional payload into `mcxt`.
            unsafe { keep_payload(v, sh, mcxt, col, slot) };
            return;
        }
        _ => {}
    }
    match shred_type {
        SIFT_SHRED_FLOAT4 | SIFT_SHRED_FLOAT8 => v.v.f = sd.val_f,
        SIFT_SHRED_TEXT | SIFT_SHRED_ASTEXT => {
            v.v.s = if text.is_null() {
                ptr::null()
            } else {
                // SAFETY: `text` holds copied doc text buffer of at least `str_off + str_len`.
                unsafe { text.add(sd.str_off as usize) }
            };
            v.len = sd.str_len;
        }
        _ => v.v.i = sd.val_i,
    }
}

/// Shreds one tuple into `row->val` / `row->elem` in `mcxt`.
///
/// # Safety
/// `a`, `values`, `isnull`, `row`, `first`, and `mcxt` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_shred_row_rc(
    a: *mut SiftColShredAdapter,
    values: *const usize,
    isnull: *const bool,
    row: *mut SiftColRow,
    first: *const c_int,
    mcxt: *mut HostMemCtx,
    rc: *mut c_void,
) -> bool {
    // SAFETY: caller guarantees `a` is valid.
    let Some(a) = (unsafe { a.as_mut() }) else {
        return true;
    };
    if a.sh.is_null() {
        // SAFETY: lazily initializes shredder in `a.mcxt` inside `PG_TRY`.
        a.sh = unsafe { sift_flip7_jsonb_shred_ensure(a.mcxt, a.spec, a.keep_payloads) };
        if a.sh.is_null() {
            return false;
        }
    }
    let natts_u = a.natts.max(0) as usize;
    let mut names = Vec::with_capacity(natts_u);
    let mut has_leaves = Vec::with_capacity(natts_u);
    let mut is_array = Vec::with_capacity(natts_u);
    for i in 1..=natts_u {
        // SAFETY: `i <= natts_u`.
        let at = unsafe { &*a.attr.add(i) };
        names.push(at.name as *const c_char);
        has_leaves.push(at.n > 0);
        is_array.push(at.array);
    }
    let mut text: *const c_char = ptr::null();
    // SAFETY: runs PG jsonb/array shredding inside `PG_TRY` / `PG_FINALLY` and copies `doc.text` in `mcxt`.
    let ok = unsafe {
        sift_flip7_jsonb_shred_row_fill(
            a.sh,
            mcxt,
            a.natts,
            names.as_ptr(),
            has_leaves.as_ptr(),
            is_array.as_ptr(),
            values,
            isnull,
            rc,
            &mut text,
        )
    };
    if !ok {
        return false;
    }

    // SAFETY: caller guarantees `row`, `first`, and `isnull` are valid.
    let row_ref = unsafe { &mut *row };
    for i in 1..=natts_u {
        // SAFETY: `i <= natts_u`.
        let at = unsafe { &*a.attr.add(i) };
        // SAFETY: `first` has `natts + 1` elements.
        let base_slot = (unsafe { *first.add(i) } + at.base) as usize;
        for l in 0..(at.n as usize) {
            // SAFETY: `l < at.n`.
            let lf = unsafe { &*at.leaf.add(l) };
            match lf.kind {
                LeafKind::RootCol => {
                    let mut ci = SpecColInfo::default();
                    // SAFETY: reads column type from spec.
                    unsafe { sift_flip7_jsonb_spec_col(a.spec, lf.col, &mut ci) };
                    // SAFETY: `base_slot + l` is within `row.val`.
                    unsafe {
                        set_value(
                            &mut *row_ref.val.add(base_slot + l),
                            a.sh,
                            mcxt,
                            text,
                            lf.col,
                            ci.shred_type,
                            0,
                        )
                    };
                }
                LeafKind::Group => {
                    let mut n = 0u32;
                    let mut lstate = 0u8;
                    let mut ltag = 0u8;
                    // SAFETY: reads group header from `a.sh->doc`.
                    unsafe {
                        sift_flip7_jsonb_doc_group_info(
                            a.sh,
                            lf.group,
                            &mut n,
                            &mut lstate,
                            &mut ltag,
                        );
                    }
                    // SAFETY: `base_slot + l` is within `row.val`.
                    let gv = unsafe { &mut *row_ref.val.add(base_slot + l) };
                    *gv = SiftColValue::zeroed();
                    if lstate != SIFT_SHRED_VALUE {
                        gv.isnull = true;
                        gv.overflow = lstate == SIFT_SHRED_OVERFLOW;
                        gv.tag = ltag;
                        if gv.overflow {
                            // SAFETY: copies group overflow payload into `mcxt`.
                            unsafe { keep_payload(gv, a.sh, mcxt, -(1 + lf.group), 0) };
                        }
                        continue;
                    }
                    gv.v.i = n as i64;
                    let mut child_idx = l + 1;
                    while child_idx < (at.n as usize) {
                        // SAFETY: `child_idx < at.n`.
                        let cl = unsafe { &*at.leaf.add(child_idx) };
                        if cl.def.parent != (l as i16) {
                            break;
                        }
                        let alloc_n = (n as usize).max(1);
                        // SAFETY: allocates child value array in `mcxt`.
                        let e_ptr = unsafe {
                            host_alloc_in(
                                mcxt,
                                alloc_n * size_of::<SiftColValue>(),
                                align_of::<SiftColValue>(),
                                true,
                            )
                        }
                        .cast::<SiftColValue>();
                        if !e_ptr.is_null() {
                            let mut ci = SpecColInfo::default();
                            if cl.kind != LeafKind::MapKey {
                                // SAFETY: reads child column type.
                                unsafe { sift_flip7_jsonb_spec_col(a.spec, cl.col, &mut ci) };
                            }
                            for k in 0..n {
                                // SAFETY: `k < n <= alloc_n`.
                                let slot_v = unsafe { &mut *e_ptr.add(k as usize) };
                                if cl.kind == LeafKind::MapKey {
                                    *slot_v = SiftColValue::zeroed();
                                    let mut klen = 0u32;
                                    // SAFETY: looks up map key string in shredder dictionary.
                                    let ks = unsafe {
                                        sift_flip7_jsonb_doc_group_key(a.sh, lf.group, k, &mut klen)
                                    };
                                    if ks.is_null() {
                                        slot_v.isnull = true;
                                        slot_v.overflow = true;
                                    } else {
                                        slot_v.v.s = ks;
                                        slot_v.len = klen;
                                    }
                                } else {
                                    // SAFETY: copies child value from shredder doc.
                                    unsafe {
                                        set_value(
                                            slot_v,
                                            a.sh,
                                            mcxt,
                                            text,
                                            cl.col,
                                            ci.shred_type,
                                            k,
                                        );
                                    }
                                }
                            }
                        }
                        // SAFETY: `base_slot + child_idx` is within `row.elem`.
                        unsafe { *row_ref.elem.add(base_slot + child_idx) = e_ptr };
                        child_idx += 1;
                    }
                }
                LeafKind::Present => {
                    // SAFETY: `base_slot + l` is within `row.val` and `i - 1 < natts`.
                    unsafe {
                        let v = &mut *row_ref.val.add(base_slot + l);
                        *v = SiftColValue::zeroed();
                        v.isnull = *isnull.add(i - 1);
                        v.v.i = 1;
                    }
                }
                LeafKind::ChildCol | LeafKind::MapKey => {}
            }
        }
    }
    let _ = SIFT_SHRED_NO_KEY;
    true
}

/// Helper for `sift_col_shred_create`: retrieves index `paths`, `desc`, and `natts` via C hooks.
///
/// # Safety
/// `index`, `desc_out`, `natts_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_shred_index_paths(
    index: *const c_void,
    desc_out: *mut *const c_void,
    natts_out: *mut c_int,
) -> *const c_char {
    // SAFETY: reads paths reloption from `index`.
    let paths = unsafe { sift_col_options_paths(index) };
    if paths.is_null() {
        return ptr::null();
    }
    // SAFETY: `paths` is a valid NUL-terminated string.
    if unsafe { *paths == 0 } {
        return ptr::null();
    }
    // SAFETY: reads TupleDesc and natts from `index`.
    unsafe { *desc_out = sift_flip7_jsonb_index_desc(index, natts_out) };
    paths
}
