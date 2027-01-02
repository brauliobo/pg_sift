use crate::common::call_eb;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_scope::preagg::pdl::abi::CPdlDerivedListHdr;
use sift_pg_f2_storage::host::SiftDerivedListPart;
fn locator([spc_oid, db_oid, rel_number]: [u32; 3]) -> CRelFileLocator {
    CRelFileLocator { spc_oid, db_oid, rel_number }
}
use crate::preagg::cost_hdr::CRelFileLocator;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_f2_agg::two_preagg::{
    MvccEntryVerdict, SlabPullColKey, eval_mvcc_cache_entry, find_slab_pull_col, find_slab_pull_mask, mvcc_from_xid,
    xid_precedes,
};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_base::pg::mem::alloc_typed_in;
const PART_OPEN_COST: f64 = 1000.0;
const SIFT_CACHED_OPEN_OPS: f64 = 7000.0;
const TWO_MVCC_CACHE_MAX: usize = 64;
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
struct MvccCacheEntry<'cx> {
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
    predicate: Option<&'cx [u8]>,
    snap: *const sift_abi::HostSnap,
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
    sift_f2as_pg_cpu_operator_cost, sift_f2as_pg_dlp_mvcc_ok, sift_f2as_pg_dlp_unlock, sift_f2as_pg_phase,
    sift_f2as_pg_price_preagg_setup, sift_f2as_pg_two_fanout_arm, sift_r3_pg_list_append_in, sift_r3_pg_unlock_rel_oid,
};
#[inline]
fn read_two_ctx_pull_spec(ctx: &crate::two::core::abi::CTwoPreaggCtx) -> CPullSpecHeader {
    unsafe { *(&raw const (*ctx.u).ps).cast::<CPullSpecHeader>() }
}
#[inline]
fn read_dlp_mvcc_info(dlp: &SiftDerivedListPart, snap: &sift_abi::HostSnap) -> DlpMvccInfo {
    unsafe {
        let part = dlp;
        let h = (&raw const (*part).hdr).cast::<CPdlDerivedListHdr>();
        DlpMvccInfo { hdr: h.read(), snap_xmin: (*snap.as_ptr().cast::<sift_pg_sys::pg::SnapshotData>()).xmin }
    }
}
pub fn sift_agg_preagg_open_cost(rel: Option<&sift_abi::HostRelOptInfo>, open_cost: f64) -> f64 {
    let cpu_op = sift_f2as_pg_cpu_operator_cost();
    let rows = rel.map_or(0.0, |r| unsafe { sift_pg_sys::pg_relopt_rows(ptr::from_ref(r).cast()) });
    let extra = if open_cost > SIFT_CACHED_OPEN_OPS * cpu_op && rows < 256.0 { open_cost } else { 0.0 };
    PART_OPEN_COST * cpu_op + extra
}
pub(crate) fn sift_r3_rs_agg_price_preagg(
    root: &mut sift_abi::HostPlannerInfo,
    rel: &mut sift_abi::HostRelOptInfo,
    base: u32,
    spec: &mut sift_abi::handles::SiftAggSpec,
    scan: Option<&sift_abi::handles::SiftAggScan>,
    groups: f64,
    input_rows: f64,
    path: &mut sift_pg_sys::pg::Path,
    scale_out: Option<&mut f64>,
) -> Result<f64, SiftError> {
    let mut scale_out = scale_out;
    if let Some(out) = scale_out.as_deref_mut() {
        *out = 1.0;
    }
    unsafe {
        let (mut rows, mut scan_rows, mut has_derived) = (0.0f64, 1.0f64, false);
        let (mut open_cost, mut startup, mut emit) = (0.0f64, 0.0f64, 0.0f64);
        call_eb(|eb| {
            sift_f2as_pg_price_preagg_setup(
                &mut *ptr::from_mut(root).cast(),
                &mut *ptr::from_mut(rel).cast(),
                base,
                &mut *ptr::from_mut(spec).cast(),
                scan.map(|s| &*ptr::from_ref(s).cast()),
                groups,
                &mut *ptr::from_mut(path).cast(),
                &mut rows,
                &mut scan_rows,
                &mut has_derived,
                &mut open_cost,
                &mut startup,
                &mut emit,
                eb,
            )
        })?;
        if !has_derived {
            return Ok(input_rows);
        }
        let scale = rows / scan_rows;
        let scan_work = (startup - open_cost).max(0.0);
        let new_startup = sift_agg_preagg_open_cost(Some(rel), open_cost) + scan_work * scale;
        let new_total = new_startup + emit;
        sift_pg_sys::pg_path_set_costs(ptr::from_mut(path).cast(), new_startup, new_total);
        if let Some(out) = scale_out {
            *out = scale;
        }
        Ok(input_rows.min(rows).min((input_rows * scale).max(groups)))
    }
}
fn slab_arm_buffers<T>(cx: Option<&HostMemCtx>, n: usize) -> Result<(*mut c_int, *mut T), SiftError> {
    let context = sift_pg_base::pg::mem::context_ptr(cx);
    Ok((alloc_typed_in(context, n, false)?, alloc_typed_in(context, n, true)?))
}
pub(crate) unsafe fn two_preagg_prepare_slab_fanout(
    ctxs: *const crate::two::core::abi::CTwoPreaggCtx,
    active: *const bool,
    narms: c_int,
    lead_idx: c_int,
    cx: Option<&HostMemCtx>,
    lead_ps: *mut CPullSpecHeader,
    smap: *mut CTwoSlabArmMap,
    slab_shared: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        if ctxs.is_null() || active.is_null() || lead_ps.is_null() || smap.is_null() || slab_shared.is_null() {
            return Ok(());
        }
        let na = narms.max(0) as usize;
        let (ctx_sl, act_sl, smap_sl, shared_sl) =
            (opt_slice(ctxs, na), opt_slice(active, na), opt_slice_mut(smap, na), opt_slice_mut(slab_shared, na));
        let lead_hdr = read_two_ctx_pull_spec(&ctx_sl[lead_idx as usize]);
        let lps = &mut *lead_ps;
        let mut max_cols = lps.ncols.max(0) as usize;
        let mut max_masks = lps.nmasks.max(0) as usize;
        for i in 0..na {
            if i as c_int == lead_idx || !act_sl[i] {
                continue;
            }
            let hdr = read_two_ctx_pull_spec(&ctx_sl[i]);
            if hdr.ngroups == lead_hdr.ngroups {
                max_cols += hdr.ncols.max(0) as usize;
                max_masks += hdr.nmasks.max(0) as usize;
            }
        }
        let mut col_keys: Vec<SlabPullColKey> = Vec::with_capacity(max_cols);
        let mut mask_leaves: Vec<i32> = Vec::with_capacity(max_masks);
        if let Some(p) =
            widen_pull_array(cx, opt_slice(lps.col, lps.ncols.max(0) as usize), max_cols, &mut col_keys, |c| c.key())?
        {
            lps.col = p;
        }
        if let Some(p) =
            widen_pull_array(cx, opt_slice(lps.mask, lps.nmasks.max(0) as usize), max_masks, &mut mask_leaves, |m| {
                m.leaf
            })?
        {
            lps.mask = p;
        }
        let lps_cols = opt_slice_mut(lps.col, max_cols);
        let lps_masks = opt_slice_mut(lps.mask, max_masks);
        for i in 0..na {
            if i as c_int == lead_idx || !act_sl[i] {
                continue;
            }
            let hdr = read_two_ctx_pull_spec(&ctx_sl[i]);
            if hdr.ngroups != lead_hdr.ngroups {
                continue;
            }
            let am = &mut smap_sl[i];
            if hdr.ncols > 0 {
                let nc = hdr.ncols as usize;
                (am.col_idx, am.col) = slab_arm_buffers(cx, nc)?;
                let col_idx_sl = opt_slice_mut(am.col_idx, nc);
                for (j, &col) in opt_slice(hdr.col, nc).iter().enumerate() {
                    let idx = if let Some(pos) = find_slab_pull_col(&col_keys, col.key()) {
                        pos
                    } else {
                        let pos = lps.ncols as usize;
                        lps_cols[pos] = col;
                        lps.ncols += 1;
                        col_keys.push(col.key());
                        pos
                    };
                    col_idx_sl[j] = idx as c_int;
                }
            }
            if hdr.nmasks > 0 {
                let nm = hdr.nmasks as usize;
                (am.mask_idx, am.masks) = slab_arm_buffers(cx, nm)?;
                let mask_idx_sl = opt_slice_mut(am.mask_idx, nm);
                for (k, &m) in opt_slice(hdr.mask, nm).iter().enumerate() {
                    let idx = if let Some(pos) = find_slab_pull_mask(&mask_leaves, m.leaf) {
                        pos
                    } else {
                        let pos = lps.nmasks as usize;
                        lps_masks[pos] = m;
                        lps.nmasks += 1;
                        mask_leaves.push(m.leaf);
                        pos
                    };
                    mask_idx_sl[k] = idx as c_int;
                }
            }
            shared_sl[i] = true;
        }
    }
    Ok(())
}
fn widen_pull_array<T: Copy, K>(
    cx: Option<&HostMemCtx>,
    old: &[T],
    max_n: usize,
    keys: &mut Vec<K>,
    key_of: impl Fn(&T) -> K,
) -> Result<Option<*mut T>, SiftError> {
    if max_n == 0 {
        return Ok(None);
    }
    let dst = alloc_typed_in(sift_pg_base::pg::mem::context_ptr(cx), max_n, false)?;
    if !old.is_empty() {
        unsafe { sift_pg_base::guard::copy_opt(old.as_ptr(), dst, old.len()) };
        keys.extend(old.iter().map(key_of));
    }
    Ok(Some(dst))
}
pub(crate) unsafe fn sift_r3_rs_two_fanout_slab_batch(
    ctxs: *mut c_void,
    narms: c_int,
    lead_idx: c_int,
    arms: *mut c_void,
    smap: *const CTwoSlabArmMap,
    slab_shared: *const bool,
    b: &CSiftF2ExtBatch,
) -> Result<(), SiftError> {
    unsafe {
        if ctxs.is_null() || smap.is_null() || slab_shared.is_null() {
            return Ok(());
        }
        let batch = *b;
        let na = narms.max(0) as usize;
        let (ctx_sl, smap_sl, shared_sl) = (
            opt_slice(ctxs.cast::<crate::two::core::abi::CTwoPreaggCtx>(), na),
            opt_slice(smap, na),
            opt_slice(slab_shared, na),
        );
        for i in 0..na {
            if !shared_sl[i] {
                continue;
            }
            let hdr = read_two_ctx_pull_spec(&ctx_sl[i]);
            let am = &smap_sl[i];
            let (nc, nm) = (hdr.ncols.max(0) as usize, hdr.nmasks.max(0) as usize);
            for (dst, &s) in opt_slice_mut(am.col, nc).iter_mut().zip(opt_slice(am.col_idx, nc)) {
                *dst = opt_slice(batch.col, s as usize + 1)[s as usize];
            }
            for (dst, &s) in opt_slice_mut(am.masks, nm).iter_mut().zip(opt_slice(am.mask_idx, nm)) {
                *dst = opt_slice(batch.masks, s as usize + 1)[s as usize];
            }
            let mut view = batch;
            view.col = am.col;
            view.masks = am.masks;
            call_eb(|eb| sift_f2as_pg_two_fanout_arm(ctxs, i as c_int, lead_idx, arms.cast(), am.col_idx, &view, eb))?;
        }
        Ok(())
    }
}
#[inline]
const fn rfl_eq(a: CRelFileLocator, b: CRelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}
fn mvcc_entry_matches(
    e: &MvccCacheEntry<'_>,
    info: &DlpMvccInfo,
    snap: &sift_abi::HostSnap,
    predicate: Option<&[u8]>,
) -> bool {
    let bypass_only = (info.hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY) != 0;
    if e.snap != snap.as_ptr() || e.bypass_only != bypass_only {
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

    e.predicate == predicate
}
pub(crate) fn sift_r3_rs_derived_list_mvcc_cached(
    cache: &mut Option<ptr::NonNull<sift_abi::PgList>>,
    cache_cx: Option<&HostMemCtx>,
    list_part: &mut SiftDerivedListPart,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<bool, SiftError> {
    let cache_context = sift_pg_base::pg::mem::context_ptr(cache_cx);

    unsafe {
        sift_f2as_pg_phase(5);
        let Some(snap) = snap else { return Ok(false) };
        let info = read_dlp_mvcc_info(list_part, snap);
        let bypass_only = (info.hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY) != 0;
        let entity_from = if bypass_only { 0 } else { mvcc_from_xid(info.snap_xmin, info.hdr.entity_stamp.xmin) };
        let lookup_from = if bypass_only { 0 } else { mvcc_from_xid(info.snap_xmin, info.hdr.lookup_stamp.xmin) };
        let list = cache.map_or(ptr::null_mut(), ptr::NonNull::as_ptr);
        let cache_iter = sift_pg_base::pg::ast::list_iter_ptr::<MvccCacheEntry<'_>>(list.cast());
        let len = cache_iter.len();
        let predicate = sift_pg_base::cstr::opt_c_str(list_part.where_str).map(core::ffi::CStr::to_bytes);
        let mut existing_ok = None;
        for entry in cache_iter.take(TWO_MVCC_CACHE_MAX) {
            let Some(e) = entry.as_ref() else { continue };
            if !mvcc_entry_matches(e, &info, snap, predicate) {
                continue;
            }
            match eval_mvcc_cache_entry(e.ok, bypass_only, e.entity_from, e.lookup_from, entity_from, lookup_from) {
                MvccEntryVerdict::HitValid => {
                    list_part.mvcc_cached.set(true);
                    return Ok(true);
                }
                MvccEntryVerdict::HitInvalid => return Ok(false),
                MvccEntryVerdict::UpgradeCandidate => {
                    existing_ok = Some(entry);
                }
                MvccEntryVerdict::NoMatch => {}
            }
        }
        let ok = call_eb(|eb| sift_f2as_pg_dlp_mvcc_ok(list_part, Some(snap), eb))?;
        if ok && let Some(entry) = existing_ok {
            let ex = &mut *entry;
            if !bypass_only {
                if xid_precedes(entity_from, ex.entity_from) {
                    ex.entity_from = entity_from;
                }
                if xid_precedes(lookup_from, ex.lookup_from) {
                    ex.lookup_from = lookup_from;
                }
            }
            call_eb(|eb| sift_f2as_pg_dlp_unlock(list_part, eb))?;
            list_part.mvcc_cached.set(true);
            return Ok(true);
        }
        if len < TWO_MVCC_CACHE_MAX {
            let cx = McxtRef::from_raw(cache_context);
            let predicate =
                sift_pg_base::cstr::opt_c_str(list_part.where_str).map(|s| cx.alloc_slice(s.to_bytes())).transpose()?;
            let entry = cx.alloc(MvccCacheEntry {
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
                predicate: predicate.map(|bytes| &*bytes),
                snap: snap.as_ptr(),
                ok,
            })?;
            *cache = ptr::NonNull::new(
                call_eb(|eb| sift_r3_pg_list_append_in(cache_context, list.cast(), ptr::from_mut(entry).cast(), eb))?
                    .cast(),
            );
            if ok {
                list_part.mvcc_cached.set(true);
            }
        }
        Ok(ok)
    }
}
pub(crate) unsafe fn sift_r3_rs_derived_list_close_mvcc_cache(
    mvcc_cache: *mut sift_abi::PgList,
) -> Result<(), SiftError> {
    unsafe {
        for e_ptr in
            sift_pg_base::pg::ast::list_iter_ptr::<MvccCacheEntry<'_>>(mvcc_cache.cast()).take(TWO_MVCC_CACHE_MAX)
        {
            if e_ptr.is_null() {
                continue;
            }
            let e = &*e_ptr;
            if !e.ok {
                continue;
            }
            for oid in [e.lookup.jrnl_oid, e.lookup.relid, e.entity.jrnl_oid, e.entity.relid] {
                call_eb(|eb| sift_r3_pg_unlock_rel_oid(oid, eb))?;
            }
        }
        Ok(())
    }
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
