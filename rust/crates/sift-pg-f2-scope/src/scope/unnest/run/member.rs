use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::grow_cols;
use crate::host::{sift_gather_width, sift_r3_rs_pull_payload, sift_r3_rs_pull_tag};
use crate::shared::{CSiftBatchSel, CSiftF2ElemStream, CSiftF2ExtBatch, CSiftStrView, CSiftVec, CSiftVecParts};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::agg::{SVEC_DICT32, SVEC_F64, SVEC_I64};
use sift_abi::col::{SIFT_COLTAG_NONE, SIFT_COLTAG_UNKNOWN};
use sift_f2_agg::unnest::exec::find_map_dict_code;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_col::shred::exports::{kept_jsonb_int, kept_jsonb_len};
use sift_vec::{VEC_LEN, VEC_WORDS};
fn set_valid_bit(valid: &mut [u64], r: usize) {
    valid[r >> 6] |= 1u64 << (r & 63);
}
fn get_valid_bit(valid: &[u64], r: usize) -> bool {
    ((valid[r >> 6] >> (r & 63)) & 1) != 0
}
pub(crate) fn grow_pg_array<T>(ptr_io: &mut *mut T, cap_io: &mut c_int, init_cap: c_int) -> Result<(), SiftError> {
    let old_cap = *cap_io;
    let new_cap = if old_cap == 0 { init_cap } else { old_cap * 2 };
    let p = unsafe {
        pg_alloc_rs(
            ptr::null_mut(),
            (*ptr_io).cast(),
            (old_cap as usize) * size_of::<T>(),
            (new_cap as usize) * size_of::<T>(),
            0,
            true,
        )
    }?;
    *ptr_io = p.cast();
    *cap_io = new_cap;
    Ok(())
}
crate::scope::leaf::pg_safe_fns! {
fn set_jvalid(u: &CUnRun, i: usize, r: usize) {
    set_valid_bit(opt_slice_mut(u.slices().jvalid[i], VEC_WORDS), r);
}
fn write_jdata_i64(u: &CUnRun, i: usize, r: usize, v: i64) {
    opt_slice_mut(u.slices().jdata[i].cast::<i64>(), VEC_LEN)[r] = v;
}
fn write_jdata_f64(u: &CUnRun, i: usize, r: usize, v: f64) {
    opt_slice_mut(u.slices().jdata[i].cast::<f64>(), VEC_LEN)[r] = v;
}
fn json_type(c: &CUnCol) -> u32 {
    if c.cls == UN_CLS_TEXT { UN_OID_TEXT } else { c.typid }
}
fn json_held(c: &CUnCol) -> bool {
    c.cls == UN_CLS_I64 && !c.jint
}
pub(crate) fn json_column(u: &mut CUnRun, i: usize, b: &CSiftF2ExtBatch, bs: &CSiftBatchSel) -> Result<(), SiftError> {
    let src = &u.batch_cols(b)[i];
    let words = (b.n as usize).div_ceil(64);
    let w = sift_gather_width(src.ty());
    let (jdata, jvalid_ptr, col, pcol_i) = {
        let sl = u.slices();
        (sl.jdata[i], sl.jvalid[i], sl.cols[i], sl.pcol[i])
    };
    sift_pg_base::guard::copy_opt(src.data_mut_ptr().cast::<u8>(), jdata.cast::<u8>(), (b.n as usize) * w);
    let jvalid = opt_slice_mut(jvalid_ptr, VEC_WORDS);
    if src.all_valid {
        jvalid[..words].fill(u64::MAX);
    } else {
        let src_v = opt_slice(src.valid_mut_ptr(), words);
        jvalid[..words].copy_from_slice(src_v);
    }
    let col_cls = col.cls;
    let jtyp = json_type(&col);
    let held_i = json_held(&col);
    for wd in 0..words {
        let mut bits = bs.mask[wd] & !jvalid[wd];
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = (wd * 64 + bit) as u16;
            let ru = r as usize;
            let (pay, plen) = sift_r3_rs_pull_payload(u.pull, pcol_i, r)?;
            let mut res = UN_JX_NULL;
            let mut ival = 0i64;
            let mut fval = 0.0f64;
            let mut tptr = ptr::null();
            let mut tlen = 0u32;
            if !pay.is_null() && !held_i {
                let pay_s = opt_slice(pay.cast::<u8>(), plen as usize);
                u_pg_json_exc(
                    jtyp,
                    false,
                    pay_s,
                    &*u.bcx,
                    0,
                    col_cls as i32,
                    0.0,
                    &mut res,
                    &mut ival,
                    &mut fval,
                    &mut tptr,
                    &mut tlen,
                )?;
            }
            if res == UN_JX_RAISES {
                u.raised[wd] |= 1u64 << (r & 63);
            }
            if held_i && !pay.is_null() {
                if let Some(hval) = kept_jsonb_int(Some(opt_slice(pay.cast(), kept_jsonb_len(plen)?)))? {
                    write_jdata_i64(u, i, ru, hval);
                    set_valid_bit(jvalid, ru);
                }
            }
            if res != UN_JX_VALUE {
                continue;
            }
            if col_cls == UN_CLS_F64 {
                write_jdata_f64(u, i, ru, fval);
            } else if col_cls == UN_CLS_TEXT {
                opt_slice_mut(jdata.cast::<CSiftStrView>(), VEC_LEN)[ru] = make_str_view(tptr.cast::<u8>(), tlen);
            } else {
                write_jdata_i64(u, i, ru, ival);
            }
            set_valid_bit(jvalid, ru);
        }
    }
    let fv = &mut u.slices_mut().1[i];
    *fv = CSiftVec::from_parts(CSiftVecParts {
        data: jdata.cast(),
        valid: jvalid_ptr,
        all_valid: false,
        ..fv.parts()
    })?;
    Ok(())
}
pub(crate) fn json_raise_col(u: &mut CUnRun, i: usize, r: u32) -> Result<(), SiftError> {
    let (c, jvalid_p, pcol_i) = {
        let sl = u.slices();
        (sl.cols[i], sl.jvalid[i], sl.pcol[i])
    };
    if !c.json || !c.read || c.member || c.mask != 0 {
        return Ok(());
    }
    let jvalid = opt_slice(jvalid_p, VEC_WORDS);
    if get_valid_bit(jvalid, r as usize) || json_held(&c) {
        return Ok(());
    }
    let jtyp = json_type(&c);
        let (pay, plen) = sift_r3_rs_pull_payload(u.pull, pcol_i, r as u16)?;
        if pay.is_null() {
            return Ok(());
        }
        let mut res = UN_JX_NULL;
        let mut ival = 0i64;
        let mut fval = 0.0f64;
        let mut tptr = ptr::null();
        let mut tlen = 0u32;
        let pay_s = opt_slice(pay.cast::<u8>(), plen as usize);
        u_pg_json_exc(
            jtyp,
            false,
            pay_s,
            &*u.bcx,
            0,
            c.cls as i32,
            0.0,
            &mut res,
            &mut ival,
            &mut fval,
            &mut tptr,
            &mut tlen,
        )?;
        if res == UN_JX_RAISES {
            return u_pg_json_exc(
                jtyp, false, pay_s, &*u.bcx, 1, 0, 0.0, &mut res, &mut ival, &mut fval, &mut tptr, &mut tlen,
            );
        }
        Ok(())

}
pub(crate) fn member_col(u: &mut CUnRun, r: &CUnLeaves, c: &CSiftAggCol) -> Result<c_int, SiftError> {
            let sch = &*r.schema;
        let sch_cols = sch.cols();
        let jl = (c.jleaf - 1) as usize;
        let cdef = &sch_cols[jl];
        let length = cdef.kind == UN_COLK_GROUP;
        let mut path = ptr::null_mut();
        let mut nm = ptr::null();
        let mut key = ptr::null();
        let mut klen = 0i32;
        u_pg_member_meta(u.spec, c.jmember, length, &mut path, &mut nm, &mut key, &mut klen);
        let mut map_id = 0i32;
        if !length && cdef.parent >= 0 {
            let group = i32::from(cdef.parent);
            let mut found = u.slices().map.iter().position(|m| m.group == group).map_or(-1i32, |idx| idx as i32);
            if found < 0 {
                let mut key_leaf = -1i32;
                for (l, d) in sch_cols.iter().enumerate() {
                    if i32::from(d.parent) == group {
                        let ps = sift_pg_base::cstr::cstr_bytes(d.path);
                        if ps.windows(4).any(|w| w == b"#key") {
                            key_leaf = l as i32;
                        }
                    }
                }
                if u.nmaps >= u.maps_cap {
                    grow_pg_array(&mut u.map, &mut u.maps_cap, 4)?;
                }
                found = u.nmaps;
                u.nmaps += 1;
                opt_slice_mut(u.map, u.nmaps as usize)[found as usize] =
                    CUnMap { group, key: key_leaf, value: c.jleaf - 1 };
            }
            map_id = 1 + found;
        }
        let leaf = if map_id > 0 { u.slices().map[(map_id - 1) as usize].group } else { c.jleaf - 1 };
        let key_bytes = crate::guard::opt_slice(key.cast::<u8>(), klen as usize);
        for (i, uc) in u.slices().cols.iter().enumerate() {
            if uc.member
                && uc.leaf == leaf
                && uc.jsonb_cast == c.jsonb_cast
                && uc.typid == c.typid
                && t_pg_node_pred(uc.numeric_match.cast::<core::ffi::c_void>().as_ref(), nm.as_ref(), 0)
                && uc.keylen == klen
                && crate::guard::opt_slice(uc.key.cast::<u8>(), uc.keylen as usize) == key_bytes
            {
                return Ok(i as i32);
            }
        }
        grow_cols(u)?;
        let idx = u.ncols;
        u.ncols += 1;
        let ileaf = !length && map_id == 0 && sch_cols[leaf as usize].store == UN_COLS_INT;
        u.slices_mut().0[idx as usize] = CUnCol {
            leaf,
            cls: crate::host::agg_class_of_oid(c.typid),
            json: true,
            typid: c.typid,
            read: true,
            jsonb_cast: c.jsonb_cast,
            heap_att: u_pg_heap_attno(u.host.cast::<core::ffi::c_void>().as_ref(), u.table, c.attno),
            key,
            keylen: klen,
            member: true,
            map: map_id,
            path: path.cast(),
            length,
            ileaf,
            numeric_match: nm.cast(),
            ..Default::default()
        };
        Ok(idx)

}
fn put_match(u: &mut CUnRun, i: usize, r: u32, m: bool) {
    write_jdata_i64(u, i, r as usize, i64::from(m));
    set_jvalid(u, i, r as usize);
}
fn put_member_val(
    u: &mut CUnRun,
    i: usize,
    r: u32,
    number: bool,
    f: f64,
    pay: Option<&[u8]>,
) -> Result<bool, SiftError> {
    let c = u.slices().cols[i];
        if !number && !c.numeric_match.is_null() {
            let mut ni = CUNodeInfo::default();
            u_pg_node_unpack(c.numeric_match.cast::<PgNode>().as_ref(), false, &mut ni);
            let wanted = ni.val as i64;
            let hit = match pay {
                Some(p) => kept_jsonb_int(Some(&p[..kept_jsonb_len(p.len() as u32)?]))? == Some(wanted),
                None => false,
            };
            put_match(u, i, r, hit);
            return Ok(true);
        }
        let mut res = UN_JX_VALUE;
        let mut ival = 0i64;
        let mut fval = f;
        let mut tptr = ptr::null();
        let mut tlen = 0u32;
        if number && c.cls != UN_CLS_F64 {
            u_pg_json_exc(
                c.typid,
                false,
                &[],
                &*u.bcx,
                2,
                c.cls as i32,
                f,
                &mut res,
                &mut ival,
                &mut fval,
                &mut tptr,
                &mut tlen,
            )?;
            if res != UN_JX_VALUE {
                return Ok(false);
            }
        } else if !number {
            u_pg_json_exc(
                c.typid,
                c.jsonb_cast,
                pay.unwrap_or(&[]),
                &*u.bcx,
                0,
                c.cls as i32,
                0.0,
                &mut res,
                &mut ival,
                &mut fval,
                &mut tptr,
                &mut tlen,
            )?;
            if res == UN_JX_RAISES {
                return Ok(false);
            }
            if res != UN_JX_VALUE {
                return Ok(true);
            }
        }
        if c.cls == UN_CLS_F64 {
            write_jdata_f64(u, i, r as usize, if number { f } else { fval });
        } else {
            write_jdata_i64(u, i, r as usize, ival);
        }
        set_jvalid(u, i, r as usize);
        Ok(true)

}
fn doc_member(u: &mut CUnRun, i: usize, r: u32, tid: u64, from_slot: bool, raise: bool) -> Result<bool, SiftError> {
    let mut pay = ptr::null();
    let mut plen = 0u32;
    let mut found = false;
    u_pg_doc_payload(u, i as i32, tid, from_slot, &mut pay, &mut plen, &mut found)?;
    let mut ok = true;
    let c = u.slices().cols[i];
    let pay_s = opt_slice(pay.cast::<u8>(), plen as usize);
    if found {
        if c.length {
            let mut n = 0i64;
            u_pg_json_arr_len(pay_s, &*u.bcx, false, &mut n, &mut ok)?;
            if ok {
                write_jdata_i64(u, i, r as usize, n);
                set_jvalid(u, i, r as usize);
            }
        } else {
            ok = put_member_val(u, i, r, false, 0.0, (!pay.is_null()).then_some(pay_s))?;
        }
    }
    if !ok && raise {
        if c.length {
            let mut n = 0i64;
            let mut ig = false;
            u_pg_json_arr_len(pay_s, &*u.bcx, true, &mut n, &mut ig)?;
            return Ok(false);
        }
        let mut res = 0;
        let mut iv = 0;
        let mut fv = 0.0;
        let mut tp = ptr::null();
        let mut tl = 0;
        u_pg_json_exc(
            c.typid,
            c.jsonb_cast,
            pay_s,
            &*u.bcx,
            1,
            0,
            0.0,
            &mut res,
            &mut iv,
            &mut fv,
            &mut tp,
            &mut tl,
        )?;
        return Ok(false);
    }
    Ok(ok)
}
}
fn heap_member(u: &mut CUnRun, i: usize, tid: u64, r: u32) -> Result<(), SiftError> {
    let ok = { doc_member(u, i, r, tid, false, false) }?;
    if !ok {
        u.raised[(r >> 6) as usize] |= 1u64 << (r & 63);
    }
    Ok(())
}
crate::scope::leaf::pg_safe_fns! {
fn number_member(u: &mut CUnRun, i: usize, tid: u64, r: u32, f: f64) -> Result<(), SiftError> {
    {
        let c = u.slices().cols[i];
        if !c.numeric_match.is_null() {
            let mut ni = CUNodeInfo::default();
            u_pg_node_unpack(c.numeric_match.cast::<PgNode>().as_ref(), false, &mut ni);
            let wanted = ni.val as i64;
            if f == (wanted as f64) && !f8_exact_int(f) {
                return heap_member(u, i, tid, r);
            }
            put_match(u, i, r, f == (wanted as f64));
            return Ok(());
        }
        if c.cls != UN_CLS_F64 {
            let mut need_heap = !c.jsonb_cast;
            if !need_heap {
                let (mut res, mut iv, mut fv, mut tp, mut tl) = (UN_JX_RAISES, 0, 0.0, ptr::null(), 0);
                u_pg_json_exc(c.typid, false, &[], &*u.bcx, 3, 0, f, &mut res, &mut iv, &mut fv, &mut tp, &mut tl)?;
                need_heap = res == UN_JX_INEXACT;
            }
            if need_heap {
                return heap_member(u, i, tid, r);
            }
        }
        let ok = put_member_val(u, i, r, true, f, None)?;
        if !ok {
            u.raised[(r >> 6) as usize] |= 1u64 << (r & 63);
        }
    }
    Ok(())
}
pub(crate) fn member_column(
    u: &mut CUnRun,
    i: usize,
    b: &CSiftF2ExtBatch,
    bs: &CSiftBatchSel,
) -> Result<(), SiftError> {
        let leaf = &u.batch_cols(b)[i];
        let (jdata_i, jvalid_i) = {
            let sl = u.slices();
            (sl.jdata[i], sl.jvalid[i])
        };
        opt_slice_mut(jvalid_i, VEC_WORDS).fill(0);
        let words = (b.n as usize).div_ceil(64);
        let nstreams = (u.nst + u.nmaps).max(1) as usize;
        let streams_p: *const CSiftF2ElemStream = b.elem.cast();
        let streams = opt_slice(streams_p, nstreams);
        let es0_poison = opt_slice(streams[0].poison, words);
        let tids = opt_slice(b.tid, b.n as usize);
        let leaf_valid = opt_slice(leaf.valid_mut_ptr(), words);
        for w in 0..words {
            let mut bits = bs.mask[w] & !es0_poison[w];
            while bits != 0 {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                let r = (w as u32) * 64 + bit;
                let ru = r as usize;
                let c_copy = u.slices().cols[i];
                let tid = tids[ru];
                if c_copy.map > 0 {
                    let sidx = (u.nst + c_copy.map - 1) as usize;
                    let es = &streams[sidx];
                    let mut at = UN_GATHER_NONE;
                    let mut found_ok = true;
                    let poisoned = get_valid_bit(opt_slice(es.poison, words), ru);
                    let es_offsets = opt_slice(es.layout.offsets, b.n as usize + 1);
                    let (lo, hi) = (es_offsets[ru], es_offsets[ru + 1]);
                    if poisoned {
                        found_ok = false;
                    } else if es.child_type[0] == SVEC_DICT32 && !es.child_dict[0].is_null() {
                        let c_mut = &mut u.slices_mut().0[i];
                        let d0 = es.child_dict[0];
                        let d0_gen = (&*d0).gcx_gen;
                        let target = sift_f2_agg_dict_resolve_cached(
                            &mut c_mut.key_dict,
                            &mut c_mut.key_dict_gen,
                            &mut c_mut.key_code,
                            &*d0,
                            d0_gen,
                            opt_slice(c_mut.key.cast(), c_mut.keylen as usize),
                        );
                        let (codes, valid) = (es.child_data[0].cast::<u32>(), es.child_valid[0]);
                        found_ok = !codes.is_null() && !valid.is_null() && lo <= hi;
                        if found_ok {
                            let (lo, hi) = (lo as usize, hi as usize);
                            let (codes, valid) = (opt_slice(codes, hi), opt_slice(valid, hi.div_ceil(64)));
                            (found_ok, at) = find_map_dict_code(codes, valid, lo, hi, target);
                        }
                    } else {
                        let keys_p: *const CSiftStrView = es.child_data[0].cast();
                        let keys = opt_slice(keys_p, hi as usize);
                        let cv0 = opt_slice(es.child_valid[0], (hi as usize).div_ceil(64));
                        let want = opt_slice(c_copy.key.cast::<u8>(), c_copy.keylen as usize);
                        for e in lo..hi {
                            if !get_valid_bit(cv0, e as usize) {
                                found_ok = false;
                                break;
                            }
                            if keys[e as usize].as_bytes() == want {
                                at = e;
                            }
                        }
                    }
                    if !found_ok {
                        heap_member(u, i, tid, r)?;
                    } else if at != UN_GATHER_NONE {
                        let cv1 = opt_slice(es.child_valid[1], (at as usize + 1).div_ceil(64));
                        if get_valid_bit(cv1, at as usize) {
                            let f = opt_slice(es.child_data[1].cast::<f64>(), at as usize + 1)[at as usize];
                            number_member(u, i, tid, r, f)?;
                        } else if !c_copy.numeric_match.is_null() {
                            put_match(u, i, r, false);
                        }
                    }
                } else {
                    let is_valid = leaf.all_valid || get_valid_bit(leaf_valid, ru);
                    if (c_copy.length || c_copy.ileaf) && is_valid {
                        let val = opt_slice(leaf.data_mut_ptr().cast::<i64>(), b.n as usize)[ru];
                        write_jdata_i64(u, i, ru, val);
                        set_jvalid(u, i, ru);
                    } else if is_valid {
                        let f = opt_slice(leaf.data_mut_ptr().cast::<f64>(), b.n as usize)[ru];
                        number_member(u, i, tid, r, f)?;
                    } else if c_copy.length && !u.pull.is_null() {
                        let pcol_i = u.slices().pcol[i];
                        let tag = sift_r3_rs_pull_tag(u.pull, pcol_i, r as u16)?;
                        if tag != SIFT_COLTAG_UNKNOWN && tag != SIFT_COLTAG_NONE {
                            heap_member(u, i, tid, r)?;
                        }
                    } else {
                        heap_member(u, i, tid, r)?;
                    }
                }
            }
        }
        let cls = u.slices().cols[i].cls;
        u.slices_mut().1[i] = CSiftVec::from_parts(CSiftVecParts {
            data: jdata_i.cast(),
            valid: jvalid_i,
            len: b.n,
            all_valid: false,
            dense: true,
            r#type: if cls == UN_CLS_F64 { SVEC_F64 } else { SVEC_I64 },
            ..Default::default()
        })?;
        Ok(())

}
pub(crate) fn member_heap_col(u: &mut CUnRun, i: usize, r: u32) -> Result<(), SiftError> {
    if !u.slices().cols[i].member {
        return Ok(());
    }
    let _ = { doc_member(u, i, r, 0, true, true) }?;
    Ok(())
}
}
