//! C-ABI FFI exports for JSONB shredder path-spec parsing & deparsing
//! (`src/col/shred/spec.c`), backed by `sift_shred::path::{parse_spec, parse_spec_one_level}`.

use core::cmp::Ordering;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shred::{ShredNode, ShredSpec, SpecLimits, parse_spec_with_limits};

use crate::c_host::{sift_host_alloc, sift_host_limit_get};
pub use sift_pg_col::host::types::{
    CSiftShredColDef, CSiftShredGroupDef, CSiftShredMember, CSiftShredNode, CSiftShredSpec,
};

fn host_alloc_zero(bytes: usize) -> Result<*mut c_void, SiftError> {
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

fn host_dup_str(s: &str) -> Result<*mut c_char, SiftError> {
    let bytes = s.as_bytes();
    let raw = host_alloc_zero(bytes.len() + 1)?.cast::<u8>();
    unsafe { sift_pg_base::guard::write_slice(raw, bytes.as_ref()) };
    Ok(raw.cast::<c_char>())
}

fn materialize_node(node: &ShredNode) -> Result<*mut CSiftShredNode, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let out = host_alloc_zero(core::mem::size_of::<CSiftShredNode>())?.cast::<CSiftShredNode>();
        let elem = match &node.elem {
            Some(child) => materialize_node(child)?,
            None => ptr::null_mut(),
        };
        let nmembers = node.members.len();
        let members = if nmembers == 0 {
            ptr::null_mut()
        } else {
            let arr = host_alloc_zero(nmembers * core::mem::size_of::<CSiftShredMember>())?
                .cast::<CSiftShredMember>();
            for (i, m) in node.members.iter().enumerate() {
                let key = host_dup_str(&m.key)?;
                let mnode = materialize_node(&m.node)?;

                ptr::write(
                    arr.add(i),
                    CSiftShredMember {
                        key,
                        len: m.key.len() as c_int,
                        node: mnode,
                    },
                );
            }
            arr
        };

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

        Ok(out)
    }
}

fn materialize_spec(spec: &ShredSpec) -> Result<*mut CSiftShredSpec, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let out = host_alloc_zero(core::mem::size_of::<CSiftShredSpec>())?.cast::<CSiftShredSpec>();
        let ncols = spec.cols.len();
        let ngroups = spec.groups.len();
        let cols = host_alloc_zero(ncols.max(1) * core::mem::size_of::<CSiftShredColDef>())?
            .cast::<CSiftShredColDef>();
        for (i, c) in spec.cols.iter().enumerate() {
            let name = host_dup_str(&c.name)?;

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
        let groups = host_alloc_zero(ngroups.max(1) * core::mem::size_of::<CSiftShredGroupDef>())?
            .cast::<CSiftShredGroupDef>();
        for (g, gd) in spec.groups.iter().enumerate() {
            let name = host_dup_str(&gd.name)?;
            let gcols =
                host_alloc_zero((ncols + 1) * core::mem::size_of::<c_int>())?.cast::<c_int>();
            for (i, &cidx) in gd.cols.iter().enumerate() {
                *gcols.add(i) = cidx as c_int;
            }
            let gch =
                host_alloc_zero(ngroups.max(1) * core::mem::size_of::<c_int>())?.cast::<c_int>();
            for (i, &ch) in gd.children.iter().enumerate() {
                *gch.add(i) = ch as c_int;
            }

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
        let canonical = host_dup_str(&spec.canonical)?;
        let root = materialize_node(&spec.root)?;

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

        Ok(out)
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if n.is_null() {
            sift_pg_base::guard::write_opt(pos, 0);
            return ptr::null_mut();
        }
        let node = &*n;
        let nm = node.nmembers.max(0) as usize;
        let key_bytes: &[u8] = if len <= 0 || key.is_null() {
            &[]
        } else {
            slice::from_raw_parts(key.cast::<u8>(), len as usize)
        };
        let mut lo = 0usize;
        let mut hi = nm;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let m = &*node.members.add(mid);
            let m_bytes = if m.len <= 0 || m.key.is_null() {
                &[]
            } else {
                slice::from_raw_parts(m.key.cast::<u8>(), m.len as usize)
            };
            let ord = m_bytes
                .len()
                .cmp(&key_bytes.len())
                .then_with(|| m_bytes.cmp(key_bytes));
            match ord {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => {
                    sift_pg_base::guard::write_opt(pos, mid as c_int);
                    return node.members.add(mid);
                }
            }
        }
        sift_pg_base::guard::write_opt(pos, lo as c_int);
        ptr::null_mut()
    }
}

/// Parses a shredder path spec into a `CurrentMemoryContext`-allocated `SiftShredSpec`.
///
/// # Safety
/// `text` must be a valid NUL-terminated C string; `out_spec` is writable; `err` is null or writable.
pub unsafe fn sift_rs_shred_spec_parse(
    text: *const c_char,
    one_level: bool,
    out_spec: *mut *mut CSiftShredSpec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            if out_spec.is_null() {
                return Err(SiftError::InvalidParam {
                    msg: "sift_shred_spec_parse: null output pointer".to_owned(),
                });
            }
            let s = if text.is_null() {
                ""
            } else {
                CStr::from_ptr(text)
                    .to_str()
                    .map_err(|_| SiftError::Syntax {
                        msg: "sift shred paths: invalid UTF-8".to_owned(),
                    })?
            };
            let def = SpecLimits::default();
            let limits = SpecLimits {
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
            };
            let parsed = match parse_spec_with_limits(s, one_level, limits) {
                #[cfg(feature = "host-pg")]
                Err(SiftError::Syntax { msg })
                    if msg.contains("expected a type after the path") =>
                {
                    const SHRED_TYPE_HINT: &str = "Name the type of every path, 'doc.id int4, doc.items[]{sku text}'; 'auto' lets the build choose the paths from the documents.";
                    return Err(crate::storage::root::host::pg_sqlstate_err(
                        *b"42601",
                        msg,
                        SHRED_TYPE_HINT,
                    ));
                }
                other => other?,
            };
            let c_spec = materialize_spec(&parsed)?;
            *out_spec = c_spec;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
