//! Second half of flat `sift_f2cv_pg_op` wrappers (Xform, Vacuum, Drop, and
//! testing hooks), split out of `f2cv_op.rs` to stay under the 1,000-line ceiling.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
#[cfg(feature = "testing")]
use core::mem::zeroed;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::f2d_storage_ffi::abi_structs::{CSiftF2Store, CSiftManifestRead, CSiftPartitionEntry};
#[cfg(feature = "testing")]
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartSpec};

use super::f2cv_op::{CF2CvOp, cv_op, sift_f2c_rel_is_table, sift_f2cv_pg_op};
use super::vac_maint_api::CSiftMaintClaim;

unsafe extern "C" {

    #[cfg(feature = "testing")]
    static sift_test_manifest_dir_visits: u64;
    #[cfg(feature = "testing")]
    static mut sift_test_compact_delete: c_int;
    #[cfg(feature = "testing")]
    static sift_test_compact_delete_xid: bool;
    static sift_dead_rewrite_pct: c_int;

    pub(crate) fn list_free(list: *mut c_void);
    fn VacuumUpdateCosts();
    #[cfg(feature = "testing")]
    fn GetCurrentTransactionId() -> u32;
}

#[inline]
unsafe fn sift_manifest_read_range(
    rel: *mut c_void,
    lo: *const u8,
    hi: *const u8,
) -> CSiftManifestRead {
    unsafe {
        crate::f2::storage::compact::exec_core::drop_api::sift_manifest_read_range(rel, lo, hi)
    }
}

#[cfg(feature = "testing")]
#[inline]
unsafe fn sift_manifest_read_parts(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    np: *mut c_int,
) -> *mut CSiftPartDesc {
    unsafe {
        crate::f2::storage::compact::exec_core::drop_api::sift_manifest_read_parts(rel, e, np)
    }
}

#[inline]
unsafe fn sift_f2st_phase_visit(which: c_int) {
    unsafe { crate::f2::storage::abi::sift_f2st_phase_visit(which) };
}

#[allow(non_snake_case)]
#[inline]
unsafe fn initStringInfo(si: *mut c_void) {
    unsafe { crate::pg::externs::initStringInfo(si) };
}

#[inline]
unsafe fn sift_col_meta_read(rel: *mut c_void) -> SiftColMetaPageData {
    unsafe { crate::f2::storage::root::rel::meta_ops::sift_col_meta_read(rel) }
}

#[inline]
unsafe fn sift_put_cc_ints(
    si: *mut c_void,
    codes: *const i64,
    n: c_int,
    opt: *const c_void,
) -> c_int {
    unsafe { crate::r3_col_ffi::gran_tramps::sift_put_cc_ints(si, codes, n, opt) }
}

#[inline]
unsafe fn sift_derived_has_preagg(rel: *mut c_void) -> bool {
    unsafe { crate::f2::preagg::pdl_pg::derived_bind::sift_derived_has_preagg(rel) }
}

#[inline]
unsafe fn sift_derived_base_oid(heap: *mut c_void, idx_oid: u32) -> u32 {
    unsafe { crate::f2::preagg::pdl_pg::derived_bind::sift_derived_base_oid(heap, idx_oid) }
}

#[inline]
unsafe fn sift_try_index_open_nowait(oid: u32, lockmode: c_int, busy: *mut bool) -> *mut c_void {
    unsafe { crate::sys::crt::host::sql_misc::sift_try_index_open_nowait(oid, lockmode, busy) }
}

#[inline]
unsafe fn sift_preagg_index_granularity(idx: *mut c_void) -> c_int {
    unsafe { crate::f2::preagg::pdl_pg::preagg_core::sift_preagg_index_granularity(idx) }
}

#[repr(C)]
struct CCacheCounts {
    hits: AtomicU64,
    misses: AtomicU64,
}

static ROOT_CACHE_COUNTS: CCacheCounts = CCacheCounts {
    hits: AtomicU64::new(0),
    misses: AtomicU64::new(0),
};

#[repr(transparent)]
struct SyncCacheKind(crate::r3_core_ffi::cachebudget::CCacheKind);
// SAFETY: `CCacheKind` holds only static C string, atomic counts pointer, and fn pointers.
unsafe impl Sync for SyncCacheKind {}
unsafe impl Send for SyncCacheKind {}

static ROOT_CACHE_KIND: OnceLock<SyncCacheKind> = OnceLock::new();

pub(crate) unsafe fn sift_f2c_stringinfo_init<T>(si: *mut T) {
    unsafe { initStringInfo(si.cast()) };
}

pub(crate) unsafe fn sift_f2c_hyb_put_cc_ints(
    codes: *const i64,
    n: c_int,
    alg: c_int,
    len_out: *mut u64,
) -> *mut u8 {
    #[repr(C)]
    struct CStringInfo {
        data: *mut u8,
        len: c_int,
        maxlen: c_int,
        cursor: c_int,
    }
    #[repr(C)]
    struct CChunkOpts {
        tier: c_int,
        alg: c_int,
        cdict: *const c_void,
    }
    let mut out = CStringInfo {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
    };
    let opt = CChunkOpts {
        tier: 3, // SIFT_TIER_COLD_L2
        alg,
        cdict: ptr::null(),
    };
    unsafe {
        sift_f2c_stringinfo_init(&mut out);
        sift_put_cc_ints((&raw mut out).cast(), codes, n, (&raw const opt).cast());
        *len_out = out.len as u64;
    }
    out.data
}

pub(crate) unsafe fn sift_f2c_hyb_copy_preagg_plan(
    pa: *mut u8,
    pp0: *const c_void,
    decl: *const c_void,
    nc: c_int,
    extrema: bool,
) {
    let mut a = CF2CvOp {
        p0: pa.cast(),
        p1: pp0.cast_mut(),
        p2: decl.cast_mut(),
        n0: 6,
        n1: nc,
        b0: extrema,
        ..Default::default()
    };
    unsafe { cv_op(10, &mut a) };
}

pub(crate) unsafe fn sift_xform_pg_has_scope_dep(rel: *mut c_void) -> bool {
    unsafe {
        let sc = crate::f2b_scope_ffi::scope_lineage_api::sift_f2s_scope_dependents(rel);
        let has = !sc.is_null();
        if has {
            list_free(sc);
        }
        has
    }
}

pub(crate) unsafe fn sift_xform_pg_cache_register(
    o: unsafe extern "C" fn(*mut c_void) -> u64,
    e: unsafe extern "C" fn(*mut c_void) -> bool,
    b: unsafe extern "C" fn(*mut c_void) -> usize,
) {
    let kind = ROOT_CACHE_KIND.get_or_init(|| {
        SyncCacheKind(crate::r3_core_ffi::cachebudget::CCacheKind {
            name: c"transform_root".as_ptr(),
            oldest: Some(o),
            evict_one: Some(e),
            evict_all: None,
            counts: (&raw const ROOT_CACHE_COUNTS).cast_mut().cast(),
            bytes: Some(b),
            ctx: ptr::null_mut(),
        })
    });
    unsafe { crate::r3_core_ffi::cachebudget_evict::sift_cache_register(&kind.0) };
}

pub(crate) unsafe fn sift_xform_pg_cache_counted(hit: bool) {
    if hit {
        ROOT_CACHE_COUNTS.hits.fetch_add(1, Ordering::Relaxed);
    } else {
        ROOT_CACHE_COUNTS.misses.fetch_add(1, Ordering::Relaxed);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_has_preagg(rel: *mut c_void) -> bool {
    unsafe {
        if !sift_f2c_rel_is_table(rel) {
            return sift_derived_has_preagg(rel);
        }
        let mut a = CF2CvOp {
            p0: rel,
            n0: 4,
            ..Default::default()
        };
        cv_op(11, &mut a);
        let preagg_am = a.u0 as u32;
        let mut idx_op = crate::f2_storage::store::types::CStorePgOp {
            p0: rel,
            ..Default::default()
        };
        let _ = crate::f2_storage::store::types::store_op_c(4, &mut idx_op);
        let oids_p = idx_op.p1.cast::<u32>();
        let n = idx_op.n0.max(0) as usize;
        let mut found = false;
        for i in 0..n {
            let mut q = CF2CvOp {
                u0: u64::from(*oids_p.add(i)),
                n0: 5,
                ..Default::default()
            };
            cv_op(11, &mut q);
            if q.u1 as u32 == preagg_am {
                found = true;
                break;
            }
        }
        if !oids_p.is_null() {
            crate::c_host::sift_host_free(oids_p.cast());
        }
        found
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_preagg_caps(
    rel: *mut c_void,
    need_str_dicts: *mut bool,
    granule_only: *mut bool,
) {
    unsafe {
        let mut a = CF2CvOp {
            p0: rel,
            n0: 4,
            ..Default::default()
        };
        cv_op(11, &mut a);
        let heap = a.p1;
        let preagg_am = a.u0 as u32;
        let baseoid = a.u1 as u32;
        let is_index = a.b0;
        let mut idx_op = crate::f2_storage::store::types::CStorePgOp {
            p0: heap,
            ..Default::default()
        };
        let _ = crate::f2_storage::store::types::store_op_c(4, &mut idx_op);
        let oids_p = idx_op.p1.cast::<u32>();
        let n = idx_op.n0.max(0) as usize;
        let mut needs = false;
        let mut gonly = true;
        let mut found = false;
        for i in 0..n {
            let oid = *oids_p.add(i);
            let mut q = CF2CvOp {
                u0: u64::from(oid),
                n0: 5,
                ..Default::default()
            };
            cv_op(11, &mut q);
            if q.u1 as u32 != preagg_am || (is_index && sift_derived_base_oid(heap, oid) != baseoid)
            {
                continue;
            }
            let mut busy = false;
            let idx = sift_try_index_open_nowait(oid, 1, &mut busy);
            if idx.is_null() {
                if busy {
                    found = true;
                    gonly = false;
                    needs = true;
                }
                continue;
            }
            found = true;
            if sift_preagg_index_granularity(idx) != 1 {
                gonly = false;
            }
            if !needs {
                sift_f2st_phase_visit(6);
                let mut chk = CF2CvOp {
                    p0: idx,
                    n0: 6,
                    ..Default::default()
                };
                cv_op(11, &mut chk);
                if chk.b0 {
                    needs = true;
                }
            }
            let mut cl = crate::f2_storage::store::types::CStorePgOp {
                p0: idx,
                n0: 1,
                ..Default::default()
            };
            let _ = crate::f2_storage::store::types::store_op_c(1, &mut cl);
        }
        if !oids_p.is_null() {
            crate::c_host::sift_host_free(oids_p.cast());
        }
        if is_index {
            let mut cl = crate::f2_storage::store::types::CStorePgOp {
                p0: heap,
                n0: 3,
                ..Default::default()
            };
            let _ = crate::f2_storage::store::types::store_op_c(1, &mut cl);
        }
        if !need_str_dicts.is_null() {
            *need_str_dicts = needs;
        }
        if !granule_only.is_null() {
            *granule_only = found && gonly;
        }
    }
}

pub(crate) unsafe fn sift_f2v_vm_bounds(heap: *mut c_void, nb: *mut u32, nvm: *mut u32) -> bool {
    let mut a = CF2CvOp {
        p0: heap,
        n0: 0,
        ..Default::default()
    };
    unsafe {
        cv_op(12, &mut a);
        *nb = a.u0 as u32;
        *nvm = a.u1 as u32;
    }
    a.b0
}

pub(crate) unsafe fn sift_f2v_vm_read_page(heap: *mut c_void, blk: u32, words: *mut u64) {
    let mut a = CF2CvOp {
        p0: heap,
        p1: words.cast(),
        u0: u64::from(blk),
        n0: 1,
        ..Default::default()
    };
    unsafe { cv_op(12, &mut a) };
}

pub(crate) unsafe fn sift_f2v_stat_add(stat: c_int, delta: i64) {
    let mut a = CF2CvOp {
        n0: 2,
        n1: stat,
        i0: delta,
        ..Default::default()
    };
    unsafe { cv_op(12, &mut a) };
}

pub(crate) unsafe fn sift_f2v_drop_finish_stats(rel: *mut c_void, store: *const CSiftF2Store) {
    unsafe {
        if (*store).opts.vacuum_truncate {
            let _ = crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_tail_shrink(rel, false);
        }
        let m = sift_col_meta_read(rel);
        let mut a = CF2CvOp {
            p0: rel,
            u0: m.total_rows.saturating_sub(m.total_dead),
            u1: m.total_dead,
            n0: 3,
            ..Default::default()
        };
        cv_op(12, &mut a);
    }
}

pub(crate) unsafe fn sift_f2v_drop_dsm_wide_fail() {
    let mut a = CF2CvOp {
        n0: 4,
        ..Default::default()
    };
    unsafe { cv_op(12, &mut a) };
}

pub(crate) unsafe fn sift_f2v_req_check(rel: *mut c_void, kind: c_int) -> c_int {
    let mut a = CF2CvOp {
        p0: rel,
        n0: 5,
        n1: kind,
        ..Default::default()
    };
    unsafe { cv_op(12, &mut a) };
    a.n2
}

pub(crate) unsafe fn sift_f2v_index_delta_fold(mode: c_int) -> c_int {
    let mut a = CF2CvOp {
        n0: 6,
        n1: mode,
        ..Default::default()
    };
    unsafe { cv_op(12, &mut a) };
    a.n2
}

pub(crate) unsafe fn sift_f2v_limits_cd_fold(mp: *mut u32, fb: *mut u64, lm: *mut u32) {
    let mut a = CF2CvOp {
        n0: 7,
        ..Default::default()
    };
    unsafe {
        cv_op(12, &mut a);
        *mp = a.u0 as u32;
        *fb = a.u1;
        *lm = a.u2 as u32;
    }
}

#[repr(C)]
struct CSiftU64Set {
    key: *mut u64,
    used: *mut u64,
    mask: u64,
    n: u64,
    cxt: *mut c_void,
    stack_key: [u64; 128],
    stack_used: [u64; 2],
}

pub(crate) unsafe fn sift_f2v_finish_sweep_u64set(
    relid: u32,
    entries: *const CSiftPartitionEntry,
    done: *const u32,
    ndone: c_int,
) {
    let count = ndone.max(0) as usize;
    if count > 0 {
        let mut cap = 128usize;
        while cap / 2 < count {
            cap *= 2;
        }
        let mask = (cap - 1) as u64;
        let mut keys = vec![0u64; cap];
        let mut used = vec![0u64; cap / 64];
        let mut n_unique = 0u64;
        for i in 0..count {
            let idx = unsafe { *done.add(i) } as usize;
            let k = unsafe { (*entries.add(idx)).part_id };
            let h = k.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut p = ((h ^ (h >> 32)) & mask) as usize;
            loop {
                let bit = 1u64 << (p % 64);
                if (used[p / 64] & bit) == 0 {
                    used[p / 64] |= bit;
                    keys[p] = k;
                    n_unique += 1;
                    break;
                }
                if keys[p] == k {
                    break;
                }
                p = (p + 1) & (mask as usize);
            }
        }
        let fin = CSiftU64Set {
            key: keys.as_mut_ptr(),
            used: used.as_mut_ptr(),
            mask,
            n: n_unique,
            cxt: ptr::null_mut(),
            stack_key: [0; 128],
            stack_used: [0; 2],
        };
        if n_unique > 0 {
            unsafe {
                crate::maint_pg_ffi::step_drain_ops::sift_maint_rel_vacuum_compacted(
                    relid,
                    (&raw const fin).cast(),
                );
            }
        }
    }
    unsafe { super::f2cv_op::sift_f2c_gate(5, ptr::null_mut(), false) };
}

pub(crate) unsafe fn sift_f2v_vac_update_costs() {
    unsafe { VacuumUpdateCosts() };
}

pub(crate) unsafe fn sift_f2v_maint_ring_swap(open: bool, saved: *mut *mut c_void) {
    let mut a = CF2CvOp {
        p0: saved.cast(),
        n0: 10,
        b0: open,
        ..Default::default()
    };
    unsafe { cv_op(12, &mut a) };
}

pub(crate) unsafe fn sift_f2v_policy_raw(
    rel: *mut c_void,
    l0: *mut c_int,
    sc: *mut f64,
    pct: *mut c_int,
) {
    unsafe {
        if sift_f2c_rel_is_table(rel) {
            let o = &(*crate::f2_storage::store::sift_f2_store_open(rel)).opts;
            *l0 = o.compact_l0_threshold;
            *sc = o.dead_scale_factor;
            *pct = if o.dead_rewrite_pct > 0 {
                o.dead_rewrite_pct
            } else {
                sift_dead_rewrite_pct
            };
            return;
        }
        let mut a = CF2CvOp {
            p0: rel,
            n0: 11,
            ..Default::default()
        };
        cv_op(12, &mut a);
        *l0 = a.n1;
        *sc = a.d0;
        *pct = sift_dead_rewrite_pct;
    }
}

pub(crate) unsafe fn sift_f2v_maint_read_all(rel: *mut c_void) -> CSiftManifestRead {
    let mr = unsafe { sift_manifest_read_range(rel, ptr::null(), ptr::null()) };
    #[cfg(feature = "testing")]
    super::f2cv_op::CLAIM_ROUTE_VISITS.with(|c| {
        if c.get() == 0 {
            c.set(mr.pages.max(1) as u64);
        }
    });
    mr
}

pub(crate) unsafe fn sift_f2v_maint_read_claim(
    rel: *mut c_void,
    claim: *const CSiftMaintClaim,
) -> CSiftManifestRead {
    unsafe {
        if (*claim).part_id == 0 {
            return sift_f2v_maint_read_all(rel);
        }
        let cur = crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut());
        let entry = crate::r3_f2_pc_ffi::pg_alloc_in(cur, size_of::<CSiftPartitionEntry>(), false)
            .map_or(ptr::null_mut(), |p| p.cast::<CSiftPartitionEntry>());
        #[cfg(feature = "testing")]
        let vis = sift_test_manifest_dir_visits;
        let found = crate::f2_fsm_manifest_ffi::mf_rt_read::sift_manifest_find_entry(
            rel,
            (*claim).part_id,
            (*claim).part_key.as_ptr(),
            entry.cast(),
        );
        #[cfg(feature = "testing")]
        super::f2cv_op::CLAIM_ROUTE_VISITS.with(|c| {
            if c.get() == 0 {
                c.set(sift_test_manifest_dir_visits.saturating_sub(vis).max(1));
            }
        });
        CSiftManifestRead {
            entries: entry,
            n: c_int::from(found),
            pages: 0,
            version: 0,
            path_hi: 0,
            _pad0: 0,
        }
    }
}

pub(crate) unsafe fn sift_vac_rel_close_nolock(rel: *mut c_void) {
    let mut op = crate::r3_f2_pc_ffi::tier_policy_ffi::CTierPgOp {
        rel,
        n0: 4,
        n1: 0,
        ..Default::default()
    };
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(5, &mut op) };
}

pub(crate) unsafe fn sift_vac_drop_clock_horizon(
    rel: *mut c_void,
    store: *const CSiftF2Store,
    slot: c_int,
    cutoff: i64,
    clock_out: *mut i64,
    horizon_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CF2CvOp {
        p0: rel,
        p1: store.cast_mut().cast(),
        n1: slot,
        i0: cutoff,
        ..Default::default()
    };
    let st = unsafe { sift_f2cv_pg_op(13, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *clock_out = a.i1;
            *horizon_out = a.u0;
        }
    }
    st
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_f2c_test_compact_delete_pending() -> bool {
    unsafe { sift_test_compact_delete > 0 }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_f2c_test_compact_delete_take(xid_out: *mut u32) -> c_int {
    unsafe {
        let n = sift_test_compact_delete;
        sift_test_compact_delete = 0;
        *xid_out = if sift_test_compact_delete_xid {
            GetCurrentTransactionId()
        } else {
            0
        };
        n
    }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_f2c_test_delete_aborted_subxact(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    d: *const CSiftPartDesc,
    spec: *const CSiftPartSpec,
    n: c_int,
) {
    let mut a = CF2CvOp {
        p0: rel,
        p1: key_lo.cast_mut().cast(),
        p2: d.cast_mut().cast(),
        p3: spec.cast_mut().cast(),
        u0: part_id,
        n0: 2,
        n1: n,
        ..Default::default()
    };
    unsafe { cv_op(14, &mut a) };
}

#[cfg(feature = "testing")]
unsafe fn l0_bytes_rs(rel: *mut c_void, e: *const CSiftPartitionEntry) -> u64 {
    let mut np: c_int = 0;
    let parts = unsafe { sift_manifest_read_parts(rel, e, &mut np) };
    let mut bytes = 0u64;
    for i in 0..np.max(0) as usize {
        // SAFETY: `parts` has `np` entries.
        let d = unsafe { &*parts.add(i) };
        if d.level == 0 {
            bytes += d.nbytes;
        }
    }
    if !parts.is_null() {
        unsafe { crate::c_host::sift_host_free(parts.cast()) };
    }
    bytes
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_f2v_settle_log_before(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    l0_out: *mut u64,
    wal_out: *mut u64,
    fpi_out: *mut i64,
) {
    let mut a = CF2CvOp {
        n0: 3,
        ..Default::default()
    };
    unsafe {
        *l0_out = l0_bytes_rs(rel, e);
        cv_op(14, &mut a);
        *wal_out = a.u1;
        *fpi_out = a.i0;
    }
}

#[cfg(feature = "testing")]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2v_settle_log_after(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    l0_before: u64,
    out_before: u64,
    out_after: u64,
    wal_before: u64,
    fpi_before: i64,
) {
    unsafe {
        let mut after: CSiftPartitionEntry = zeroed();
        if crate::f2_fsm_manifest_ffi::mf_rt_read::sift_manifest_find_entry(
            rel,
            (*e).part_id,
            (*e).key_lo.as_ptr(),
            (&raw mut after).cast(),
        ) {
            let mut a = CF2CvOp {
                n0: 3,
                ..Default::default()
            };
            cv_op(14, &mut a);
            let merged = l0_before.wrapping_sub(l0_bytes_rs(rel, &after));
            let written = out_after.wrapping_sub(out_before);
            let wal = a.u1.wrapping_sub(wal_before);
            let fpi = a.i0.wrapping_sub(fpi_before);
            let _ = crate::r3_f2_pc_ffi::tier_policy_ffi::pg_ereport(
                crate::r3_f2_pc_ffi::tier_policy_ffi::PG_DEBUG1,
                0,
                &format!(
                    "sift l0 settle part={} merged={merged} written={written} wal={wal} fpi={fpi}",
                    (*e).part_id
                ),
                None,
            );
        }
    }
}
