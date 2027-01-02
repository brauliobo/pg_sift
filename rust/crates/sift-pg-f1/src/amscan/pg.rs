pub(super) use crate::abi::consts::UUID_LEN;
use crate::abi::pg_req::{RootOptions, RootPage};
pub(super) use crate::abi::ws::{BT_EQUAL_STRATEGY, SK_ISNULL};
use crate::amscan::ordered::OrdRow;
use crate::amscan::ordered::sift_col_ordered_type;
use crate::amscan::{AmScan, INDEX_MAX_KEYS};
use crate::leaf::pg;
use crate::root::pg_callbacks::rel_meta_info;
pub(super) use crate::scan::{
    SIFT_COLO_NOCHECKS, SIFT_COLO_NOWBUF, SIFT_COLO_POINT_LAZY, SIFT_COLO_POINT_TIDS, SIFT_COLO_POINTS,
};
use crate::store::eng_tbl::sift_col_maint_tick;
use crate::table::col::api::SiftColDef;
pub(super) use crate::track::SIFT_TOMB_LOCK;
use core::ffi::c_int;
use core::ptr::{self, NonNull};
use sift_abi::HostIndexScan;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg_leaf;
pub(super) const SIFT_TOMB_DELETES: i32 = 1;
#[inline]
pub fn status_from_res(res: Result<(), SiftError>, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || res) }
}
#[inline]
pub(super) fn inv_err(msg: &str) -> SiftError {
    SiftError::invariant(msg)
}
pub(super) struct ScanFields<'a> {
    state: *mut core::ffi::c_void,
    pub idx: &'a HostRel,
    snap: Option<&'a sift_abi::HostSnap>,
    pub desc: &'a sift_abi::PgTupleDesc,
    pub nkeys: i32,
    pub want_itup: bool,
    pub is_mvcc: bool,
}
impl<'a> ScanFields<'a> {
    pub fn snapshot(&self) -> Result<&'a sift_abi::HostSnap, SiftError> {
        self.snap.ok_or_else(|| inv_err("missing index scan snapshot"))
    }
    pub fn owner(&self) -> Result<sift_pg_base::pg::PgOwned<'a, AmScan>, SiftError> {
        unsafe { sift_pg_base::pg::PgOwned::from_opaque(self.state) }
    }
}
pub(super) fn scan_fields(scan: &HostIndexScan) -> ScanFields<'_> {
    unsafe {
        let r = pg::scan_fields(scan);
        ScanFields {
            state: (*r.0.cast::<super::ColScanOpaqueC>()).state,
            idx: &*r.1,
            snap: r.2.as_ref(),
            desc: &*r.3,
            nkeys: r.5,
            want_itup: r.6,
            is_mvcc: r.7,
        }
    }
}
pub(super) fn scan_opaque(scan: &HostIndexScan) -> Result<&mut AmScan, SiftError> {
    scan_fields(scan).owner()?.into_mut().ok_or_else(|| inv_err("index scan has ended"))
}
#[inline]
pub(super) fn tdesc_attr(desc: &sift_abi::PgTupleDesc, att_idx: i32, align_off: usize) -> (u32, i32, bool, usize) {
    let natts = unsafe { sift_pg_base::sys::pg_tupdesc_natts(ptr::from_ref(desc).cast()) };
    assert!(att_idx >= 0 && att_idx < natts, "attribute index {att_idx} out of range (natts={natts})");
    let r = pg::att_align_nominal(desc, att_idx, align_off as u64);
    (r.0, r.1, r.2, r.3 as usize)
}
/// Forms an index tuple in the current context: its bytes, and the offset of the values in it.
#[inline]
pub(super) fn form_index_tuple<'a>(
    desc: &sift_abi::PgTupleDesc,
    vals: &[usize],
    nulls: &[bool],
) -> Result<(&'a mut [u8], usize), SiftError> {
    let natts = unsafe { sift_pg_base::sys::pg_tupdesc_natts(ptr::from_ref(desc).cast()) }.max(0) as usize;
    if vals.len() < natts || nulls.len() < natts {
        return Err(SiftError::invariant("index tuple values/nulls shorter than tuple descriptor"));
    }
    unsafe {
        let r = pg::index_form_tuple(desc.as_ptr().cast(), vals.as_ptr().cast(), nulls.as_ptr())?;
        Ok((opt_slice_mut(r.0.cast(), r.2 as usize), r.1 as usize))
    }
}
#[inline]
fn int_key_pg(typid: u32, datum: usize) -> Result<i64, SiftError> {
    let r = pg::int_key(typid, datum as u64)?;
    Ok(r)
}
fn ord_key_put(otype: u32, dst: &mut [u8], key: i64) {
    match otype {
        INT2OID => dst[..2].copy_from_slice(&(key as i16).to_ne_bytes()),
        INT4OID | DATEOID => dst[..4].copy_from_slice(&(key as i32).to_ne_bytes()),
        _ => dst[..8].copy_from_slice(&key.to_ne_bytes()),
    }
}
/// What the relcache holds of an index for a scan: its leaf columns, and for each attribute its first leaf, its
/// number of leaves, whether it is a `name` and whether its strings can be returned.
pub(super) struct RelScanInfo<'a> {
    pub defs: &'a [SiftColDef],
    pub first: &'a [c_int],
    pub nleaves: &'a [c_int],
    pub name: &'a [bool],
    pub ret: &'a [bool],
    pub natts: c_int,
    pub rowkey: bool,
}
impl RelScanInfo<'_> {
    pub(super) fn leaves(&self, att: usize) -> Option<&[SiftColDef]> {
        self.defs.get(*self.first.get(att)? as usize..)?.get(..*self.nleaves.get(att)? as usize)
    }
    pub(super) fn first_leaf(&self, att: usize) -> c_int {
        if self.leaves(att).is_some_and(|leaves| !leaves.is_empty()) { self.first[att] } else { -1 }
    }
}
#[inline]
pub(super) fn col_rel_scan_info(index: &HostRel) -> Result<RelScanInfo<'_>, SiftError> {
    unsafe {
        let r = pg_leaf!(RootOptions; i32s_0: 4, p0: index.as_ptr()).try_run()?;
        let n = r.i32s_2.max(0) as usize + 1;
        Ok(RelScanInfo {
            defs: opt_slice(r.p1.cast(), r.i32s_3.max(0) as usize),
            first: opt_slice(r.p2.cast(), n),
            nleaves: opt_slice(r.p3.cast(), n),
            name: opt_slice(r.p4.cast(), n),
            ret: opt_slice(r.p5.cast(), n),
            natts: r.i32s_2,
            rowkey: r.b0,
        })
    }
}
pub(crate) fn gbuf_register() {
    {
        let _ = pg::scan_cache_register();
    };
}
pub(crate) fn noskip_enabled() -> bool {
    pg::no_skip()
}
pub(crate) fn gdead_stat_add(delta: u64) {
    let _ = pg::count_dead(delta);
}
/// The condition of an ordered pair scan on its first column.
pub(super) enum PairKey {
    All,
    Null,
    Value(i64),
}
/// The index tuples an ordered scan returns, whose values it overwrites in place.
pub(super) struct OrdTuples {
    key: NonNull<[u8]>,
    null: NonNull<[u8]>,
    otype: u32,
    gtype: u32,
    koff: usize,
    goff: usize,
    goffn: usize,
    pair: bool,
}
impl OrdTuples {
    /// # Safety
    /// The context current now outlives the tuples.
    pub(super) fn form(scan: &HostIndexScan, pair: bool) -> Result<Self, SiftError> {
        let desc = scan_fields(scan).desc;
        // SAFETY: an ordered scan has these attributes.
        let (otype, attlen, _, _) = tdesc_attr(desc, i32::from(pair), 0);
        let mut vals = [0usize; INDEX_MAX_KEYS];
        let mut nulls = [true; INDEX_MAX_KEYS];
        let probe: i64 = 0x0102_0304_0506_0708;
        let gprobe: i64 = 0x1112_1314_1516_1718;
        let group = pair.then(|| {
            // SAFETY: a pair scan has two attributes.
            let (gtype, gattlen, _, _) = tdesc_attr(desc, 0, 0);
            nulls[0] = false;
            vals[0] = sift_abi::datum::from_int(gtype, gprobe);
            (gtype, gattlen)
        });
        // SAFETY: the arrays cover every key, and the caller keeps the context.
        let (ntup, goffn) = form_index_tuple(desc, &vals, &nulls)?;
        let key = usize::from(pair);
        nulls[key] = false;
        vals[key] = sift_abi::datum::from_int(otype, probe);
        // SAFETY: as above.
        let (ktup, start) = form_index_tuple(desc, &vals, &nulls)?;
        let koff = match group {
            // SAFETY: the second attribute follows the first.
            Some((_, len)) => tdesc_attr(desc, 1, start + len as usize).3,
            None => start,
        };
        let mut chk = ktup.to_vec();
        chk[start..koff + attlen as usize].fill(0);
        if let Some((gtype, _)) = group {
            ord_key_put(gtype, &mut chk[start..], gprobe);
        }
        ord_key_put(otype, &mut chk[koff..], probe);
        if *ktup != *chk {
            return Err(inv_err(if pair {
                "the index tuple of an ordered pair scan has its values elsewhere"
            } else {
                "the index tuple of an ordered scan has its first value elsewhere"
            }));
        }
        Ok(Self {
            key: NonNull::from(ktup),
            null: NonNull::from(ntup),
            otype,
            gtype: group.map_or(0, |g| g.0),
            koff,
            goff: if pair { start } else { 0 },
            goffn: if pair { goffn } else { 0 },
            pair,
        })
    }
    /// Makes the tuple of one row the returned one of `scan`.
    pub(super) fn fill(&mut self, scan: &HostIndexScan, g: i64, key: i64, isnull: bool, tid: &CItemPointerData) {
        // SAFETY: the tuples live in the context of the scan, and no one else borrows them.
        let t = unsafe { if isnull { self.null.as_mut() } else { self.key.as_mut() } };
        if !isnull {
            ord_key_put(self.otype, &mut t[self.koff..], key);
        }
        if self.pair {
            ord_key_put(self.gtype, &mut t[if isnull { self.goffn } else { self.goff }..], g);
        }
        let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
        // SAFETY: the tuple matches the descriptor of the scan.
        unsafe {
            let _ = pg::scan_tuple(
                scan,
                blk,
                u32::from(tid.ip_posid),
                false,
                true,
                t.as_mut_ptr().cast::<sift_pg_sys::pg::IndexTupleData>().as_mut(),
            );
        }
    }
    pub(super) fn pair_key(&self, scan: &HostIndexScan) -> Result<PairKey, SiftError> {
        let nkeys = scan_fields(scan).nkeys;
        if nkeys <= 0 {
            return Ok(PairKey::All);
        }
        // SAFETY: the scan has a first key.
        let (attno, strat, flags, arg) = pg::sk_argument(scan, 0);
        if nkeys != 1 || attno != 1 || strat != BT_EQUAL_STRATEGY as i32 || (flags & !SK_ISNULL as i32) != 0 {
            return Err(inv_err("an ordered pair scan with a condition that is not g = value"));
        }
        if (flags & SK_ISNULL as i32) != 0 {
            return Ok(PairKey::Null);
        }
        Ok(PairKey::Value(int_key_pg(self.gtype, arg as usize)?))
    }
}
pub(crate) fn ord_open_heap_first_pg_try(scan: &HostIndexScan, so: &mut AmScan) -> Result<(), SiftError> {
    {
        let idx = scan_fields(scan).idx;
        let rm = rel_meta_info(idx)?;
        so.open_heap(rm.indrelid)?;
        if so.first.is_empty() {
            so.first.extend_from_slice(col_rel_scan_info(idx)?.first);
        }
        Ok(())
    }
}
pub(super) fn fetch_heap_tuple(
    so: &mut AmScan,
    snap: &sift_abi::HostSnap,
    tid: &CItemPointerData,
) -> Result<bool, SiftError> {
    unsafe {
        if so.fetch.is_null() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(so.cxt);
            let res = (|| -> Result<(), SiftError> {
                let rf = pg_leaf!(RootPage; i32s_0: 8, p0: so.heap()?.as_ptr()).try_run()?;
                so.fetch = rf.p1;
                let rs = pg_leaf!(RootPage; i32s_0: 8, p0: so.heap()?.as_ptr(), b1: true).try_run()?;
                so.slot = rs.p1.cast();
                Ok(())
            })();
            drop(_old_mcxt);
            res?;
        }
        let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
        let req = pg_leaf!(RootPage; i32s_0: 9, p0: so.fetch, p1: snap.as_ptr(), p2: so.slot, u32s_0: blk, u32s_1: u32::from(tid.ip_posid)).try_run()?;
        Ok(req.b0)
    }
}
/// The key the heap has at `tid`, `Some(None)` for NULL, or `None` when the row is not visible in the group `gcur`.
pub(super) fn ord_heap_key_pg_try(
    scan: &HostIndexScan,
    so: &mut AmScan,
    tuples: &OrdTuples,
    gcur: i64,
    t: &CItemPointerData,
) -> Result<Option<Option<i64>>, SiftError> {
    // SAFETY: `so` is the state of `scan`, and the attributes are the key columns of its index.
    unsafe {
        let fields = scan_fields(scan);
        let snap = fields.snapshot()?;
        let idx = fields.idx;
        let rm = rel_meta_info(idx)?;
        if !fetch_heap_tuple(so, snap, t)? {
            return Ok(None);
        }
        if tuples.pair {
            let att0 = (rm.indkey[0]) as i32;
            let mut rg = pg_leaf!(RootPage; i32s_0: 10, p0:  so.slot , i32s_2: att0);
            rg.try_call()?;
            if rg.b0 || int_key_pg(tuples.gtype, rg.u64s_0 as usize)? != gcur {
                return Ok(None);
            }
        }
        let att = (rm.indkey[usize::from(tuples.pair)]) as i32;
        let rg = pg_leaf!(RootPage; i32s_0: 10, p0:  so.slot , i32s_2: att).try_run()?;
        Ok(Some(if rg.b0 { None } else { Some(int_key_pg(tuples.otype, rg.u64s_0 as usize)?) }))
    }
}
pub(crate) fn ord_work_mem_kb() -> usize {
    let r = pg::col_am_oid().unwrap_or_default();
    r.0 as usize
}
pub(crate) fn ord_spill_visit() {
    {
        let _ = pg::scan_phase_visit();
    };
}
/// The tuplesort an ordered scan moves to when its arrays pass the budget.
pub(super) struct OrdSort {
    state: NonNull<sift_pg_base::sys::pg::Tuplesortstate>,
    put: NonNull<sift_abi::HostSlot>,
    get: NonNull<sift_abi::HostSlot>,
}
impl OrdSort {
    pub(super) fn begin(cx: &HostMemCtx, desc: bool, pair: bool, mem_kb: usize) -> Result<Self, SiftError> {
        // SAFETY: the context is live, and the sort and its slots are new.
        let r = pg::ord_sort_create(desc, pair, cx, mem_kb as u64)?;
        match (NonNull::new(r.2.cast()), NonNull::new(r.0.cast()), NonNull::new(r.1.cast())) {
            (Some(state), Some(put), Some(get)) => Ok(Self { state, put, get }),
            _ => Err(inv_err("an ordered scan sort without its slots")),
        }
    }
    pub(super) fn put(&mut self, row: OrdRow) -> Result<(), SiftError> {
        let (put, state) = (self.put.as_ptr().cast(), self.state.as_ptr().cast());
        // SAFETY: the sort takes rows through its slot.
        unsafe { pg::ord_sort_put(&*put, row.g, row.k, row.tid, row.knull, &mut *state) }
    }
    pub(super) fn perform(&mut self) -> Result<(), SiftError> {
        // SAFETY: the sort is open.
        unsafe { sift_pg_base::pg::tuplesort_performsort(&mut *self.state.as_ptr().cast()) }
    }
    pub(super) fn next(&mut self) -> Result<Option<OrdRow>, SiftError> {
        // SAFETY: the sort is performed.
        let r = unsafe { pg::ord_sort_next(self.get.as_ref(), self.state.as_mut())? };
        Ok(r.0.then_some(OrdRow { g: r.1, knull: r.2, k: r.3, tid: r.4 }))
    }
    pub(super) fn end(self) -> Result<(), SiftError> {
        let mut put = pg_leaf!(RootPage; i32s_0: 7, p0: self.put.as_ptr(), b1: true);
        let mut get = pg_leaf!(RootPage; i32s_0: 7, p0: self.get.as_ptr(), b1: true);
        // SAFETY: the sort and its slots end once.
        unsafe {
            let r0 = sift_pg_base::pg::tuplesort_end(self.state.cast());
            let r1 = put.try_call();
            let r2 = get.try_call();
            r0.and(r1).and(r2)
        }
    }
}
pub(crate) fn ord_check_open_pg_try(scan: &HostIndexScan, ordpair: bool) -> Result<(), SiftError> {
    let crate::amscan::pg::ScanFields { desc, nkeys, .. } = scan_fields(scan);
    let (typid, _, _, _) = tdesc_attr(desc, 0, 0);
    if !((nkeys == 0 || (ordpair && nkeys == 1)) && sift_col_ordered_type(typid)) {
        return Err(inv_err("an ordered scan with an index condition or a column it cannot order"));
    }
    Ok(())
}
pub(crate) fn ord_want_itup(scan: &HostIndexScan) -> bool {
    scan_fields(scan).want_itup
}
pub(crate) fn ord_index_rel(scan: &HostIndexScan) -> &HostRel {
    scan_fields(scan).idx
}
pub(crate) fn ord_snapshot(scan: &HostIndexScan) -> Result<&sift_abi::HostSnap, SiftError> {
    scan_fields(scan).snapshot()
}
pub(crate) fn fetch_end_pg(so: &mut AmScan) -> Result<(), SiftError> {
    unsafe {
        let r1 = if !so.slot.is_null() {
            let mut r = pg_leaf!(RootPage; i32s_0: 7, p0: so.slot, b1: true);
            so.slot = ptr::null_mut();
            r.try_call()
        } else {
            Ok(())
        };
        let r2 = if !so.fetch.is_null() {
            let mut r = pg_leaf!(RootPage; i32s_0: 7, p0: so.fetch, b0: true);
            so.fetch = ptr::null_mut();
            r.try_call()
        } else {
            Ok(())
        };
        r1.and(r2)
    }
}
pub(crate) fn amrescan_copy_keys(scan: &HostIndexScan, keys: &[sift_pg_base::sys::pg::ScanKeyData]) {
    let keys = if keys.is_empty() { ptr::null_mut() } else { keys.as_ptr().cast_mut().cast() };
    unsafe { pg::scan_keys(scan.as_ptr(), keys) };
}
pub(crate) fn amendscan_finish_pg_try(scan: &HostIndexScan, so: &mut AmScan, dirty_rows: i64) -> Result<(), SiftError> {
    unsafe {
        let idx = scan_fields(scan).idx;
        let rm = rel_meta_info(idx)?;
        {
            let (scx, cxt) = (so.scx, so.cxt);
            so.close_heap();
            let r1 = crate::pg::mcxt::host_mcxt_delete(scx);
            let r2 = crate::pg::mcxt::host_mcxt_delete(cxt);
            sift_col_maint_tick(rm.oid, dirty_rows);
            r1.and(r2)?;
        }
        Ok(())
    }
}
