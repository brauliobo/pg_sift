//! Core shredder state machine for `src/col/shred/shred.c`.

use core::ffi::{c_char, c_int, c_void};
use core::{ptr, slice};
use sift_abi::col::{
    SIFT_COLTAG_ARRAY, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE,
    SIFT_COLTAG_NUMBER, SIFT_COLTAG_OBJECT, SIFT_COLTAG_STRING, SIFT_COLTAG_UNKNOWN,
};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shred::ShredType;
use sift_shred::dec::int_fits as shred_int_fits;

use crate::c_host::sift_host_free;
#[cfg(feature = "host-pg")]
use crate::shred::abi::SIFT_SHRED_FLOAT8;
use crate::shred::exports::sift_shred_at_root;
use crate::shred::kern::sift_shred_init;
use crate::{
    host::f2_store::find_member, host::types::CSiftShredNode, host::types::CSiftShredSpec,
};
use crate::{
    host::table::sift_cdict_create, host::table::sift_cdict_find, host::table::sift_rs_cdict_intern,
};
use crate::{
    shred::abi::CSiftShred, shred::abi::CSiftShredCol, shred::abi::CSiftShredFrame,
    shred::abi::CSiftShredGroup, shred::abi::CSiftShredLimits, shred::abi::CSiftShredStr,
    shred::abi::MAX_FRAMES, shred::abi::N_LEAF, shred::abi::N_LIST, shred::abi::N_MAP,
    shred::abi::N_OBJ, shred::abi::SIFT_SHRED_ASTEXT, shred::abi::SIFT_SHRED_BOOL,
    shred::abi::SIFT_SHRED_DEFAULT_BYTES, shred::abi::SIFT_SHRED_DEFAULT_ELEMS,
    shred::abi::SIFT_SHRED_DEFAULT_KEYS, shred::abi::SIFT_SHRED_FLOAT4,
    shred::abi::SIFT_SHRED_INT2, shred::abi::SIFT_SHRED_INT4, shred::abi::SIFT_SHRED_INT8,
    shred::abi::SIFT_SHRED_MAX_KEY_BYTES, shred::abi::SIFT_SHRED_NO_KEY,
    shred::abi::SIFT_SHRED_NULL, shred::abi::SIFT_SHRED_OVERFLOW, shred::abi::SIFT_SHRED_OVF_KEYS,
    shred::abi::SIFT_SHRED_OVF_LENGTH, shred::abi::SIFT_SHRED_OVF_RANGE,
    shred::abi::SIFT_SHRED_OVF_SHAPE, shred::abi::SIFT_SHRED_OVF_TRUNC,
    shred::abi::SIFT_SHRED_OVF_TYPE, shred::abi::SIFT_SHRED_SKIP, shred::abi::SIFT_SHRED_STOP,
    shred::abi::SIFT_SHRED_TAKE, shred::abi::SIFT_SHRED_VALUE, shred::abi::alloc_in,
    shred::abi::ctx_create, shred::abi::ctx_delete, shred::abi::is_numeric, shred::abi::is_textual,
    shred::abi::open_element, shred::abi::pay_ht_reset, shred::abi::pay_keep, shred::abi::regrow,
    shred::abi::release_large, shred::abi::shred_limit_u32, shred::abi::sift_test_no_roots,
};
use sift_pg_core::{
    shred_dec::SiftShredDec, shred_dec::sift_shred_dec_float, shred_dec::sift_shred_dec_integral,
    shred_dec::sift_shred_dec_parse,
};

pub unsafe fn peek_target(sh: &CSiftShred) -> *const CSiftShredNode {
    if sh.nframes == 0 {
        if sh.root_done {
            return ptr::null();
        }
        // SAFETY: `sh.spec` is valid.
        return unsafe { (*sh.spec).root };
    }
    // SAFETY: `sh.nframes > 0`.
    unsafe {
        let f = &*sh.frames.add((sh.nframes - 1) as usize);
        if (*f.node).kind == N_OBJ {
            f.pending
        } else if f.truncated {
            ptr::null()
        } else {
            (*f.node).elem
        }
    }
}

pub unsafe fn list_set(sh: &mut CSiftShred, n: *const CSiftShredNode, st: u8, tag: u8) {
    // SAFETY: `n` and group indices are valid for `sh.doc.grp`.
    unsafe {
        let p = ((*sh.doc.grp.add((*n).pgroup as usize)).n - 1) as usize;
        let gr = &mut *sh.doc.grp.add((*n).group as usize);
        *gr.lstate.add(p) = st;
        *gr.ltag.add(p) = tag;
    }
}

unsafe fn list_overflow(
    sh: &mut CSiftShred,
    n: *const CSiftShredNode,
    ev: *const c_void,
    tag: u8,
) -> Result<(), SiftError> {
    // SAFETY: `n` and group indices are valid.
    let (group, p) = unsafe {
        let p = (*sh.doc.grp.add((*n).pgroup as usize)).n - 1;
        let gr = &mut *sh.doc.grp.add((*n).group as usize);
        *gr.lstate.add(p as usize) = SIFT_SHRED_OVERFLOW;
        *gr.ltag.add(p as usize) = tag;
        ((*n).group, p)
    };
    // SAFETY: records payload for group overflow.
    unsafe { pay_keep(sh, ev, -(1 + group), p, tag) }
}

unsafe fn leaf_set(sh: &mut CSiftShred, n: *const CSiftShredNode, st: u8, reason: u32, tag: u8) {
    // SAFETY: `n.col` and `n.group` are valid.
    unsafe {
        let col = &mut *sh.doc.col.add((*n).col as usize);
        let i = ((*sh.doc.grp.add((*n).group as usize)).n - 1) as usize;
        *col.state.add(i) = st;
        *col.tag.add(i) = tag;
        col.ovf |= reason;
    }
}

unsafe fn leaf_overflow(
    sh: &mut CSiftShred,
    n: *const CSiftShredNode,
    reason: u32,
    tag: u8,
) -> Result<(), SiftError> {
    // SAFETY: sets leaf state and records payload if `pay_fn` is installed.
    unsafe {
        leaf_set(sh, n, SIFT_SHRED_OVERFLOW, reason, tag);
        let col_key = (*n).col;
        let slot = (*sh.doc.grp.add((*n).group as usize)).n - 1;
        let ev = sh.ev;
        pay_keep(sh, ev, col_key, slot, tag)
    }
}

unsafe fn text_kind(sh: &CSiftShred, t: *const CSiftShredNode) -> u8 {
    // SAFETY: `t` is valid.
    if unsafe { (*t).ty } == SIFT_SHRED_ASTEXT && sh.evtag != SIFT_COLTAG_STRING {
        sh.evtag
    } else {
        SIFT_COLTAG_UNKNOWN
    }
}

pub unsafe fn flag_leaves(sh: &mut CSiftShred, n: *const CSiftShredNode, reason: u32) {
    // SAFETY: traverses finite spec node tree.
    unsafe {
        match (*n).kind {
            N_LEAF => (*sh.doc.col.add((*n).col as usize)).ovf |= reason,
            N_OBJ => {
                for i in 0..((*n).nmembers.max(0) as usize) {
                    flag_leaves(sh, (*(*n).members.add(i)).node, reason);
                }
            }
            _ => flag_leaves(sh, (*n).elem, reason),
        }
    }
}

unsafe fn mark_overflow(
    sh: &mut CSiftShred,
    n: *const CSiftShredNode,
    reason: u32,
    tag: u8,
) -> Result<(), SiftError> {
    // SAFETY: traverses finite spec node tree.
    unsafe {
        match (*n).kind {
            N_LEAF => leaf_overflow(sh, n, reason, tag),
            N_OBJ => {
                for i in 0..((*n).nmembers.max(0) as usize) {
                    mark_overflow(sh, (*(*n).members.add(i)).node, reason, SIFT_COLTAG_NONE)?;
                }
                Ok(())
            }
            _ => {
                let ev = sh.ev;
                list_overflow(sh, n, ev, tag)?;
                flag_leaves(sh, (*n).elem, reason);
                Ok(())
            }
        }
    }
}

unsafe fn take_target(sh: &mut CSiftShred) -> Result<*const CSiftShredNode, SiftError> {
    if sh.nframes == 0 {
        // SAFETY: `sh` is valid.
        let root = unsafe { peek_target(sh) };
        sh.root_done = true;
        return Ok(root);
    }
    // SAFETY: `sh.nframes > 0`.
    unsafe {
        let f_ptr = sh.frames.add((sh.nframes - 1) as usize);
        let n = (*f_ptr).node;
        if (*n).kind == N_OBJ {
            let t = (*f_ptr).pending;
            (*f_ptr).pending = ptr::null();
            return Ok(t);
        }
        if (*f_ptr).truncated {
            return Ok(ptr::null());
        }
        if sh.doc.nelems >= sh.limits.max_elems {
            let ev = (*f_ptr).ev;
            let evtag = (*f_ptr).evtag;
            list_overflow(sh, n, ev, evtag)?;
            flag_leaves(sh, (*n).elem, SIFT_SHRED_OVF_TRUNC);
            (*f_ptr).truncated = true;
            return Ok(ptr::null());
        }
        let keyid = (*f_ptr).keyid;
        sh.doc.nelems += 1;
        open_element(sh, (*n).group as usize, keyid)?;
        if keyid == SIFT_SHRED_NO_KEY {
            let evtag = sh.evtag;
            mark_overflow(sh, (*n).elem, SIFT_SHRED_OVF_KEYS, evtag)?;
            return Ok(ptr::null());
        }
        Ok((*n).elem)
    }
}

unsafe fn intern_key(sh: &mut CSiftShred, key: *const c_char, len: u32) -> Result<u32, SiftError> {
    if sh.dict_cx.is_null() {
        let dcx = ctx_create(sh.mcxt, c"sift shred keys", false, true)?;
        sh.dict_cx = dcx;
        // SAFETY: `dcx` is a valid host `MemoryContext`.
        sh.dict = unsafe { sift_cdict_create(dcx) };
    }
    // SAFETY: `sh.dict` is non-null; `key` holds `len` readable bytes.
    let id = unsafe { sift_cdict_find(sh.dict, key, len) };
    if id >= 0 {
        return Ok(id as u32);
    }
    // SAFETY: `sh.dict` is valid.
    let n = unsafe { (*sh.dict).n };
    let max_kb = shred_limit_u32(2, SIFT_SHRED_MAX_KEY_BYTES as u32);
    if n >= sh.limits.max_keys || len > max_kb {
        return Ok(SIFT_SHRED_NO_KEY);
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_cdict_intern` reports errors via `eb` without longjmp.
    let code = unsafe { sift_rs_cdict_intern(sh.dict, key, len, &mut eb) };
    if !SiftStatus::from_u32(eb.status).is_ok() {
        return Err(SiftError::from_err_buf(
            SiftStatus::from_u32(eb.status),
            &eb,
        ));
    }
    Ok(code)
}

unsafe fn scalar_in_object(sh: &mut CSiftShred, t: *const CSiftShredNode) -> Result<(), SiftError> {
    // SAFETY: `sh.frames` valid when `nframes > 0`.
    unsafe {
        if sh.nframes > 0 && (*(*sh.frames.add((sh.nframes - 1) as usize)).node).kind != N_OBJ {
            let evtag = sh.evtag;
            mark_overflow(sh, t, SIFT_SHRED_OVF_SHAPE, evtag)?;
        }
    }
    Ok(())
}

unsafe fn leaf_text(
    sh: &mut CSiftShred,
    t: *const CSiftShredNode,
    s: *const c_char,
    len: c_int,
) -> Result<(), SiftError> {
    // SAFETY: `t` and `sh.doc` are valid; `s` holds `len` readable bytes.
    unsafe {
        let ulen = len.max(0) as u32;
        if !is_textual((*t).ty) {
            let evtag = sh.evtag;
            leaf_overflow(sh, t, SIFT_SHRED_OVF_TYPE, evtag)
        } else if ulen > (*t).maxlen && !sh.any_length {
            let evtag = sh.evtag;
            leaf_overflow(sh, t, SIFT_SHRED_OVF_LENGTH, evtag)
        } else if u64::from(sh.doc.ntext) + u64::from(ulen) > u64::from(sh.limits.max_bytes) {
            let evtag = sh.evtag;
            leaf_overflow(sh, t, SIFT_SHRED_OVF_TRUNC, evtag)
        } else {
            let need = u64::from(sh.doc.ntext) + u64::from(ulen);
            if sh.doc.text.is_null() || need > u64::from(sh.doc.textcap) {
                let cap = 4096u64
                    .max(u64::from(sh.doc.textcap) * 2)
                    .min(u64::from(sh.limits.max_bytes))
                    .max(need) as u32;
                sh.doc.text = regrow(sh, sh.doc.text.cast(), cap as usize)?.cast();
                sh.doc.textcap = cap;
            }
            if ulen > 0 {
                ptr::copy_nonoverlapping(s, sh.doc.text.add(sh.doc.ntext as usize), ulen as usize);
            }
            let gi = ((*sh.doc.grp.add((*t).group as usize)).n - 1) as usize;
            let v = &mut *(*sh.doc.col.add((*t).col as usize)).val.add(gi);
            v.s = CSiftShredStr {
                off: sh.doc.ntext,
                len: ulen,
            };
            sh.doc.ntext += ulen;
            let tk = text_kind(sh, t);
            leaf_set(sh, t, SIFT_SHRED_VALUE, 0, tk);
            Ok(())
        }
    }
}

unsafe fn leaf_number(
    sh: &mut CSiftShred,
    t: *const CSiftShredNode,
    text: *const c_char,
    len: c_int,
) -> Result<(), SiftError> {
    // SAFETY: `t` and `sh.doc` are valid; `text` holds `len` bytes when non-null.
    unsafe {
        if (*t).ty == SIFT_SHRED_ASTEXT && !text.is_null() {
            return leaf_text(sh, t, text, len);
        }
        let mut d = SiftShredDec {
            neg: false,
            ip: ptr::null(),
            nint: 0,
            fp: ptr::null(),
            nfrac: 0,
            ex: 0,
        };
        if !is_numeric((*t).ty) || text.is_null() || !sift_shred_dec_parse(text, len, &mut d) {
            let evtag = sh.evtag;
            return leaf_overflow(sh, t, SIFT_SHRED_OVF_TYPE, evtag);
        }
        let gi = ((*sh.doc.grp.add((*t).group as usize)).n - 1) as usize;
        let v = &mut *(*sh.doc.col.add((*t).col as usize)).val.add(gi);
        let ok = if (*t).ty <= SIFT_SHRED_INT8 {
            let mut mag = 0u64;
            if sift_shred_dec_integral(&d, &mut mag) {
                let st = match (*t).ty {
                    SIFT_SHRED_INT2 => ShredType::Int2,
                    SIFT_SHRED_INT4 => ShredType::Int4,
                    _ => ShredType::Int8,
                };
                if let Some(iv) = shred_int_fits(st, d.neg, mag) {
                    v.i = iv;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            let mut fv = 0.0f64;
            if sift_shred_dec_float(&d, text, len, (*t).ty == SIFT_SHRED_FLOAT4, &mut fv) {
                v.f = fv;
                true
            } else {
                false
            }
        };
        if !ok {
            let evtag = sh.evtag;
            leaf_overflow(sh, t, SIFT_SHRED_OVF_RANGE, evtag)
        } else {
            leaf_set(sh, t, SIFT_SHRED_VALUE, 0, SIFT_COLTAG_UNKNOWN);
            Ok(())
        }
    }
}

pub unsafe fn shred_create_impl(
    spec: *const CSiftShredSpec,
    limits: *const CSiftShredLimits,
    cached: bool,
) -> Result<*mut CSiftShred, SiftError> {
    let cx = ctx_create(
        ptr::null_mut(),
        if cached {
            c"sift cache shred"
        } else {
            c"sift shred"
        },
        cached,
        false,
    )?;
    let res = (|| -> Result<*mut CSiftShred, SiftError> {
        let sh_ptr = alloc_in(cx, core::mem::size_of::<CSiftShred>(), true)?.cast::<CSiftShred>();
        sift_shred_init();
        // SAFETY: `sh_ptr` is newly zeroed; `spec` is valid.
        unsafe {
            let sh = &mut *sh_ptr;
            sh.mcxt = cx;
            sh.spec = spec;
            let lim_ref = limits.as_ref();
            sh.limits.max_elems = lim_ref
                .and_then(|l| (l.max_elems != 0).then_some(l.max_elems))
                .unwrap_or_else(|| shred_limit_u32(0, SIFT_SHRED_DEFAULT_ELEMS));
            sh.limits.max_bytes = lim_ref
                .and_then(|l| (l.max_bytes != 0).then_some(l.max_bytes))
                .unwrap_or(SIFT_SHRED_DEFAULT_BYTES);
            sh.limits.max_keys = lim_ref
                .and_then(|l| (l.max_keys != 0).then_some(l.max_keys))
                .unwrap_or_else(|| shred_limit_u32(1, SIFT_SHRED_DEFAULT_KEYS));
            let ncols = (*spec).ncols.max(0) as usize;
            let ngroups = (*spec).ngroups.max(0) as usize;
            sh.doc.col = alloc_in(cx, ncols * core::mem::size_of::<CSiftShredCol>(), true)?.cast();
            sh.doc.grp =
                alloc_in(cx, ngroups * core::mem::size_of::<CSiftShredGroup>(), true)?.cast();
            sh.frames = alloc_in(
                cx,
                MAX_FRAMES * core::mem::size_of::<CSiftShredFrame>(),
                false,
            )?
            .cast();
            sh.maxframes = MAX_FRAMES as c_int;
        }
        Ok(sh_ptr)
    })();
    if res.is_err() {
        ctx_delete(cx);
    }
    res
}

pub unsafe fn shred_begin_impl(sh: *mut CSiftShred) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        let sh = &mut *sh;
        for i in 0..(sh.doc.npay as usize) {
            let p = (*sh.doc.pay.add(i)).ptr;
            if !p.is_null() {
                sift_host_free(p.cast_mut().cast());
            }
        }
        pay_ht_reset(&mut sh.doc);
        release_large(sh);
        for g in 0..((*sh.spec).ngroups.max(0) as usize) {
            let gr = &mut *sh.doc.grp.add(g);
            gr.n = 0;
            gr.pn = 0;
        }
        for c in 0..((*sh.spec).ncols.max(0) as usize) {
            (*sh.doc.col.add(c)).ovf = 0;
        }
        sh.doc.ntext = 0;
        sh.doc.nelems = 0;
        sh.doc.npay = 0;
        sh.doc.npaytext = 0;
        sh.doc.pay_own_bytes = 0;
        sh.ev = ptr::null();
        sh.nframes = 0;
        sh.root_done = false;
        sh.docdepth = 0;
        open_element(sh, 0, 0)
    }
}

pub unsafe fn shred_key_impl(
    sh: *mut CSiftShred,
    key: *const c_char,
    len: c_int,
) -> Result<c_int, SiftError> {
    // SAFETY: caller guarantees `sh` is inside an object/map frame and `key` has `len` bytes.
    unsafe {
        let sh = &mut *sh;
        let f_idx = (sh.nframes - 1) as usize;
        let node = (*sh.frames.add(f_idx)).node;
        if (*node).kind == N_MAP {
            let id = intern_key(sh, key, len.max(0) as u32)?;
            (*sh.frames.add(f_idx)).keyid = id;
            return Ok(SIFT_SHRED_TAKE);
        }
        let matched = (*sh.frames.add(f_idx)).matched;
        let nm = (*node).nmembers.max(0) as u32;
        let mut m = if matched < nm {
            (*node).members.add(matched as usize)
        } else {
            ptr::null_mut()
        };
        let fast_hit = !m.is_null()
            && (*m).len == len
            && (len <= 0
                || slice::from_raw_parts((*m).key.cast::<u8>(), len as usize)
                    == slice::from_raw_parts(key.cast::<u8>(), len as usize));
        if !fast_hit {
            m = find_member(node, key, len, ptr::null_mut());
        }
        if m.is_null() {
            return Ok(SIFT_SHRED_SKIP);
        }
        let f = &mut *sh.frames.add(f_idx);
        f.pending = (*m).node;
        f.matched += 1;
        Ok(if f.matched == nm {
            SIFT_SHRED_STOP
        } else {
            SIFT_SHRED_TAKE
        })
    }
}

pub unsafe fn shred_enter_impl(sh: *mut CSiftShred, is_array: bool) -> Result<bool, SiftError> {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        let sh = &mut *sh;
        sh.evtag = if is_array {
            SIFT_COLTAG_ARRAY
        } else {
            SIFT_COLTAG_OBJECT
        };
        let t = take_target(sh)?;
        if t.is_null() {
            return Ok(false);
        }
        if (*t).kind == N_LEAF || ((*t).kind == N_LIST) != is_array {
            let evtag = sh.evtag;
            mark_overflow(sh, t, SIFT_SHRED_OVF_SHAPE, evtag)?;
            return Ok(false);
        }
        if (*t).kind != N_OBJ {
            list_set(sh, t, SIFT_SHRED_VALUE, SIFT_COLTAG_UNKNOWN);
        }
        if sh.nframes == sh.maxframes {
            return Err(SiftError::Invariant {
                msg: "sift shred: nesting deeper than the spec allows".to_owned(),
            });
        }
        let f = &mut *sh.frames.add(sh.nframes as usize);
        sh.nframes += 1;
        *f = CSiftShredFrame {
            node: t,
            pending: ptr::null(),
            keyid: 0,
            matched: 0,
            truncated: false,
            ev: sh.ev,
            evtag: sh.evtag,
        };
        Ok(true)
    }
}

#[cfg(feature = "host-pg")]
unsafe fn shred_leaf_slot(
    sh: *mut CSiftShred,
    write: impl FnOnce(*mut crate::shred::abi::CSiftShredVal),
) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        let sh = &mut *sh;
        let t = take_target(sh)?;
        if t.is_null() {
            return Ok(());
        }
        let gi = ((*sh.doc.grp.add((*t).group as usize)).n - 1) as usize;
        write((*sh.doc.col.add((*t).col as usize)).val.add(gi));
        leaf_set(sh, t, SIFT_SHRED_VALUE, 0, SIFT_COLTAG_UNKNOWN);
        Ok(())
    }
}

#[cfg(feature = "host-pg")]
pub unsafe fn shred_value_i64_impl(sh: *mut CSiftShred, v: i64) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `sh`.
    unsafe { shred_leaf_slot(sh, |slot| (*slot).i = v) }
}

#[cfg(feature = "host-pg")]
pub unsafe fn shred_value_f64_impl(sh: *mut CSiftShred, v: f64) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `sh`.
    unsafe { shred_leaf_slot(sh, |slot| (*slot).f = v) }
}

pub unsafe fn shred_null_impl(sh: *mut CSiftShred) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        let sh = &mut *sh;
        sh.evtag = SIFT_COLTAG_UNKNOWN;
        let t = take_target(sh)?;
        if t.is_null() {
            return Ok(());
        }
        match (*t).kind {
            N_OBJ => scalar_in_object(sh, t),
            N_LEAF => {
                leaf_set(sh, t, SIFT_SHRED_NULL, 0, SIFT_COLTAG_JNULL);
                Ok(())
            }
            _ => {
                list_set(sh, t, SIFT_SHRED_NULL, SIFT_COLTAG_JNULL);
                Ok(())
            }
        }
    }
}

unsafe fn shred_scalar_target(
    sh: *mut CSiftShred,
    evtag: u8,
    on_leaf: impl FnOnce(&mut CSiftShred, *const CSiftShredNode) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        let sh = &mut *sh;
        sh.evtag = evtag;
        let t = take_target(sh)?;
        if t.is_null() {
            return Ok(());
        }
        if (*t).kind == N_OBJ {
            scalar_in_object(sh, t)
        } else if (*t).kind != N_LEAF {
            mark_overflow(sh, t, SIFT_SHRED_OVF_SHAPE, evtag)
        } else {
            on_leaf(sh, t)
        }
    }
}

pub unsafe fn shred_bool_impl(sh: *mut CSiftShred, b: bool) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        shred_scalar_target(sh, SIFT_COLTAG_BOOLEAN, |sh, t| {
            if (*t).ty == SIFT_SHRED_ASTEXT {
                let (s, len) = if b {
                    (c"true".as_ptr(), 4)
                } else {
                    (c"false".as_ptr(), 5)
                };
                leaf_text(sh, t, s, len)
            } else if (*t).ty != SIFT_SHRED_BOOL {
                leaf_overflow(sh, t, SIFT_SHRED_OVF_TYPE, SIFT_COLTAG_BOOLEAN)
            } else {
                let gi = ((*sh.doc.grp.add((*t).group as usize)).n - 1) as usize;
                (*(*sh.doc.col.add((*t).col as usize)).val.add(gi)).i = i64::from(b);
                leaf_set(sh, t, SIFT_SHRED_VALUE, 0, SIFT_COLTAG_UNKNOWN);
                Ok(())
            }
        })
    }
}

pub unsafe fn shred_string_impl(
    sh: *mut CSiftShred,
    s: *const c_char,
    len: c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `sh` and `s[..len]`.
    unsafe {
        let at_root = sift_shred_at_root(sh);
        let sh = &mut *sh;
        sh.evtag = SIFT_COLTAG_STRING;
        let t = take_target(sh)?;
        if t.is_null() {
            return Ok(());
        }
        if (*t).kind == N_OBJ {
            if !sift_test_no_roots && at_root {
                mark_overflow(sh, t, SIFT_SHRED_OVF_SHAPE, SIFT_COLTAG_NONE)
            } else {
                scalar_in_object(sh, t)
            }
        } else if (*t).kind != N_LEAF {
            let evtag = sh.evtag;
            mark_overflow(sh, t, SIFT_SHRED_OVF_SHAPE, evtag)
        } else {
            leaf_text(sh, t, s, len)
        }
    }
}

#[cfg(feature = "host-pg")]
pub unsafe fn shred_number_range_impl(sh: *mut CSiftShred) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        let sh = &mut *sh;
        sh.evtag = SIFT_COLTAG_NUMBER;
        let t = take_target(sh)?;
        if !t.is_null() {
            let evtag = sh.evtag;
            leaf_overflow(sh, t, SIFT_SHRED_OVF_RANGE, evtag)?;
        }
        Ok(())
    }
}

pub unsafe fn shred_number_impl(
    sh: *mut CSiftShred,
    text: *const c_char,
    len: c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `sh` and `text[..len]` when non-null.
    unsafe {
        shred_scalar_target(sh, SIFT_COLTAG_NUMBER, |sh, t| {
            leaf_number(sh, t, text, len)
        })
    }
}

#[cfg(feature = "host-pg")]
pub unsafe fn shred_number_i64_impl(sh: *mut CSiftShred, v: i64) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `sh`.
    unsafe {
        let t = peek_target(&*sh);
        (*sh).evtag = SIFT_COLTAG_NUMBER;
        if t.is_null() || (*t).kind != N_LEAF {
            shred_number_impl(sh, ptr::null(), 0)
        } else if (*t).ty >= SIFT_SHRED_INT2 && (*t).ty <= SIFT_SHRED_INT8 {
            let mag = v.unsigned_abs();
            let st = match (*t).ty {
                SIFT_SHRED_INT2 => ShredType::Int2,
                SIFT_SHRED_INT4 => ShredType::Int4,
                _ => ShredType::Int8,
            };
            if let Some(iv) = shred_int_fits(st, v < 0, mag) {
                shred_value_i64_impl(sh, iv)
            } else {
                shred_number_range_impl(sh)
            }
        } else if (*t).ty == SIFT_SHRED_FLOAT4 || (*t).ty == SIFT_SHRED_FLOAT8 {
            let fv = if (*t).ty == SIFT_SHRED_FLOAT4 {
                f64::from(v as f32)
            } else {
                v as f64
            };
            shred_value_f64_impl(sh, fv)
        } else {
            shred_number_impl(sh, ptr::null(), 0)
        }
    }
}

pub unsafe fn shred_finish_impl(sh: *mut CSiftShred) -> Result<(), SiftError> {
    // SAFETY: caller guarantees valid `sh`.
    let nf = unsafe { (*sh).nframes };
    if nf != 0 {
        return Err(SiftError::Invariant {
            msg: format!("sift shred: finished with {nf} containers open"),
        });
    }
    Ok(())
}
