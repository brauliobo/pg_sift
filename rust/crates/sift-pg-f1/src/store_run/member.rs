use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{
    JSON_EXTRACT_INEXACT, JSON_EXTRACT_RAISES, JSON_EXTRACT_VALUE, SCL_OBJECT, SCL_SCALAR, SCV_CODE, SCV_F64,
    SiftAggJsonValueC, SiftSrcVecC, SiftStrViewC,
};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::leaf::pg;
use crate::store_run::elem::f1_strview_impl;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::pg::{BOOLOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[derive(Debug)]
pub struct SiftF1MemberC<'a> {
    slot: [usize; 3],
    path: &'a sift_abi::PgList,
    key: &'a [u8],
    typid: u32,
    numeric_match: Option<i64>,
    dict_id: Option<ptr::NonNull<c_void>>,
    text: bool,
    jsonb_cast: bool,
    code: Option<u32>,
    poison: [u64; SIFT_VEC_WORDS],
}
fn child_of(leaves: &[SiftSrcLeafC], group: c_int, name: &[u8]) -> Option<usize> {
    leaves.iter().position(|leaf| {
        leaf.parent == group && leaf.name.iter().map(|&c| c as u8).take_while(|&c| c != 0).eq(name.iter().copied())
    })
}
#[inline]
fn is_value_leaf(l: &SiftSrcLeafC) -> bool {
    if l.vtype == SCV_F64 { l.typid == FLOAT8OID && !l.astext } else { l.vtype == SCV_CODE && l.typid == TEXTOID }
}
fn f8_exact_int(f: f64) -> bool {
    const F8_INT_LIM: f64 = 9_007_199_254_740_992.0;
    f > -F8_INT_LIM && f < F8_INT_LIM && f == (f as i64 as f64)
}
pub fn sift_f1_member_batch(m: &mut SiftF1MemberC<'_>) {
    m.poison = [0; SIFT_VEC_WORDS];
}
pub fn sift_f1_member_poison<'a>(m: &'a SiftF1MemberC<'_>) -> &'a [u64] {
    &m.poison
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
pub fn sift_f1_num_match(f: f64, wanted: i64) -> (i64, bool) {
    let eq = f == (wanted as f64);
    (i64::from(eq), !eq || f8_exact_int(f))
}
pub fn sift_f1_put_f8_int(
    s: &mut SiftF1SrcC<'_>,
    i: usize,
    n: usize,
    f: f64,
    member: Option<&mut SiftF1MemberC<'_>>,
) -> Result<(), SiftError> {
    unsafe {
        let typid = member.as_ref().map_or(s.r#in.col[i].typid, |m| m.typid);
        let (kind, d) = crate::host::sift_agg_json_float_int(typid, f);
        let kind = kind as c_int;
        let w = n >> 6;
        let bit = 1u64 << (n & 63);
        match kind {
            JSON_EXTRACT_VALUE => {
                ptr::write_unaligned(s.column_data(i)?.as_ptr().cast::<i64>().add(n), sift_f1_datum_int(typid, d));
                s.set_valid(i, n, true)?;
            }
            JSON_EXTRACT_INEXACT => {
                if let Some(m) = member {
                    m.poison[w] |= bit;
                } else {
                    s.mark_unheld(i, n)?;
                }
            }
            _ => {
                s.mark_raises(i, n)?;
            }
        }
    }
    Ok(())
}
pub fn sift_f1_num_match_payload(wanted: i64, payload: &[u8]) -> Result<i64, SiftError> {
    let held = crate::col::shred::exports::kept_jsonb_int(Some(payload))?;
    Ok(i64::from(held == Some(wanted)))
}
pub fn sift_rs_f1_member_value_leaf(
    lay: &SiftSrcLayoutC,
    att: c_int,
    path: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
) -> Result<c_int, SiftError> {
    unsafe {
        let leaves = lay.leaves();
        let plen = path.len() as c_int;
        for (g, l) in leaves.iter().enumerate() {
            if l.kind != SCL_OBJECT
                || l.attno != att
                || l.parent >= 0
                || PgListRef::<sift_pg_sys::pg::Node>::from_raw(l.path.cast()).len() as c_int != plen - 1
            {
                continue;
            }
            if !sift_pg_base::pg::pg_try_call(|| {
                let lpath = path.as_ptr();
                let prefix = sift_pg_base::pg::server::list_copy_head(lpath.cast(), plen - 1);
                sift_pg_base::pg::server::equal(prefix.cast(), l.path.cast())
            })? {
                continue;
            }
            if let (Some(key), Some(value)) =
                (child_of(leaves, g as c_int, b"key"), child_of(leaves, g as c_int, b"value"))
            {
                let vl = &leaves[value];
                if leaves[key].vtype == SCV_CODE && vl.kind == SCL_SCALAR && !vl.wide && is_value_leaf(vl) {
                    return Ok(value as c_int);
                }
            }
        }
        Ok(-1)
    }
}
pub(super) fn open_member<'a>(
    sp: &mut SiftF1SrcC<'a>,
    i: usize,
    leaves: &[SiftSrcLeafC],
    value: usize,
    cx: McxtRef<'a>,
) -> Result<usize, SiftError> {
    let col = sp.r#in.col[i];
    let group = leaves[value].parent;
    let key =
        child_of(leaves, group, b"key").ok_or_else(|| crate::common::invariant_err("a map member has a key leaf"))?;
    let slot = [group as usize, key, value].map(|leaf| super::open::read_slot(sp, &leaves[leaf]) as usize);
    let text = leaves[value].vtype == SCV_CODE;
    let typid = if text {
        TEXTOID
    } else if matches!(col.typid, INT2OID | INT4OID | INT8OID) {
        col.typid
    } else {
        FLOAT8OID
    };
    sp.mem_att[i] = leaves[group as usize].attno as i16;
    let member = unsafe {
        cx.alloc(SiftF1MemberC {
            slot,
            path: col.path.as_ref().ok_or_else(|| SiftError::invariant("missing member path"))?,
            key: sift_pg_base::cstr::cstr_bytes(pg::str_val(col.path.as_ref())),
            typid,
            numeric_match: col
                .numeric_match
                .as_ref()
                .map(|v| sift_pg_base::sys::pg_const_value(ptr::from_ref(v).cast()) as i64),
            dict_id: None,
            text,
            jsonb_cast: col.jsonb_cast,
            code: None,
            poison: [0; SIFT_VEC_WORDS],
        })?
    };
    sp.set_member(i, member);
    Ok(if text { size_of::<SiftStrViewC>() } else { size_of::<i64>() })
}
pub(crate) fn f1_member_unit_impl(m: &mut SiftF1MemberC<'_>, read: &[SiftSrcVecC]) -> Result<(), SiftError> {
    unsafe {
        let dict = &*read[m.slot[1]].dict;
        let id = ptr::NonNull::new(dict.id.cast_mut());
        if id.is_some() && id == m.dict_id {
            return Ok(());
        }
        m.dict_id = id;
        m.code = None;
        let mut buf = None;
        for c in 0..dict.n {
            if crate::store_run::batch::srcdict_lookup(dict, c, &mut buf)? == m.key {
                m.code = Some(c);
                break;
            }
        }
        Ok(())
    }
}
enum MemberValue {
    Unheld,
    Absent,
    Null,
    Value(usize),
}
fn row_element(m: &SiftF1MemberC<'_>, read: &[SiftSrcVecC], o: u32) -> MemberValue {
    unsafe {
        let [group, key, val] = m.slot.map(|slot| &read[slot]);
        if group.overflow_at(o) {
            return MemberValue::Unheld;
        }
        let row = o as usize;
        if !group.isnull.is_null() && opt_slice(group.isnull, row + 1)[row] != 0 {
            return MemberValue::Absent;
        }
        if group.eoff.is_null() {
            return MemberValue::Unheld;
        }
        let offsets = opt_slice(group.eoff, row + 2);
        let (lo, hi) = (offsets[row] as usize, offsets[row + 1] as usize);
        let k_null = if key.isnull.is_null() { &[][..] } else { opt_slice(key.isnull, hi) };
        let v_null = if val.isnull.is_null() { &[][..] } else { opt_slice(val.isnull, hi) };
        let k_bytes = opt_slice(key.data.cast::<u8>(), hi * 4);
        for i in lo..hi {
            let e = i as u32;
            if k_null.get(i).is_some_and(|&b| b != 0) || key.overflow_at(e) {
                return MemberValue::Unheld;
            }
            if m.code.is_none_or(|code| sift_abi::bytes::u32_at(k_bytes, i * 4) != code) {
                continue;
            }
            if val.overflow_at(e) {
                return MemberValue::Unheld;
            }
            if v_null.get(i).is_some_and(|&b| b != 0) {
                return MemberValue::Null;
            }
            return MemberValue::Value(i);
        }
        MemberValue::Absent
    }
}
pub(crate) fn f1_member_put_impl(
    sp: &mut SiftF1SrcC<'_>,
    i: usize,
    cx: McxtRef<'_>,
    o: u32,
    n: usize,
) -> Result<(), SiftError> {
    unsafe {
        let m = sp.member(i).ok_or_else(|| SiftError::invariant("missing column member"))?.as_mut();
        let read = &sp.read_vec[..sp.nread as usize];
        let val = &read[m.slot[2]];
        let element = row_element(m, read, o);
        let data = sp.column_data(i)?.as_ptr().cast::<SiftStrViewC>();

        let nw = n >> 6;
        let bit = 1u64 << (n & 63);
        if matches!(element, MemberValue::Unheld) {
            m.poison[nw] |= bit;
        }
        let MemberValue::Value(el) = element else {
            if m.numeric_match.is_some() {
                if matches!(element, MemberValue::Null) {
                    ptr::write_unaligned(data.cast::<i64>().add(n), 0);
                    sp.set_valid(i, n, true)?;
                }
            } else if m.text {
                *data.add(n) = SiftStrViewC { len: 0, prefix: [0; 4], u: [0; 8] };
            } else {
                ptr::write_unaligned(data.cast::<i64>().add(n), 0);
            }
            return Ok(());
        };
        if m.text && m.numeric_match.is_none() {
            let code = ptr::read_unaligned(val.data.cast::<u32>().add(el));
            data.add(n).write(f1_strview_impl(cx, &*val.dict, code)?);
        } else {
            let fv = ptr::read_unaligned(val.data.cast::<f64>().add(el));
            if let Some(wanted) = m.numeric_match {
                let (matched, exact) = sift_f1_num_match(fv, wanted);
                ptr::write_unaligned(data.cast::<i64>().add(n), matched);
                if !exact {
                    m.poison[nw] |= bit;
                }
            } else if m.typid != FLOAT8OID {
                ptr::write_unaligned(data.cast::<i64>().add(n), 0);
                sift_f1_put_f8_int(sp, i, n, fv, Some(m))?;
                return Ok(());
            } else {
                ptr::write_unaligned(data.cast::<f64>().add(n), if fv != 0.0 { fv } else { 0.0 });
            }
        }
        sp.set_valid(i, n, true)?;
        Ok(())
    }
}
fn fetch_member_payload<'a>(
    doc: usize,
    member: &SiftF1MemberC<'_>,
    cx: McxtRef<'a>,
) -> Result<Option<&'a [u8]>, SiftError> {
    let (mut pay, mut plen) = (ptr::null::<c_char>(), 0u32);
    // SAFETY: the document is a live jsonb datum, and the payload is read from the memory of `cx`.
    unsafe {
        let out = (&raw mut pay).cast();
        let found = pg::datum_get_jsonb_p(doc as u64, member.path, cx, out, (&raw mut plen).cast())?;
        Ok((found != 0).then(|| opt_slice(pay.cast(), plen as usize)))
    }
}
pub fn sift_rs_f1_member_doc(s: &mut SiftF1SrcC<'_>, i: usize, doc: usize, n: usize) -> Result<bool, SiftError> {
    unsafe {
        let mr = s.member(i).ok_or_else(|| SiftError::invariant("missing column member"))?.as_ref();
        let cx = McxtRef::from_raw(s.batch_cx().as_ptr());
        let data = s.column_data(i)?.as_ptr().cast::<SiftStrViewC>();
        let Some(payload) = fetch_member_payload(doc, mr, cx)? else {
            return Ok(false);
        };
        if let Some(wanted) = mr.numeric_match {
            let matched = if payload.is_empty() {
                0
            } else {
                crate::col::shred::exports::kept_jsonb_len(payload.len() as u32)?;
                sift_f1_num_match_payload(wanted, payload)?
            };
            ptr::write_unaligned(data.cast::<i64>().add(n), matched);
            return Ok(true);
        }
        let mut v = SiftAggJsonValueC { text: ptr::null(), tlen: 0, value: 0 };
        let x = pg::agg_json_exception_raise(
            false,
            u64::from(mr.typid),
            mr.jsonb_cast,
            payload.as_ptr().cast(),
            payload.len() as u64,
            cx,
            (&raw mut v).cast(),
        )? as i64 as c_int;
        if x == JSON_EXTRACT_RAISES as c_int {
            s.mark_raises(i, n)?;
        }
        if x != JSON_EXTRACT_VALUE {
            return Ok(false);
        }
        if mr.text {
            *data.add(n) = SiftStrViewC::make(crate::guard::opt_slice(v.text.cast(), v.tlen as usize));
        } else if mr.typid == FLOAT8OID {
            ptr::write_unaligned(data.cast::<f64>().add(n), f64::from_bits(v.value as u64));
        } else {
            ptr::write_unaligned(data.cast::<i64>().add(n), sift_f1_datum_int(mr.typid, v.value));
        }
        Ok(true)
    }
}
pub fn sift_rs_f1_member_raise(mr: &SiftF1MemberC<'_>, doc: usize, cx: McxtRef<'_>) -> Result<(), SiftError> {
    unsafe {
        if let Some(payload) = fetch_member_payload(doc, mr, cx)? {
            pg::agg_json_exception_raise(
                true,
                u64::from(mr.typid),
                mr.jsonb_cast,
                payload.as_ptr().cast(),
                payload.len() as u64,
                cx,
                ptr::null_mut(),
            )?;
        }
        Ok(())
    }
}
