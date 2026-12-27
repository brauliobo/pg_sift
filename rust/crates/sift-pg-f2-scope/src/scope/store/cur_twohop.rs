use super::CRelFileLocator;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::shared::SiftMeasMaskC;
use core::cell::RefCell;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::cur_twohop_exec::{
    BridgeLookupRec, CONN_STAMP_BYTES, LocatorKey, RangeResumeState, SCOPE_JOURNALS,
    ScopeRootRingCache, WatermarkState, apply_layout_base_bins, filter_unkept_edits,
    walk_bridge_coverage,
};
use sift_host::SiftError;
use std::collections::HashSet;
thread_local! {
    static WATERMARK: RefCell<WatermarkState> = RefCell::new(WatermarkState::default());
    static RANGE_RESUME: RefCell<RangeResumeState> = RefCell::new(RangeResumeState::default());
    static SCOPE_ROOT_CACHE: RefCell<ScopeRootRingCache> = RefCell::new(ScopeRootRingCache::new());
}
#[inline]
fn to_loc(loc: CRelFileLocator) -> LocatorKey {
    LocatorKey {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
    }
}
unsafe fn read_meta_stamps(
    stamps_24: *const u8,
    nj: usize,
) -> [[u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS] {
    let mut out = [[0u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS];
    if stamps_24.is_null() {
        return out;
    }
    let n = nj.min(SCOPE_JOURNALS);
    let raw = unsafe { opt_slice(stamps_24, n * 24) };
    for j in 0..n {
        out[j].copy_from_slice(&raw[j * 24..j * 24 + CONN_STAMP_BYTES]);
    }
    out
}
unsafe fn read_conn_stamps(stamps_16: *const u8) -> [[u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS] {
    let mut out = [[0u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS];
    if stamps_16.is_null() {
        return out;
    }
    let raw = unsafe { opt_slice(stamps_16, SCOPE_JOURNALS * CONN_STAMP_BYTES) };
    for j in 0..SCOPE_JOURNALS {
        out[j].copy_from_slice(&raw[j * CONN_STAMP_BYTES..(j + 1) * CONN_STAMP_BYTES]);
    }
    out
}
unsafe fn write_conn_stamps(dst_16: *mut u8, stamps: &[[u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS]) {
    let dst = unsafe { opt_slice_mut(dst_16, SCOPE_JOURNALS * CONN_STAMP_BYTES) };
    for j in 0..SCOPE_JOURNALS {
        dst[j * CONN_STAMP_BYTES..(j + 1) * CONN_STAMP_BYTES].copy_from_slice(&stamps[j]);
    }
}
pub(crate) unsafe fn sift_rs_f2b_watermark_ahead(
    loc: CRelFileLocator,
    gen_id: u64,
    meta_stamps_24: *const u8,
    nj: u32,
) -> bool {
    let ms = unsafe { read_meta_stamps(meta_stamps_24, nj as usize) };
    WATERMARK.with(|w| {
        w.borrow()
            .ahead_of_meta(to_loc(loc), gen_id, &ms, nj as usize)
    })
}
pub(crate) unsafe fn sift_rs_f2b_watermark_resolve(
    loc: CRelFileLocator,
    gen_id: u64,
    meta_stamps_24: *const u8,
    nj: u32,
    out_stamps_16: *mut u8,
) {
    unsafe {
        let ms = read_meta_stamps(meta_stamps_24, nj as usize);
        let res = WATERMARK.with(|w| {
            w.borrow()
                .resolve_stamps(to_loc(loc), gen_id, &ms, nj as usize)
        });
        write_conn_stamps(out_stamps_16, &res);
    }
}
pub(crate) unsafe fn sift_rs_f2b_watermark_set(
    loc: CRelFileLocator,
    gen_id: u64,
    stamps_16: *const u8,
) {
    let st = unsafe { read_conn_stamps(stamps_16) };
    WATERMARK.with(|w| w.borrow_mut().update(to_loc(loc), gen_id, st));
}
pub(crate) unsafe fn sift_rs_f2b_range_resume_record(
    loc: CRelFileLocator,
    ord: i32,
    gen_id: u64,
    after_member: i64,
    has_stamps: bool,
    stamps_16: *const u8,
) {
    let st = if has_stamps {
        Some(unsafe { read_conn_stamps(stamps_16) })
    } else {
        None
    };
    RANGE_RESUME.with(|r| {
        r.borrow_mut()
            .record(to_loc(loc), ord, gen_id, after_member, st)
    });
}
pub(crate) fn sift_rs_f2b_range_resume_clear(loc: CRelFileLocator, ord: i32) {
    RANGE_RESUME.with(|r| r.borrow_mut().clear(to_loc(loc), ord));
}
pub(crate) unsafe fn sift_rs_f2b_range_resume_match(
    loc: CRelFileLocator,
    ord: i32,
    meta_gen: u64,
    start_member_out: &mut i64,
    stamps_16_out: *mut u8,
) -> bool {
    let found = RANGE_RESUME.with(|r| r.borrow().match_start(to_loc(loc), ord, meta_gen));
    let Some((start, st)) = found else {
        return false;
    };
    unsafe {
        *start_member_out = start;
        write_conn_stamps(stamps_16_out, &st);
    }
    true
}
pub(crate) extern "C" fn sift_rs_f2b_range_resume_invalidate() {
    RANGE_RESUME.with(|r| r.borrow_mut().invalidate());
}
pub(crate) unsafe fn sift_rs_f2b_cur_filter_edits(
    keys: *mut i64,
    kept: *const bool,
    n: u32,
    nkeys_filter: u32,
) -> u32 {
    let nu = n as usize;
    let (ks, kopt) = unsafe {
        (
            opt_slice_mut(keys, nu),
            if kept.is_null() {
                None
            } else {
                Some(opt_slice(kept, nu))
            },
        )
    };
    filter_unkept_edits(ks, kopt, nkeys_filter) as u32
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_am_root_cache_get(
    loc: CRelFileLocator,
    link_blk: u32,
    nlinks: u32,
    link_gen: u64,
    header_out: *mut u8,
    hdr_len: usize,
    root_out: *mut u8,
    root_len: usize,
    found_out: &mut bool,
) -> bool {
    SCOPE_ROOT_CACHE.with(|c| {
        let cache = c.borrow();
        let Some((found, h, r)) = cache.lookup(to_loc(loc), link_blk, nlinks, link_gen) else {
            return false;
        };
        if h.len() != hdr_len || (found && r.len() != root_len) {
            return false;
        }
        unsafe {
            opt_slice_mut(header_out, hdr_len).copy_from_slice(h);
            if found {
                opt_slice_mut(root_out, root_len).copy_from_slice(r);
            }
            *found_out = found;
        }
        true
    })
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_am_root_cache_put(
    loc: CRelFileLocator,
    link_blk: u32,
    nlinks: u32,
    link_gen: u64,
    found: bool,
    header: *const u8,
    hdr_len: usize,
    root: *const u8,
    root_len: usize,
) {
    let (h, r) = unsafe {
        (
            opt_slice(header, hdr_len),
            if found {
                opt_slice(root, root_len)
            } else {
                &[]
            },
        )
    };
    SCOPE_ROOT_CACHE.with(|c| {
        c.borrow_mut()
            .insert(to_loc(loc), link_blk, nlinks, link_gen, found, h, r)
    });
}
pub(crate) unsafe fn sift_rs_f2b_layout_apply_base_bins(
    base_nmeas: u32,
    has_base_bins: bool,
    meta_bin_meas: SiftMeasMaskC,
    meta_bin_cuts: *const [f64; 2],
    cfg_bin_meas: &mut SiftMeasMaskC,
    cfg_bin_cuts: *mut [f64; 2],
) {
    let nb = base_nmeas as usize;
    unsafe {
        let mut bm = cfg_bin_meas.to_wire();
        let mc = opt_slice(meta_bin_cuts, nb);
        let cc = opt_slice_mut(cfg_bin_cuts, nb);
        apply_layout_base_bins(nb, has_base_bins, meta_bin_meas.to_wire(), mc, &mut bm, cc);
        *cfg_bin_meas = SiftMeasMaskC::from_wire(bm);
    }
}
pub type BridgeCovLookupFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    gen_id: u64,
    found_out: *mut bool,
    old_gens_out: *mut u64,
    old_rows_out: *mut u64,
    nold_out: *mut u32,
    new_gens_out: *mut u64,
    nnew_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_bridge_coverage_walk(
    retired: *const u64,
    nretired: u32,
    live_gens: *const u64,
    nlive: u32,
    named_gens: *const u64,
    nnamed: u32,
    max_hops: u32,
    ctx: *mut c_void,
    lookup_cb: BridgeCovLookupFn,
    covered_out: &mut *mut u64,
    ncovered_out: &mut u32,
    unnamed_rows_out: &mut u64,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (ret, live_sl, named_sl) = (
            opt_slice(retired, nretired as usize),
            opt_slice(live_gens, nlive as usize),
            opt_slice(named_gens, nnamed as usize),
        );
        let live: HashSet<u64> = live_sl.iter().copied().filter(|&g| g != 0).collect();
        let named: HashSet<u64> = named_sl.iter().copied().filter(|&g| g != 0).collect();
        let res = walk_bridge_coverage::<SiftError>(ret, &live, &named, max_hops, |gen_id| {
            let mut found = false;
            let mut old_gens = [0u64; 32];
            let mut old_rows = [0u64; 32];
            let mut new_gens = [0u64; 16];
            let (nold, nnew) = sift_pg_base::guard::host_out((0u32, 0u32), |(nold, nnew), eb| {
                lookup_cb(
                    ctx,
                    gen_id,
                    &mut found,
                    old_gens.as_mut_ptr(),
                    old_rows.as_mut_ptr(),
                    nold,
                    new_gens.as_mut_ptr(),
                    nnew,
                    eb,
                )
            })?;
            if !found {
                return Ok(None);
            }
            let o = (0..(nold as usize).min(32))
                .map(|i| (old_gens[i], old_rows[i]))
                .collect();
            let n = new_gens[..(nnew as usize).min(16)].to_vec();
            Ok(Some(BridgeLookupRec {
                old_gens: o,
                new_gens: n,
            }))
        })?;
        match res {
            Some((cov, unnamed)) => {
                let ptr = super::state::alloc_copy_host(&cov)?;
                *covered_out = ptr;
                *ncovered_out = cov.len() as u32;
                *unnamed_rows_out = unnamed;
                *ok_out = true;
            }
            None => {
                *covered_out = core::ptr::null_mut();
                *ncovered_out = 0;
                *ok_out = false;
            }
        }
        Ok(())
    }
}
