use crate::consts::{SIFT_CARD_MAX_PREDS, SIFT_CSTAT_HAS_NDV};
use crate::leaf::preaggregate;

use crate::stats::card_mstats::{CSiftCardJoint, F2ColCardStats};

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::acc::Acc;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec};
use sift_pg_base::abi::consts_shared::SIFT_MEM_HARD;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::leaf::primitives;
pub(super) fn all_rows_sel(n: u16) -> CSiftBatchSel {
    let mut bs: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
    bs.n_raw = n;
    bs.n_active = n;
    bs.all_active = true;
    for r in 0..usize::from(n) {
        bs.mask[r >> 6] |= 1u64 << (r & 63);
    }
    bs
}
#[derive(Default, Debug)]
pub(crate) struct GranuleHeader {
    record: *mut c_void,
    header: *const c_void,
}
impl Drop for GranuleHeader {
    fn drop(&mut self) {
        unsafe { crate::common::host_free_ptr(self.record) }
    }
}
impl GranuleHeader {
    pub(crate) fn no_overflow(&mut self, o: &GranuleOffer<'_>, phys: c_int) -> Result<bool, SiftError> {
        unsafe {
            if self.header.is_null() {
                let mut oa = preaggregate::Rel1064::new(4, core::ptr::from_ref(o.record()).cast_mut().cast());
                pg_try(|eb| oa.call(eb))?;
                let mut op = preaggregate::LazyGranuleOpenDesc::new(oa.oid0, oa.arg0.cast(), oa.arg1.cast(), oa.arg2);
                pg_try(|eb| op.call(eb))?;
                self.record = op.arg0.cast();
                self.header = op.arg1;
            }
            Ok(!super::preagg_direct::chunks_has_overflow(self.header.cast::<sift_abi::PgNode>().as_ref(), phys))
        }
    }
}
pub(crate) fn sift_f2e_pg_part_gran_nrows(
    rel: &HostRel,
    part: &sift_abi::handles::SiftPart,
    dir_io: &mut *const c_void,
    g: u32,
) -> Result<u32, SiftError> {
    unsafe {
        let mut dir = *dir_io;
        if dir.is_null() {
            let mut a = preaggregate::PartGranuleDir::new(rel.as_ptr().cast(), ptr::from_ref(part).cast_mut().cast());
            pg_try(|eb| a.call(eb))?;
            if a.arg0.is_null() {
                return Ok(0);
            }
            dir = a.arg0.cast();
            *dir_io = dir;
        }
        let gu = g as usize;
        let dir_p: *const CSiftGranuleDesc = dir.cast();
        Ok(u32::from(opt_slice(dir_p, gu + 1)[gu].nrows))
    }
}
pub(crate) fn sift_f2e_pg_elem_eval_one(
    eev: &mut sift_abi::handles::SiftAggElemEval,
    ev1: &CSiftVec,
    keep: &mut [u64],
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval(
                sift_pg_base::pg::borrow::PgRef::from_raw(ptr::from_mut(eev).cast()),
                sift_pg_base::pg::borrow::PgRef::from_raw(ptr::from_ref(ev1).cast_mut().cast()),
                0,
                1,
                None,
                sift_pg_base::pg::borrow::PgRef::from_raw(keep.as_mut_ptr().cast()),
            );
        })
    }
}
pub(crate) fn sift_f2e_pg_group_merge_count<G>(group: &mut G, count: u32) -> Result<(), SiftError> {
    let acc = Acc { n: i64::from(count), ..Acc::default() };
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_exec::abi::entry::sift_agg_group_merge_cells(
                ptr::from_mut(group).cast(),
                ptr::null(),
                &raw const acc,
                1,
            );
        })
    }
}
pub(crate) unsafe fn sift_f2e_pg_pin_range_zone(
    rel: *mut HostRel,
    pin: *mut c_void,
    g: u32,
    leaf: c_int,
    range_type: u32,
    nvalues_out: &mut u32,
    min_out: &mut [i64],
    max_out: &mut [i64],
) -> Result<bool, SiftError> {
    let mut a = preaggregate::F2PinRangeZone::new(7, g, range_type, leaf, rel.cast(), pin.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    if !a.flag0 {
        return Ok(false);
    }
    *nvalues_out = a.oid0;
    {
        let min_sl = &mut *min_out;
        min_sl[0] = a.number0;
        min_sl[1] = a.number1;
        let max_sl = &mut *max_out;
        max_sl[0] = a.number2;
        max_sl[1] = a.number3;
    }
    Ok(true)
}
pub(crate) unsafe fn sift_f2e_pg_pin_zones(
    rel: *mut HostRel,
    pin: *mut c_void,
    leaf: c_int,
) -> Result<*const SiftZone, SiftError> {
    let mut a = preaggregate::F2PinZones::new(leaf, rel.cast(), pin.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
/// Memory for rows that a scan keeps, counted against `work_mem`.
#[derive(Debug)]
pub(crate) struct RowMemory(*mut c_void);

impl RowMemory {
    pub(crate) fn new() -> Result<Self, SiftError> {
        let mut a = primitives::MemInit38::default();
        pg_try(|eb| unsafe { a.call(eb) })?;
        Ok(Self(a.arg0.cast()))
    }

    pub(crate) fn would_exceed(&self, extra: usize) -> bool {
        // SAFETY: `new` made the memory, and it lives until `end`.
        unsafe { primitives::MemWouldExceed::new(self.0.cast(), extra as u64).query().flag0 }
    }

    pub(crate) fn alloc(&self, bytes: usize) -> Result<*mut c_void, SiftError> {
        let mut a = primitives::MemAlloc::new(self.0.cast(), bytes as u64);
        // SAFETY: as in `would_exceed`.
        pg_try(|eb| unsafe { a.call(eb) })?;
        Ok(a.arg0.cast())
    }

    pub(crate) fn is_full(&self) -> bool {
        // SAFETY: as in `would_exceed`.
        unsafe { primitives::MemPressure::new(4, self.0.cast(), true).query().oid0 == SIFT_MEM_HARD as u32 }
    }

    /// Frees the memory with all rows in it.
    pub(crate) fn end(self) {
        // SAFETY: as in `would_exceed`.
        let _ = unsafe { primitives::MemEnd39::new(self.0.cast()).query() };
    }
}
#[repr(C)]
pub(crate) struct CSiftCardStatsViewPrefix {
    total_live_rows: u64,
    total_granules: u64,
    total_bytes: u64,
    ncols: u32,
    nparts: u32,
    nfiles: u32,
    n_sample: u32,
    has_l0: bool,
    rows_from_pg: bool,
    cols: *const F2ColCardStats,
    parts: *const c_void,
    sample: *const c_void,
    sample_zones: *const c_void,
    col_zones: *const c_void,
    ensure_col: *const c_void,
    scope: *const c_void,
    n_scope: u32,
    scope_total_rows: u64,
    joints: *const CSiftCardJoint,
    n_joints: u32,
}
pub(crate) unsafe fn sift_f2e_pg_granule_cell_inputs(
    view_p: *const CSiftCardStatsViewPrefix,
    ix_p: *const c_void,
    spec_p: *const CSiftAggSpec,
    total_live_out: &mut u64,
    nkeys_out: &mut c_int,
    leaves_out: &mut [u16],
    ndvs_out: &mut [f64],
    n_out: &mut c_int,
    joints_out: &mut *const CSiftCardJoint,
    njoints_out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let view = if view_p.is_null() { None } else { Some(&*view_p.cast::<CSiftCardStatsViewPrefix>()) };
        let spec = if spec_p.is_null() { None } else { Some(&*spec_p.cast::<CSiftAggSpec>()) };
        *total_live_out = view.map_or(0, |v| v.total_live_rows);
        *nkeys_out = spec.map_or(0, |s| s.keys.count());
        *n_out = 0;
        *joints_out = view.map_or(ptr::null(), |v| v.joints);
        *njoints_out = view.map_or(0, |v| v.n_joints);
        let (Some(v), Some(sp)) = (view, spec) else {
            return Ok(());
        };
        if sp.keys.count() == 0 || ix_p.is_null() || v.total_live_rows == 0 {
            return Ok(());
        }
        let ix_m = ix_p.cast_mut();
        let view_m = view_p.cast_mut();
        let leaves_sl = &mut *leaves_out;
        let ndvs_sl = &mut *ndvs_out;
        let keys_sp = &*sp.keys;
        let mut nk = 0usize;
        for key in keys_sp {
            if nk >= SIFT_CARD_MAX_PREDS {
                break;
            }
            let mut leaf = -1i32;
            if key.jleaf > 0 {
                leaf = key.jleaf - 1;
            } else if key.attno > 0 {
                let mut ix_a = preaggregate::AggCardLeaf::new(15, true, ptr::null_mut(), ix_m.cast());
                pg_try(|eb| ix_a.call(eb))?;
                let keys: *const i16 = ix_a.arg0.cast();
                let ncols_ix = ix_a.index2.max(0) as usize;
                for (c, &katt) in (opt_slice(keys, ncols_ix)).iter().enumerate() {
                    if i32::from(katt) == i32::from(key.attno) {
                        let mut cl = preaggregate::AggCardLeaf {
                            oid0: 15,
                            index0: c as c_int,
                            arg0: ptr::null_mut(),
                            arg1: ix_m.cast(),
                            ..Default::default()
                        };
                        pg_try(|eb| cl.call(eb))?;
                        leaf = cl.index0;
                        break;
                    }
                }
            }
            if leaf >= 0 && (leaf as u32) < v.ncols {
                let mut ca = preaggregate::AggCardLeaf {
                    oid0: 15,
                    oid1: leaf as u32,
                    arg0: ptr::null_mut(),
                    arg1: ix_m.cast(),
                    arg2: view_m.cast(),
                    ..Default::default()
                };
                pg_try(|eb| ca.call(eb))?;
                if !ca.arg0.is_null() {
                    let cs = &*ca.arg0.cast::<F2ColCardStats>();
                    if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 {
                        leaves_sl[nk] = leaf as u16;
                        ndvs_sl[nk] = cs.ndv_est;
                        nk += 1;
                    }
                }
            }
        }
        *n_out = nk as c_int;
        Ok(())
    }
}
