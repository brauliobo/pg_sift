use crate::col::pg_prim::sift_cpg_palloc;
use crate::common::host_out;
pub(crate) use crate::conn::pg::dispatch::{SiftConnProbeC, SiftConnProbeScanC};
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, TEXTOID, UUIDOID};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::{TableRow, TableRows, guard_with};
use sift_pg_col::admin::CSiftIxScan;
const PROBE_IXSCAN_ROW: c_int = -1;
/// Takes the two keys of a row.
pub(crate) type PairFn<'f> = &'f mut dyn FnMut(i64, i64) -> Result<(), SiftError>;
/// Takes the slot of a row that a probe found, and says whether to go on.
pub(crate) type SlotFn<'f> = &'f mut dyn FnMut(*mut c_void) -> Result<bool, SiftError>;
pub(crate) type SiftConnProbeFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;
unsafe fn conn_int_code(typid: u32, datum: u64) -> Result<Option<i64>, SiftError> {
    let ic = unsafe { pg::run(|eb| pg::raw::col_int_datum(u64::from(typid), datum, eb))? };
    Ok((ic.0 != 0).then_some(ic.1))
}
unsafe fn open_scan(
    rel: &HostRel,
    idx: &HostRel,
    snap: &sift_abi::HostSnap,
    nkeys: c_int,
    atts: Option<&[i16]>,
) -> Result<CSiftIxScan, SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_col::am::tramps::sift_ixscan_init(rel, idx, snap, nkeys, atts)) }
}
fn row_value(row: TableRow<'_>, att: i16) -> Result<Option<(u32, u64)>, SiftError> {
    // SAFETY: the body owns no value.
    let value = unsafe { guard_with(|token| row.value(token, att)) }?;
    Ok(value.map(|value| (value.type_id(), value.datum() as u64)))
}
pub(crate) unsafe fn conn_slot_code_rs(
    row: TableRow<'_>,
    att: i16,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
) -> Result<Option<i64>, SiftError> {
    let Some((typid, datum)) = row_value(row, att)? else { return Ok(None) };
    if km.is_null() {
        return unsafe { conn_int_code(typid, datum) };
    }
    let (known, code) = unsafe { pg::run(|eb| pg::raw::keymap_code(km, datum, eb))? };
    Ok((known != 0).then_some(code))
}
pub(crate) unsafe fn conn_slot_word_rs(row: TableRow<'_>, att: i16) -> Result<Option<i64>, SiftError> {
    let Some((typid, datum)) = row_value(row, att)? else { return Ok(None) };
    let (hashed, word) = unsafe { pg::run(|eb| pg::raw::keymap_type(u64::from(typid), datum, eb))? };
    if hashed != 0 { Ok(Some(word)) } else { unsafe { conn_int_code(typid, datum) } }
}
#[allow(clippy::too_many_arguments)]
unsafe fn emit_slot_pair(
    slot: TableRow<'_>,
    key: i16,
    km1: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    key2: i16,
    km2: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    f: PairFn<'_>,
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
        f(k1, k2)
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
    f: PairFn<'_>,
) -> Result<(), SiftError> {
    unsafe {
        for km in [km1, km2] {
            if !km.is_null() {
                sift_pg_base::pg::pg_try_call(|| crate::host::sift_keymap_hold(km))?;
            }
        }
        let res = (|| -> Result<(), SiftError> {
            if pred_index != 0 {
                if rel.is_null() || snap.is_null() {
                    return Err(SiftError::invariant("index scan requires an open relation and snapshot"));
                };
                let idx = sift_pg_base::pg::pg_try_call(|| {
                    sift_pg_base::pg::server::index_open(pred_index, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw())
                })?;
                let atts = [key, key2];
                let natts = if key2 == 0 { 1 } else { 2 };
                let ires = (|| -> Result<(), SiftError> {
                    let mut ix = open_scan(&*rel, &*idx, &*snap, 0, Some(&atts[..natts]))?;
                    let sres = (|| -> Result<(), SiftError> {
                        sift_pg_base::pg::pg_try_call(|| {
                            sift_pg_col::am::tramps::sift_ixscan_rescan(ptr::from_mut(&mut ix).cast(), ptr::null_mut())
                        })?;
                        loop {
                            let sl = pg::run(|eb| pg::raw::ixscan_next_slot(ptr::from_mut(&mut ix).cast(), eb))?;
                            if sl.is_null() {
                                break;
                            }
                            emit_slot_pair(TableRow::new(&mut *sl.cast()), key, km1, key2, km2, f)?;
                        }
                        Ok(())
                    })();
                    let _ = sift_pg_base::pg::pg_try_call(|| {
                        sift_pg_col::am::connection_api::sift_ixscan_end(ptr::from_mut(&mut ix).cast())
                    });
                    sres
                })();
                let _ = pg::run(|eb| pg::raw::index_close(idx, eb));
                ires
            } else {
                TableRows::new(rel.cast(), snap.cast())
                    .try_scan(None, |_, row| emit_slot_pair(row, key, km1, key2, km2, f))
            }
        })();
        for km in [km1, km2] {
            if !km.is_null() {
                let _ = sift_pg_base::pg::pg_try_call(|| crate::host::sift_keymap_release(km));
            }
        }
        res
    }
}
pub(crate) unsafe fn conn_probe_begin_on_rs(
    cx: &HostMemCtx,
    parent: *mut c_void,
    btree: u32,
    key: i16,
    snap: &sift_abi::HostSnap,
) -> Result<*mut SiftConnProbeC, SiftError> {
    unsafe {
        let p =
            host_out(ptr::null_mut(), |o, eb| sift_cpg_palloc(cx.as_ptr(), size_of::<SiftConnProbeC>(), true, o, eb))?
                .cast::<SiftConnProbeC>();
        let c = pg::run(|eb| pg::raw::seg_index_open(parent.cast(), u64::from(btree), i64::from(key), eb))?;
        let seen = crate::conn::keys_probe::new_seen_keys(cx)?;
        (*p).parent = c.2 as u32;
        (*p).index = btree;
        (*p).pos = c.1 as i16;
        (*p).keytype = c.0 as u32;
        (*p).snap = snap.as_ptr();
        (*p).cx = cx.as_ptr();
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
pub(crate) unsafe fn conn_probe_codec_rs(p: &mut SiftConnProbeC, km: *mut sift_pg_base::abi::engine::CSiftKeyMap) {
    unsafe {
        p.km = km;
        p.keytype = if pg::keymap_typid(km) as u32 == UUIDOID { UUIDOID } else { TEXTOID };
    }
}
pub(crate) unsafe fn conn_probe_open_rs(pr: &SiftConnProbeC) -> Result<SiftConnProbeScanC, SiftError> {
    unsafe {
        let reads = if pr.nreads == PROBE_IXSCAN_ROW {
            None
        } else {
            Some(pr.reads.get(..pr.nreads as usize).ok_or_else(|| SiftError::invariant("invalid probe read count"))?)
        };
        let heap = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::server::table_open(pr.parent, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw())
        })?;
        let idx = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::server::index_open(pr.index, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw())
        })?;
        let ix = open_scan(&*heap, &*idx, &*pr.snap, 1, reads)?;
        Ok(SiftConnProbeScanC { heap, idx, ix })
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
            .then_some((sift_abi::datum::from_i16(k as i16) as u64, 63)));
    }
    if p.keytype == INT4OID {
        return Ok((i64::from(i32::MIN)..=i64::from(i32::MAX))
            .contains(&k)
            .then_some((sift_abi::datum::from_i32(k as i32) as u64, 65)));
    }
    Ok(Some((k as u64, 467)))
}
unsafe fn scan_probe_keys(
    pr: &SiftConnProbeC,
    scan: &mut SiftConnProbeScanC,
    eq: u32,
    each: SlotFn<'_>,
    key: u64,
    values: &mut [usize],
) -> Result<(), SiftError> {
    let ix = ptr::from_mut(&mut scan.ix).cast();
    let collation = if pr.km.is_null() { 0 } else { unsafe { pg::keymap_collation(pr.km) } };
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
        loop {
            let sl = pg::run(|eb| pg::raw::ixscan_next_slot(ix.cast(), eb))?;
            if sl.is_null() || !each(sl)? {
                return Ok(());
            }
        }
    }
}
pub(crate) unsafe fn conn_probe_key_rs(
    pr: &SiftConnProbeC,
    s: &mut SiftConnProbeScanC,
    key: i64,
    each: SlotFn<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let Some((d, eq)) = probe_key_datum(pr, key)? else {
            return Ok(());
        };
        scan_probe_keys(pr, s, eq, each, d, &mut [])
    }
}
pub(crate) unsafe fn conn_probe_keys_rs(
    p: &SiftConnProbeC,
    s: &mut SiftConnProbeScanC,
    keys: &[i64],
    each: SlotFn<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let mut vals = Vec::<usize>::with_capacity(keys.len());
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
        scan_probe_keys(p, s, eq, each, 0, &mut vals)
    }
}
pub(crate) unsafe fn conn_probe_close_rs(s: &mut SiftConnProbeScanC) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| sift_pg_col::am::connection_api::sift_ixscan_end((&raw mut s.ix).cast()))?;
        pg::run(|eb| pg::raw::index_close(s.idx.cast(), eb))?;
        pg::run(|eb| pg::raw::table_close(s.heap, eb))
    }
}
/// Whether the parent has a row with `key`.
///
/// # Safety
/// `scan` is open on the live probe `probe`.
pub(crate) unsafe fn has_row(
    probe: &SiftConnProbeC,
    scan: &mut SiftConnProbeScanC,
    key: i64,
) -> Result<bool, SiftError> {
    let mut found = false;
    let mut first = |_| {
        found = true;
        Ok(false)
    };
    unsafe { conn_probe_key_rs(probe, scan, key, &mut first)? };
    Ok(found)
}
