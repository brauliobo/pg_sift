use crate::guard::opt_slice;
use crate::{SiftFst, SiftQNode};
use core::ffi::{c_char, c_int};
use core::slice;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::dict::fst::{FstBuilder, FstView};
use sift_host::SiftError;
pub type SiftFstHashFn = Option<unsafe extern "C" fn(*const u8, usize) -> u64>;
#[derive(Debug)]
pub struct RsFstBuilder {
    inner: FstBuilder,
    hash_fn: SiftFstHashFn,
}
use crate::consts::{SQ_FUZZY, SQ_REGEX};
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SQ_PREFIX;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SQ_WILDCARD;
pub extern "C" fn sift_rs_fst_builder_new() -> *mut RsFstBuilder {
    Box::into_raw(Box::new(RsFstBuilder {
        inner: FstBuilder::new(),
        hash_fn: None,
    }))
}
pub unsafe extern "C" fn sift_rs_fst_builder_drop(b: *mut RsFstBuilder) {
    if !b.is_null() {
        let _ = unsafe { Box::from_raw(b) };
    }
}
pub unsafe extern "C" fn sift_rs_fst_builder_set_hash(b: *mut RsFstBuilder, fn_ptr: SiftFstHashFn) {
    if let Some(builder) = { unsafe { b.as_mut() } } {
        builder.hash_fn = fn_ptr;
    }
}
pub unsafe fn sift_rs_fst_builder_add(
    b: *mut RsFstBuilder,
    term: *const c_char,
    len: c_int,
    val: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let builder = b.as_mut().ok_or_else(|| SiftError::InvalidParam {
            msg: "sift fst: null builder".to_owned(),
        })?;
        if len < 1 || term.is_null() {
            return Err(SiftError::Invariant {
                msg: format!("sift fst: invalid term len {len}"),
            });
        }
        let slice = slice::from_raw_parts(term.cast::<u8>(), len as usize);
        if let Some(hf) = builder.hash_fn {
            let wrapper = |canon: &[u8]| hf(canon.as_ptr(), canon.len());
            builder.inner.add_with_hash(slice, val, Some(&wrapper))
        } else {
            builder.inner.add(slice, val)
        }
    }
}
pub unsafe extern "C" fn sift_rs_fst_builder_buffered(b: *const RsFstBuilder) -> usize {
    unsafe { b.as_ref() }.map_or(0, |builder| builder.inner.buffered_len())
}
pub unsafe extern "C" fn sift_rs_fst_builder_written(b: *const RsFstBuilder) -> u64 {
    unsafe { b.as_ref() }.map_or(0, |builder| builder.inner.written_bytes())
}
pub unsafe extern "C" fn sift_rs_fst_builder_bytes(b: *const RsFstBuilder) -> u64 {
    unsafe { b.as_ref() }.map_or(0, |builder| builder.inner.estimated_bytes())
}
pub unsafe extern "C" fn sift_rs_fst_builder_seal(b: *mut RsFstBuilder) {
    unsafe {
        let Some(builder) = b.as_mut() else {
            return;
        };
        if let Some(hf) = builder.hash_fn {
            let wrapper = |canon: &[u8]| hf(canon.as_ptr(), canon.len());
            builder.inner.seal_with_hash(Some(&wrapper));
        } else {
            builder.inner.seal_with_hash::<fn(&[u8]) -> u64>(None);
        }
    }
}
pub unsafe extern "C" fn sift_rs_fst_builder_take_chunk(
    b: *mut RsFstBuilder,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) {
    unsafe {
        if out_ptr.is_null() || out_len.is_null() || out_cap.is_null() {
            return;
        }
        let Some(builder) = b.as_mut() else {
            *out_ptr = core::ptr::null_mut();
            *out_len = 0;
            *out_cap = 0;
            return;
        };
        crate::guard::export_vec_parts(builder.inner.take_chunk(), out_ptr, out_len, out_cap);
    }
}
pub unsafe extern "C" fn sift_rs_fst_open_mem(
    data: *const u8,
    len: u64,
    out: *mut SiftFst,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if out.is_null() {
                return Err(SiftError::InvalidParam {
                    msg: "sift_rs_fst_open_mem: null output".to_owned(),
                });
            }
            let bytes = opt_slice(data, len as usize);
            let view = FstView::open_slice(bytes)?;
            *out = SiftFst {
                data,
                len: view.body_len() as u64,
                root_off: view.root_off(),
            };
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
#[inline]
unsafe fn fst_as_view<'a>(fst: *const SiftFst) -> Option<FstView<'a>> {
    unsafe {
        let f = fst.as_ref()?;
        let body = opt_slice(f.data, f.len as usize);
        Some(FstView::from_parts(body, f.root_off))
    }
}
pub unsafe fn sift_fst_lookup(
    fst: *const SiftFst,
    term: *const c_char,
    len: c_int,
    val: *mut u64,
) -> bool {
    unsafe {
        if len < 0 || val.is_null() {
            return false;
        }
        let Some(view) = fst_as_view(fst) else {
            return false;
        };
        let bytes = opt_slice(term.cast::<u8>(), len as usize);
        let Some(v) = view.lookup(bytes) else {
            return false;
        };
        *val = v;
        true
    }
}
pub unsafe extern "C" fn sift_rs_fst_scan_collect(
    fst: *const SiftFst,
    leaf: *const SiftQNode,
    field: c_char,
    out_blocks: *mut *mut u64,
    out_count: *mut usize,
    handled: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if out_blocks.is_null() || out_count.is_null() || handled.is_null() {
                return Err(SiftError::InvalidParam {
                    msg: "sift_rs_fst_scan_collect: null output pointer".to_owned(),
                });
            }
            *out_blocks = core::ptr::null_mut();
            *out_count = 0;
            *handled = false;
            let (Some(view), Some(node)) = (fst_as_view(fst), leaf.as_ref()) else {
                return Ok(());
            };
            let field_opt = (field != 0).then_some(field as u8);
            let text = opt_slice(node.text.cast::<u8>(), node.textlen.max(0) as usize);
            let mut blocks: Vec<u64> = Vec::new();
            let mut visitor = |blk: u64| -> bool {
                blocks.push(blk);
                true
            };
            let ok = match node.kind {
                SQ_PREFIX => {
                    view.scan_prefix(text, field_opt, &mut visitor);
                    true
                }
                SQ_WILDCARD => view.scan_wildcard(text, field_opt, &mut visitor),
                SQ_REGEX => view.scan_regex(text, field_opt, &mut visitor),
                SQ_FUZZY => {
                    let headlen = (node.headlen.max(0) as usize).min(text.len());
                    let tail = opt_slice(node.tail, node.ntail.max(0) as usize);
                    view.scan_fuzzy_u32(
                        &text[..headlen],
                        tail,
                        node.fuzzy.clamp(0, 255) as u8,
                        field_opt,
                        &mut visitor,
                    )
                }
                _ => false,
            };
            if !ok {
                return Ok(());
            }
            if !blocks.is_empty() {
                let nbytes = blocks.len() * core::mem::size_of::<u64>();
                let dst =
                    crate::host_alloc_checked(core::ptr::null_mut(), nbytes, false)?.cast::<u64>();
                sift_pg_base::guard::write_slice(dst, blocks.as_ref());
                *out_blocks = dst;
                *out_count = blocks.len();
            }
            *handled = true;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
