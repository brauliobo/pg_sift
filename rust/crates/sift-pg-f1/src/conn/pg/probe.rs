use crate::col::pg_prim::sift_cpg_palloc;
use crate::common::host_out;
use crate::conn::pg::dispatch::*;
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, TEXTOID, UUIDOID};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
const PROBE_IXSCAN_ROW: c_int = -1;
pub(crate) type SiftConnKeyFn = unsafe extern "C" fn(*mut c_void, i64, i64);
pub(crate) type SiftConnProbeFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;
unsafe fn conn_int_code(typid: u32, datum: u64) -> Result<Option<i64>, SiftError> {
    let ic = unsafe { pg::run(|eb| pg::raw::col_int_datum(u64::from(typid), datum, eb))? };
    Ok((ic.0 != 0).then_some(ic.1))
}
unsafe fn conn_ix_each_slot(
    ix: *mut c_void,
    each: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    loop {
        let sl = unsafe { pg::run(|eb| pg::raw::ixscan_next_slot(ix.cast(), eb))? };
        if sl.is_null() || !unsafe { each(arg, sl) } {
            break;
        }
    }
    Ok(())
}
pub(crate) unsafe fn conn_slot_code_rs(
    slot: *mut sift_abi::HostSlot,
    att: i16,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
) -> Result<Option<i64>, SiftError> {
    unsafe {
        let c = pg::run(|eb| pg::raw::slot_getattr(slot.cast(), i64::from(att), eb))?;
        if c.2 {
            return Ok(None);
        }
        let (typid, datum) = (c.0 as u32, c.1);
        if !km.is_null() {
            let kc = pg::run(|eb| pg::raw::keymap_code(km, datum, eb))?;
            return Ok((kc.0 != 0).then_some(kc.1));
        }
        conn_int_code(typid, datum)
    }
}
pub(crate) unsafe fn conn_slot_word_rs(
    slot: *mut sift_abi::HostSlot,
    att: i16,
) -> Result<Option<i64>, SiftError> {
    unsafe {
        let c = pg::run(|eb| pg::raw::slot_getattr(slot.cast(), i64::from(att), eb))?;
        if c.2 {
            return Ok(None);
        }
        let (typid, datum) = (c.0 as u32, c.1);
        let hc = pg::run(|eb| pg::raw::keymap_type(u64::from(typid), datum, eb))?;
        if hc.0 != 0 {
            return Ok(Some(hc.1));
        }
        conn_int_code(typid, datum)
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn emit_slot_pair(
    slot: *mut sift_abi::HostSlot,
    key: i16,
    km1: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    key2: i16,
    km2: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    f: SiftConnKeyFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let Some(k1) = conn_slot_code_rs(slot, key, km1)? else {
            return Ok(());
        };
        let k2 = if key2 != 0 {
            let Some(v) = conn_slot_code_rs(slot, key2, km2)? else {
                return Ok(());
            };
            v
        } else {
            0
        };
        f(arg, k1, k2);
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn conn_scan_pairs_rs(
    rel: *mut HostRel,
    pred_index: u32,
    key: i16,
    km1: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    key2: i16,
    km2: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: *mut sift_abi::HostSnap,
    f: SiftConnKeyFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        for km in [km1, km2] {
            if !km.is_null() {
                pg::run(|eb| pg::raw::keymap_hold(km, eb))?;
            }
        }
        let res = (|| -> Result<(), SiftError> {
            if pred_index != 0 {
                let idx = pg::run(|eb| pg::raw::index_open(u64::from(pred_index), eb))?;
                let atts = [key, key2];
                let natts = if key2 == 0 { 1 } else { 2 };
                let mut ix = [0u64; 14];
                let ires = (|| -> Result<(), SiftError> {
                    pg::run(|eb| {
                        pg::raw::ixscan_init(
                            ix.as_mut_ptr().cast(),
                            rel,
                            idx,
                            snap,
                            0,
                            atts.as_ptr().cast_mut().cast(),
                            natts,
                            eb,
                        )
                    })?;
                    let sres = (|| -> Result<(), SiftError> {
                        pg::run(|eb| {
                            pg::raw::ixscan_rescan(ix.as_mut_ptr().cast(), ptr::null_mut(), eb)
                        })?;
                        loop {
                            let sl = pg::run(|eb| {
                                pg::raw::ixscan_next_slot(ix.as_mut_ptr().cast(), eb)
                            })?;
                            if sl.is_null() {
                                break;
                            }
                            emit_slot_pair(sl.cast(), key, km1, key2, km2, f, arg)?;
                        }
                        Ok(())
                    })();
                    let _ = pg::run(|eb| pg::raw::ixscan_end(ix.as_mut_ptr().cast(), eb));
                    sres
                })();
                let _ = pg::run(|eb| pg::raw::index_close(idx, eb));
                ires
            } else {
                let scan = pg::run(|eb| pg::raw::table_beginscan(rel, snap, eb))?;
                let slc = match pg::run(|eb| pg::raw::snapshot_slot_create(rel, eb)) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = pg::run(|eb| pg::raw::heap_scan_end(ptr::null_mut(), scan, eb));
                        return Err(e);
                    }
                };
                let (tmp_snap, slot) = (
                    ptr::with_exposed_provenance_mut::<c_void>(slc.0 as usize),
                    slc.1,
                );
                let sres = (|| -> Result<(), SiftError> {
                    while pg::run(|eb| pg::raw::heap_scan_next(scan, slot.cast(), eb))? != 0 {
                        emit_slot_pair(slot.cast(), key, km1, key2, km2, f, arg)?;
                    }
                    Ok(())
                })();
                let _ = pg::run(|eb| pg::raw::heap_scan_end(ptr::null_mut(), scan, eb));
                let _ = pg::run(|eb| pg::raw::snapshot_slot_drop(slot.cast(), tmp_snap.cast(), eb));
                sres
            }
        })();
        for km in [km1, km2] {
            if !km.is_null() {
                let _ = pg::run(|eb| pg::raw::keymap_release(km, eb));
            }
        }
        res
    }
}
pub(crate) unsafe fn conn_probe_begin_on_rs(
    cx: *mut HostMemCtx,
    parent: *mut c_void,
    btree: u32,
    key: i16,
    snap: *mut sift_abi::HostSnap,
) -> Result<*mut SiftConnProbeC, SiftError> {
    unsafe {
        let p = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_palloc(cx, size_of::<SiftConnProbeC>(), true, o, eb)
        })?
        .cast::<SiftConnProbeC>();
        let c = pg::run(|eb| {
            pg::raw::seg_index_open(parent.cast(), u64::from(btree), i64::from(key), eb)
        })?;
        let seen = host_out(ptr::null_mut(), |o, eb| {
            crate::conn::keys_probe::sift_rs_probe_seen_new(cx, o, eb)
        })?;
        (*p).parent = c.2 as u32;
        (*p).index = btree;
        (*p).pos = c.1 as i16;
        (*p).keytype = c.0 as u32;
        (*p).snap = snap;
        (*p).cx = cx;
        (*p).seen = seen.cast();
        (*p).nreads = PROBE_IXSCAN_ROW;
        Ok(p)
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
) {
    unsafe {
        (*p).km = km;
        (*p).keytype = if pg::keymap_typid(km) as u32 == UUIDOID {
            UUIDOID
        } else {
            TEXTOID
        };
    }
}
pub(crate) unsafe fn conn_probe_open_rs(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
) -> Result<(), SiftError> {
    unsafe {
        let pr = &*p;
        let heap = pg::run(|eb| pg::raw::table_open(u64::from(pr.parent), eb))?;
        let idx = pg::run(|eb| pg::raw::index_open(u64::from(pr.index), eb))?;
        (*s).heap = heap.cast();
        (*s).idx = idx.cast();
        pg::run(|eb| {
            pg::raw::ixscan_init(
                (&raw mut (*s).ix).cast(),
                heap.cast(),
                idx,
                pr.snap,
                1,
                pr.reads.as_ptr().cast_mut().cast(),
                i64::from(pr.nreads),
                eb,
            )
        })
    }
}
unsafe fn probe_key_datum(p: &SiftConnProbeC, k: i64) -> Result<Option<(u64, u32)>, SiftError> {
    if !p.km.is_null() {
        let kc = unsafe { pg::run(|eb| pg::raw::keymap_datum(p.km, k, eb))? };
        return Ok(Some((kc, if p.keytype == UUIDOID { 2956 } else { 67 })));
    }
    if p.keytype == INT2OID {
        return Ok((i64::from(i16::MIN)..=i64::from(i16::MAX))
            .contains(&k)
            .then_some((k as i16 as u16 as u64, 63)));
    }
    if p.keytype == INT4OID {
        return Ok((i64::from(i32::MIN)..=i64::from(i32::MAX))
            .contains(&k)
            .then_some((k as i32 as u32 as u64, 65)));
    }
    Ok(Some((k as u64, 467)))
}
#[allow(clippy::too_many_arguments)]
unsafe fn scan_probe_keys(
    pr: &SiftConnProbeC,
    scan: *mut SiftConnProbeScanC,
    eq: u32,
    each: SiftConnProbeFn,
    arg: *mut c_void,
    key: u64,
    values: &mut [usize],
) -> Result<(), SiftError> {
    let ix = unsafe { (&raw mut (*scan).ix).cast() };
    let collation = if pr.km.is_null() {
        0
    } else {
        unsafe { pg::keymap_collation(pr.km) }
    };
    unsafe {
        pg::run(|eb| {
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
                eb,
            )
        })?;
        conn_ix_each_slot(ix.cast(), each, arg)
    }
}
pub(crate) unsafe fn conn_probe_key_rs(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    key: i64,
    each: SiftConnProbeFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let pr = &*p;
        let Some((d, eq)) = probe_key_datum(pr, key)? else {
            return Ok(());
        };
        scan_probe_keys(pr, s, eq, each, arg, d, &mut [])
    }
}
pub(crate) unsafe fn conn_probe_keys_rs(
    p: &SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    keys: &[i64],
    n: u32,
    each: SiftConnProbeFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mut vals = Vec::<usize>::with_capacity(n as usize);
        let mut eq = 467u32;
        for &k in keys {
            if let Some((d, e)) = probe_key_datum(p, k)? {
                vals.push(d as usize);
                eq = e;
            }
        }
        if vals.is_empty() {
            return Ok(());
        }
        scan_probe_keys(p, s, eq, each, arg, 0, &mut vals)
    }
}
pub(crate) unsafe fn conn_probe_close_rs(s: *mut SiftConnProbeScanC) -> Result<(), SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::ixscan_end((&raw mut (*s).ix).cast(), eb))?;
        pg::run(|eb| pg::raw::index_close((*s).idx.cast(), eb))?;
        pg::run(|eb| pg::raw::table_close((*s).heap, eb))
    }
}
unsafe extern "C" fn seen_one_cb(arg: *mut c_void, _slot: *mut c_void) -> bool {
    unsafe { *arg.cast::<bool>() = true };
    false
}
pub(crate) unsafe fn sift_r3_conn_probe_seen_one(
    probe: *mut c_void,
    scan: *mut sift_abi::HostIndexScan,
    key: i64,
) -> Result<bool, SiftError> {
    let mut found = false;
    unsafe {
        conn_probe_key_rs(
            probe.cast(),
            scan.cast(),
            key,
            seen_one_cb,
            (&raw mut found).cast(),
        )?
    };
    Ok(found)
}
