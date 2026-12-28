use crate::common::{err_failed, err_status, finish_out, host_alloc_in};
use sift_pg_f2_scope::preagg::pdl::abi::CPdlDerivedListHdr;
use sift_pg_f2_storage::host::SiftDerivedListPart;
#[repr(C)]
struct SnapshotPrefix {
    kind: i32,
    xmin: u32,
}
fn locator([spc_oid, db_oid, rel_number]: [u32; 3]) -> CRelFileLocator {
    CRelFileLocator {
        spc_oid,
        db_oid,
        rel_number,
    }
}
use crate::preagg::cost_hdr::CRelFileLocator;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::{
    MvccEntryVerdict, SlabPullColKey, eval_mvcc_cache_entry, find_slab_pull_col,
    find_slab_pull_mask, mvcc_from_xid, xid_precedes,
};
use sift_pg_agg_exec::CSiftVec;
const PART_OPEN_COST: f64 = 1000.0;
const SIFT_CACHED_OPEN_OPS: f64 = 7000.0;
const TWO_MVCC_CACHE_MAX: usize = 64;
/// C-ABI mirror of `SiftVexprMaskIn` (`src/agg/vexpr.h`).
pub use sift_pg_agg_exec::vexpr_eval::CSiftVexprMaskIn;
pub use sift_pg_f2_storage::host::{CSiftF2PullCol, CSiftF2PullMask};
use sift_pg_f2_storage::storage::abi::consts::SIFT_DERIVED_LIST_BYPASS_ONLY;
/// C-ABI mirror of `TwoSlabArmMap` (`src/col/f2/agg/scan_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoSlabArmMap {
    pub col_idx: *mut c_int,
    pub mask_idx: *mut c_int,
    pub col: *mut CSiftVec,
    pub masks: *mut CSiftVexprMaskIn,
}
pub use sift_pg_f2_storage::host::CSiftF2ExtBatch;
#[derive(Copy, Clone, Debug)]
struct DlpMvccInfo {
    hdr: CPdlDerivedListHdr,
    where_ptr: *const c_char,
    snap_xmin: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CachedRelation {
    relid: u32,
    jrnl_oid: u32,
    rel_loc: CRelFileLocator,
    jrnl_loc: CRelFileLocator,
    lineage: u64,
}
impl CachedRelation {
    fn matches(&self, other: &Self, bypass_only: bool) -> bool {
        self.relid == other.relid
            && self.jrnl_oid == other.jrnl_oid
            && rfl_eq(self.rel_loc, other.rel_loc)
            && rfl_eq(self.jrnl_loc, other.jrnl_loc)
            && (bypass_only || self.lineage == other.lineage)
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CTwoMvccCacheEntry {
    entity: CachedRelation,
    entity_from: u32,
    entity_pk_attnum: i16,
    entity_attr_attnum: i16,
    lookup: CachedRelation,
    lookup_from: u32,
    lk_attr_attnum: i16,
    lk_key_attnum: [i16; 2],
    out_attnum: [i16; 2],
    n_out: u8,
    bypass_only: bool,
    where_ptr: *mut c_char,
    snap: *mut sift_abi::HostSnap,
    ok: bool,
}
/// Prefix of `SiftF2PullSpec` (`src/col/f2/part/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPullSpecHeader {
    pub ncols: c_int,
    pub col: *mut CSiftF2PullCol,
    pub nmasks: c_int,
    pub mask: *mut CSiftF2PullMask,
    pub ngroups: c_int,
}
use crate::leaf::scan_api::{
    SiftF2asPgPricePreaggSetupArgs, sift_f2as_pg_cpu_operator_cost, sift_f2as_pg_dlp_mvcc_ok,
    sift_f2as_pg_dlp_unlock, sift_f2as_pg_phase, sift_f2as_pg_price_preagg_setup,
    sift_f2as_pg_two_fanout_arm, sift_r3_pg_list_append_in, sift_r3_pg_list_len,
    sift_r3_pg_list_nth, sift_r3_pg_preagg_probe_first_granule, sift_r3_pg_unlock_rel_oid,
};
#[inline]
unsafe fn read_two_ctx_pull_spec(ctxs: *const c_void, idx: c_int) -> CPullSpecHeader {
    unsafe {
        let ctx = ctxs
            .cast::<crate::two::core::abi::CTwoPreaggCtx>()
            .add(idx as usize);
        let ps = (&raw const (*(*ctx).u).ps).cast::<CPullSpecHeader>();
        *ps
    }
}
#[inline]
unsafe fn read_dlp_mvcc_info(dlp: *const c_void, snap: *const sift_abi::HostSnap) -> DlpMvccInfo {
    unsafe {
        let part = dlp.cast::<SiftDerivedListPart>();
        let h = (&raw const (*part).hdr).cast::<CPdlDerivedListHdr>();
        DlpMvccInfo {
            hdr: h.read(),
            where_ptr: (*part).where_str,
            snap_xmin: (*snap.cast::<SnapshotPrefix>()).xmin,
        }
    }
}
pub unsafe fn sift_agg_preagg_open_cost(rel: *const c_void, open_cost: f64) -> f64 {
    unsafe {
        let cpu_op = sift_f2as_pg_cpu_operator_cost();
        let rows = if rel.is_null() {
            0.0
        } else {
            sift_pg_sys::pg_relopt_rows(rel.cast())
        };
        let extra = if open_cost > SIFT_CACHED_OPEN_OPS * cpu_op && rows < 256.0 {
            open_cost
        } else {
            0.0
        };
        PART_OPEN_COST * cpu_op + extra
    }
}
pub(crate) struct SiftR3RsAggPricePreaggArgs<'a0, 'a1> {
    pub(crate) root: *mut sift_abi::HostPlannerInfo,
    pub(crate) rel: *mut sift_abi::HostRelOptInfo,
    pub(crate) base: u32,
    pub(crate) spec: *mut c_void,
    pub(crate) scan: *const c_void,
    pub(crate) groups: f64,
    pub(crate) input_rows: f64,
    pub(crate) path: *mut c_void,
    pub(crate) scale_out: *mut f64,
    pub(crate) out: &'a0 mut f64,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_rs_agg_price_preagg(
    SiftR3RsAggPricePreaggArgs {
        root,
        rel,
        base,
        spec,
        scan,
        groups,
        input_rows,
        path,
        scale_out,
        out,
        err,
    }: SiftR3RsAggPricePreaggArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::write_opt(scale_out, 1.0);
        let (mut rows, mut scan_rows, mut has_derived) = (0.0f64, 1.0f64, false);
        let (mut open_cost, mut startup, mut emit) = (0.0f64, 0.0f64, 0.0f64);
        sift_f2as_pg_price_preagg_setup(SiftF2asPgPricePreaggSetupArgs {
            root: root.cast(),
            rel: rel.cast(),
            base,
            spec,
            scan,
            groups,
            path,
            rows_out: &mut rows,
            scan_rows_out: &mut scan_rows,
            has_derived_out: &mut has_derived,
            open_cost_out: &mut open_cost,
            startup_out: &mut startup,
            emit_out: &mut emit,
            err,
        });
        if err_failed(err) || !has_derived {
            return finish_out(out, err, input_rows);
        }
        let scale = rows / scan_rows;
        let scan_work = (startup - open_cost).max(0.0);
        let new_startup = sift_agg_preagg_open_cost(rel.cast(), open_cost) + scan_work * scale;
        let new_total = new_startup + emit;
        sift_pg_sys::pg_path_set_costs(path.cast(), new_startup, new_total);
        sift_pg_base::guard::write_opt(scale_out, scale);
        finish_out(
            out,
            err,
            input_rows.min(rows).min((input_rows * scale).max(groups)),
        )
    }
}
unsafe fn slab_arm_buffers<T>(cx: *mut HostMemCtx, n: usize) -> (*mut c_int, *mut T) {
    unsafe {
        (
            host_alloc_in(cx, n * size_of::<c_int>(), 4, false).cast(),
            host_alloc_in(cx, n * size_of::<T>(), 8, true).cast(),
        )
    }
}
pub(crate) struct TwoPreaggPrepareSlabFanoutArgs {
    pub(crate) ctxs: *const c_void,
    pub(crate) active: *const bool,
    pub(crate) narms: c_int,
    pub(crate) lead_idx: c_int,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) lead_ps: *mut CPullSpecHeader,
    pub(crate) smap: *mut CTwoSlabArmMap,
    pub(crate) slab_shared: *mut bool,
}
pub(crate) unsafe fn two_preagg_prepare_slab_fanout(
    TwoPreaggPrepareSlabFanoutArgs {
        ctxs,
        active,
        narms,
        lead_idx,
        cx,
        lead_ps,
        smap,
        slab_shared,
    }: TwoPreaggPrepareSlabFanoutArgs,
) {
    unsafe {
        if ctxs.is_null()
            || active.is_null()
            || lead_ps.is_null()
            || smap.is_null()
            || slab_shared.is_null()
        {
            return;
        }
        let lead_hdr = read_pull_spec_hdr(ctxs, lead_idx);
        let lps = &mut *lead_ps;
        let mut max_cols = lps.ncols.max(0) as usize;
        let mut max_masks = lps.nmasks.max(0) as usize;
        for i in 0..narms.max(0) {
            if i == lead_idx || !*active.add(i as usize) {
                continue;
            }
            let hdr = read_pull_spec_hdr(ctxs, i);
            if hdr.ngroups == lead_hdr.ngroups {
                max_cols += hdr.ncols.max(0) as usize;
                max_masks += hdr.nmasks.max(0) as usize;
            }
        }
        let mut col_keys: Vec<SlabPullColKey> = Vec::with_capacity(max_cols);
        let mut mask_leaves: Vec<i32> = Vec::with_capacity(max_masks);
        let widened = widen_pull_array(
            cx,
            &mut lps.col,
            lps.ncols.max(0) as usize,
            max_cols,
            8,
            &mut col_keys,
            |c| c.key(),
        ) && widen_pull_array(
            cx,
            &mut lps.mask,
            lps.nmasks.max(0) as usize,
            max_masks,
            4,
            &mut mask_leaves,
            |m| m.leaf,
        );
        if !widened {
            return;
        }
        for i in 0..narms.max(0) {
            if i == lead_idx || !*active.add(i as usize) {
                continue;
            }
            let hdr = read_two_ctx_pull_spec(ctxs, i);
            if hdr.ngroups != lead_hdr.ngroups {
                continue;
            }
            let am = &mut *smap.add(i as usize);
            if hdr.ncols > 0 {
                let nc = hdr.ncols as usize;
                (am.col_idx, am.col) = slab_arm_buffers(cx, nc);
                for (j, &col) in sift_pg_base::guard::opt_slice(hdr.col, nc)
                    .iter()
                    .enumerate()
                {
                    let idx = if let Some(pos) = find_slab_pull_col(&col_keys, col.key()) {
                        pos
                    } else {
                        let pos = lps.ncols as usize;
                        *lps.col.add(pos) = col;
                        lps.ncols += 1;
                        col_keys.push(col.key());
                        pos
                    };
                    *am.col_idx.add(j) = idx as i32;
                }
            }
            if hdr.nmasks > 0 {
                let nm = hdr.nmasks as usize;
                (am.mask_idx, am.masks) = slab_arm_buffers(cx, nm);
                for (k, &m) in sift_pg_base::guard::opt_slice(hdr.mask, nm)
                    .iter()
                    .enumerate()
                {
                    let idx = if let Some(pos) = find_slab_pull_mask(&mask_leaves, m.leaf) {
                        pos
                    } else {
                        let pos = lps.nmasks as usize;
                        *lps.mask.add(pos) = m;
                        lps.nmasks += 1;
                        mask_leaves.push(m.leaf);
                        pos
                    };
                    *am.mask_idx.add(k) = idx as i32;
                }
            }
            *slab_shared.add(i as usize) = true;
        }
    }
}
fn read_pull_spec_hdr(ctxs: *const c_void, arm: c_int) -> CPullSpecHeader {
    let _hdr = CPullSpecHeader {
        ncols: 0,
        col: ptr::null_mut(),
        nmasks: 0,
        mask: ptr::null_mut(),
        ngroups: 0,
    };
    unsafe { read_two_ctx_pull_spec(ctxs, arm) }
}
unsafe fn widen_pull_array<T: Copy, K>(
    cx: *mut HostMemCtx,
    old_ptr: &mut *mut T,
    old_n: usize,
    max_n: usize,
    align: usize,
    keys: &mut Vec<K>,
    key_of: impl Fn(&T) -> K,
) -> bool {
    unsafe {
        if max_n == 0 {
            return true;
        }
        let dst = host_alloc_in(cx, max_n * size_of::<T>(), align, false).cast::<T>();
        if dst.is_null() {
            return false;
        }
        if old_n > 0 {
            ptr::copy_nonoverlapping(*old_ptr, dst, old_n);
            let entries = sift_pg_base::guard::opt_slice(dst, old_n);
            keys.extend(entries.iter().map(key_of));
        }
        *old_ptr = dst;
        true
    }
}
pub(crate) struct SiftR3RsTwoFanoutSlabBatchArgs<'a0, 'a1> {
    pub(crate) ctxs: *mut c_void,
    pub(crate) narms: c_int,
    pub(crate) lead_idx: c_int,
    pub(crate) arms: *mut c_void,
    pub(crate) smap: *const CTwoSlabArmMap,
    pub(crate) slab_shared: *const bool,
    pub(crate) b: &'a0 CSiftF2ExtBatch,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_rs_two_fanout_slab_batch(
    SiftR3RsTwoFanoutSlabBatchArgs {
        ctxs,
        narms,
        lead_idx,
        arms,
        smap,
        slab_shared,
        b,
        err,
    }: SiftR3RsTwoFanoutSlabBatchArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        if ctxs.is_null() || smap.is_null() || slab_shared.is_null() {
            return err_status(err);
        }
        let batch = *b;
        for i in 0..narms.max(0) {
            if !*slab_shared.add(i as usize) {
                continue;
            }
            let hdr = read_pull_spec_hdr(ctxs, i);
            let am = &*smap.add(i as usize);
            for j in 0..hdr.ncols.max(0) as usize {
                {
                    let src_idx = *am.col_idx.add(j) as usize;
                    *am.col.add(j) = *batch.col.add(src_idx);
                }
            }
            for k in 0..hdr.nmasks.max(0) as usize {
                {
                    let src_idx = *am.mask_idx.add(k) as usize;
                    *am.masks.add(k) = *batch.masks.add(src_idx);
                }
            }
            let mut view = batch;
            view.col = am.col;
            view.masks = am.masks;
            sift_f2as_pg_two_fanout_arm(ctxs, i, lead_idx, arms, am.col_idx, &view, err);
            if err_failed(err) {
                return err_status(err);
            }
        }
        err_status(err)
    }
}
#[inline]
const fn rfl_eq(a: CRelFileLocator, b: CRelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}
unsafe fn cstr_opt_eq(a: *const c_char, b: *const c_char) -> bool {
    if a.is_null() != b.is_null() {
        return false;
    }
    if a.is_null() {
        return true;
    }
    unsafe { CStr::from_ptr(a) == CStr::from_ptr(b) }
}
unsafe fn mvcc_entry_matches(
    e: &CTwoMvccCacheEntry,
    info: &DlpMvccInfo,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    let bypass_only = (info.hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY) != 0;
    if e.snap != snap || e.bypass_only != bypass_only {
        return false;
    }
    if !e.entity.matches(&info.entity(), bypass_only)
        || e.entity_pk_attnum != info.hdr.entity_pk_attnum
        || e.entity_attr_attnum != info.hdr.entity_attr_attnum
    {
        return false;
    }
    if !e.lookup.matches(&info.lookup(), bypass_only)
        || e.lk_attr_attnum != info.hdr.lk_attr_attnum
        || u16::from(e.n_out) != info.hdr.n_out
        || e.lk_key_attnum != info.hdr.lk_key_attnum
        || e.out_attnum != info.hdr.out_attnum
    {
        return false;
    }

    unsafe { cstr_opt_eq(e.where_ptr, info.where_ptr) }
}
pub(crate) unsafe fn sift_r3_rs_derived_list_mvcc_cached(
    cache: &mut *mut c_void,
    cache_cx: *mut HostMemCtx,
    dlp: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let list_part = dlp.cast::<SiftDerivedListPart>();

    unsafe {
        sift_f2as_pg_phase(5);
        if dlp.is_null() || snap.is_null() {
            return finish_out(out, err, false);
        }
        let info = read_dlp_mvcc_info(dlp, snap);
        let bypass_only = (info.hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY) != 0;
        let entity_from = if bypass_only {
            0
        } else {
            mvcc_from_xid(info.snap_xmin, info.hdr.entity_stamp.xmin)
        };
        let lookup_from = if bypass_only {
            0
        } else {
            mvcc_from_xid(info.snap_xmin, info.hdr.lookup_stamp.xmin)
        };
        let list = *cache;
        let len = sift_r3_pg_list_len(list.cast()).max(0) as usize;
        let mut existing_ok: *mut CTwoMvccCacheEntry = ptr::null_mut();
        for i in 0..len.min(TWO_MVCC_CACHE_MAX) {
            let e_ptr = sift_r3_pg_list_nth(list.cast(), i as i32).cast::<CTwoMvccCacheEntry>();
            if e_ptr.is_null() {
                continue;
            }
            let e = &*e_ptr;
            if !mvcc_entry_matches(e, &info, snap) {
                continue;
            }
            match eval_mvcc_cache_entry(
                e.ok,
                bypass_only,
                e.entity_from,
                e.lookup_from,
                entity_from,
                lookup_from,
            ) {
                MvccEntryVerdict::HitValid => {
                    (*list_part).mvcc_cached = true;
                    return finish_out(out, err, true);
                }
                MvccEntryVerdict::HitInvalid => return finish_out(out, err, false),
                MvccEntryVerdict::UpgradeCandidate => {
                    existing_ok = e_ptr;
                }
                MvccEntryVerdict::NoMatch => {}
            }
        }
        let ok = sift_f2as_pg_dlp_mvcc_ok(dlp, snap, &mut *err);
        if err_failed(err) {
            return finish_out(out, err, false);
        }
        if ok && !existing_ok.is_null() {
            let ex = &mut *existing_ok;
            if !bypass_only {
                if xid_precedes(entity_from, ex.entity_from) {
                    ex.entity_from = entity_from;
                }
                if xid_precedes(lookup_from, ex.lookup_from) {
                    ex.lookup_from = lookup_from;
                }
            }
            sift_f2as_pg_dlp_unlock(dlp, &mut *err);
            (*list_part).mvcc_cached = true;
            return finish_out(out, err, !err_failed(err));
        }
        if len < TWO_MVCC_CACHE_MAX {
            let ent_ptr = host_alloc_in(cache_cx, size_of::<CTwoMvccCacheEntry>(), 8, true)
                .cast::<CTwoMvccCacheEntry>();
            if !ent_ptr.is_null() {
                let where_copy = if !info.where_ptr.is_null() {
                    let bytes = CStr::from_ptr(info.where_ptr).to_bytes_with_nul();
                    let dst = host_alloc_in(cache_cx, bytes.len(), 1, false).cast::<c_char>();
                    if !dst.is_null() {
                        ptr::copy_nonoverlapping(info.where_ptr, dst, bytes.len());
                    }
                    dst
                } else {
                    ptr::null_mut()
                };
                *ent_ptr = CTwoMvccCacheEntry {
                    entity: info.entity(),
                    entity_from,
                    entity_pk_attnum: info.hdr.entity_pk_attnum,
                    entity_attr_attnum: info.hdr.entity_attr_attnum,
                    lookup: info.lookup(),
                    lookup_from,
                    lk_attr_attnum: info.hdr.lk_attr_attnum,
                    lk_key_attnum: info.hdr.lk_key_attnum,
                    out_attnum: info.hdr.out_attnum,
                    n_out: info.hdr.n_out as u8,
                    bypass_only,
                    where_ptr: where_copy,
                    snap,
                    ok,
                };
                *cache =
                    sift_r3_pg_list_append_in(cache_cx, list.cast(), ent_ptr.cast::<c_void>(), err)
                        .cast();
                if !err_failed(err) && ok {
                    (*list_part).mvcc_cached = true;
                }
            }
        }
        finish_out(out, err, ok)
    }
}
pub(crate) unsafe fn sift_r3_rs_derived_list_close_mvcc_cache(
    mvcc_cache: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if mvcc_cache.is_null() {
            return err_status(err);
        }
        let len = sift_r3_pg_list_len(mvcc_cache.cast()).max(0) as usize;
        for i in 0..len.min(TWO_MVCC_CACHE_MAX) {
            let e_ptr =
                sift_r3_pg_list_nth(mvcc_cache.cast(), i as i32).cast::<CTwoMvccCacheEntry>();
            if e_ptr.is_null() {
                continue;
            }
            let e = &*e_ptr;
            if !e.ok {
                continue;
            }
            sift_r3_pg_unlock_rel_oid(e.lookup.jrnl_oid, err);
            if err_failed(err) {
                return err_status(err);
            }
            sift_r3_pg_unlock_rel_oid(e.lookup.relid, err);
            if err_failed(err) {
                return err_status(err);
            }
            sift_r3_pg_unlock_rel_oid(e.entity.jrnl_oid, err);
            if err_failed(err) {
                return err_status(err);
            }
            sift_r3_pg_unlock_rel_oid(e.entity.relid, err);
            if err_failed(err) {
                return err_status(err);
            }
        }
        err_status(err)
    }
}
pub unsafe fn sift_r3_rs_preagg_probe_first_granule(
    heap: *mut HostRel,
    base: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    probe_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_pg_preagg_probe_first_granule(heap, base, snap, probe_fn, arg, err) };
    err_status(err)
}

impl DlpMvccInfo {
    fn entity(&self) -> CachedRelation {
        CachedRelation {
            relid: self.hdr.entity_relid,
            jrnl_oid: self.hdr.entity_jrnl_oid,
            rel_loc: locator(self.hdr.entity_rel_loc),
            jrnl_loc: locator(self.hdr.entity_jrnl_loc),
            lineage: self.hdr.entity_stamp.lineage,
        }
    }

    fn lookup(&self) -> CachedRelation {
        CachedRelation {
            relid: self.hdr.lookup_relid,
            jrnl_oid: self.hdr.lookup_jrnl_oid,
            rel_loc: locator(self.hdr.lookup_rel_loc),
            jrnl_loc: locator(self.hdr.lookup_jrnl_loc),
            lineage: self.hdr.lookup_stamp.lineage,
        }
    }
}
