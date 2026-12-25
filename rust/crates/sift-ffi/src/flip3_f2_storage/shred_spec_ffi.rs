//! C-ABI FFI exports for JSONB shredder path-spec parsing & deparsing
//! (`src/col/shred/spec.c`), backed by `sift_shred::path::{parse_spec, parse_spec_one_level}`.

use core::cmp::Ordering;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shred::{ShredNode, ShredSpec, SpecLimits, parse_spec_with_limits};

use crate::c_host::{sift_host_alloc, sift_host_limit_get};
use crate::ffi_guard;

/// C-ABI mirror of `SiftShredColDef` in `src/col/shred/shred.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredColDef {
    pub name: *const c_char,
    pub ty: c_int,
    pub group: c_int,
    pub maxlen: u32,
    pub explicit_len: bool,
}

/// C-ABI mirror of `SiftShredGroupDef` in `src/col/shred/shred.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredGroupDef {
    pub name: *const c_char,
    pub kind: c_int,
    pub parent: c_int,
    pub ncols: c_int,
    pub cols: *mut c_int,
    pub nchildren: c_int,
    pub children: *mut c_int,
}

/// C-ABI mirror of `Member` in `src/col/shred/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredMember {
    pub key: *mut c_char,
    pub len: c_int,
    pub node: *mut CSiftShredNode,
}

/// C-ABI mirror of `SiftShredNode` in `src/col/shred/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredNode {
    pub kind: c_int,
    pub col: c_int,
    pub ty: c_int,
    pub maxlen: u32,
    pub group: c_int,
    pub pgroup: c_int,
    pub elem: *mut CSiftShredNode,
    pub nmembers: c_int,
    pub capmembers: c_int,
    pub members: *mut CSiftShredMember,
}

/// C-ABI mirror of `SiftShredSpec` in `src/col/shred/shred.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredSpec {
    pub ncols: c_int,
    pub ngroups: c_int,
    pub cols: *mut CSiftShredColDef,
    pub groups: *mut CSiftShredGroupDef,
    pub canonical: *mut c_char,
    pub fingerprint: u64,
    pub root: *mut CSiftShredNode,
}

unsafe fn host_alloc_zero(bytes: usize) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: allocates zeroed memory in `CurrentMemoryContext` with PG_TRY protection.
    let ptr = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            bytes.max(1),
            8,
            true,
            &mut eb,
        )
    };
    if ptr.is_null() {
        return Err(SiftError::from_err_buf(
            SiftStatus::from_u32(eb.status),
            &eb,
        ));
    }
    Ok(ptr)
}

unsafe fn host_dup_str(s: &str) -> Result<*mut c_char, SiftError> {
    let bytes = s.as_bytes();
    // SAFETY: allocates `bytes.len() + 1` zeroed bytes via `sift_host_alloc`.
    let raw = unsafe { host_alloc_zero(bytes.len() + 1)? }.cast::<u8>();
    if !bytes.is_empty() {
        // SAFETY: `raw` has `bytes.len() + 1` writable bytes.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), raw, bytes.len()) };
    }
    Ok(raw.cast::<c_char>())
}

unsafe fn materialize_node(node: &ShredNode) -> Result<*mut CSiftShredNode, SiftError> {
    // SAFETY: allocates one zeroed `CSiftShredNode` in `CurrentMemoryContext`.
    let out = unsafe { host_alloc_zero(core::mem::size_of::<CSiftShredNode>())? }
        .cast::<CSiftShredNode>();
    let elem = match &node.elem {
        // SAFETY: recursively materializes child element node.
        Some(child) => unsafe { materialize_node(child)? },
        None => ptr::null_mut(),
    };
    let nmembers = node.members.len();
    let members = if nmembers == 0 {
        ptr::null_mut()
    } else {
        // SAFETY: allocates `nmembers` `CSiftShredMember` entries.
        let arr = unsafe { host_alloc_zero(nmembers * core::mem::size_of::<CSiftShredMember>())? }
            .cast::<CSiftShredMember>();
        for (i, m) in node.members.iter().enumerate() {
            // SAFETY: duplicates key string and materializes child node.
            let key = unsafe { host_dup_str(&m.key)? };
            // SAFETY: recursively materializes member node.
            let mnode = unsafe { materialize_node(&m.node)? };
            // SAFETY: `i < nmembers`.
            unsafe {
                ptr::write(
                    arr.add(i),
                    CSiftShredMember {
                        key,
                        len: m.key.len() as c_int,
                        node: mnode,
                    },
                );
            }
        }
        arr
    };
    // SAFETY: `out` is valid writable memory for `CSiftShredNode`.
    unsafe {
        ptr::write(
            out,
            CSiftShredNode {
                kind: node.kind as c_int,
                col: node.col as c_int,
                ty: node.ty as c_int,
                maxlen: node.maxlen,
                group: node.group as c_int,
                pgroup: node.pgroup as c_int,
                elem,
                nmembers: nmembers as c_int,
                capmembers: nmembers as c_int,
                members,
            },
        );
    }
    Ok(out)
}

unsafe fn materialize_spec(spec: &ShredSpec) -> Result<*mut CSiftShredSpec, SiftError> {
    // SAFETY: allocates `CSiftShredSpec` in `CurrentMemoryContext`.
    let out = unsafe { host_alloc_zero(core::mem::size_of::<CSiftShredSpec>())? }
        .cast::<CSiftShredSpec>();
    let ncols = spec.cols.len();
    let ngroups = spec.groups.len();
    // SAFETY: allocates `max(ncols, 1)` `CSiftShredColDef`s.
    let cols = unsafe { host_alloc_zero(ncols.max(1) * core::mem::size_of::<CSiftShredColDef>())? }
        .cast::<CSiftShredColDef>();
    for (i, c) in spec.cols.iter().enumerate() {
        // SAFETY: duplicates column name in `CurrentMemoryContext`.
        let name = unsafe { host_dup_str(&c.name)? };
        // SAFETY: `i < ncols`.
        unsafe {
            ptr::write(
                cols.add(i),
                CSiftShredColDef {
                    name,
                    ty: c.ty as c_int,
                    group: c.group as c_int,
                    maxlen: c.maxlen,
                    explicit_len: c.explicit_len,
                },
            );
        }
    }
    // SAFETY: allocates `ngroups` `CSiftShredGroupDef`s.
    let groups =
        unsafe { host_alloc_zero(ngroups.max(1) * core::mem::size_of::<CSiftShredGroupDef>())? }
            .cast::<CSiftShredGroupDef>();
    for (g, gd) in spec.groups.iter().enumerate() {
        // SAFETY: duplicates group name.
        let name = unsafe { host_dup_str(&gd.name)? };
        // SAFETY: allocates `ncols + 1` ints for group columns.
        let gcols = unsafe { host_alloc_zero((ncols + 1) * core::mem::size_of::<c_int>())? }
            .cast::<c_int>();
        for (i, &cidx) in gd.cols.iter().enumerate() {
            // SAFETY: `i <= ncols`.
            unsafe { *gcols.add(i) = cidx as c_int };
        }
        // SAFETY: allocates `ngroups` ints for child groups.
        let gch = unsafe { host_alloc_zero(ngroups.max(1) * core::mem::size_of::<c_int>())? }
            .cast::<c_int>();
        for (i, &ch) in gd.children.iter().enumerate() {
            // SAFETY: `i < ngroups`.
            unsafe { *gch.add(i) = ch as c_int };
        }
        // SAFETY: `g < ngroups`.
        unsafe {
            ptr::write(
                groups.add(g),
                CSiftShredGroupDef {
                    name,
                    kind: gd.kind as c_int,
                    parent: gd.parent.map_or(-1, |p| p as c_int),
                    ncols: gd.cols.len() as c_int,
                    cols: gcols,
                    nchildren: gd.children.len() as c_int,
                    children: gch,
                },
            );
        }
    }
    // SAFETY: duplicates canonical string and materializes node tree.
    let canonical = unsafe { host_dup_str(&spec.canonical)? };
    // SAFETY: materializes compiled root node tree.
    let root = unsafe { materialize_node(&spec.root)? };
    // SAFETY: `out` is valid writable memory.
    unsafe {
        ptr::write(
            out,
            CSiftShredSpec {
                ncols: ncols as c_int,
                ngroups: ngroups as c_int,
                cols,
                groups,
                canonical,
                fingerprint: spec.fingerprint,
                root,
            },
        );
    }
    Ok(out)
}

/// Returns the canonical deparsed string of a parsed `SiftShredSpec` (`sift_shred_spec_deparse`).
///
/// # Safety
/// `spec` must point to a valid `SiftShredSpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_spec_deparse(spec: *const CSiftShredSpec) -> *const c_char {
    if spec.is_null() {
        return ptr::null();
    }
    // SAFETY: caller passes a valid `SiftShredSpec`.
    unsafe { (*spec).canonical }
}

/// Binary-searches `n->members` by PostgreSQL JSONB `(len, bytes)` order (`find_member`).
///
/// # Safety
/// `n` must point to a valid `SiftShredNode`; `key` holds `len` bytes; `pos` is null or writable.
pub unsafe extern "C" fn find_member(
    n: *const CSiftShredNode,
    key: *const c_char,
    len: c_int,
    pos: *mut c_int,
) -> *mut CSiftShredMember {
    if n.is_null() {
        if !pos.is_null() {
            // SAFETY: caller guarantees `pos` is writable.
            unsafe { *pos = 0 };
        }
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `n` points to a valid `CSiftShredNode`.
    let node = unsafe { &*n };
    let nm = node.nmembers.max(0) as usize;
    let key_bytes: &[u8] = if len <= 0 || key.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `key` holds `len` readable bytes.
        unsafe { slice::from_raw_parts(key.cast::<u8>(), len as usize) }
    };
    let mut lo = 0usize;
    let mut hi = nm;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `mid < nm` and `node.members` holds `nm` valid entries.
        let m = unsafe { &*node.members.add(mid) };
        let m_bytes = if m.len <= 0 || m.key.is_null() {
            &[]
        } else {
            // SAFETY: `m.key` holds `m.len` readable bytes.
            unsafe { slice::from_raw_parts(m.key.cast::<u8>(), m.len as usize) }
        };
        let ord = m_bytes
            .len()
            .cmp(&key_bytes.len())
            .then_with(|| m_bytes.cmp(key_bytes));
        match ord {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => {
                if !pos.is_null() {
                    // SAFETY: caller guarantees `pos` is writable.
                    unsafe { *pos = mid as c_int };
                }
                // SAFETY: `mid < nm`.
                return unsafe { node.members.add(mid) };
            }
        }
    }
    if !pos.is_null() {
        // SAFETY: caller guarantees `pos` is writable.
        unsafe { *pos = lo as c_int };
    }
    ptr::null_mut()
}

/// Parses a shredder path spec into a `CurrentMemoryContext`-allocated `SiftShredSpec`.
///
/// # Safety
/// `text` must be a valid NUL-terminated C string; `out_spec` is writable; `err` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_shred_spec_parse(
    text: *const c_char,
    one_level: bool,
    out_spec: *mut *mut CSiftShredSpec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_spec.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_shred_spec_parse: null output pointer".to_owned(),
            });
        }
        let s = if text.is_null() {
            ""
        } else {
            // SAFETY: caller guarantees `text` is a NUL-terminated C string.
            unsafe { CStr::from_ptr(text) }
                .to_str()
                .map_err(|_| SiftError::Syntax {
                    msg: "sift shred paths: invalid UTF-8".to_owned(),
                })?
        };
        let def = SpecLimits::default();
        // SAFETY: `sift_host_limit_get` reads a NUL-terminated static limit name.
        let limits = unsafe {
            SpecLimits {
                max_spec_bytes: sift_host_limit_get(
                    c"shred_spec_bytes".as_ptr(),
                    def.max_spec_bytes as i64,
                )
                .max(1) as usize,
                max_cols: sift_host_limit_get(c"shred_leaves".as_ptr(), def.max_cols as i64).max(1)
                    as usize,
                max_groups: sift_host_limit_get(c"shred_groups".as_ptr(), def.max_groups as i64)
                    .max(1) as usize,
                max_steps: sift_host_limit_get(c"shred_steps".as_ptr(), def.max_steps as i64).max(1)
                    as usize,
                max_text_len: sift_host_limit_get(
                    c"shred_text".as_ptr(),
                    i64::from(def.max_text_len),
                )
                .max(1) as u32,
            }
        };
        let parsed = parse_spec_with_limits(s, one_level, limits)?;
        // SAFETY: allocates C mirror structs via `sift_host_alloc`.
        let c_spec = unsafe { materialize_spec(&parsed)? };
        // SAFETY: `out_spec` checked non-null.
        unsafe { *out_spec = c_spec };
        Ok(())
    })
}
