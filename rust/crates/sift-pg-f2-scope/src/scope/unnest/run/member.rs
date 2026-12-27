//! JSON exception columns and map/member extraction helpers (`unnest/cols` split).

use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::VEC_WORDS;

use crate::f2::scope::unnest::core::sift_rs_unnest_find_map_dict;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::grow_cols;
use crate::host::sift_gather_width;
use crate::host::sift_r3_rs_pull_payload;
use crate::shared::CSiftBatchSel;
use crate::shared::CSiftF2ElemStream;
use crate::shared::CSiftF2ExtBatch;
use crate::shared::CSiftStrView;
use sift_abi::agg::SVEC_DICT32;
use sift_abi::agg::SVEC_F64;
use sift_abi::agg::SVEC_I64;

/// Allocates or grows a zeroed PG array buffer.
pub(crate) unsafe fn grow_pg_array<T>(
    ptr_io: &mut *mut T,
    cap_io: &mut c_int,
    init_cap: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old_cap = *cap_io;
    let new_cap = if old_cap == 0 { init_cap } else { old_cap * 2 };
    let p = unsafe {
        u_pg_alloc(
            ptr::null_mut(),
            (*ptr_io).cast(),
            (old_cap as usize) * size_of::<T>(),
            (new_cap as usize) * size_of::<T>(),
            0,
            true,
            err,
        )
    };
    if p.is_null() {
        return status_from_err(err);
    }
    *ptr_io = p.cast();
    *cap_io = new_cap;
    SiftStatus::Ok
}

fn json_type(u: &CUnRun, i: usize) -> u32 {
    // SAFETY: `i < u.ncols`.
    let c = unsafe { &*u.cols.add(i) };
    if c.cls == UN_CLS_TEXT {
        UN_OID_TEXT
    } else {
        c.typid
    }
}

#[inline]
fn json_held(u: &CUnRun, i: usize) -> bool {
    // SAFETY: `i < u.ncols`.
    let c = unsafe { &*u.cols.add(i) };
    c.cls == UN_CLS_I64 && !c.jint
}

/// # Safety
/// `u`, `b`, `bs`, and `err` must be valid.
pub(crate) unsafe fn json_column(
    u: &mut CUnRun,
    i: usize,
    b: &CSiftF2ExtBatch,
    bs: &CSiftBatchSel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let src = &*b.col.add(i);
        let words = (b.n as usize).div_ceil(64);
        let w = sift_gather_width(src.r#type);
        let (jdata, jvalid) = (*u.jdata.add(i), *u.jvalid.add(i));

        ptr::copy_nonoverlapping(
            src.data.cast::<u8>(),
            jdata.cast::<u8>(),
            (b.n as usize) * w,
        );
        if src.all_valid {
            ptr::write_bytes(jvalid.cast::<u8>(), 0xff, words * size_of::<u64>());
        } else {
            ptr::copy_nonoverlapping(src.valid, jvalid, words);
        }

        let col_cls = (*u.cols.add(i)).cls;
        let jtyp = json_type(u, i);
        let held_i = json_held(u, i);
        let pcol_i = *u.pcol.add(i);
        for wd in 0..words {
            let mut bits = bs.mask[wd] & !*jvalid.add(wd);
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = (wd * 64 + bit) as u16;
                let mut plen = 0u32;
                let mut pay = ptr::null();
                crate::try_status!(sift_r3_rs_pull_payload(
                    u.pull, pcol_i, r, &mut plen, &mut pay, err
                ));
                let mut res = UN_JX_NULL;
                let mut ival = 0i64;
                let mut fval = 0.0f64;
                let mut tptr = ptr::null();
                let mut tlen = 0u32;
                if !pay.is_null() && !held_i {
                    crate::try_status!(u_pg_json_exc(
                        jtyp,
                        false,
                        pay,
                        plen,
                        u.bcx,
                        0,
                        col_cls as c_int,
                        0.0,
                        &mut res,
                        &mut ival,
                        &mut fval,
                        &mut tptr,
                        &mut tlen,
                        err,
                    ));
                }
                if res == UN_JX_RAISES {
                    u.raised[wd] |= 1u64 << (r & 63);
                }
                if held_i && !pay.is_null() {
                    let mut hval = 0i64;
                    if sift_shred_held_int(pay, plen, &mut hval) {
                        *jdata.cast::<i64>().add(r as usize) = hval;
                        *jvalid.add((r >> 6) as usize) |= 1u64 << (r & 63);
                    }
                }
                if res != UN_JX_VALUE {
                    continue;
                }

                if col_cls == UN_CLS_F64 {
                    *jdata.cast::<f64>().add(r as usize) = fval;
                } else if col_cls == UN_CLS_TEXT {
                    *jdata.cast::<CSiftStrView>().add(r as usize) =
                        make_str_view(tptr.cast::<u8>(), tlen);
                } else {
                    *jdata.cast::<i64>().add(r as usize) = ival;
                }
                *jvalid.add((r >> 6) as usize) |= 1u64 << (r & 63);
            }
        }
        {
            let fv = &mut *u.fv.add(i);
            fv.data = jdata;
            fv.valid = jvalid;
            fv.all_valid = false;
        }
        SiftStatus::Ok
    }
}

/// # Safety
/// `u` and `err` must be valid.
pub(crate) unsafe fn json_raise_col(
    u: &mut CUnRun,
    i: usize,
    r: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let c = &*u.cols.add(i);
        if !c.json || !c.read || c.member || c.mask != 0 {
            return SiftStatus::Ok;
        }
        let valid_bit = (*(*u.jvalid.add(i)).add((r >> 6) as usize) >> (r & 63)) & 1;
        if valid_bit != 0 {
            return SiftStatus::Ok;
        }
        if json_held(u, i) {
            return SiftStatus::Ok;
        }
        let jtyp = json_type(u, i);
        let pcol_i = *u.pcol.add(i);
        let mut plen = 0u32;
        let mut pay = ptr::null();
        crate::try_status!(sift_r3_rs_pull_payload(
            u.pull, pcol_i, r as u16, &mut plen, &mut pay, err
        ));
        if pay.is_null() {
            return SiftStatus::Ok;
        }
        let mut res = UN_JX_NULL;
        let mut ival = 0i64;
        let mut fval = 0.0f64;
        let mut tptr = ptr::null();
        let mut tlen = 0u32;
        crate::try_status!(u_pg_json_exc(
            jtyp,
            false,
            pay,
            plen,
            u.bcx,
            0,
            c.cls as c_int,
            0.0,
            &mut res,
            &mut ival,
            &mut fval,
            &mut tptr,
            &mut tlen,
            err,
        ));
        if res == UN_JX_RAISES {
            return u_pg_json_exc(
                jtyp, false, pay, plen, u.bcx, 1, 0, 0.0, &mut res, &mut ival, &mut fval,
                &mut tptr, &mut tlen, err,
            );
        }
        SiftStatus::Ok
    }
}

/// # Safety
/// `u`, `r`, `c`, and `err` must be valid.
pub(crate) unsafe fn member_col(
    u: &mut CUnRun,
    r: &CUnLeaves,
    c: &CSiftAggCol,
    out_idx: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sch = &*r.schema;
        let jl = (c.jleaf - 1) as usize;
        let cdef = &*sch.cols.add(jl);
        let length = cdef.kind == UN_COLK_GROUP;
        let mut path = ptr::null_mut();
        let mut nm = ptr::null();
        let mut key = ptr::null();
        let mut klen = 0i32;

        u_pg_member_meta(
            u.spec, c.jmember, length, &mut path, &mut nm, &mut key, &mut klen,
        );

        let mut map_id = 0i32;
        if !length && cdef.parent >= 0 {
            let group = i32::from(cdef.parent);
            let mut found = -1i32;
            for i in 0..(u.nmaps as usize) {
                if (*u.map.add(i)).group == group {
                    found = i as i32;
                    break;
                }
            }
            if found < 0 {
                let mut key_leaf = -1i32;
                for (l, d) in sift_pg_base::guard::opt_slice(sch.cols, sch.ncols as usize)
                    .iter()
                    .enumerate()
                {
                    if i32::from(d.parent) == group {
                        let ps = CStr::from_ptr(d.path).to_bytes();
                        if ps.windows(4).any(|w| w == b"#key") {
                            key_leaf = l as i32;
                        }
                    }
                }
                if u.nmaps >= u.maps_cap {
                    crate::try_status!(grow_pg_array(&mut u.map, &mut u.maps_cap, 4, err));
                }
                found = u.nmaps;
                u.nmaps += 1;

                *u.map.add(found as usize) = CUnMap {
                    group,
                    key: key_leaf,
                    value: c.jleaf - 1,
                };
            }
            map_id = 1 + found;
        }
        let leaf = if map_id > 0 {
            (*u.map.add((map_id - 1) as usize)).group
        } else {
            c.jleaf - 1
        };
        let key_bytes = slice::from_raw_parts(key.cast::<u8>(), klen as usize);
        for (i, uc) in sift_pg_base::guard::opt_slice(u.cols, u.ncols as usize)
            .iter()
            .enumerate()
        {
            if uc.member
                && uc.leaf == leaf
                && uc.jsonb_cast == c.jsonb_cast
                && uc.typid == c.typid
                && t_pg_node_pred(uc.numeric_match, nm, 0)
                && uc.keylen == klen
                && slice::from_raw_parts(uc.key.cast::<u8>(), uc.keylen as usize) == key_bytes
            {
                *out_idx = i as c_int;
                return SiftStatus::Ok;
            }
        }
        crate::try_status!(grow_cols(u, err));
        let idx = u.ncols;
        u.ncols += 1;
        let ileaf = !length && map_id == 0 && (*sch.cols.add(leaf as usize)).store == UN_COLS_INT;
        {
            let mut uc: CUnCol = core::mem::zeroed();
            uc.leaf = leaf;
            uc.cls = crate::host::agg_class_of_oid(c.typid);
            uc.json = true;
            uc.typid = c.typid;
            uc.read = true;
            uc.jsonb_cast = c.jsonb_cast;
            uc.heap_att = u_pg_heap_attno(u.host, u.table, c.attno);
            uc.key = key;
            uc.keylen = klen;
            uc.member = true;
            uc.map = map_id;
            uc.path = path;
            uc.length = length;
            uc.ileaf = ileaf;
            uc.numeric_match = nm;
            *u.cols.add(idx as usize) = uc;
        }
        *out_idx = idx;
        SiftStatus::Ok
    }
}

#[inline]
fn put_match(u: &mut CUnRun, i: usize, r: u32, m: bool) {
    // SAFETY: `u.jdata[i]` and `u.jvalid[i]` are allocated for `VEC_LEN`.
    unsafe {
        *(*u.jdata.add(i)).cast::<i64>().add(r as usize) = i64::from(m);
        *(*u.jvalid.add(i)).add((r >> 6) as usize) |= 1u64 << (r & 63);
    }
}

unsafe fn put_member_val(
    u: &mut CUnRun,
    i: usize,
    r: u32,
    number: bool,
    f: f64,
    pay: *const c_char,
    len: u32,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let c = *u.cols.add(i);
        if !number && !c.numeric_match.is_null() {
            let mut num = 0i64;
            let mut ni = CUNodeInfo::default();
            u_pg_node_unpack(c.numeric_match, false, &mut ni);
            let wanted = ni.val as i64;
            let hit = sift_shred_held_int(pay, len, &mut num) && num == wanted;
            put_match(u, i, r, hit);
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let mut res = UN_JX_VALUE;
        let mut ival = 0i64;
        let mut fval = f;
        let mut tptr = ptr::null();
        let mut tlen = 0u32;
        if number && c.cls != UN_CLS_F64 {
            crate::try_status!(u_pg_json_exc(
                c.typid,
                false,
                ptr::null(),
                0,
                u.bcx,
                2,
                c.cls as c_int,
                f,
                &mut res,
                &mut ival,
                &mut fval,
                &mut tptr,
                &mut tlen,
                err,
            ));
            if res != UN_JX_VALUE {
                *ok_out = false;
                return SiftStatus::Ok;
            }
        } else if !number {
            crate::try_status!(u_pg_json_exc(
                c.typid,
                c.jsonb_cast,
                pay,
                len,
                u.bcx,
                0,
                c.cls as c_int,
                0.0,
                &mut res,
                &mut ival,
                &mut fval,
                &mut tptr,
                &mut tlen,
                err,
            ));
            if res == UN_JX_RAISES {
                *ok_out = false;
                return SiftStatus::Ok;
            }
            if res != UN_JX_VALUE {
                *ok_out = true;
                return SiftStatus::Ok;
            }
        }
        {
            if c.cls == UN_CLS_F64 {
                *(*u.jdata.add(i)).cast::<f64>().add(r as usize) = if number { f } else { fval };
            } else {
                *(*u.jdata.add(i)).cast::<i64>().add(r as usize) = ival;
            }
            *(*u.jvalid.add(i)).add((r >> 6) as usize) |= 1u64 << (r & 63);
        }
        *ok_out = true;
        SiftStatus::Ok
    }
}

unsafe fn doc_member(
    u: &mut CUnRun,
    i: usize,
    r: u32,
    tid: u64,
    from_slot: bool,
    raise: bool,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut pay = ptr::null();
        let mut plen = 0u32;
        let mut found = false;
        crate::try_status!(u_pg_doc_payload(
            u, i as c_int, tid, from_slot, &mut pay, &mut plen, &mut found, err,
        ));
        let mut ok = true;
        let c = *u.cols.add(i);
        if found {
            if c.length {
                let mut n = 0i64;
                crate::try_status!(u_pg_json_arr_len(
                    pay, plen, u.bcx, false, &mut n, &mut ok, err
                ));
                if ok {
                    *(*u.jdata.add(i)).cast::<i64>().add(r as usize) = n;
                    *(*u.jvalid.add(i)).add((r >> 6) as usize) |= 1u64 << (r & 63);
                }
            } else {
                crate::try_status!(put_member_val(u, i, r, false, 0.0, pay, plen, &mut ok, err));
            }
        }
        if !ok && raise {
            if c.length {
                let mut n = 0i64;
                let mut ig = false;
                return u_pg_json_arr_len(pay, plen, u.bcx, true, &mut n, &mut ig, err);
            }
            let mut res = 0;
            let mut iv = 0;
            let mut fv = 0.0;
            let mut tp = ptr::null();
            let mut tl = 0;
            return u_pg_json_exc(
                c.typid,
                c.jsonb_cast,
                pay,
                plen,
                u.bcx,
                1,
                0,
                0.0,
                &mut res,
                &mut iv,
                &mut fv,
                &mut tp,
                &mut tl,
                err,
            );
        }
        *ok_out = ok;
        SiftStatus::Ok
    }
}

unsafe fn heap_member(
    u: &mut CUnRun,
    i: usize,
    tid: u64,
    r: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ok = true;
    // SAFETY: reads member from heap doc cache.
    crate::try_status!(unsafe { doc_member(u, i, r, tid, false, false, &mut ok, err) });
    if !ok {
        u.raised[(r >> 6) as usize] |= 1u64 << (r & 63);
    }
    SiftStatus::Ok
}

unsafe fn number_member(
    u: &mut CUnRun,
    i: usize,
    tid: u64,
    r: u32,
    f: f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `i < u.ncols`.
    let c = unsafe { *u.cols.add(i) };
    if !c.numeric_match.is_null() {
        let mut ni = CUNodeInfo::default();
        // SAFETY: unpacks `Const` integer value.
        unsafe { u_pg_node_unpack(c.numeric_match, false, &mut ni) };
        let wanted = ni.val as i64;
        if f == (wanted as f64) && !f8_exact_int(f) {
            return unsafe { heap_member(u, i, tid, r, err) };
        }
        put_match(u, i, r, f == (wanted as f64));
        return SiftStatus::Ok;
    }
    if c.cls != UN_CLS_F64 {
        let mut need_heap = !c.jsonb_cast;
        if !need_heap {
            let mut res = UN_JX_RAISES;
            let mut iv = 0;
            let mut fv = 0.0;
            let mut tp = ptr::null();
            let mut tl = 0;
            // SAFETY: checks if float-to-int conversion is inexact.
            crate::try_status!(unsafe {
                u_pg_json_exc(
                    c.typid,
                    false,
                    ptr::null(),
                    0,
                    u.bcx,
                    3,
                    0,
                    f,
                    &mut res,
                    &mut iv,
                    &mut fv,
                    &mut tp,
                    &mut tl,
                    err,
                )
            });
            need_heap = res == UN_JX_INEXACT;
        }
        if need_heap {
            return unsafe { heap_member(u, i, tid, r, err) };
        }
    }
    let mut ok = false;
    // SAFETY: stores numeric member value.
    crate::try_status!(unsafe { put_member_val(u, i, r, true, f, ptr::null(), 0, &mut ok, err) });
    if !ok {
        u.raised[(r >> 6) as usize] |= 1u64 << (r & 63);
    }
    SiftStatus::Ok
}

/// # Safety
/// `u`, `b`, `bs`, and `err` must be valid.
pub(crate) unsafe fn member_column(
    u: &mut CUnRun,
    i: usize,
    b: &CSiftF2ExtBatch,
    bs: &CSiftBatchSel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let leaf = &*b.col.add(i);
        ptr::write_bytes(*u.jvalid.add(i), 0, VEC_WORDS);
        let words = (b.n as usize).div_ceil(64);
        let es0 = &*b.elem.cast::<CSiftF2ElemStream>();
        for w in 0..words {
            let mut bits = bs.mask[w] & !*es0.poison.add(w);
            while bits != 0 {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                let r = (w as u32) * 64 + bit;
                let (c_copy, tid) = (*u.cols.add(i), *b.tid.add(r as usize));
                if c_copy.map > 0 {
                    let sidx = (u.nst + c_copy.map - 1) as usize;
                    let es = &*b.elem.cast::<CSiftF2ElemStream>().add(sidx);
                    let mut at = UN_GATHER_NONE;
                    let mut found_ok = true;
                    let poisoned = (*es.poison.add((r >> 6) as usize) >> (r & 63)) & 1 != 0;
                    if poisoned {
                        found_ok = false;
                    } else if es.child_type[0] == SVEC_DICT32 && !es.child_dict[0].is_null() {
                        let c_mut = &mut *u.cols.add(i);
                        let d0 = es.child_dict[0];
                        let d0_gen = (*d0).gcx_gen;
                        let target = sift_f2_agg_dict_resolve_cached(
                            &mut c_mut.key_dict,
                            &mut c_mut.key_dict_gen,
                            &mut c_mut.key_code,
                            d0,
                            d0_gen,
                            c_mut.key,
                            c_mut.keylen as u32,
                        );
                        let (lo, hi) = (
                            *es.layout.offsets.add(r as usize),
                            *es.layout.offsets.add(r as usize + 1),
                        );
                        found_ok = sift_rs_unnest_find_map_dict(
                            es.child_data[0].cast::<u32>(),
                            es.child_valid[0],
                            lo,
                            hi,
                            target,
                            &mut at,
                        );
                    } else {
                        let keys = es.child_data[0].cast::<CSiftStrView>();
                        let want =
                            slice::from_raw_parts(c_copy.key.cast::<u8>(), c_copy.keylen as usize);
                        let (lo, hi) = (
                            *es.layout.offsets.add(r as usize),
                            *es.layout.offsets.add(r as usize + 1),
                        );
                        for e in lo..hi {
                            let vbit = (*es.child_valid[0].add((e >> 6) as usize) >> (e & 63)) & 1;
                            if vbit == 0 {
                                found_ok = false;
                                break;
                            }
                            let sv = &*keys.add(e as usize);
                            if sv.as_bytes() == want {
                                at = e;
                            }
                        }
                    }
                    if !found_ok {
                        crate::try_status!(heap_member(u, i, tid, r, err));
                    } else if at != UN_GATHER_NONE {
                        let v1 = (*es.child_valid[1].add((at >> 6) as usize) >> (at & 63)) & 1;
                        if v1 != 0 {
                            let f = *es.child_data[1].cast::<f64>().add(at as usize);
                            crate::try_status!(number_member(u, i, tid, r, f, err));
                        } else if !c_copy.numeric_match.is_null() {
                            put_match(u, i, r, false);
                        }
                    }
                } else {
                    let is_valid =
                        leaf.all_valid || (*leaf.valid.add((r >> 6) as usize) >> (r & 63)) & 1 != 0;
                    if (c_copy.length || c_copy.ileaf) && is_valid {
                        *(*u.jdata.add(i)).cast::<i64>().add(r as usize) =
                            *leaf.data.cast::<i64>().add(r as usize);
                        *(*u.jvalid.add(i)).add((r >> 6) as usize) |= 1u64 << (r & 63);
                    } else if is_valid {
                        let f = *leaf.data.cast::<f64>().add(r as usize);
                        crate::try_status!(number_member(u, i, tid, r, f, err));
                    } else {
                        crate::try_status!(heap_member(u, i, tid, r, err));
                    }
                }
            }
        }
        {
            let cls = (*u.cols.add(i)).cls;
            let fv = &mut *u.fv.add(i);
            *fv = core::mem::zeroed();
            fv.data = *u.jdata.add(i);
            fv.valid = *u.jvalid.add(i);
            fv.len = b.n;
            fv.all_valid = false;
            fv.dense = true;
            fv.r#type = if cls == UN_CLS_F64 {
                SVEC_F64
            } else {
                SVEC_I64
            };
        }
        SiftStatus::Ok
    }
}

/// # Safety
/// `u` and `err` must be valid.
pub(crate) unsafe fn member_heap_col(
    u: &mut CUnRun,
    i: usize,
    r: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `i < u.ncols`.
    if !unsafe { (*u.cols.add(i)).member } {
        return SiftStatus::Ok;
    }
    let mut ok = true;
    // SAFETY: reads member from `u.vet.slot` and raises on error.
    unsafe { doc_member(u, i, r, 0, true, true, &mut ok, err) }
}
