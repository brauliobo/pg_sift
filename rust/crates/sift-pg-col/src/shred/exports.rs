use crate::host::types::CSiftShredSpec;
#[cfg(not(feature = "host-pg"))]
use crate::shred::abi::SIFT_SHRED_SKIP;
#[cfg(not(feature = "host-pg"))]
use crate::shred::core::{shred_bool_impl, shred_null_impl, shred_number_impl, shred_string_impl};
use crate::{
    shred::abi::CSiftShred, shred::abi::CSiftShredDoc, shred::abi::CSiftShredLimits, shred::abi::N_LEAF,
    shred::abi::N_OBJ, shred::abi::ctx_delete, shred::abi::is_numeric, shred::abi::pay_hash,
};
#[cfg(feature = "host-pg")]
use crate::{
    shred::abi::SIFT_SHRED_OVERFLOW, shred::abi::SIFT_SHRED_OVF_SHAPE, shred::abi::SIFT_SHRED_T_ELEM,
    shred::abi::SIFT_SHRED_T_LEAF, shred::abi::SIFT_SHRED_T_LIST, shred::abi::SIFT_SHRED_T_NONE,
    shred::abi::SIFT_SHRED_T_OBJECT,
};
#[cfg(feature = "host-pg")]
use crate::{shred::core::flag_leaves, shred::core::list_set};
use crate::{
    shred::core::peek_target, shred::core::shred_begin_impl, shred::core::shred_create_impl,
    shred::core::shred_enter_impl, shred::core::shred_finish_impl, shred::core::shred_key_impl,
};
use core::ffi::{c_char, c_int};
use core::ptr;
#[cfg(feature = "host-pg")]
use sift_abi::col::SIFT_COLTAG_UNKNOWN;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_shred::jsonb::shred_held_int as rs_shred_held_int;
pub unsafe extern "C" fn sift_shred_reset_keys(sh: *mut CSiftShred) {
    let Some(sh) = (unsafe { sift_pg_base::view::opt_mut(sh) }) else {
        return;
    };
    if !sh.dict_cx.is_null() {
        ctx_delete(sh.dict_cx);
        sh.dict_cx = ptr::null_mut();
        sh.dict = ptr::null_mut();
    }
}
pub unsafe extern "C" fn sift_shred_free(sh: *mut CSiftShred) {
    let Some(sh) = (unsafe { sift_pg_base::view::opt_ref(sh) }) else {
        return;
    };
    ctx_delete(sh.mcxt);
}
pub unsafe extern "C" fn sift_shred_leave(sh: *mut CSiftShred) {
    unsafe {
        let sh = &mut *sh;
        sh.nframes -= 1;
        let idx = sh.nframes as usize;
        let Some(f) = sift_pg_base::guard::opt_slice(sh.frames, idx + 1).get(idx) else {
            return;
        };
        let node = &*f.node;
        if node.kind != N_OBJ {
            let ngroups = (&*sh.spec).ngroups.max(0) as usize;
            let grps = sift_pg_base::guard::opt_slice_mut(sh.doc.grp, ngroups);
            if let Some(pg) = grps.get(node.pgroup as usize) {
                let p = (pg.n - 1) as usize;
                if let Some(gr) = grps.get_mut(node.group as usize)
                    && let Some(end_slot) = sift_pg_base::guard::opt_slice_mut(gr.end, p + 1).get_mut(p)
                {
                    *end_slot = gr.n;
                }
            }
        }
    }
}
pub unsafe extern "C" fn sift_shred_full(sh: *const CSiftShred) -> bool {
    unsafe {
        let sh = &*sh;
        sh.nframes > 0
            && sift_pg_base::guard::opt_slice(sh.frames, sh.nframes as usize)
                .get((sh.nframes - 1) as usize)
                .is_some_and(|f| f.truncated)
    }
}
pub unsafe extern "C" fn sift_shred_object_keys(sh: *const CSiftShred) -> c_int {
    unsafe {
        let sh = &*sh;
        if sh.nframes <= 0 {
            return 0;
        }
        let Some(f) = sift_pg_base::guard::opt_slice(sh.frames, sh.nframes as usize).get((sh.nframes - 1) as usize)
        else {
            return 0;
        };
        let n = &*f.node;
        if n.kind == N_OBJ { n.nmembers } else { 0 }
    }
}
pub unsafe extern "C" fn sift_shred_object_key(sh: *const CSiftShred, i: c_int, len: *mut c_int) -> *const c_char {
    unsafe {
        let sh = &*sh;
        let Some(f) = sift_pg_base::guard::opt_slice(sh.frames, sh.nframes as usize).get((sh.nframes - 1) as usize)
        else {
            return ptr::null();
        };
        let n = &*f.node;
        let Some(m) = sift_pg_base::guard::opt_slice(n.members, n.nmembers.max(0) as usize).get(i as usize) else {
            return ptr::null();
        };
        *len = m.len;
        m.key
    }
}
pub unsafe extern "C" fn sift_shred_wants_number(sh: *const CSiftShred) -> bool {
    unsafe { sift_pg_base::view::opt_ref(peek_target(&*sh)).is_some_and(|t| t.kind == N_LEAF && is_numeric(t.ty)) }
}
#[cfg(feature = "host-pg")]
pub unsafe fn sift_shred_target(sh: *const CSiftShred, id: &mut c_int) -> c_int {
    unsafe {
        let sh = &*sh;
        let Some(t) = sift_pg_base::view::opt_ref(peek_target(sh)) else {
            return SIFT_SHRED_T_NONE;
        };
        match t.kind {
            N_LEAF => {
                *id = t.col;
                SIFT_SHRED_T_LEAF
            }
            N_OBJ => {
                *id = t.group;
                if sh.nframes > 0
                    && (&*sift_pg_base::guard::opt_slice(sh.frames, sh.nframes as usize)[(sh.nframes - 1) as usize]
                        .node)
                        .kind
                        != N_OBJ
                {
                    SIFT_SHRED_T_ELEM
                } else {
                    SIFT_SHRED_T_OBJECT
                }
            }
            _ => {
                *id = t.group;
                SIFT_SHRED_T_LIST
            }
        }
    }
}
pub fn sift_shred_in_row(sh: &mut CSiftShred) {
    sh.docdepth = 1;
}
pub unsafe fn sift_shred_at_root(sh: *const CSiftShred) -> bool {
    unsafe {
        let sh = &*sh;
        sh.nframes == sh.docdepth && (sh.docdepth > 0 || !sh.root_done)
    }
}
#[cfg(feature = "host-pg")]
pub unsafe fn sift_shred_poison(sh: *mut CSiftShred) {
    unsafe {
        let sh = &mut *sh;
        let nf = sh.nframes.max(0) as usize;
        for i in (0..nf).rev() {
            let n_ptr = sift_pg_base::guard::opt_slice(sh.frames, nf)[i].node;
            let n = &*n_ptr;
            if n.kind == N_OBJ {
                continue;
            }
            list_set(sh, n_ptr, SIFT_SHRED_OVERFLOW, SIFT_COLTAG_UNKNOWN);
            flag_leaves(sh, n.elem, SIFT_SHRED_OVF_SHAPE);
            return;
        }
    }
}
pub unsafe fn sift_shred_pay(
    doc: *const CSiftShredDoc,
    key: i32,
    slot: u32,
    len: &mut u32,
    tag: *mut u8,
) -> *const c_char {
    unsafe {
        let doc = &*doc;
        let pays = sift_pg_base::guard::opt_slice(doc.pay, doc.npay as usize);
        let mut found = doc.npay;
        if !doc.pay_ht.is_null() {
            let ht = sift_pg_base::guard::opt_slice(doc.pay_ht, doc.pay_ht_cap as usize);
            let mask = doc.pay_ht_cap - 1;
            let mut at = pay_hash(key, slot) & mask;
            while ht[at as usize] != 0 {
                let idx = ht[at as usize] - 1;
                let p = &pays[idx as usize];
                if p.key == key && p.slot == slot {
                    found = idx;
                    break;
                }
                at = (at + 1) & mask;
            }
        } else {
            for (i, p) in pays.iter().enumerate().rev() {
                if p.key == key && p.slot == slot {
                    found = i as u32;
                    break;
                }
            }
        }
        if found >= doc.npay {
            return ptr::null();
        }
        let p = &pays[found as usize];
        *len = p.len;
        *tag = p.tag;
        if !p.ptr.is_null() {
            p.ptr
        } else {
            sift_pg_base::guard::opt_slice(doc.paytext, doc.npaytext as usize)[p.off as usize..].as_ptr()
        }
    }
}
pub unsafe extern "C" fn sift_shred_expand_parents(doc: *const CSiftShredDoc, g: c_int, parent: *mut u32) {
    unsafe {
        let doc = &*doc;
        let gu = g as usize;
        let Some(gr) = sift_pg_base::guard::opt_slice(doc.grp, gu + 1).get(gu) else {
            return;
        };
        let ends = sift_pg_base::guard::opt_slice(gr.end, gr.pn as usize);
        let rows = ends.last().map_or(0, |&end| end as usize);
        let mut from = 0;
        for (p, &end) in ends.iter().enumerate() {
            sift_pg_base::guard::opt_slice_mut(parent, rows)[from..end as usize].fill(p as u32);
            from = end as usize;
        }
    }
}
pub unsafe fn sift_rs_shred_held_int(payload: *const c_char, len: u32, out: *mut i64) -> c_int {
    unsafe {
        if payload.is_null() {
            return 0;
        }
        let ulen = len as usize;
        if !(8..=PG_MAX_ALLOC_SIZE).contains(&ulen) {
            return -1;
        }
        let bytes = sift_pg_base::guard::opt_slice(payload.cast::<u8>(), ulen);
        match rs_shred_held_int(Some(bytes)) {
            Ok(Some(v)) => {
                sift_pg_base::guard::write_opt(out, v);
                1
            }
            Ok(None) => 0,
            Err(_) => -1,
        }
    }
}
pub unsafe fn sift_rs_shred_create(
    spec: *const CSiftShredSpec,
    limits: *const CSiftShredLimits,
    cached: bool,
    out: *mut *mut CSiftShred,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sh = shred_create_impl(spec, limits, cached)?;
        *out = sh;
        Ok(())
    }
}
pub unsafe fn sift_rs_shred_begin(sh: *mut CSiftShred) -> Result<(), sift_host::SiftError> {
    unsafe { shred_begin_impl(sh) }
}
pub unsafe fn sift_rs_shred_key(
    sh: *mut CSiftShred,
    key: *const c_char,
    len: c_int,
    out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let act = shred_key_impl(sh, key, len)?;
        *out = act;
        Ok(())
    }
}
pub unsafe fn sift_rs_shred_enter(
    sh: *mut CSiftShred,
    is_array: bool,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let entered = shred_enter_impl(sh, is_array)?;
        *out = entered;
        Ok(())
    }
}
pub unsafe fn sift_rs_shred_finish(sh: *mut CSiftShred) -> Result<(), sift_host::SiftError> {
    unsafe { shred_finish_impl(sh) }
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_create(
    spec: *const CSiftShredSpec,
    limits: *const CSiftShredLimits,
    cached: bool,
) -> *mut CSiftShred {
    unsafe { shred_create_impl(spec, limits, cached) }.unwrap_or(ptr::null_mut())
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_begin(sh: *mut CSiftShred) {
    let _ = unsafe { shred_begin_impl(sh) };
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_key(sh: *mut CSiftShred, key: *const c_char, len: c_int) -> c_int {
    unsafe { shred_key_impl(sh, key, len) }.unwrap_or(SIFT_SHRED_SKIP)
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_enter(sh: *mut CSiftShred, is_array: bool) -> bool {
    unsafe { shred_enter_impl(sh, is_array) }.unwrap_or(false)
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_null(sh: *mut CSiftShred) {
    let _ = unsafe { shred_null_impl(sh) };
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_bool(sh: *mut CSiftShred, b: bool) {
    let _ = unsafe { shred_bool_impl(sh, b) };
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_string(sh: *mut CSiftShred, s: *const c_char, len: c_int) {
    let _ = unsafe { shred_string_impl(sh, s, len) };
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_number(sh: *mut CSiftShred, text: *const c_char, len: c_int) {
    let _ = unsafe { shred_number_impl(sh, text, len) };
}
#[cfg(not(feature = "host-pg"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shred_finish(sh: *mut CSiftShred) {
    let _ = unsafe { shred_finish_impl(sh) };
}
