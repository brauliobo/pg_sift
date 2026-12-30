use crate::c::sift_host_free;
#[cfg(feature = "host-pg")]
use crate::shred::abi::SIFT_SHRED_FLOAT8;
use crate::shred::exports::sift_shred_at_root;
use crate::shred::kern::sift_shred_init;
use crate::views::{ShredNodeView, ShredSpecView};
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
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COLTAG_ARRAY, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE,
    SIFT_COLTAG_NUMBER, SIFT_COLTAG_OBJECT, SIFT_COLTAG_STRING, SIFT_COLTAG_UNKNOWN,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_core::{
    shred_dec::SiftShredDec, shred_dec::sift_shred_dec_float, shred_dec::sift_shred_dec_integral,
    shred_dec::sift_shred_dec_parse,
};
use sift_shred::ShredType;
use sift_shred::dec::int_fits as shred_int_fits;
pub unsafe fn peek_target(sh: &CSiftShred) -> *const CSiftShredNode {
    // SAFETY: caller guarantees `sh.spec` and `sh.frames[..sh.nframes]` are valid.
    unsafe {
        if sh.nframes == 0 {
            if sh.root_done {
                return ptr::null();
            }
            return ShredSpecView::from_raw(sh.spec)
                .and_then(|sv| sv.root)
                .map_or(ptr::null(), ptr::from_ref);
        }
        let f = &sift_pg_base::guard::opt_slice(sh.frames, sh.nframes as usize)
            [(sh.nframes - 1) as usize];
        let node = &*f.node;
        if node.kind == N_OBJ {
            f.pending
        } else if f.truncated {
            ptr::null()
        } else {
            node.elem
        }
    }
}
pub unsafe fn list_set(sh: &mut CSiftShred, n: *const CSiftShredNode, st: u8, tag: u8) {
    unsafe {
        let node = &*n;
        let ngroups = (&*sh.spec).ngroups.max(0) as usize;
        let grps = sift_pg_base::guard::opt_slice_mut(sh.doc.grp, ngroups);
        let p = (grps[node.pgroup as usize].n - 1) as usize;
        let gr = &mut grps[node.group as usize];
        sift_pg_base::guard::opt_slice_mut(gr.lstate, p + 1)[p] = st;
        sift_pg_base::guard::opt_slice_mut(gr.ltag, p + 1)[p] = tag;
    }
}
unsafe fn list_overflow(
    sh: &mut CSiftShred,
    n: &CSiftShredNode,
    ev: *const c_void,
    tag: u8,
) -> Result<(), SiftError> {
    unsafe {
        let (group, p) = {
            let ngroups = (&*sh.spec).ngroups.max(0) as usize;
            let grps = sift_pg_base::guard::opt_slice_mut(sh.doc.grp, ngroups);
            let p = grps[n.pgroup as usize].n - 1;
            let pu = p as usize;
            let gr = &mut grps[n.group as usize];
            sift_pg_base::guard::opt_slice_mut(gr.lstate, pu + 1)[pu] = SIFT_SHRED_OVERFLOW;
            sift_pg_base::guard::opt_slice_mut(gr.ltag, pu + 1)[pu] = tag;
            (n.group, p)
        };
        pay_keep(sh, ev, -(1 + group), p, tag)
    }
}
fn leaf_set(sh: &mut CSiftShred, n: &CSiftShredNode, st: u8, reason: u32, tag: u8) {
    unsafe {
        let spec = &*sh.spec;
        let cols = sift_pg_base::guard::opt_slice_mut(sh.doc.col, spec.ncols.max(0) as usize);
        let grps = sift_pg_base::guard::opt_slice(sh.doc.grp, spec.ngroups.max(0) as usize);
        let col = &mut cols[n.col as usize];
        let i = (grps[n.group as usize].n - 1) as usize;
        sift_pg_base::guard::opt_slice_mut(col.state, i + 1)[i] = st;
        sift_pg_base::guard::opt_slice_mut(col.tag, i + 1)[i] = tag;
        col.ovf |= reason;
    }
}
unsafe fn leaf_overflow(
    sh: &mut CSiftShred,
    n: &CSiftShredNode,
    reason: u32,
    tag: u8,
) -> Result<(), SiftError> {
    unsafe {
        leaf_set(sh, n, SIFT_SHRED_OVERFLOW, reason, tag);
        let grps = sift_pg_base::guard::opt_slice(sh.doc.grp, (&*sh.spec).ngroups.max(0) as usize);
        let slot = grps[n.group as usize].n - 1;
        let ev = sh.ev;
        pay_keep(sh, ev, n.col, slot, tag)
    }
}
fn text_kind(sh: &CSiftShred, t: &CSiftShredNode) -> u8 {
    if t.ty == SIFT_SHRED_ASTEXT && sh.evtag != SIFT_COLTAG_STRING {
        sh.evtag
    } else {
        SIFT_COLTAG_UNKNOWN
    }
}
pub unsafe fn flag_leaves(sh: &mut CSiftShred, n: *const CSiftShredNode, reason: u32) {
    // SAFETY: caller guarantees `sh` and `n` tree nodes are valid.
    unsafe {
        let Some(nv) = ShredNodeView::from_raw(n) else {
            return;
        };
        match nv.raw.kind {
            N_LEAF => {
                let ncols = (&*sh.spec).ncols.max(0) as usize;
                sift_pg_base::guard::opt_slice_mut(sh.doc.col, ncols)[nv.raw.col as usize].ovf |=
                    reason;
            }
            N_OBJ => {
                for m in nv.members {
                    flag_leaves(sh, m.node, reason);
                }
            }
            _ => flag_leaves(sh, nv.raw.elem, reason),
        }
    }
}
unsafe fn mark_overflow(
    sh: &mut CSiftShred,
    n: *const CSiftShredNode,
    reason: u32,
    tag: u8,
) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `sh` and `n` tree nodes are valid.
    unsafe {
        let Some(nv) = ShredNodeView::from_raw(n) else {
            return Ok(());
        };
        match nv.raw.kind {
            N_LEAF => leaf_overflow(sh, nv.raw, reason, tag),
            N_OBJ => {
                for m in nv.members {
                    mark_overflow(sh, m.node, reason, SIFT_COLTAG_NONE)?;
                }
                Ok(())
            }
            _ => {
                let ev = sh.ev;
                list_overflow(sh, nv.raw, ev, tag)?;
                flag_leaves(sh, nv.raw.elem, reason);
                Ok(())
            }
        }
    }
}
fn take_target(sh: &mut CSiftShred) -> Result<*const CSiftShredNode, SiftError> {
    unsafe {
        if sh.nframes == 0 {
            let root = peek_target(sh);
            sh.root_done = true;
            return Ok(root);
        }
        let f_idx = (sh.nframes - 1) as usize;
        let frames = sift_pg_base::guard::opt_slice_mut(sh.frames, sh.nframes as usize);
        let node_ptr = frames[f_idx].node;
        let node = &*node_ptr;
        if node.kind == N_OBJ {
            let t = frames[f_idx].pending;
            frames[f_idx].pending = ptr::null();
            return Ok(t);
        }
        if frames[f_idx].truncated {
            return Ok(ptr::null());
        }
        if sh.doc.nelems >= sh.limits.max_elems {
            let (ev, evtag) = (frames[f_idx].ev, frames[f_idx].evtag);
            list_overflow(sh, node, ev, evtag)?;
            flag_leaves(sh, node.elem, SIFT_SHRED_OVF_TRUNC);
            sift_pg_base::guard::opt_slice_mut(sh.frames, sh.nframes as usize)[f_idx].truncated =
                true;
            return Ok(ptr::null());
        }
        let keyid = frames[f_idx].keyid;
        sh.doc.nelems += 1;
        open_element(sh, node.group as usize, keyid)?;
        if keyid == SIFT_SHRED_NO_KEY {
            let evtag = sh.evtag;
            mark_overflow(sh, node.elem, SIFT_SHRED_OVF_KEYS, evtag)?;
            return Ok(ptr::null());
        }
        Ok(node.elem)
    }
}
unsafe fn intern_key(sh: &mut CSiftShred, key: *const c_char, len: u32) -> Result<u32, SiftError> {
    unsafe {
        if sh.dict_cx.is_null() {
            let dcx = ctx_create(sh.mcxt, c"sift shred keys", false, true)?;
            sh.dict_cx = dcx;
            sh.dict = sift_cdict_create(dcx);
        }
        let id = sift_cdict_find(sh.dict, key, len);
        if id >= 0 {
            return Ok(id as u32);
        }
        let n = (&*sh.dict).n;
        let max_kb = shred_limit_u32(2, SIFT_SHRED_MAX_KEY_BYTES as u32);
        if n >= sh.limits.max_keys || len > max_kb {
            return Ok(SIFT_SHRED_NO_KEY);
        }
        let mut eb = SiftErrBuf::default();
        let code = sift_rs_cdict_intern(sh.dict, key, len, &mut eb);
        if !SiftStatus::from_u32(eb.status).is_ok() {
            return Err(SiftError::from_err_buf(
                SiftStatus::from_u32(eb.status),
                &eb,
            ));
        }
        Ok(code)
    }
}
unsafe fn scalar_in_object(sh: &mut CSiftShred, t: *const CSiftShredNode) -> Result<(), SiftError> {
    unsafe {
        if sh.nframes > 0 {
            let frames = sift_pg_base::guard::opt_slice(sh.frames, sh.nframes as usize);
            let parent = &*frames[(sh.nframes - 1) as usize].node;
            if parent.kind != N_OBJ {
                let evtag = sh.evtag;
                mark_overflow(sh, t, SIFT_SHRED_OVF_SHAPE, evtag)?;
            }
        }
    }
    Ok(())
}
unsafe fn leaf_text(
    sh: &mut CSiftShred,
    t: &CSiftShredNode,
    s: *const c_char,
    len: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let ulen = len.max(0) as u32;
        if !is_textual(t.ty) {
            let evtag = sh.evtag;
            leaf_overflow(sh, t, SIFT_SHRED_OVF_TYPE, evtag)
        } else if ulen > t.maxlen && !sh.any_length {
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
                let dst = sift_pg_base::guard::opt_slice_mut(
                    sh.doc.text.cast::<u8>(),
                    sh.doc.textcap as usize,
                );
                let src = sift_pg_base::guard::opt_slice(s.cast::<u8>(), ulen as usize);
                let off = sh.doc.ntext as usize;
                dst[off..off + ulen as usize].copy_from_slice(src);
            }
            let spec = &*sh.spec;
            let grps = sift_pg_base::guard::opt_slice(sh.doc.grp, spec.ngroups.max(0) as usize);
            let cols = sift_pg_base::guard::opt_slice_mut(sh.doc.col, spec.ncols.max(0) as usize);
            let gi = (grps[t.group as usize].n - 1) as usize;
            let vals = sift_pg_base::guard::opt_slice_mut(cols[t.col as usize].val, gi + 1);
            vals[gi].s = CSiftShredStr {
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
    t: &CSiftShredNode,
    text: *const c_char,
    len: c_int,
) -> Result<(), SiftError> {
    unsafe {
        if t.ty == SIFT_SHRED_ASTEXT && !text.is_null() {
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
        if !is_numeric(t.ty) || text.is_null() || !sift_shred_dec_parse(text, len, &mut d) {
            let evtag = sh.evtag;
            return leaf_overflow(sh, t, SIFT_SHRED_OVF_TYPE, evtag);
        }
        let spec = &*sh.spec;
        let grps = sift_pg_base::guard::opt_slice(sh.doc.grp, spec.ngroups.max(0) as usize);
        let cols = sift_pg_base::guard::opt_slice_mut(sh.doc.col, spec.ncols.max(0) as usize);
        let gi = (grps[t.group as usize].n - 1) as usize;
        let v = &mut sift_pg_base::guard::opt_slice_mut(cols[t.col as usize].val, gi + 1)[gi];
        let ok = if t.ty <= SIFT_SHRED_INT8 {
            let mut mag = 0u64;
            if sift_shred_dec_integral(&d, &mut mag) {
                let st = match t.ty {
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
            if sift_shred_dec_float(&d, text, len, t.ty == SIFT_SHRED_FLOAT4, &mut fv) {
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
            let sp = &*spec;
            let ncols = sp.ncols.max(0) as usize;
            let ngroups = sp.ngroups.max(0) as usize;
            sh.doc.col = alloc_in(cx, ncols * core::mem::size_of::<CSiftShredCol>(), true)?.cast();
            sh.doc.grp =
                alloc_in(cx, ngroups * core::mem::size_of::<CSiftShredGroup>(), true)?.cast();
            sh.frames = alloc_in(
                cx,
                MAX_FRAMES * core::mem::size_of::<CSiftShredFrame>(),
                false,
            )?
            .cast();
            sh.maxframes = MAX_FRAMES as i32;
        }
        Ok(sh_ptr)
    })();
    if res.is_err() {
        ctx_delete(cx);
    }
    res
}
pub unsafe fn shred_begin_impl(sh: *mut CSiftShred) -> Result<(), SiftError> {
    unsafe {
        let sh = &mut *sh;
        for pay in sift_pg_base::guard::opt_slice(sh.doc.pay, sh.doc.npay as usize) {
            if !pay.ptr.is_null() {
                sift_host_free(pay.ptr.cast_mut());
            }
        }
        pay_ht_reset(&mut sh.doc);
        release_large(sh);
        let spec = &*sh.spec;
        for gr in sift_pg_base::guard::opt_slice_mut(sh.doc.grp, spec.ngroups.max(0) as usize) {
            gr.n = 0;
            gr.pn = 0;
        }
        for col in sift_pg_base::guard::opt_slice_mut(sh.doc.col, spec.ncols.max(0) as usize) {
            col.ovf = 0;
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
    unsafe {
        let sh = &mut *sh;
        let f_idx = (sh.nframes - 1) as usize;
        let node_ptr = sift_pg_base::guard::opt_slice(sh.frames, sh.nframes as usize)[f_idx].node;
        let node = &*node_ptr;
        if node.kind == N_MAP {
            let id = intern_key(sh, key, len.max(0) as u32)?;
            sift_pg_base::guard::opt_slice_mut(sh.frames, sh.nframes as usize)[f_idx].keyid = id;
            return Ok(SIFT_SHRED_TAKE);
        }
        let frames = sift_pg_base::guard::opt_slice_mut(sh.frames, sh.nframes as usize);
        let matched = frames[f_idx].matched;
        let nm = node.nmembers.max(0) as u32;
        let members = sift_pg_base::guard::opt_slice(node.members, nm as usize);
        let mut m = if matched < nm {
            &raw const members[matched as usize]
        } else {
            ptr::null()
        };
        let fast_hit = sift_pg_base::view::opt_ref(m).is_some_and(|mr| {
            mr.len == len
                && (len <= 0
                    || sift_pg_base::guard::opt_slice(mr.key.cast::<u8>(), len.max(0) as usize)
                        == sift_pg_base::guard::opt_slice(key.cast::<u8>(), len.max(0) as usize))
        });
        if !fast_hit {
            m = find_member(node_ptr, key, len, ptr::null_mut());
        }
        let Some(mr) = sift_pg_base::view::opt_ref(m) else {
            return Ok(SIFT_SHRED_SKIP);
        };
        let f = &mut frames[f_idx];
        f.pending = mr.node;
        f.matched += 1;
        Ok(if f.matched == nm {
            SIFT_SHRED_STOP
        } else {
            SIFT_SHRED_TAKE
        })
    }
}
pub unsafe fn shred_enter_impl(sh: *mut CSiftShred, is_array: bool) -> Result<bool, SiftError> {
    unsafe {
        let sh = &mut *sh;
        sh.evtag = if is_array {
            SIFT_COLTAG_ARRAY
        } else {
            SIFT_COLTAG_OBJECT
        };
        let t = take_target(sh)?;
        let Some(node) = sift_pg_base::view::opt_ref(t) else {
            return Ok(false);
        };
        if node.kind == N_LEAF || (node.kind == N_LIST) != is_array {
            let evtag = sh.evtag;
            mark_overflow(sh, t, SIFT_SHRED_OVF_SHAPE, evtag)?;
            return Ok(false);
        }
        if node.kind != N_OBJ {
            list_set(sh, t, SIFT_SHRED_VALUE, SIFT_COLTAG_UNKNOWN);
        }
        if sh.nframes == sh.maxframes {
            return Err(SiftError::invariant(
                "sift shred: nesting deeper than the spec allows",
            ));
        }
        let idx = sh.nframes as usize;
        sh.nframes += 1;
        let f = &mut sift_pg_base::guard::opt_slice_mut(sh.frames, sh.nframes as usize)[idx];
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
    write: impl FnOnce(&mut crate::shred::abi::CSiftShredVal),
) -> Result<(), SiftError> {
    unsafe {
        let sh = &mut *sh;
        let t = take_target(sh)?;
        let Some(node) = sift_pg_base::view::opt_ref(t) else {
            return Ok(());
        };
        let spec = &*sh.spec;
        let grps = sift_pg_base::guard::opt_slice(sh.doc.grp, spec.ngroups.max(0) as usize);
        let cols = sift_pg_base::guard::opt_slice_mut(sh.doc.col, spec.ncols.max(0) as usize);
        let gi = (grps[node.group as usize].n - 1) as usize;
        write(&mut sift_pg_base::guard::opt_slice_mut(cols[node.col as usize].val, gi + 1)[gi]);
        leaf_set(sh, node, SIFT_SHRED_VALUE, 0, SIFT_COLTAG_UNKNOWN);
        Ok(())
    }
}
#[cfg(feature = "host-pg")]
pub unsafe fn shred_value_i64_impl(sh: *mut CSiftShred, v: i64) -> Result<(), SiftError> {
    unsafe { shred_leaf_slot(sh, |slot| slot.i = v) }
}
#[cfg(feature = "host-pg")]
pub unsafe fn shred_value_f64_impl(sh: *mut CSiftShred, v: f64) -> Result<(), SiftError> {
    unsafe { shred_leaf_slot(sh, |slot| slot.f = v) }
}
pub unsafe fn shred_null_impl(sh: *mut CSiftShred) -> Result<(), SiftError> {
    unsafe {
        let sh = &mut *sh;
        sh.evtag = SIFT_COLTAG_UNKNOWN;
        let t = take_target(sh)?;
        let Some(node) = sift_pg_base::view::opt_ref(t) else {
            return Ok(());
        };
        match node.kind {
            N_OBJ => scalar_in_object(sh, t),
            N_LEAF => {
                leaf_set(sh, node, SIFT_SHRED_NULL, 0, SIFT_COLTAG_JNULL);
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
    on_leaf: impl FnOnce(&mut CSiftShred, &CSiftShredNode) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let sh = &mut *sh;
        sh.evtag = evtag;
        let t = take_target(sh)?;
        let Some(node) = sift_pg_base::view::opt_ref(t) else {
            return Ok(());
        };
        if node.kind == N_OBJ {
            scalar_in_object(sh, t)
        } else if node.kind != N_LEAF {
            mark_overflow(sh, t, SIFT_SHRED_OVF_SHAPE, evtag)
        } else {
            on_leaf(sh, node)
        }
    }
}
pub unsafe fn shred_bool_impl(sh: *mut CSiftShred, b: bool) -> Result<(), SiftError> {
    unsafe {
        shred_scalar_target(sh, SIFT_COLTAG_BOOLEAN, |sh, t| {
            if t.ty == SIFT_SHRED_ASTEXT {
                let (s, len) = if b {
                    (c"true".as_ptr(), 4)
                } else {
                    (c"false".as_ptr(), 5)
                };
                leaf_text(sh, t, s, len)
            } else if t.ty != SIFT_SHRED_BOOL {
                leaf_overflow(sh, t, SIFT_SHRED_OVF_TYPE, SIFT_COLTAG_BOOLEAN)
            } else {
                let spec = &*sh.spec;
                let grps = sift_pg_base::guard::opt_slice(sh.doc.grp, spec.ngroups.max(0) as usize);
                let cols =
                    sift_pg_base::guard::opt_slice_mut(sh.doc.col, spec.ncols.max(0) as usize);
                let gi = (grps[t.group as usize].n - 1) as usize;
                sift_pg_base::guard::opt_slice_mut(cols[t.col as usize].val, gi + 1)[gi].i =
                    i64::from(b);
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
    unsafe {
        let at_root = sift_shred_at_root(sh);
        let sh = &mut *sh;
        sh.evtag = SIFT_COLTAG_STRING;
        let t = take_target(sh)?;
        let Some(node) = sift_pg_base::view::opt_ref(t) else {
            return Ok(());
        };
        if node.kind == N_OBJ {
            if !sift_test_no_roots && at_root {
                mark_overflow(sh, t, SIFT_SHRED_OVF_SHAPE, SIFT_COLTAG_NONE)
            } else {
                scalar_in_object(sh, t)
            }
        } else if node.kind != N_LEAF {
            let evtag = sh.evtag;
            mark_overflow(sh, t, SIFT_SHRED_OVF_SHAPE, evtag)
        } else {
            leaf_text(sh, node, s, len)
        }
    }
}
#[cfg(feature = "host-pg")]
pub unsafe fn shred_number_range_impl(sh: *mut CSiftShred) -> Result<(), SiftError> {
    unsafe {
        let sh = &mut *sh;
        sh.evtag = SIFT_COLTAG_NUMBER;
        let t = take_target(sh)?;
        if let Some(node) = sift_pg_base::view::opt_ref(t) {
            let evtag = sh.evtag;
            leaf_overflow(sh, node, SIFT_SHRED_OVF_RANGE, evtag)?;
        }
        Ok(())
    }
}
pub unsafe fn shred_number_impl(
    sh: *mut CSiftShred,
    text: *const c_char,
    len: c_int,
) -> Result<(), SiftError> {
    unsafe {
        shred_scalar_target(sh, SIFT_COLTAG_NUMBER, |sh, t| {
            leaf_number(sh, t, text, len)
        })
    }
}
#[cfg(feature = "host-pg")]
pub unsafe fn shred_number_i64_impl(sh: *mut CSiftShred, v: i64) -> Result<(), SiftError> {
    unsafe {
        let t = peek_target(&*sh);
        (&mut *sh).evtag = SIFT_COLTAG_NUMBER;
        let Some(node) = sift_pg_base::view::opt_ref(t) else {
            return shred_number_impl(sh, ptr::null(), 0);
        };
        if node.kind != N_LEAF {
            shred_number_impl(sh, ptr::null(), 0)
        } else if node.ty >= SIFT_SHRED_INT2 && node.ty <= SIFT_SHRED_INT8 {
            let mag = v.unsigned_abs();
            let st = match node.ty {
                SIFT_SHRED_INT2 => ShredType::Int2,
                SIFT_SHRED_INT4 => ShredType::Int4,
                _ => ShredType::Int8,
            };
            if let Some(iv) = shred_int_fits(st, v < 0, mag) {
                shred_value_i64_impl(sh, iv)
            } else {
                shred_number_range_impl(sh)
            }
        } else if node.ty == SIFT_SHRED_FLOAT4 || node.ty == SIFT_SHRED_FLOAT8 {
            let fv = if node.ty == SIFT_SHRED_FLOAT4 {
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
    let nf = unsafe { &*sh }.nframes;
    if nf != 0 {
        return Err(SiftError::invariant(format!(
            "sift shred: finished with {nf} containers open"
        )));
    }
    Ok(())
}
