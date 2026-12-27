//! Distinct dict/row/prefix/gflat Rust host implementations.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::abi::spec::SIFT_AGG_MAX_KEYS;
use crate::abi::vec::CSiftAggSlot64;
use crate::c_host::sift_host_free;
use crate::common::vec_int_at;
use crate::distinct::key::append;
use crate::distinct::key::{sift_dkey_free, sift_dkey_init, sift_dkey_reset};
use crate::group::abi::{CAggDictSlot, CAggFusedGroup, CAggSet, CSiftAggGroup, CSiftBytes};
use crate::group::dist::{AggDistKeyFn, CSiftDictSrc, sift_rs_group_dist_dist_of};
use crate::group::dist_tiered::DIST_TIER_MOVED;
use crate::group::fast::{CSiftInlineKey16, sift_pack_key};
use crate::group::rec::CSiftAggStrIn;
use crate::group::summary::group_dist_note_peak;

use crate::shared::exec_abi_vec::CSiftVec;
use crate::spill::group::group_keys_put;
use sift_host::SiftError;

use crate::leaf::dist::{
    call_dist_put, dkey_append_row, sift_r3_dist_add_dkey, sift_r3_dist_add_raw,
};
use crate::leaf::sift_r3_sp_hbytes_put;

unsafe fn put_group_key(
    k: *mut CSiftBytes,
    nulls: u64,
    p: *const u8,
    len: u32,
) -> Result<(), SiftError> {
    let plen = size_of::<u64>() as u32 + len;
    // SAFETY: k owns its buffer and p covers the packed group key.
    unsafe {
        let key = &mut *k.cast();
        append(key, &plen.to_ne_bytes())?;
        append(key, &nulls.to_ne_bytes())?;
        append(key, crate::common::opt_slice(p, len as usize))
    }
}

pub unsafe fn sift_r3_dist_dict_create(
    cx: *mut HostMemCtx,
    budget: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || crate::vexpr::host::sift_dictseen_create(cx.cast::<c_void>(), budget).cast(),
            |value| *out = value,
        )
    }
}

struct DictEmitCtx {
    ds: *mut CAggDictSlot,
    fn_cb: Option<AggDistKeyFn>,
    arg: *mut c_void,
    st: Result<(), sift_host::SiftError>,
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
        let st = crate::distinct::key::bytes(&mut *(&raw mut (*g).dkey).cast(), bytes, len);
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
            c.st = crate::leaf::dist::try_call_dist_put(
                g,
                (*c.ds).set,
                (*c.ds).slot,
                (*g).dkey.buf,
                (*g).dkey.len,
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
            c.st = super::direct::try_pg(|| {
                f(
                    c.arg,
                    u64::from(set_idx) as u32,
                    u64::from((*c.ds).slot) as u32,
                    (*g).dkey.buf.cast::<c_void>(),
                    u64::from((*g).dkey.len) as u32,
                );
            });
        }
    }
}

unsafe fn try_with_dict<T: Copy>(
    ds: *mut CAggDictSlot,
    fn_cb: Option<AggDistKeyFn>,
    arg: *mut c_void,
    run: impl FnOnce(*mut crate::vexpr::host::CSiftDictSeen, *const c_void, *mut c_void) -> T,
    write: impl FnOnce(T),
) -> Result<(), sift_host::SiftError> {
    let mut ctx = DictEmitCtx {
        ds,
        fn_cb,
        arg,
        st: Ok(()),
    };
    let emit = if fn_cb.is_some() {
        drain_emit_cb
    } else {
        dict_emit_cb
    };
    let value = unsafe {
        super::direct::try_pg(|| {
            run(
                (*ds).seen.cast(),
                emit as *const () as *const c_void,
                (&raw mut ctx).cast(),
            )
        })?
    };
    ctx.st?;
    write(value);
    Ok(())
}

pub unsafe fn sift_r3_dist_dict_batch(
    ds: *mut CAggDictSlot,
    src: *const CSiftDictSrc,
    codes: *const c_void,
    take: *const u64,
    valid: *const u64,
    n_raw: u16,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            dist_dict_batch(ds, src, codes, take, valid, n_raw, ok_out),
            err,
        )
    }
}

pub(crate) unsafe fn dist_dict_batch(
    ds: *mut CAggDictSlot,
    src: *const CSiftDictSrc,
    codes: *const c_void,
    take: *const u64,
    valid: *const u64,
    n_raw: u16,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        try_with_dict(
            ds,
            None,
            ptr::null_mut(),
            |d, emit, arg| {
                crate::vexpr::host::sift_dictseen_batch(
                    d,
                    src.cast(),
                    codes.cast(),
                    take,
                    valid,
                    n_raw,
                    emit,
                    arg,
                )
            },
            |ok| *ok_out = ok,
        )
    }
}

pub unsafe fn sift_r3_dist_dict_part(
    ds: *mut CAggDictSlot,
    src: *const CSiftDictSrc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(dist_dict_part(ds, src), err) }
}

pub(crate) unsafe fn dist_dict_part(
    ds: *mut CAggDictSlot,
    src: *const CSiftDictSrc,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        try_with_dict(
            ds,
            None,
            ptr::null_mut(),
            |d, emit, arg| crate::vexpr::host::sift_dictseen_part(d, src.cast(), emit, arg),
            |_| {},
        )
    }
}

pub unsafe fn sift_r3_dist_dict_exact(
    ds: *mut CAggDictSlot,
    ok_out: *mut bool,
    n_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(dist_dict_exact(ds, ok_out, n_out), err) }
}

pub(crate) unsafe fn dist_dict_exact(
    ds: *mut CAggDictSlot,
    ok_out: *mut bool,
    n_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        try_with_dict(
            ds,
            None,
            ptr::null_mut(),
            |d, emit, arg| {
                let mut n = 0;
                let ok = crate::vexpr::host::sift_dictseen_exact(d, emit, arg, &mut n);
                (ok, n)
            },
            |(ok, n)| {
                *ok_out = ok;
                *n_out = n;
            },
        )
    }
}

pub(crate) unsafe fn dist_dict_drain_one(
    ds: *mut CAggDictSlot,
    fn_cb: AggDistKeyFn,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        try_with_dict(
            ds,
            Some(fn_cb),
            arg,
            |d, emit, ctx| crate::vexpr::host::sift_dictseen_drain(d, emit, ctx),
            |_| {},
        )
    }
}

pub unsafe fn sift_r3_dist_plain_row(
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
        crate::try_status!(if row_key {
            dkey_append_row(g, (*(*g).spec).agg.add(j as usize), j, argvec, r, err)
        } else {
            crate::distinct::key::integer(
                &mut *(&raw mut (*g).dkey).cast(),
                vec_int_at(&**argvec.add(j as usize), usize::from(r)),
            )
            .map_or_else(|e| crate::guard::write_error(err, &e), |_| SiftStatus::Ok)
        });
        call_dist_put(g, set, slot, (*g).dkey.buf, (*g).dkey.len, err)
    }
}

pub unsafe fn sift_r3_dist_dict_rows(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::leaf::grp_compact::group_dist_dict_rows_rs(g, set, j, argvec, n, err) }
}

pub(crate) unsafe fn group_dist_put_slot_prefix(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    k: *mut CSiftBytes,
    slot: *const CSiftAggSlot64,
) -> Result<(), SiftError> {
    // SAFETY: mirrors `group_dist_put_slot_prefix` directly in Rust.
    unsafe {
        if !(*g).gkeys.is_null() {
            let mut keys = [0i64; SIFT_AGG_MAX_KEYS];
            let mut str_in = [CSiftAggStrIn {
                p: ptr::null(),
                len: 0,
            }; SIFT_AGG_MAX_KEYS];
            let mut nulls = 0u64;
            crate::spill::group::group_slot_keys(
                g.cast(),
                set.cast(),
                (&raw const (*set).ht).cast(),
                slot.cast(),
                keys.as_mut_ptr(),
                str_in.as_mut_ptr().cast(),
                &mut nulls,
            );
            (*g).kbuf.len = 0;
            let hash = group_keys_put(
                g,
                set,
                keys.as_ptr(),
                str_in.as_ptr(),
                nulls,
                &raw mut (*g).kbuf,
            )?;
            let plen = (2 * size_of::<u64>() + (*g).kbuf.len) as u32;
            sift_dkey_reset(k.cast());
            let mut hdr = [0u8; 20];
            hdr[..4].copy_from_slice(&plen.to_ne_bytes());
            hdr[4..12].copy_from_slice(&nulls.to_ne_bytes());
            hdr[12..20].copy_from_slice(&hash.to_ne_bytes());
            let key = &mut *k.cast();
            append(key, &hdr)?;
            append(key, crate::common::opt_slice((*g).kbuf.buf, (*g).kbuf.len))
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
            sift_dkey_reset(k.cast());
            put_group_key(k, nulls, p, len)
        }
    }
}

pub(crate) unsafe fn group_dist_add_pair(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    k: *mut CSiftBytes,
    s: *const CSiftAggSlot64,
    value: i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        group_dist_put_slot_prefix(g, set, k, s)?;
        crate::distinct::key::integer(&mut *k.cast(), value)?;
        crate::leaf::dist::try_call_dist_put(g, set, slot, (*k).buf, (*k).len)
    }
}

pub unsafe fn sift_r3_dist_row_to_dist_pg(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    argvec: *const *mut CSiftVec,
    r: u16,
    s: *const CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::try_status!(crate::common::status(
            group_dist_put_slot_prefix(g, set, &raw mut (*g).dkey, s),
            err
        ));
        crate::try_status!(dkey_append_row(
            g,
            (*(*g).spec).agg.add(j as usize),
            j,
            argvec,
            r,
            err
        ));
        let dslot = *(*g).dslot.add(j as usize) as u32;
        call_dist_put(g, set, dslot, (*g).dkey.buf, (*g).dkey.len, err)
    }
}

pub unsafe fn sift_r3_dist_gflat_create(
    cx: *mut HostMemCtx,
    budget: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || crate::pipe::pg_exec::sift_du64g_create(cx.cast::<c_void>(), budget).cast(),
            |value| *out = value,
        )
    }
}

pub unsafe fn sift_r3_dist_gflat_add_batch(
    d: *mut c_void,
    gid: *const u32,
    val: *const u64,
    m: u32,
    done_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                u64::from(crate::pipe::pg_exec::sift_du64g_add_batch(
                    d.cast(),
                    gid.cast_mut().cast(),
                    val.cast_mut().cast(),
                    m,
                ))
            },
            |value| *done_out = value as u32,
        )
    }
}

#[derive(Debug)]
pub struct DrainCtx {
    pub g: *mut CSiftAggGroup,
    pub set: *mut CAggSet,
    pub slot: u32,
    pub k: *mut CSiftBytes,
    pub s: *const CSiftAggSlot64,
    pub by_gid: *mut *const CSiftAggSlot64,
    pub fg: *const CAggFusedGroup,
    pub fs: *mut c_void,
    pub off: u32,
    pub st: Result<(), sift_host::SiftError>,
}

pub unsafe extern "C" fn move_pair_cb(arg: *mut c_void, gid: u32, v: u64) {
    unsafe {
        let c = &mut *arg.cast::<DrainCtx>();
        if c.st.is_ok() {
            c.st = group_dist_add_pair(
                c.g,
                c.set,
                c.slot,
                c.k,
                *c.by_gid.add(gid as usize),
                v as i64,
            );
        }
    }
}

pub(crate) unsafe fn try_drain_gflat_slot(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    k: *mut CSiftBytes,
    sub_op: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut by_gid = ptr::null_mut();
        let st = crate::group::dist_ops::group_dist_slots_by_gid(&(*set).ht, &mut by_gid);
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
            st: Ok(()),
        };
        let st = super::direct::try_pg(|| {
            use crate::pipe::pg_exec::*;
            let d = (*gf_p).cast();
            if sub_op == 5 {
                sift_du64g_set_budget(d, sift_du64g_bytes(d));
            }
            sift_du64g_pairs(
                d,
                move_pair_cb as *const () as *const c_void,
                (&raw mut ctx).cast(),
            );
        });
        sift_host_free(by_gid.cast());
        if !st.is_ok() || !ctx.st.is_ok() {
            return if !st.is_ok() { st } else { ctx.st };
        }
        group_dist_note_peak(g.cast());
        let st = super::direct::try_pg(|| {
            crate::pipe::pg_exec::sift_du64g_free(*gf_p.cast());
        });
        *gf_p = ptr::null_mut();
        st
    }
}

pub unsafe fn sift_r3_dist_gflat_move(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(dist_gflat_move(g, set, slot), err) }
}

pub(crate) unsafe fn dist_gflat_move(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut k = CSiftBytes {
            cx: ptr::null_mut(),
            buf: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        sift_dkey_init((&raw mut k).cast(), (*g).cx);
        let st = try_drain_gflat_slot(g, set, slot, &raw mut k, 2);
        sift_dkey_free((&raw mut k).cast());
        if st.is_ok() {
            *(*set).dstate.tier.add(slot as usize) = DIST_TIER_MOVED;
        }
        st
    }
}

pub unsafe fn sift_r3_dist_fold_value_pg(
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

                crate::try_status!(sift_r3_sp_hbytes_put(
                    (&raw mut (*g).kbuf).cast(),
                    (&raw const packed).cast(),
                    size_of::<CSiftInlineKey16>(),
                    err
                ));
            } else if (*set).wide {
                let strs = str_in.cast::<CSiftAggStrIn>();
                for i in 0..(*set).nk as usize {
                    if ((nulls >> i) & 1) == 0 {
                        let si = &*strs.add(i);
                        crate::try_status!(if !si.p.is_null() {
                            crate::common::status(
                                crate::leaf::append_text_key(
                                    &raw mut (*g).kbuf,
                                    si.p.cast(),
                                    si.len,
                                ),
                                err,
                            )
                        } else {
                            sift_r3_sp_hbytes_put(
                                (&raw mut (*g).kbuf).cast(),
                                key.add(i).cast(),
                                size_of::<i64>(),
                                err,
                            )
                        });
                    }
                }
            } else {
                let x = if (nulls & 1) != 0 { 0i64 } else { *key };

                crate::try_status!(sift_r3_sp_hbytes_put(
                    (&raw mut (*g).kbuf).cast(),
                    (&raw const x).cast(),
                    size_of::<i64>(),
                    err
                ));
            }
            crate::try_status!(crate::common::status(
                put_group_key(k, nulls, (*g).kbuf.buf, (*g).kbuf.len as u32),
                err
            ));
        }
        crate::try_status!(if is_text {
            crate::distinct::key::bytes(&mut *k.cast(), text.cast(), len)
                .map_or_else(|e| crate::guard::write_error(err, &e), |_| SiftStatus::Ok)
        } else {
            crate::distinct::key::integer(&mut *k.cast(), value as i64)
                .map_or_else(|e| crate::guard::write_error(err, &e), |_| SiftStatus::Ok)
        });
        let mut d = ptr::null_mut();
        crate::try_status!(sift_rs_group_dist_dist_of(g, set, &mut d, err));
        sift_r3_dist_add_dkey(d, slot, k, err)
    }
}

pub unsafe fn sift_r3_dist_finish_add_fn() -> AggDistKeyFn {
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
