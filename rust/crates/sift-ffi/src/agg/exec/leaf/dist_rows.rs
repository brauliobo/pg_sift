//! Distinct dict/row/prefix/gflat Rust host implementations.

use crate::agg::exec::leaf::leaf_drain;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::spec::SIFT_AGG_MAX_KEYS;
use crate::agg::exec::abi::vec::CSiftAggSlot64;
use crate::agg::exec::abi::vec::CSiftVec;
use crate::agg::exec::common::vec_int_at;
use crate::agg::exec::distinct::key::{
    sift_dkey_free, sift_dkey_init, sift_dkey_reset, sift_rs_dkey_bytes, sift_rs_dkey_i64,
};
use crate::agg::exec::group::abi::{
    CAggDictSlot, CAggFusedGroup, CAggSet, CSiftAggGroup, CSiftBytes,
};
use crate::agg::exec::group::dist::{AggDistKeyFn, CSiftDictSrc, sift_rs_group_dist_dist_of};
use crate::agg::exec::group::dist_ops::sift_rs_group_dist_slots_by_gid;
use crate::agg::exec::group::dist_tiered::DIST_TIER_MOVED;
use crate::agg::exec::group::fast::{CSiftInlineKey16, sift_pack_key};
use crate::agg::exec::group::rec::CSiftAggStrIn;
use crate::agg::exec::group::summary::group_dist_note_peak;
use crate::agg::exec::spill::group::sift_rs_group_keys_put;
use crate::c_host::sift_host_free;
use crate::r3_apv_ffi::group_ffi::sift_rs_group_append_key_str;

use crate::agg::exec::leaf::dist::{
    bytes_put_raw, call_dist_put, dkey_append_row, sift_r3_dist_add_dkey, sift_r3_dist_add_raw,
};
use crate::agg::exec::leaf::{
    LOP_DICTSEEN_OP, LOP_DU64G_OP, LOP_GROUP_CALL_CB, LOP_HBYTES_OP, SiftAggLeafArgs, leaf_op,
};

pub(crate) unsafe fn sift_r3_dist_dict_create(
    cx: *mut HostMemCtx,
    budget: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_ptr(
            LOP_DICTSEEN_OP,
            &[cx.cast()],
            &[0, budget],
            &[],
            1,
            out,
            err,
        )
    }
}

struct DictEmitCtx {
    ds: *mut CAggDictSlot,
    fn_cb: Option<AggDistKeyFn>,
    arg: *mut c_void,
    st: SiftStatus,
    err: *mut SiftErrBuf,
}

unsafe fn dict_emit_prep(
    c: &mut DictEmitCtx,
    bytes: *const c_void,
    len: u32,
) -> Option<*mut CSiftAggGroup> {
    if !c.st.is_ok() {
        return None;
    }
    unsafe {
        let g = (*c.ds).g;
        sift_dkey_reset((&raw mut (*g).dkey).cast());
        let st = sift_rs_dkey_bytes((&raw mut (*g).dkey).cast(), bytes, len, c.err);
        if !st.is_ok() {
            c.st = st;
            return None;
        }
        Some(g)
    }
}

unsafe extern "C" fn dict_emit_cb(arg: *mut c_void, bytes: *const c_void, len: u32) {
    unsafe {
        let c = &mut *arg.cast::<DictEmitCtx>();
        if let Some(g) = dict_emit_prep(c, bytes, len) {
            (*c.ds).mixed = true;
            c.st = call_dist_put(
                g,
                (*c.ds).set,
                (*c.ds).slot,
                (*g).dkey.buf,
                (*g).dkey.len,
                c.err,
            );
        }
    }
}

unsafe extern "C" fn drain_emit_cb(arg: *mut c_void, bytes: *const c_void, len: u32) {
    unsafe {
        let c = &mut *arg.cast::<DictEmitCtx>();
        if let Some(g) = dict_emit_prep(c, bytes, len)
            && let Some(f) = c.fn_cb
        {
            let set_idx = (*c.ds).set.offset_from((*g).set) as u32;
            c.st = crate::agg::exec::leaf::leaf_void(
                LOP_GROUP_CALL_CB,
                &[f as *const () as *mut c_void, c.arg, (*g).dkey.buf.cast()],
                &[
                    0,
                    u64::from(set_idx),
                    u64::from((*c.ds).slot),
                    u64::from((*g).dkey.len),
                ],
                &[],
                c.err,
            );
        }
    }
}

unsafe fn run_dict_op(
    sub_op: u64,
    ds: *mut CAggDictSlot,
    fn_cb: Option<AggDistKeyFn>,
    arg: *mut c_void,
    ptrs: &[*mut c_void],
    extra_u: &[u64],
    cb: unsafe extern "C" fn(*mut c_void, *const c_void, u32),
    err: *mut SiftErrBuf,
) -> Result<SiftAggLeafArgs, SiftStatus> {
    let mut ctx = DictEmitCtx {
        ds,
        fn_cb,
        arg,
        st: SiftStatus::Ok,
        err,
    };
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = sub_op;
    a.p[0] = unsafe { (*ds).seen };
    let n = ptrs.len();
    for (idx, &p) in ptrs.iter().enumerate() {
        a.p[1 + idx] = p;
    }
    a.p[1 + n] = cb as *const () as *mut c_void;
    a.p[2 + n] = (&raw mut ctx).cast();
    for (idx, &u) in extra_u.iter().enumerate() {
        a.u[1 + idx] = u;
    }
    let st = unsafe { leaf_op(LOP_DICTSEEN_OP, &mut a, err) };
    if !st.is_ok() {
        return Err(st);
    }
    if !ctx.st.is_ok() {
        return Err(ctx.st);
    }
    Ok(a)
}

pub(crate) unsafe fn sift_r3_dist_dict_batch(
    ds: *mut CAggDictSlot,
    src: *const CSiftDictSrc,
    codes: *const c_void,
    take: *const u64,
    valid: *const u64,
    n_raw: u16,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        run_dict_op(
            1,
            ds,
            None,
            ptr::null_mut(),
            &[
                src.cast_mut().cast(),
                codes.cast_mut(),
                take.cast_mut().cast(),
                valid.cast_mut().cast(),
            ],
            &[u64::from(n_raw)],
            dict_emit_cb,
            err,
        )
    } {
        Ok(a) => {
            unsafe { *ok_out = a.u[2] != 0 };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_dist_dict_part(
    ds: *mut CAggDictSlot,
    src: *const CSiftDictSrc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_dict_op(
            2,
            ds,
            None,
            ptr::null_mut(),
            &[src.cast_mut().cast()],
            &[],
            dict_emit_cb,
            err,
        )
        .err()
        .unwrap_or(SiftStatus::Ok)
    }
}

pub(crate) unsafe fn sift_r3_dist_dict_exact(
    ds: *mut CAggDictSlot,
    ok_out: *mut bool,
    n_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { run_dict_op(3, ds, None, ptr::null_mut(), &[], &[], dict_emit_cb, err) } {
        Ok(a) => {
            unsafe {
                *ok_out = a.u[1] != 0;
                *n_out = a.u[2];
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_dist_dict_drain_one(
    ds: *mut CAggDictSlot,
    fn_cb: AggDistKeyFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_dict_op(4, ds, Some(fn_cb), arg, &[], &[], drain_emit_cb, err)
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
}

pub(crate) unsafe fn sift_r3_dist_plain_row(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    slot: u32,
    row_key: bool,
    argvec: *const *mut CSiftVec,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_dkey_reset((&raw mut (*g).dkey).cast());
        let st = if row_key {
            dkey_append_row(g, (*(*g).spec).agg.add(j as usize), j, argvec, r, err)
        } else {
            sift_rs_dkey_i64(
                (&raw mut (*g).dkey).cast(),
                vec_int_at(&**argvec.add(j as usize), usize::from(r)),
                err,
            )
        };
        if !st.is_ok() {
            return st;
        }
        call_dist_put(g, set, slot, (*g).dkey.buf, (*g).dkey.len, err)
    }
}

pub(crate) unsafe fn sift_r3_dist_dict_rows(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::grp_compact::group_dist_dict_rows_rs(g, set, j, argvec, n, err)
    }
}

pub(crate) unsafe fn sift_r3_dist_put_slot_prefix_pg(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    k: *mut CSiftBytes,
    slot: *const CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: mirrors `group_dist_put_slot_prefix` directly in Rust.
    unsafe {
        if !(*g).gkeys.is_null() {
            let mut keys = [0i64; SIFT_AGG_MAX_KEYS];
            let mut str_in = [CSiftAggStrIn {
                p: ptr::null(),
                len: 0,
            }; SIFT_AGG_MAX_KEYS];
            let mut nulls = 0u64;
            let st = crate::agg::exec::spill::group::group_slot_keys(
                g.cast(),
                set.cast(),
                (&raw const (*set).ht).cast(),
                slot.cast(),
                keys.as_mut_ptr(),
                str_in.as_mut_ptr().cast(),
                &mut nulls,
            );
            let _ = st;
            (*g).kbuf.len = 0;
            let mut hash = 0u64;
            let st = sift_rs_group_keys_put(
                g.cast(),
                set.cast(),
                keys.as_ptr(),
                str_in.as_ptr().cast(),
                nulls,
                (&raw mut (*g).kbuf).cast(),
                &mut hash,
                err,
            );
            if !st.is_ok() {
                return st;
            }
            let plen = (2 * size_of::<u64>() + (*g).kbuf.len) as u32;
            sift_dkey_reset(k.cast());
            let mut hdr = [0u8; 20];
            hdr[..4].copy_from_slice(&plen.to_ne_bytes());
            hdr[4..12].copy_from_slice(&nulls.to_ne_bytes());
            hdr[12..20].copy_from_slice(&hash.to_ne_bytes());
            let st = bytes_put_raw(k, hdr.as_ptr(), 20, err);
            if !st.is_ok() {
                return st;
            }
            bytes_put_raw(k, (*g).kbuf.buf, (*g).kbuf.len as u32, err)
        } else {
            let sref = &*set;
            let sl = &*slot;
            let (p, len, nulls) = if sref.wide {
                let wr = sl.key[0] as usize as *const u8;
                let wlen = *wr.cast::<u32>();
                (wr.add(4), wlen, sl.key[1])
            } else if sref.packed {
                (
                    (&raw const sl.key).cast::<u8>(),
                    size_of::<CSiftInlineKey16>() as u32,
                    0u64,
                )
            } else {
                (
                    (&raw const sl.key[0]).cast::<u8>(),
                    size_of::<i64>() as u32,
                    sl.key[1],
                )
            };
            let plen = size_of::<u64>() as u32 + len;
            sift_dkey_reset(k.cast());
            let st = bytes_put_raw(k, (&raw const plen).cast(), size_of::<u32>() as u32, err);
            if !st.is_ok() {
                return st;
            }
            let st = bytes_put_raw(k, (&raw const nulls).cast(), size_of::<u64>() as u32, err);
            if !st.is_ok() {
                return st;
            }
            bytes_put_raw(k, p, len, err)
        }
    }
}

pub(crate) unsafe fn group_dist_add_pair_rs(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    k: *mut CSiftBytes,
    s: *const CSiftAggSlot64,
    value: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = sift_r3_dist_put_slot_prefix_pg(g, set, k, s, err);
        if !st.is_ok() {
            return st;
        }
        let st = sift_rs_dkey_i64(k.cast(), value, err);
        if !st.is_ok() {
            return st;
        }
        call_dist_put(g, set, slot, (*k).buf, (*k).len, err)
    }
}

pub(crate) unsafe fn sift_r3_dist_row_to_dist_pg(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    argvec: *const *mut CSiftVec,
    r: u16,
    s: *const CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = sift_r3_dist_put_slot_prefix_pg(g, set, &raw mut (*g).dkey, s, err);
        if !st.is_ok() {
            return st;
        }
        let st = dkey_append_row(g, (*(*g).spec).agg.add(j as usize), j, argvec, r, err);
        if !st.is_ok() {
            return st;
        }
        let dslot = *(*g).dslot.add(j as usize) as u32;
        call_dist_put(g, set, dslot, (*g).dkey.buf, (*g).dkey.len, err)
    }
}

pub(crate) unsafe fn sift_r3_dist_gflat_create(
    cx: *mut HostMemCtx,
    budget: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_ptr(
            LOP_DU64G_OP,
            &[cx.cast()],
            &[0, budget],
            &[],
            1,
            out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_dist_gflat_add_batch(
    d: *mut c_void,
    gid: *const u32,
    val: *const u64,
    m: u32,
    done_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_u32(
            LOP_DU64G_OP,
            &[d, gid.cast_mut().cast(), val.cast_mut().cast()],
            &[1, u64::from(m)],
            &[],
            2,
            done_out,
            err,
        )
    }
}

pub(crate) struct DrainCtx {
    pub(crate) g: *mut CSiftAggGroup,
    pub(crate) set: *mut CAggSet,
    pub(crate) slot: u32,
    pub(crate) k: *mut CSiftBytes,
    pub(crate) s: *const CSiftAggSlot64,
    pub(crate) by_gid: *mut *const CSiftAggSlot64,
    pub(crate) fg: *const CAggFusedGroup,
    pub(crate) fs: *mut c_void,
    pub(crate) off: u32,
    pub(crate) st: SiftStatus,
    pub(crate) err: *mut SiftErrBuf,
}

pub(crate) unsafe extern "C" fn move_pair_cb(arg: *mut c_void, gid: u32, v: u64) {
    unsafe {
        let c = &mut *arg.cast::<DrainCtx>();
        if c.st.is_ok() {
            c.st = group_dist_add_pair_rs(
                c.g,
                c.set,
                c.slot,
                c.k,
                *c.by_gid.add(gid as usize),
                v as i64,
                c.err,
            );
        }
    }
}

pub(crate) unsafe fn drain_gflat_slot(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    k: *mut CSiftBytes,
    sub_op: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut by_gid = ptr::null_mut();
        let st = sift_rs_group_dist_slots_by_gid(&(*set).ht, &mut by_gid, err);
        if !st.is_ok() {
            return st;
        }
        let gf_p = (*set).dstate.gflat.add(slot as usize);
        let mut ctx = DrainCtx {
            g,
            set,
            slot,
            k,
            s: ptr::null(),
            by_gid,
            fg: ptr::null(),
            fs: ptr::null_mut(),
            off: 0,
            st: SiftStatus::Ok,
            err,
        };
        let st = leaf_drain(
            LOP_DU64G_OP,
            *gf_p,
            move_pair_cb as *const (),
            &mut ctx,
            sub_op,
            err,
        );
        sift_host_free(by_gid.cast());
        if !st.is_ok() || !ctx.st.is_ok() {
            return if !st.is_ok() { st } else { ctx.st };
        }
        group_dist_note_peak(g.cast());
        let st = crate::agg::exec::leaf::leaf_void(LOP_DU64G_OP, &[*gf_p], &[4], &[], err);
        *gf_p = ptr::null_mut();
        st
    }
}

pub(crate) unsafe fn sift_r3_dist_gflat_move(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut k = CSiftBytes {
            cx: ptr::null_mut(),
            buf: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        sift_dkey_init((&raw mut k).cast(), (*g).cx);
        let st = drain_gflat_slot(g, set, slot, &raw mut k, 2, err);
        sift_dkey_free((&raw mut k).cast());
        if st.is_ok() {
            *(*set).dstate.tier.add(slot as usize) = DIST_TIER_MOVED;
        }
        st
    }
}

pub(crate) unsafe fn sift_r3_dist_fold_value_pg(
    g: *mut CSiftAggGroup,
    slot: u32,
    key: *const i64,
    str_in: *const c_void,
    nulls: u64,
    value: u64,
    text: *const u8,
    len: u32,
    is_text: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let set = (*g).set;
        let k = &raw mut (*g).dkey;
        sift_dkey_reset(k.cast());
        if (*set).nk > 0 {
            (*g).kbuf.len = 0;
            if (*set).packed {
                let mut packed = CSiftInlineKey16 { u64s: [0; 2] };
                sift_pack_key((&raw const (*set).pack).cast(), key, nulls, &mut packed);
                let mut a = SiftAggLeafArgs::default();
                a.u[0] = 3; // hbytes_put
                a.p[0] = (&raw mut (*g).kbuf).cast();
                a.p[1] = (&raw const packed).cast_mut().cast();
                a.u[1] = size_of::<CSiftInlineKey16>() as u64;
                let st = leaf_op(LOP_HBYTES_OP, &mut a, err);
                if !st.is_ok() {
                    return st;
                }
            } else if (*set).wide {
                let strs = str_in.cast::<CSiftAggStrIn>();
                for i in 0..(*set).nk as usize {
                    if ((nulls >> i) & 1) == 0 {
                        let si = &*strs.add(i);
                        let st = if !si.p.is_null() {
                            sift_rs_group_append_key_str(g, si.p.cast(), si.len, err)
                        } else {
                            let mut a = SiftAggLeafArgs::default();
                            a.u[0] = 3;
                            a.p[0] = (&raw mut (*g).kbuf).cast();
                            a.p[1] = key.add(i).cast_mut().cast();
                            a.u[1] = size_of::<i64>() as u64;
                            leaf_op(LOP_HBYTES_OP, &mut a, err)
                        };
                        if !st.is_ok() {
                            return st;
                        }
                    }
                }
            } else {
                let x = if (nulls & 1) != 0 { 0i64 } else { *key };
                let mut a = SiftAggLeafArgs::default();
                a.u[0] = 3;
                a.p[0] = (&raw mut (*g).kbuf).cast();
                a.p[1] = (&raw const x).cast_mut().cast();
                a.u[1] = size_of::<i64>() as u64;
                let st = leaf_op(LOP_HBYTES_OP, &mut a, err);
                if !st.is_ok() {
                    return st;
                }
            }
            let plen = size_of::<u64>() as u32 + (*g).kbuf.len as u32;
            let st = bytes_put_raw(k, (&raw const plen).cast(), size_of::<u32>() as u32, err);
            if !st.is_ok() {
                return st;
            }
            let st = bytes_put_raw(k, (&raw const nulls).cast(), size_of::<u64>() as u32, err);
            if !st.is_ok() {
                return st;
            }
            let st = bytes_put_raw(k, (*g).kbuf.buf, (*g).kbuf.len as u32, err);
            if !st.is_ok() {
                return st;
            }
        }
        let st = if is_text {
            sift_rs_dkey_bytes(k.cast(), text.cast(), len, err)
        } else {
            sift_rs_dkey_i64(k.cast(), value as i64, err)
        };
        if !st.is_ok() {
            return st;
        }
        let mut d = ptr::null_mut();
        let st = sift_rs_group_dist_dist_of(g, set, &mut d, err);
        if !st.is_ok() {
            return st;
        }
        sift_r3_dist_add_dkey(d, slot, k, err)
    }
}

pub(crate) unsafe fn sift_r3_dist_finish_add_fn() -> AggDistKeyFn {
    unsafe extern "C" fn finish_add_cb(
        arg: *mut c_void,
        set_idx: u32,
        slot: u32,
        key: *const c_void,
        len: u32,
    ) {
        // SAFETY: called from C `dictseen_drain` inside `SIFT_HOST_TRY`; errors are rare OOM.
        unsafe {
            let g = arg.cast::<CSiftAggGroup>();
            let set = (*g).set.add(set_idx as usize);
            let mut err = SiftErrBuf::default();
            let mut d = ptr::null_mut();
            if sift_rs_group_dist_dist_of(g, set, &mut d, &mut err).is_ok() {
                let _ = sift_r3_dist_add_raw(d, slot, key, len, &mut err);
            }
        }
    }
    finish_add_cb
}
