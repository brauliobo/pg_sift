use crate::abi::ws::{
    JSON_EXTRACT_INEXACT, JSON_EXTRACT_RAISES, JSON_EXTRACT_VALUE, SCL_OBJECT, SCL_SCALAR,
    SCV_CODE, SCV_F64, SIFT_SRC_DICT_ENTRY, SiftAggJsonValueC, SiftSrcVecC, SiftStrViewC,
    agg_json_exc_raise_try, agg_json_exc_read_try, const_val, f8_exact_int, list_last_str,
    list_length, list_path_prefix_eq_try, member_payload_try, sift_r3_mcxt_switch,
    sift_shred_held_int,
};
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::store_run::elem::f1_strview_impl;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::pg::{BOOLOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
#[repr(C)]
#[derive(Debug)]
pub struct SiftF1MemberC {
    leaf: [c_int; 3],
    slot: [c_int; 3],
    path: *const sift_abi::PgList,
    key: *const c_char,
    typid: u32,
    numeric_match: *const sift_abi::handles::Const,
    vec: [*const SiftSrcVecC; 3],
    dict_id: *const c_void,
    text: bool,
    jsonb_cast: bool,
    coded: bool,
    code: u32,
    poison: [u64; SIFT_VEC_WORDS],
}
#[inline]
unsafe fn bit_at(bits: *const u64, i: u32) -> bool {
    if bits.is_null() {
        return false;
    }
    unsafe { (((*bits.add((i >> 6) as usize)) >> (i & 63)) & 1) != 0 }
}
fn child_of(lay: &SiftSrcLayoutC, group: c_int, name: &[u8]) -> c_int {
    unsafe {
        for (i, l) in (opt_slice(lay.leaf, lay.nleaves as usize))
            .iter()
            .enumerate()
        {
            if l.parent == group {
                let nm = CStr::from_ptr(l.name.as_ptr()).to_bytes();
                if nm == name {
                    return i as c_int;
                }
            }
        }
        -1
    }
}
#[inline]
fn is_value_leaf(l: &SiftSrcLeafC) -> bool {
    if l.vtype == SCV_F64 {
        l.typid == FLOAT8OID && !l.astext
    } else {
        l.vtype == SCV_CODE && l.typid == TEXTOID
    }
}
#[inline]
fn make_vstr(ptr: *const c_char, len: u32) -> SiftStrViewC {
    let mut sv = SiftStrViewC {
        len,
        prefix: [0; 4],
        u: [0; 8],
    };
    let (l, p) = (len as usize, ptr as *const u8);
    unsafe {
        let pfx = l.min(4);
        if pfx > 0 {
            ptr::copy_nonoverlapping(p, sv.prefix.as_mut_ptr(), pfx);
        }
        if l > 12 {
            sv.u = (ptr as usize).to_ne_bytes();
        } else if l > 4 {
            ptr::copy_nonoverlapping(p.add(4), sv.u.as_mut_ptr(), l - 4);
        }
    }
    sv
}
pub fn sift_f1_member_text(m: &SiftF1MemberC) -> bool {
    m.text
}
pub fn sift_f1_member_leaf(m: &SiftF1MemberC, part: c_int) -> c_int {
    m.leaf[part as usize]
}
pub fn sift_f1_member_bind(m: &mut SiftF1MemberC, part: c_int, slot: c_int) {
    m.slot[part as usize] = slot;
}
pub fn sift_f1_member_batch(m: &mut SiftF1MemberC) {
    m.poison = [0; SIFT_VEC_WORDS];
}
pub unsafe fn sift_f1_member_poison(m: *const SiftF1MemberC) -> *const u64 {
    unsafe { (*m).poison.as_ptr() }
}
pub fn sift_f1_datum_int(typid: u32, d: usize) -> i64 {
    if typid == BOOLOID {
        i64::from((d & 0xFF) != 0)
    } else if typid == INT2OID {
        i64::from(d as i16)
    } else if typid == INT4OID {
        i64::from(d as i32)
    } else {
        d as i64
    }
}
pub unsafe fn sift_f1_num_match(f: f64, wanted: i64, match_out: *mut i64) -> bool {
    let eq = f == (wanted as f64);
    unsafe { *match_out = i64::from(eq) };
    !eq || f8_exact_int(f)
}
#[derive(Debug)]
pub struct SiftF1PutF8IntArgs<'a0> {
    pub typid: u32,
    pub f: f64,
    pub n: u32,
    pub data: *mut i64,
    pub valid: *mut u64,
    pub unheld: *mut u64,
    pub has_unheld: &'a0 mut bool,
    pub raises: *mut u64,
    pub has_raises: *mut bool,
}
pub unsafe fn sift_f1_put_f8_int(
    SiftF1PutF8IntArgs {
        typid,
        f,
        n,
        data,
        valid,
        unheld,
        has_unheld,
        raises,
        has_raises,
    }: SiftF1PutF8IntArgs<'_>,
) {
    unsafe {
        let mut d = 0usize;
        let kind = crate::host::sift_agg_json_float_int(typid, f, (&raw mut d).cast()) as c_int;
        let w = (n >> 6) as usize;
        let bit = 1u64 << (n & 63);
        match kind {
            JSON_EXTRACT_VALUE => {
                *data.add(n as usize) = sift_f1_datum_int(typid, d);
                *valid.add(w) |= bit;
            }
            JSON_EXTRACT_INEXACT => {
                *unheld.add(w) |= bit;
                *has_unheld = true;
            }
            _ => {
                *raises.add(w) |= bit;
                *has_raises = true;
            }
        }
    }
}
pub unsafe fn sift_f1_num_match_payload(
    wanted: *const sift_abi::handles::Const,
    pay: *const c_char,
    len: u32,
) -> i64 {
    let mut num = 0i64;
    let ok = unsafe {
        sift_shred_held_int(pay, len, &mut num) && num == (const_val(wanted.cast()) as i64)
    };
    i64::from(ok)
}
pub unsafe fn sift_rs_f1_member_value_leaf(
    lay: *const SiftSrcLayoutC,
    att: c_int,
    path: *const sift_abi::PgList,
    out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let lay_ref = &*lay;
        let plen = list_length(path.cast());
        for g in 0..lay_ref.nleaves {
            let l = &*lay_ref.leaf.add(g as usize);
            let key = child_of(lay_ref, g, b"key");
            let value = child_of(lay_ref, g, b"value");
            if l.kind != SCL_OBJECT
                || l.attno != att
                || l.parent >= 0
                || list_length(l.path.cast()) != plen - 1
            {
                continue;
            }
            let eq = list_path_prefix_eq_try(path, l.path.cast())?;
            if !eq {
                continue;
            }
            if key >= 0 && value >= 0 {
                let (kl, vl) = (
                    &*lay_ref.leaf.add(key as usize),
                    &*lay_ref.leaf.add(value as usize),
                );
                if kl.vtype == SCV_CODE && vl.kind == SCL_SCALAR && !vl.wide && is_value_leaf(vl) {
                    *out = value;
                    return Ok(());
                }
            }
        }
        *out = -1;
        Ok(())
    }
}
pub(crate) unsafe fn f1_member_new_impl(
    cx: *mut HostMemCtx,
    lay: &SiftSrcLayoutC,
    value_leaf: c_int,
    path: *const sift_abi::PgList,
    typid: u32,
    numeric_match: *const c_void,
    jsonb_cast: bool,
) -> Result<*mut SiftF1MemberC, SiftError> {
    unsafe {
        let m = pg_alloc(cx, size_of::<SiftF1MemberC>(), 8, true)? as *mut SiftF1MemberC;
        let vl = &*lay.leaf.add(value_leaf as usize);
        let group = vl.parent;
        let is_text = vl.vtype == SCV_CODE;
        let mr = &mut *m;
        mr.leaf[0] = group;
        mr.leaf[1] = child_of(lay, group, b"key");
        mr.leaf[2] = value_leaf;
        mr.path = path;
        mr.key = list_last_str(path);
        mr.text = is_text;
        mr.typid = if is_text {
            TEXTOID
        } else if typid == INT2OID || typid == INT4OID || typid == INT8OID {
            typid
        } else {
            FLOAT8OID
        };
        mr.numeric_match = numeric_match.cast();
        mr.jsonb_cast = jsonb_cast;
        Ok(m)
    }
}
pub(crate) unsafe fn f1_member_unit_impl(
    m: &mut SiftF1MemberC,
    read: *const SiftSrcVecC,
) -> Result<(), SiftError> {
    unsafe {
        for p in 0..3 {
            m.vec[p] = read.add(m.slot[p] as usize);
        }
        let dict = &*(*m.vec[1]).dict;
        if dict.id == m.dict_id && !m.dict_id.is_null() {
            return Ok(());
        }
        m.dict_id = dict.id;
        m.coded = false;
        let key_bytes = CStr::from_ptr(m.key).to_bytes();
        let mut buf: [c_char; SIFT_SRC_DICT_ENTRY] = [0; SIFT_SRC_DICT_ENTRY];
        for c in 0..dict.n {
            let (sptr, slen) = crate::store_run::batch::srcdict_lookup(dict, c, &mut buf)?;
            if slen as usize == key_bytes.len() {
                let s = core::slice::from_raw_parts(sptr as *const u8, slen as usize);
                if s == key_bytes {
                    m.coded = true;
                    m.code = c;
                    break;
                }
            }
        }
        Ok(())
    }
}
fn row_element(m: &SiftF1MemberC, o: u32) -> (bool, i64) {
    unsafe {
        let group = &*m.vec[0];
        let key = &*m.vec[1];
        let val = &*m.vec[2];
        if bit_at(group.ovf, o) {
            return (false, -1);
        }
        if !group.isnull.is_null() && *group.isnull.add(o as usize) != 0 {
            return (true, -1);
        }
        if group.eoff.is_null() {
            return (false, -1);
        }
        let e0 = *group.eoff.add(o as usize);
        let e1 = *group.eoff.add(o as usize + 1);
        let key_codes = key.data as *const u32;
        for e in e0..e1 {
            if (!key.isnull.is_null() && *key.isnull.add(e as usize) != 0) || bit_at(key.ovf, e) {
                return (false, -1);
            }
            if !m.coded || *key_codes.add(e as usize) != m.code {
                continue;
            }
            if bit_at(val.ovf, e) {
                return (false, -1);
            }
            let el = if val.isnull.is_null() || *val.isnull.add(e as usize) == 0 {
                i64::from(e)
            } else {
                -2
            };
            return (true, el);
        }
        (true, -1)
    }
}
pub(crate) struct F1MemberPutImplArgs<'a0> {
    pub(crate) m: &'a0 mut SiftF1MemberC,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) o: u32,
    pub(crate) n: u32,
    pub(crate) data: *mut SiftStrViewC,
    pub(crate) valid: *mut u64,
    pub(crate) raises: *mut u64,
    pub(crate) has_raises: *mut bool,
}
pub(crate) unsafe fn f1_member_put_impl(
    F1MemberPutImplArgs {
        m,
        cx,
        o,
        n,
        data,
        valid,
        raises,
        has_raises,
    }: F1MemberPutImplArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let val = &*m.vec[2];
        let (held, el) = row_element(m, o);
        let nw = (n >> 6) as usize;
        let bit = 1u64 << (n & 63);
        if !held {
            m.poison[nw] |= bit;
        }
        if !m.numeric_match.is_null() {
            let dst = data as *mut i64;
            if el >= 0 {
                {
                    let fv = *(val.data as *const f64).add(el as usize);
                    let wanted = const_val(m.numeric_match.cast()) as i64;
                    if !sift_f1_num_match(fv, wanted, dst.add(n as usize)) {
                        m.poison[nw] |= bit;
                    }
                    *valid.add(nw) |= bit;
                }
            } else if el == -2 {
                *dst.add(n as usize) = 0;
                *valid.add(nw) |= bit;
            }
            return Ok(());
        }
        if m.text && el >= 0 {
            let (code, sv) = (
                *(val.data as *const u32).add(el as usize),
                &mut *(data as *mut SiftStrViewC).add(n as usize),
            );
            f1_strview_impl(cx, sv, &*val.dict, code)?;
        } else if m.text {
            *(data as *mut SiftStrViewC).add(n as usize) = SiftStrViewC {
                len: 0,
                prefix: [0; 4],
                u: [0; 8],
            };
        } else if m.typid != FLOAT8OID {
            let mut poisoned = false;
            *(data as *mut i64).add(n as usize) = 0;
            if el >= 0 {
                let fv = *(val.data as *const f64).add(el as usize);
                sift_f1_put_f8_int(SiftF1PutF8IntArgs {
                    typid: m.typid,
                    f: fv,
                    n,
                    data: data as *mut i64,
                    valid,
                    unheld: m.poison.as_mut_ptr(),
                    has_unheld: &mut poisoned,
                    raises,
                    has_raises,
                });
            }
            return Ok(());
        } else {
            let out_f = if el >= 0 {
                let fv = *(val.data as *const f64).add(el as usize);
                if fv != 0.0 { fv } else { 0.0 }
            } else {
                0.0
            };
            *(data as *mut f64).add(n as usize) = out_f;
        }
        if el >= 0 {
            *valid.add(nw) |= bit;
        }
        Ok(())
    }
}
unsafe fn fetch_member_payload(
    doc: usize,
    path: *const sift_abi::PgList,
    cx: *mut HostMemCtx,
) -> Result<Option<(*const c_char, u32)>, SiftError> {
    let (mut pay, mut plen) = (ptr::null(), 0u32);
    let found = unsafe { member_payload_try(doc, path, cx, &mut pay, &mut plen) }?;
    Ok(found.then_some((pay, plen)))
}
#[derive(Debug)]
pub struct SiftRsF1MemberDocArgs<'a0> {
    pub m: *const SiftF1MemberC,
    pub doc: usize,
    pub cx: *mut HostMemCtx,
    pub data: *mut SiftStrViewC,
    pub n: u32,
    pub raises: *mut u64,
    pub has_raises: *mut bool,
    pub out: &'a0 mut bool,
}
pub unsafe fn sift_rs_f1_member_doc(
    SiftRsF1MemberDocArgs {
        m,
        doc,
        cx,
        data,
        n,
        raises,
        has_raises,
        out,
    }: SiftRsF1MemberDocArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let mr = &*m;
        let Some((pay, plen)) = fetch_member_payload(doc, mr.path, cx)? else {
            *out = false;
            return Ok(());
        };
        if !mr.numeric_match.is_null() {
            let old = sift_r3_mcxt_switch(cx);
            let matched = sift_f1_num_match_payload(mr.numeric_match, pay, plen);
            sift_r3_mcxt_switch(old);
            *(data as *mut i64).add(n as usize) = matched;
            *out = true;
            return Ok(());
        }
        let mut v = SiftAggJsonValueC {
            text: ptr::null(),
            tlen: 0,
            value: 0,
        };
        let x = agg_json_exc_read_try(mr.typid, mr.jsonb_cast, pay, plen, cx, &mut v)?;
        if x == JSON_EXTRACT_RAISES as c_int {
            *raises.add((n >> 6) as usize) |= 1u64 << (n & 63);
            *has_raises = true;
        }
        if x != JSON_EXTRACT_VALUE {
            *out = false;
            return Ok(());
        }
        if mr.text {
            *(data as *mut SiftStrViewC).add(n as usize) = make_vstr(v.text, v.tlen);
        } else if mr.typid == FLOAT8OID {
            *(data as *mut f64).add(n as usize) = f64::from_bits(v.value as u64);
        } else {
            *(data as *mut i64).add(n as usize) = sift_f1_datum_int(mr.typid, v.value);
        }
        *out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_f1_member_raise(
    mr: &SiftF1MemberC,
    doc: usize,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        if let Some((pay, plen)) = fetch_member_payload(doc, mr.path, cx)? {
            agg_json_exc_raise_try(mr.typid, mr.jsonb_cast, pay, plen, cx)?;
        }
        Ok(())
    }
}
