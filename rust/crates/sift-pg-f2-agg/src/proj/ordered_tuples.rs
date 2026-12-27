use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_pg_table::pg_leaf::dispatch::pg_off;

use sift_abi::col::SIFT_COLT_OTHER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::leaf::pg_leaf::CF2Batch;
use crate::leaf::pg_req::{
    SiftF2AsPgReq, cbs_main, f2_attr_info, f2_ext1, f2_mcxt_switch, f2_op_err, f2_slot_op,
    ptr_off_mut, rd_off, sift_f2as_col_preds, sift_f2as_consume, sift_f2as_key_set, sift_f2as_sink,
    sift_f2as_slot_action, sift_f2as_slot_info, sift_f2as_sort_action, sift_f2as_sort_get,
    sift_f2as_sort_put, sift_f2as_tuple_form, sift_f2as_tuple_free, wr_off,
};
use crate::source::pred::CColView;
use sift_pg_agg_plan::plan::quarantine::orch::sift_index_known_out;
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_f2_storage::storage::abi::structs::{CSiftColSchema, CSiftPartDesc, CSiftPartSpec};
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_table::col_am::preds_core::CColKeys;

use crate::common::{MemoryContextReset, pfree};
use crate::proj::ord_ops::{CSiftF2KeyRange, f2_sort_alloc_state, f2_view_datum_err};

#[allow(clippy::too_many_arguments)]
unsafe fn f2_sort_put_slot_row(
    s: *mut c_void,
    schema: *const CSiftColSchema,
    views: *const CColView,
    r_idx: c_int,
    sort: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    rowcx: *mut HostMemCtx,
    key0: u64,
    nkey: c_int,
    row: *const c_void,
    err: *mut SiftErrBuf,
) {
    let old = unsafe { f2_mcxt_switch(rowcx) };
    let _ = unsafe { f2_slot_op(slot, 0, err) };
    let (_, sinfo) = unsafe { f2_ext1(sift_f2as_slot_info, slot.cast(), err) };
    let vals = sinfo.p[2].cast::<usize>();
    let nulls = sinfo.p[3].cast::<bool>();
    unsafe {
        *vals = key0 as usize;
        *nulls = false;
    }
    let nret: c_int = unsafe { rd_off(s, 2076) };
    let itupdesc: *mut c_void = unsafe { rd_off(s, 2048) };
    for j in 0..nret.max(0) as usize {
        let rl: c_int = unsafe { rd_off(s, 2208 + j * 4) };
        let ra: c_int = unsafe { rd_off(s, 2080 + j * 4) };
        let (_, ar) = unsafe { f2_attr_info(itupdesc, ra - 1, err) };
        let mut dv = 0usize;
        let ok = unsafe {
            f2_view_datum_err(
                (*schema).cols.add(rl as usize),
                views.add(rl as usize),
                r_idx,
                &mut dv,
                ar.b[0],
                ar.i32s[4] as i16,
                err,
            )
        };
        unsafe {
            *vals.add(j + 1) = dv;
            *nulls.add(j + 1) = !ok;
        }
    }
    if !row.is_null() {
        let knull: u8 = unsafe { rd_off(row, 40) };
        for k in 0..nkey.max(0) as usize {
            let kv: i64 = unsafe { rd_off(row, 8 + k * 8) };
            unsafe {
                *nulls.add(nret as usize + 1 + k) = ((knull >> k) & 1) != 0;
                *vals.add(nret as usize + 1 + k) = kv as usize;
            }
        }
    }
    let _ = unsafe { f2_slot_op(slot, 1, err) };
    let mut pr = SiftF2AsPgReq::default().p(0, sort).p(1, slot);
    let _ = unsafe { sift_f2as_sort_put(&mut pr, err) };
    let _ = unsafe { f2_slot_op(slot, 0, err) };
    unsafe {
        let _ = f2_mcxt_switch(old);
        MemoryContextReset(rowcx);
    }
}

pub unsafe fn sift_f2as_pg_ord_sort_slot_put(
    os: *mut c_void,
    c: *mut c_void,
    to_slab: bool,
    row: *const c_void,
    b: *const CF2Batch,
    r_idx: c_int,
    err: *mut SiftErrBuf,
) {
    let s: *mut c_void = unsafe { rd_off(os, 0) };
    let nkey: c_int = unsafe { rd_off(os, 64) };
    if to_slab && unsafe { rd_off::<*mut c_void>(c, 512) }.is_null() {
        let pcx: *mut HostMemCtx = unsafe { rd_off(os, 672) };
        let old = unsafe { f2_mcxt_switch(pcx) };
        let sfwd: bool = unsafe { rd_off(c, 560) };
        if let Some((put, get, sort)) = unsafe { f2_sort_alloc_state(s, os, sfwd, 4, err) } {
            unsafe {
                wr_off(c, 520, put);
                wr_off(c, 528, get);
                wr_off(c, 512, sort);
            }
        }
        let _ = unsafe { f2_mcxt_switch(old) };
        if crate::common::err_failed(err) {
            return;
        }
    }
    let sort: *mut c_void = unsafe {
        if to_slab {
            rd_off(c, 512)
        } else {
            rd_off(s, 2352)
        }
    };
    let slot: *mut sift_abi::HostSlot = unsafe {
        if to_slab {
            rd_off(c, 520)
        } else {
            rd_off(s, 2360)
        }
    };
    let rowcx: *mut HostMemCtx = unsafe { rd_off(os, 680) };
    let schema: *const CSiftColSchema = unsafe { rd_off(os, 40) };
    let tid: u64 = unsafe { rd_off(row, 0) };
    let maybe: u8 = unsafe { rd_off(row, 41) };
    unsafe {
        f2_sort_put_slot_row(
            s,
            schema,
            (*b).views,
            r_idx,
            sort,
            slot,
            rowcx,
            (tid << 1) | u64::from(maybe),
            nkey,
            row,
            err,
        );
    }
}

pub unsafe fn sift_f2as_pg_ord_slab_seek(
    os: *mut c_void,
    c: *mut c_void,
    want: i64,
    err: *mut SiftErrBuf,
) {
    let mut cur: i64 = unsafe { rd_off(c, 552) };
    let valid: bool = unsafe { rd_off(c, 562) };
    if cur == want && valid {
        return;
    }
    let s: *const c_void = unsafe { rd_off(os, 0) };
    let slab_sort: *mut c_void = unsafe { rd_off(c, 512) };
    let slab_get: *mut c_void = unsafe { rd_off(c, 528) };
    if cur == want {
        if want == 0 {
            let mut tr = SiftF2AsPgReq::default().i(1, 1).p(0, slab_sort);
            if unsafe { sift_f2as_sort_action(&mut tr, err) } != SiftStatus::Ok {
                return;
            }
            cur = -1;
        } else {
            let mut tr = SiftF2AsPgReq::default()
                .b(0, false)
                .p(0, slab_sort)
                .p(1, slab_get);
            if unsafe { sift_f2as_sort_get(&mut tr, err) } != SiftStatus::Ok {
                return;
            }
            cur -= 1;
        }
    }
    while cur < want {
        let mut tr = SiftF2AsPgReq::default()
            .b(0, true)
            .p(0, slab_sort)
            .p(1, slab_get);
        if unsafe { sift_f2as_sort_get(&mut tr, err) } != SiftStatus::Ok {
            return;
        }
        cur += 1;
    }
    while cur > want {
        let mut tr = SiftF2AsPgReq::default()
            .b(0, false)
            .p(0, slab_sort)
            .p(1, slab_get);
        if unsafe { sift_f2as_sort_get(&mut tr, err) } != SiftStatus::Ok {
            return;
        }
        cur -= 1;
    }
    unsafe { wr_off(c, 552, cur) };
    let mut gr = SiftF2AsPgReq::default().i(1, 4).p(0, slab_get);
    if unsafe { sift_f2as_slot_action(&mut gr, err) } != SiftStatus::Ok {
        return;
    }
    let (_, sinfo) = unsafe { f2_ext1(sift_f2as_slot_info, slab_get, err) };
    let vals = sinfo.p[2].cast::<usize>();
    let nulls = sinfo.p[3].cast::<bool>();
    let o: *mut c_void = unsafe { rd_off(c, 488) };
    let t = unsafe { *vals } as u64;
    let nret: c_int = unsafe { rd_off(s, 2076) };
    let nkey: c_int = unsafe { rd_off(os, 64) };
    unsafe {
        wr_off(o, 0, t >> 1);
        wr_off(o, 41, (t & 1) as u8);
        wr_off(o, 32, 0i32);
        wr_off(o, 36, 0u32);
        let mut knull = 0u8;
        for k in 0..nkey.max(0) as usize {
            let nl = *nulls.add(nret as usize + 1 + k);
            if nl {
                knull |= 1u8 << k;
            }
            wr_off(
                o,
                8 + k * 8,
                if nl {
                    0i64
                } else {
                    *vals.add(nret as usize + 1 + k) as i64
                },
            );
        }
        wr_off(o, 40, knull);
        wr_off(c, 562, true);
    }
}

/// Remembers the formed tuple in its owner and hands it to the scan.
unsafe fn publish_tuple(
    scan: *mut sift_abi::HostF2Scan,
    owner: *mut c_void,
    slot: usize,
    field: usize,
    tuple: *mut c_void,
) {
    unsafe {
        wr_off(owner, slot, tuple);
        wr_off(scan, pg_off::get(field), tuple);
    }
}

unsafe fn form_tuple(
    scan: *mut sift_abi::HostF2Scan,
    index_only: bool,
    desc: usize,
    vp: *const usize,
    np: *const bool,
    err: *mut SiftErrBuf,
) -> Option<*mut c_void> {
    let desc: *mut c_void = unsafe { rd_off(scan, pg_off::get(desc)) };
    let mut fr = SiftF2AsPgReq::default()
        .b(0, index_only)
        .p(0, desc)
        .p(1, vp.cast_mut())
        .p(2, np.cast_mut());
    (unsafe { sift_f2as_tuple_form(&mut fr, err) } == SiftStatus::Ok).then(|| fr.p[3])
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_ord_form_tuple(
    scan: *mut sift_abi::HostF2Scan,
    os: *mut c_void,
    c: *mut c_void,
    vals_in: *const u64,
    nulls_in: *const bool,
    tid: u64,
    maybe: bool,
    from_slab: bool,
    err: *mut SiftErrBuf,
) {
    // sift_f2_tid_set(&scan->xs_heaptid, tid)
    let blk = (tid >> 16) as u32;
    let off = (tid & 0xffff) as u16;
    let tid_off = pg_off::get(pg_off::ISCAN_HEAPTID);
    let recheck_off = pg_off::get(pg_off::ISCAN_RECHECK);
    unsafe {
        wr_off(scan, tid_off, (blk >> 16) as u16);
        wr_off(scan, tid_off + 2, (blk & 0xffff) as u16);
        wr_off(scan, tid_off + 4, off);
        wr_off(scan, recheck_off, maybe);
    }
    let want_itup: bool = unsafe { rd_off(scan, 48) };
    if !want_itup {
        return;
    }
    let s: *mut c_void = unsafe { rd_off(os, 0) };
    let scx: *mut HostMemCtx = unsafe { rd_off(s, 128) };
    let old = unsafe { f2_mcxt_switch(scx) };
    let mut vals = [0usize; 32];
    let mut nulls = [true; 32];
    let (vp, np) = if from_slab {
        let slab_get: *mut c_void = unsafe { rd_off(c, 528) };
        let (_, sinfo) = unsafe { f2_ext1(sift_f2as_slot_info, slab_get, err) };
        let sv = sinfo.p[2].cast::<usize>();
        let sn = sinfo.p[3].cast::<bool>();
        let nret: c_int = unsafe { rd_off(s, 2076) };
        for j in 0..nret.max(0) as usize {
            let ra: c_int = unsafe { rd_off(s, 2080 + j * 4) };
            let idx = (ra - 1) as usize;
            vals[idx] = unsafe { *sv.add(j + 1) };
            nulls[idx] = unsafe { *sn.add(j + 1) };
        }
        (vals.as_ptr(), nulls.as_ptr())
    } else {
        (vals_in.cast::<usize>(), nulls_in)
    };
    let itup_ok: bool = unsafe { rd_off(os, 912) };
    if itup_ok {
        let prev: *mut c_void = unsafe { rd_off(os, 920) };
        if !prev.is_null() {
            unsafe { pfree(prev) };
        }
        if let Some(it) = unsafe { form_tuple(scan, true, pg_off::ISCAN_ITUPDESC, vp, np, err) } {
            unsafe {
                publish_tuple(scan, os, 920, pg_off::ISCAN_ITUP, it);
                ptr::copy_nonoverlapping(scan.cast::<u8>().add(tid_off), it.cast::<u8>(), 6);
            }
        }
    } else {
        let prev: *mut c_void = unsafe { rd_off(s, 2056) };
        if !prev.is_null() {
            let mut hr = SiftF2AsPgReq::default().p(0, prev);
            let _ = unsafe { sift_f2as_tuple_free(&mut hr, err) };
        }
        if let Some(hit) = unsafe { form_tuple(scan, false, pg_off::ISCAN_HITUPDESC, vp, np, err) }
        {
            unsafe {
                publish_tuple(scan, s, 2056, pg_off::ISCAN_HITUP, hit);
            }
        }
        if !from_slab {
            let rowcx: *mut HostMemCtx = unsafe { rd_off(os, 680) };
            unsafe { MemoryContextReset(rowcx) };
        }
    }
    let _ = unsafe { f2_mcxt_switch(old) };
}

pub unsafe fn sift_f2as_pg_scan_sort_put_row(
    s: *mut c_void,
    schema: *const c_void,
    key: u64,
    views: *const c_void,
    r_idx: c_int,
    err: *mut SiftErrBuf,
) {
    unsafe {
        f2_sort_put_slot_row(
            s,
            schema.cast(),
            views.cast(),
            r_idx,
            rd_off(s, 2352),
            rd_off(s, 2360),
            rd_off(s, 2336),
            key,
            0,
            ptr::null(),
            err,
        );
    }
}

/* ---- Call sink, col_keys, lead_range, amcanreturn, returned_tuple ---- */

unsafe fn call_sink(
    s: *mut sift_abi::HostF2Scan,
    request: &mut SiftF2AsPgReq,
    sink: unsafe extern "C" fn(*mut SiftF2AsPgReq, *mut SiftErrBuf) -> SiftStatus,
) {
    let caller_cx: *mut HostMemCtx = unsafe { rd_off(s, 144) };
    let old = if !caller_cx.is_null() {
        unsafe { f2_mcxt_switch(caller_cx) }
    } else {
        ptr::null_mut()
    };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sink(request, eb));
        if !caller_cx.is_null() {
            let _ = f2_mcxt_switch(old);
        }
    }
}

pub unsafe extern "C" fn sift_f2_call_sink(s: *mut sift_abi::HostF2Scan, b: *const CF2Batch) {
    let mut r = SiftF2AsPgReq::default()
        .p(0, unsafe { rd_off::<*mut c_void>(s, 8) })
        .p(1, unsafe { rd_off::<*mut c_void>(s, 16) })
        .p(2, b.cast_mut());
    unsafe { call_sink(s, &mut r, sift_f2as_consume) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_call_part_sink(
    s: *mut sift_abi::HostF2Scan,
    d: *const CSiftPartDesc,
    clean: bool,
    tids_unneeded: *mut bool,
) -> bool {
    let mut r = SiftF2AsPgReq::default()
        .b(1, clean)
        .p(0, unsafe { rd_off::<*mut c_void>(s, 24) })
        .p(1, unsafe { rd_off::<*mut c_void>(s, 16) })
        .p(2, d.cast_mut())
        .p(3, tids_unneeded);
    unsafe { call_sink(s, &mut r, sift_f2as_sink) };
    r.b[0]
}

pub unsafe fn sift_r3_pg_scan_col_keys(
    index: *mut HostRel,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut cr = SiftF2AsPgReq::sub(1).p(0, index);
    if unsafe { f2_op_err(3, &mut cr, err) } != SiftStatus::Ok {
        return;
    }
    let mut rr = SiftF2AsPgReq::sub(3).p(0, index);
    if unsafe { f2_op_err(2, &mut rr, err) } != SiftStatus::Ok {
        return;
    }
    let r_rel = cr.p[1];
    let schema: *const CSiftColSchema = unsafe { rd_off(r_rel, 8) };
    let cbs = unsafe { cbs_main() };
    let kl_fn: unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int =
        unsafe { *(&raw const cbs[10]).cast() };
    unsafe {
        *out.cast::<CColKeys>() = CColKeys {
            defs: (*schema).cols.cast(),
            ndefs: (*schema).ncols,
            first: rd_off(r_rel, 704),
            idesc: rr.p[1],
            bare_bytea: false,
            whole_jsonb: false,
            infix: true,
            key_leaf: Some(kl_fn),
            key_leaf_arg: index.cast(),
            recheck: false,
        };
    }
}

#[inline]
unsafe fn spec_int_keys_rs(sp: &CSiftPartSpec) -> c_int {
    let mut n = 0;
    while n < sp.nsort {
        let col = unsafe { *sp.sort_cols.add(n as usize) } as usize;
        if unsafe { *sp.kinds.add(col) } as u32 != sift_abi::agg::SIFT_CELL_INT {
            break;
        }
        n += 1;
    }
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_lead_range(
    index: *mut HostRel,
    keys: *const c_void,
    nkeys: c_int,
) -> CSiftF2KeyRange {
    let mut out: CSiftF2KeyRange = unsafe { core::mem::zeroed() };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut fr = SiftF2AsPgReq::sub(0).p(0, index);
            if f2_op_err(3, &mut fr, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let mut ck = MaybeUninit::<CColKeys>::zeroed();
            sift_r3_pg_scan_col_keys(index, ck.as_mut_ptr().cast(), eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            let mut ck = ck.assume_init();
            let f_rel = fr.p[1];
            let sp = &*ptr_off_mut(f_rel, 136).cast::<CSiftPartSpec>();
            if spec_int_keys_rs(sp) > 0 {
                let kc0: c_int = rd_off(f_rel, 32);
                for i in 0..nkeys.max(0) as usize {
                    let sk = keys.cast::<u8>().add(i * 72);
                    let attno: i16 = rd_off(sk, 4);
                    if *ck.first.add(attno as usize) == kc0 {
                        let mut pred = [0u8; 5 * 32];
                        let mut kp = SiftF2AsPgReq::default()
                            .i(1, 1)
                            .p(0, sk.cast_mut())
                            .p(1, pred.as_mut_ptr())
                            .p(2, (&raw mut ck));
                        if sift_f2as_col_preds(&mut kp, eb) == SiftStatus::Ok && kp.b[0] {
                            let mut ks = [0u8; 1816];
                            let mut kr = SiftF2AsPgReq::default()
                                .i(1, 1)
                                .p(0, index)
                                .p(1, f_rel)
                                .p(2, pred.as_mut_ptr())
                                .p(3, ks.as_mut_ptr());
                            if sift_f2as_key_set(&mut kr, eb) == SiftStatus::Ok && kr.b[0] {
                                ptr::copy_nonoverlapping(
                                    ks.as_ptr().add(1688),
                                    (&raw mut out).cast::<u8>(),
                                    104,
                                );
                            }
                        }
                        break;
                    }
                }
            }
            crate::common::err_status(eb)
        });
    }
    out
}

pub(crate) unsafe fn f2_amcanreturn_err(
    index: *mut HostRel,
    attno: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    if unsafe { sift_index_known_out(index) } {
        return false;
    }
    let mut cr = SiftF2AsPgReq::sub(1).p(0, index);
    if unsafe { f2_op_err(3, &mut cr, err) } != SiftStatus::Ok {
        return false;
    }
    let r_rel = cr.p[1];
    let first: *const c_int = unsafe { rd_off(r_rel, 704) };
    let meta_cols: *const CColDef = unsafe { rd_off(r_rel, 40) };
    let d = unsafe { &*meta_cols.add(*first.add(attno as usize) as usize) };
    if d.r#type == SIFT_COLT_OTHER {
        let ret: *const bool = unsafe { rd_off(r_rel, 736) };
        let nleaves: *const c_int = unsafe { rd_off(r_rel, 712) };
        unsafe {
            *ret.add(attno as usize)
                && *nleaves.add(attno as usize) == 1
                && !d.path.is_null()
                && *d.path == 0
        }
    } else {
        let mut ar = SiftF2AsPgReq::sub(7).i(1, attno).p(0, index);
        if unsafe { f2_op_err(3, &mut ar, err) } != SiftStatus::Ok {
            return false;
        }
        ar.b[0]
    }
}

pub unsafe extern "C" fn sift_f2_amcanreturn(index: *mut HostRel, attno: c_int) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r = f2_amcanreturn_err(index, attno, eb);
            crate::common::err_status(eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_returned_tuple(scan: *mut c_void, s: *mut c_void) -> *mut c_void {
    let nret: c_int = unsafe { rd_off(s, 2076) };
    let htup: *mut c_void = unsafe { rd_off(s, 2056) };
    if nret == 0 && !htup.is_null() {
        return htup;
    }
    let mut res = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let scx: *mut HostMemCtx = rd_off(s, 128);
            let old = f2_mcxt_switch(scx);
            let mut vals = [0usize; 32];
            let mut nulls = [true; 32];
            if nret > 0 {
                let get_slot: *mut c_void = rd_off(s, 2368);
                let (_, sinfo) = f2_ext1(sift_f2as_slot_info, get_slot, eb);
                let sv = sinfo.p[2].cast::<usize>();
                let sn = sinfo.p[3].cast::<bool>();
                for j in 0..nret as usize {
                    let ra: c_int = rd_off(s, 2080 + j * 4);
                    vals[(ra - 1) as usize] = *sv.add(j + 1);
                    nulls[(ra - 1) as usize] = *sn.add(j + 1);
                }
            }
            if !htup.is_null() {
                let mut hr = SiftF2AsPgReq::default().p(0, htup);
                let _ = sift_f2as_tuple_free(&mut hr, eb);
            }
            let mut fr = SiftF2AsPgReq::default()
                .b(0, false)
                .p(
                    0,
                    rd_off::<*mut c_void>(scan, pg_off::get(pg_off::ISCAN_HITUPDESC)),
                )
                .p(1, vals.as_mut_ptr())
                .p(2, nulls.as_mut_ptr());
            if sift_f2as_tuple_form(&mut fr, eb) == SiftStatus::Ok {
                wr_off(s, 2056, fr.p[3]);
                res = fr.p[3];
            }
            let _ = f2_mcxt_switch(old);
            crate::common::err_status(eb)
        });
    }
    res
}
