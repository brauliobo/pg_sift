use crate::col::pg_prim::sift_cpg_palloc;
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, TEXTOID, UUIDOID};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
const PROBE_IXSCAN_ROW: c_int = -1;
pub(crate) type SiftConnKeyFn = unsafe extern "C" fn(*mut c_void, i64, i64);
pub(crate) type SiftConnProbeFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;
use crate::conn::pg::dispatch::*;
unsafe fn conn_int_code(
    typid: u32,
    datum: u64,
    out_val: &mut i64,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (st, ic) = pg::raw::col_int_datum(u64::from(typid), datum, err);
        if st == SiftStatus::Ok {
            *ok_out = ic.0 != 0;
            if *ok_out {
                *out_val = ic.1;
            }
        }
        st
    }
}
unsafe fn conn_ix_each_slot(
    ix: *mut c_void,
    each: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        loop {
            let nc = crate::pg_value!(pg::raw::ixscan_next_slot(ix, err));
            let sl = nc;
            if sl.is_null() || !each(arg, sl) {
                break;
            }
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn conn_slot_code_rs(
    slot: *mut sift_abi::HostSlot,
    att: i16,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    k_out: &mut i64,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let c = crate::pg_value!(pg::raw::slot_getattr(slot.cast(), i64::from(att), err));
        if c.2 {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let (typid, datum) = (c.0 as u32, c.1);
        if !km.is_null() {
            let (st, kc) = pg::raw::keymap_code(km, datum, err);
            if st == SiftStatus::Ok {
                *ok_out = kc.0 != 0;
                if *ok_out {
                    *k_out = kc.1;
                }
            }
            return st;
        }
        conn_int_code(typid, datum, &mut *(k_out), ok_out, err)
    }
}
pub(crate) unsafe fn conn_slot_word_rs(
    slot: *mut sift_abi::HostSlot,
    att: i16,
    w_out: *mut i64,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let c = crate::pg_value!(pg::raw::slot_getattr(slot.cast(), i64::from(att), err));
        if c.2 {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let (typid, datum) = (c.0 as u32, c.1);
        let hc = crate::pg_value!(pg::raw::keymap_type(u64::from(typid), datum, err));
        if hc.0 != 0 {
            *w_out = hc.1;
            *ok_out = true;
            return SiftStatus::Ok;
        }
        conn_int_code(typid, datum, &mut *(w_out), ok_out, err)
    }
}
struct EmitSlotPairArgs<'a0> {
    slot: *mut sift_abi::HostSlot,
    key: i16,
    km1: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    key2: i16,
    km2: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    f: SiftConnKeyFn,
    arg: *mut c_void,
    err: &'a0 mut SiftErrBuf,
}
unsafe fn emit_slot_pair(
    EmitSlotPairArgs {
        slot,
        key,
        km1,
        key2,
        km2,
        f,
        arg,
        err,
    }: EmitSlotPairArgs<'_>,
) -> SiftStatus {
    unsafe {
        let (mut k1, mut ok1) = (0i64, false);
        let st = conn_slot_code_rs(slot, key, km1, &mut k1, &mut ok1, err);
        if st != SiftStatus::Ok || !ok1 {
            return st;
        }
        let (mut k2, mut ok2) = (0i64, key2 == 0);
        if key2 != 0 {
            crate::try_status!(conn_slot_code_rs(slot, key2, km2, &mut k2, &mut ok2, err));
        }
        if ok2 {
            f(arg, k1, k2);
        }
        SiftStatus::Ok
    }
}
pub(crate) struct ConnScanPairsRsArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) pred_index: u32,
    pub(crate) key: i16,
    pub(crate) km1: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) key2: i16,
    pub(crate) km2: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) f: SiftConnKeyFn,
    pub(crate) arg: *mut c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn conn_scan_pairs_rs(
    ConnScanPairsRsArgs {
        rel,
        pred_index,
        key,
        km1,
        key2,
        km2,
        snap,
        f,
        arg,
        err,
    }: ConnScanPairsRsArgs<'_>,
) -> SiftStatus {
    unsafe {
        for km in [km1, km2] {
            if !km.is_null() {
                crate::pg_value!(pg::raw::keymap_hold(km, err));
            }
        }
        let mut out_st = SiftStatus::Ok;
        if pred_index != 0 {
            let (st, ic) = pg::raw::index_open(u64::from(pred_index), err);
            if st != SiftStatus::Ok {
                out_st = st;
            } else {
                let idx = ic;
                let atts = [key, key2];
                let natts = if key2 == 0 { 1 } else { 2 };
                let mut ix = [0u64; 14];
                let (st, _) = pg::raw::ixscan_init(
                    ix.as_mut_ptr().cast(),
                    rel,
                    idx,
                    snap,
                    0,
                    atts.as_ptr().cast_mut().cast(),
                    natts,
                    err,
                );
                if st != SiftStatus::Ok {
                    out_st = st;
                } else {
                    let (st, _) =
                        pg::raw::ixscan_rescan(ix.as_mut_ptr().cast(), core::ptr::null_mut(), err);
                    if st != SiftStatus::Ok {
                        out_st = st;
                    } else {
                        loop {
                            let (st, nc) = pg::raw::ixscan_next_slot(ix.as_mut_ptr().cast(), err);
                            if st != SiftStatus::Ok {
                                out_st = st;
                                break;
                            }
                            let sl = nc as usize as *mut c_void;
                            if sl.is_null() {
                                break;
                            }
                            let st = emit_slot_pair(EmitSlotPairArgs {
                                slot: sl.cast(),
                                key,
                                km1,
                                key2,
                                km2,
                                f,
                                arg,
                                err,
                            });
                            if st != SiftStatus::Ok {
                                out_st = st;
                                break;
                            }
                        }
                    }
                    let mut eb2 = SiftErrBuf::default();
                    let _ = pg::raw::ixscan_end(ix.as_mut_ptr().cast(), &mut eb2).0;
                }
                let mut eb2 = SiftErrBuf::default();
                let _ = pg::raw::index_close(idx, &mut eb2).0;
            }
        } else {
            let (st, bc) = pg::raw::table_beginscan(rel, snap, err);
            if st != SiftStatus::Ok {
                out_st = st;
            } else {
                let scan = bc;
                let (st, slc) = pg::raw::snapshot_slot_create(rel, err);
                if st != SiftStatus::Ok {
                    let mut eb2 = SiftErrBuf::default();
                    let _ = pg::raw::heap_scan_end(core::ptr::null_mut(), scan, &mut eb2).0;
                    out_st = st;
                } else {
                    let (tmp_snap, slot) = (slc.0 as usize as *mut c_void, slc.1);
                    loop {
                        let (st, nc) = pg::raw::heap_scan_next(scan, slot, err);
                        if st != SiftStatus::Ok {
                            out_st = st;
                            break;
                        }
                        if nc == 0 {
                            break;
                        }
                        let st = emit_slot_pair(EmitSlotPairArgs {
                            slot: slot.cast(),
                            key,
                            km1,
                            key2,
                            km2,
                            f,
                            arg,
                            err,
                        });
                        if st != SiftStatus::Ok {
                            out_st = st;
                            break;
                        }
                    }
                    let mut eb2 = SiftErrBuf::default();
                    let _ = pg::raw::heap_scan_end(core::ptr::null_mut(), scan, &mut eb2).0;
                    pg::raw::snapshot_slot_drop(slot, tmp_snap, &mut eb2);
                }
            }
        }
        for km in [km1, km2] {
            if !km.is_null() {
                let mut eb2 = SiftErrBuf::default();
                let _ = pg::raw::keymap_release(km, &mut eb2).0;
            }
        }
        out_st
    }
}
pub(crate) unsafe fn conn_probe_begin_on_rs(
    cx: *mut HostMemCtx,
    parent: *mut c_void,
    btree: u32,
    key: i16,
    snap: *mut sift_abi::HostSnap,
    out: *mut *mut SiftConnProbeC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut raw = ptr::null_mut();
        crate::try_status!(sift_cpg_palloc(
            cx,
            size_of::<SiftConnProbeC>(),
            true,
            &mut raw,
            err
        ));
        let p = raw.cast::<SiftConnProbeC>();
        let c = crate::pg_value!(pg::raw::seg_index_open(
            parent,
            u64::from(btree),
            i64::from(key),
            err
        ));
        let mut seen = ptr::null_mut();
        crate::try_status!(crate::conn::keys_probe::sift_rs_probe_seen_new(
            cx, &mut seen, err
        ));
        (*p).parent = c.2 as u32;
        (*p).index = btree;
        (*p).pos = c.1 as i16;
        (*p).keytype = c.0 as u32;
        (*p).snap = snap;
        (*p).cx = cx;
        (*p).seen = seen;
        (*p).nreads = PROBE_IXSCAN_ROW;
        *out = p;
        SiftStatus::Ok
    }
}
pub(crate) fn conn_probe_reads_rs(p: &mut SiftConnProbeC, a: i16, b: i16) {
    p.reads[0] = if a != 0 { a } else { b };
    p.reads[1] = b;
    p.nreads = c_int::from(a != 0) + c_int::from(b != 0);
}
pub(crate) unsafe fn conn_probe_codec_rs(
    p: *mut SiftConnProbeC,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (st, c) = (sift_abi::SiftStatus::Ok, pg::keymap_typid(km));
        if st == SiftStatus::Ok {
            (*p).km = km;
            (*p).keytype = if c as u32 == UUIDOID {
                UUIDOID
            } else {
                TEXTOID
            };
        }
        st
    }
}
pub(crate) unsafe fn conn_probe_open_rs(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let pr = &*p;
        let hc = crate::pg_value!(pg::raw::table_open(u64::from(pr.parent), err));
        let heap = hc;
        let ic = crate::pg_value!(pg::raw::index_open(u64::from(pr.index), err));
        let idx = ic;
        (*s).heap = heap.cast();
        (*s).idx = idx.cast();
        pg::raw::ixscan_init(
            (&raw mut (*s).ix).cast(),
            heap.cast(),
            idx,
            pr.snap,
            1,
            pr.reads.as_ptr().cast_mut().cast(),
            i64::from(pr.nreads),
            err,
        )
        .0
    }
}
unsafe fn probe_key_datum(
    p: &SiftConnProbeC,
    k: i64,
    err: &mut SiftErrBuf,
) -> Result<Option<(u64, u32)>, SiftStatus> {
    if !p.km.is_null() {
        let (st, kc) = unsafe { pg::raw::keymap_datum(p.km, k, err) };
        st.into_result()?;
        let eq = if p.keytype == UUIDOID { 2956 } else { 67 };
        return Ok(Some((kc, eq)));
    }
    if p.keytype == INT2OID {
        if k < i64::from(i16::MIN) || k > i64::from(i16::MAX) {
            return Ok(None);
        }
        return Ok(Some((k as i16 as u16 as u64, 63)));
    }
    if p.keytype == INT4OID {
        if k < i64::from(i32::MIN) || k > i64::from(i32::MAX) {
            return Ok(None);
        }
        return Ok(Some((k as i32 as u32 as u64, 65)));
    }
    Ok(Some((k as u64, 467)))
}
struct ScanProbeKeysArgs<'a0, 'a1, 'a2> {
    pr: &'a0 SiftConnProbeC,
    scan: *mut SiftConnProbeScanC,
    eq: u32,
    each: SiftConnProbeFn,
    arg: *mut c_void,
    err: &'a1 mut SiftErrBuf,
    key: u64,
    values: &'a2 mut [usize],
}
unsafe fn scan_probe_keys(
    ScanProbeKeysArgs {
        pr,
        scan,
        eq,
        each,
        arg,
        err,
        key,
        values,
    }: ScanProbeKeysArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let ix = (&raw mut (*scan).ix).cast();
        let collation = if pr.km.is_null() {
            0
        } else {
            pg::keymap_collation(pr.km)
        };
        crate::try_status!(
            pg::raw::scan_key_entry_initialize(
                !values.is_empty(),
                i64::from(pr.pos),
                collation,
                u64::from(eq),
                key,
                u64::from(pr.keytype),
                values.as_mut_ptr().cast(),
                values.len() as i64,
                ix,
                err,
            )
            .0
        );
        conn_ix_each_slot(ix, each, arg, err)
    }
}
pub(crate) unsafe fn conn_probe_key_rs(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    key: i64,
    each: SiftConnProbeFn,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let pr = &*p;
        let Some((d, eq)) = (match probe_key_datum(pr, key, err) {
            Ok(v) => v,
            Err(st) => return st,
        }) else {
            return SiftStatus::Ok;
        };
        scan_probe_keys(ScanProbeKeysArgs {
            pr,
            scan: s,
            eq,
            each,
            arg,
            err,
            key: d,
            values: &mut [],
        })
    }
}
pub(crate) unsafe fn conn_probe_keys_rs(
    p: &SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    keys: &[i64],
    n: u32,
    each: SiftConnProbeFn,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let pr = p;
        let mut vals = Vec::<usize>::with_capacity(n as usize);
        let mut eq = 467u32;
        for &k in keys {
            match probe_key_datum(pr, k, err) {
                Ok(Some((d, e))) => {
                    vals.push(d as usize);
                    eq = e;
                }
                Ok(None) => {}
                Err(st) => return st,
            }
        }
        if vals.is_empty() {
            return SiftStatus::Ok;
        }
        scan_probe_keys(ScanProbeKeysArgs {
            pr,
            scan: s,
            eq,
            each,
            arg,
            err,
            key: 0,
            values: &mut vals,
        })
    }
}
pub(crate) unsafe fn conn_probe_close_rs(
    s: *mut SiftConnProbeScanC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::pg_value!(pg::raw::ixscan_end((&raw mut (*s).ix).cast(), err));
        crate::pg_value!(pg::raw::index_close((*s).idx.cast(), err));
        (pg::raw::table_close((*s).heap, err)).0
    }
}
unsafe extern "C" fn seen_one_cb(arg: *mut c_void, _slot: *mut c_void) -> bool {
    unsafe { *arg.cast::<bool>() = true };
    false
}
pub(crate) unsafe fn sift_r3_conn_probe_seen_one(
    probe: *mut c_void,
    scan: *mut c_void,
    key: i64,
    found_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *found_out = false;
        conn_probe_key_rs(
            probe.cast(),
            scan.cast(),
            key,
            seen_one_cb,
            found_out.cast(),
            err,
        )
    }
}
