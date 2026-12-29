use crate::abi::bm::{
    SIFT_CONN_MAX_CONNECTIONS, SIFT_SCOPE_JOURNALS, SiftColFillC, SiftConnStampC,
};
use crate::bm25::SiftSegEntry;
use crate::core::SiftColBatchC;
use crate::leaf::pg;
use crate::leaf::segment_callbacks::{maintenance_work_mem, pg_prng_seed, pg_prng_uint64_range};
use crate::scope::SiftScopeStampsC;
use crate::scope::fill::{ScopeSrcC, SiftScopeFillHeadC};
use crate::store::ops::dir_read_rs;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSlot, HostSnap};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
pub(crate) type SiftConnKeyFn = unsafe extern "C" fn(*mut c_void, i64, i64);
#[repr(C)]
#[derive(Debug)]
pub struct SiftConnProbeC {
    pub parent: u32,
    pub index: u32,
    pub keytype: u32,
    pub _pad0: u32,
    pub km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub pos: i16,
    pub reads: [i16; 2],
    pub _pad1: i16,
    pub nreads: c_int,
    pub _pad2: u32,
    pub snap: *mut HostSnap,
    pub cx: *mut HostMemCtx,
    pub seen: *mut sift_abi::handles::HTAB,
}
#[repr(C)]
#[derive(Debug, Default)]
pub struct SiftConnProbeScanC {
    pub heap: *mut HostRel,
    pub idx: *mut HostRel,
    pub ix: [u64; 10],
}
#[repr(C)]
pub(crate) struct FillConnC {
    pub(crate) found: c_int,
    pub(crate) fk_leaf: c_int,
    pub(crate) stamp: SiftConnStampC,
    pub(crate) keys: *mut c_void,
    pub(crate) probe: *mut SiftConnProbeC,
    pub(crate) one: *mut bool,
    pub(crate) one_cap: u32,
    pub(crate) orphans: bool,
}
#[repr(C)]
pub(crate) struct SiftConnFillC {
    pub(crate) hook: SiftColFillC,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) nconn: c_int,
    pub(crate) _pad0: u32,
    pub(crate) snap: *mut HostSnap,
    pub(crate) c: [FillConnC; SIFT_CONN_MAX_CONNECTIONS],
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftConnStaleC {
    pub(crate) n: c_int,
    pub(crate) _pad0: u32,
    pub(crate) snap: *mut HostSnap,
    pub(crate) heap: [*mut c_void; SIFT_CONN_MAX_CONNECTIONS],
    pub(crate) index: [*mut c_void; SIFT_CONN_MAX_CONNECTIONS],
    pub(crate) lineage: [u64; SIFT_CONN_MAX_CONNECTIONS],
    pub(crate) horizon: [u32; SIFT_CONN_MAX_CONNECTIONS],
    pub(crate) vouches: [bool; SIFT_CONN_MAX_CONNECTIONS],
    pub(crate) rows: [f64; SIFT_CONN_MAX_CONNECTIONS],
}
pub(crate) unsafe fn sift_r3_scope_cut_info(
    r: *const c_void,
    scope: c_int,
    scope_leaf_out: &mut c_int,
    time_leaf_out: &mut c_int,
) {
    let c = unsafe { pg::scope_time_leaf(r.cast_mut().cast(), i64::from(scope)) };
    let tl = c.0 as i64 as c_int;
    *scope_leaf_out = c.1 as c_int;
    *time_leaf_out = tl;
}
pub(crate) unsafe fn sift_r3_scope_fill_init_hook(head: *mut SiftScopeFillHeadC) {
    unsafe { pg::hook(head.cast()) };
}
pub(crate) unsafe fn sift_r3_scope_register_drop(
    mcxt: *mut HostMemCtx,
    state: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> Result<(), SiftError> {
    crate::common::host_out((), |_, err| unsafe {
        crate::execution_kernels::sift_host_mcxt_register_cb(mcxt, drop_fn, state, err)
    })
}
pub(crate) unsafe fn sift_r3_scope_snap_begin() -> Result<(*mut HostSnap, bool), SiftError> {
    let c = pg::run(|err| unsafe { pg::raw::latest_snapshot(err) })?;
    Ok((c.0 as usize as *mut HostSnap, c.1))
}
pub(crate) unsafe fn sift_r3_scope_snap_end(snap: *mut HostSnap) -> Result<(), SiftError> {
    pg::run(|err| unsafe { pg::raw::unregister_snapshot(snap, err) })
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_r3_scope_snap_xmin(snap: *mut HostSnap) -> u32 {
    unsafe { pg::xmin(snap) as u32 }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_scope_open_all(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    snap: *mut HostSnap,
    n_out: &mut c_int,
    nsrc_out: *mut c_int,
    srcs_out: *mut ScopeSrcC,
    stamps_out: *mut SiftConnStampC,
    fk_leaves_out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        *n_out = 0;
        let c = pg::run(|err| pg::raw::scope_info(index.cast(), mcxt, err))?;
        if c.0 == 0 {
            return Ok(());
        }
        let (n, specs, rel_p, indrelid) = (c.1 as usize, c.2, c.3, c.4 as u32);
        let heap = pg::run(|err| pg::raw::table_open(u64::from(indrelid), err))?;
        let snap_xmin = pg::xmin(snap) as u32;
        *n_out = n as c_int;
        let res = (|| -> Result<(), SiftError> {
            for i in 0..n {
                let (src0, stamp0) = (srcs_out.add(i * 3), stamps_out.add(i * SIFT_SCOPE_JOURNALS));
                let s0 = pg::run(|err| {
                    pg::raw::scope_relation(
                        index,
                        specs,
                        i as i64,
                        src0.cast(),
                        0,
                        rel_p,
                        heap.cast(),
                        mcxt,
                        err,
                    )
                })?;
                let nsrc = s0.0 as usize;
                *nsrc_out.add(i) = nsrc as c_int;
                *fk_leaves_out.add(i) = s0.1 as c_int;
                for h in 1..nsrc {
                    let srch = src0.add(h);
                    pg::run(|err| {
                        pg::raw::scope_relation(
                            index,
                            specs,
                            i as i64,
                            srch.cast(),
                            h as i64,
                            ptr::null_mut(),
                            heap.cast(),
                            ptr::null_mut(),
                            err,
                        )
                    })?;
                    (*srch).km = if h == 1 { (*src0).km } else { (*src0).kma };
                    (*srch).kma = ptr::null_mut();
                }
                let tc = pg::run(|err| {
                    pg::raw::scope_take(index.cast(), i as i64, snap, stamp0.cast(), err)
                })?;
                if (tc as i64) != 0 {
                    for j in 0..nsrc {
                        (*stamp0.add(j)).xmin = snap_xmin;
                    }
                }
            }
            Ok(())
        })();
        let _ = pg::run(|err| pg::raw::table_close(heap.cast(), err));
        res
    }
}
pub(crate) use pg::table_close as sift_r3_scope_close_rel;
pub(crate) unsafe fn sift_r3_scope_carry_info(
    index: *mut HostRel,
    nj_out: *mut c_int,
) -> Result<c_int, SiftError> {
    let c = pg::run(|err| unsafe { pg::raw::scope_config(index.cast(), nj_out.cast(), err) })?;
    Ok(c as c_int)
}
pub(crate) unsafe fn sift_r3_scope_parent_rows(rel: *mut HostRel) -> Result<f64, SiftError> {
    Ok(pg::run(|err| unsafe { pg::raw::table_relation_estimate_size(rel.cast(), true, err) })?.2)
}
#[inline]
pub(crate) fn sift_r3_scope_maint_work_mem_kb() -> usize {
    unsafe { maintenance_work_mem as usize }
}
pub(crate) fn sift_r3_scope_refuse_entries(max_entries: u32) -> Result<(), sift_host::SiftError> {
    unsafe { pg::scope_limit_error(u64::from(max_entries), core::ptr::null_mut()) }
}
pub(crate) unsafe fn sift_r3_scope_scan_pairs(
    src: *const ScopeSrcC,
    snap: *mut HostSnap,
    cb: SiftConnKeyFn,
    arg: *mut c_void,
    collect_km: bool,
) -> Result<(), SiftError> {
    unsafe {
        let s = &*src;
        if collect_km && !s.km.is_null() {
            pg::run(|err| pg::raw::keymap_collect_begin(s.km, err))?;
        }
        conn_scan_pairs_rs(s.rel, s.btree, s.a, s.kma, s.b, s.km, snap, cb, arg)?;
        if collect_km && !s.km.is_null() {
            pg::run(|err| pg::raw::keymap_collect_end(s.km, err))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_scope_probe_begin(
    cx: *mut HostMemCtx,
    src: *const ScopeSrcC,
    by: i16,
    out_att: i16,
    snap: *mut HostSnap,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let s = &*src;
        let p = conn_probe_begin_on_rs(cx, s.rel.cast(), s.btree, by, snap)?;
        conn_probe_reads_rs(&mut *p, out_att, 0);
        if by == s.b && !s.km.is_null() {
            conn_probe_codec_rs(p, s.km);
        }
        if by == s.a && !s.kma.is_null() {
            conn_probe_codec_rs(p, s.kma);
        }
        Ok(p.cast())
    }
}
pub(crate) unsafe fn sift_r3_scope_probe_open_run(
    probe: *mut c_void,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let s = crate::root::pg_callbacks::palloc_cur(size_of::<SiftConnProbeScanC>(), true)?
            .cast::<SiftConnProbeScanC>();
        conn_probe_open_rs(probe.cast(), s)?;
        if !km.is_null() {
            pg::run(|err| pg::raw::keymap_hold(km, err))?;
        }
        Ok(s.cast())
    }
}
struct ProbeCollectCtx<'a> {
    out_att: i16,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    keys: &'a mut Vec<i64>,
}
unsafe extern "C" fn probe_collect_cb(arg: *mut c_void, slot: *mut c_void) -> bool {
    unsafe {
        let ctx = &mut *arg.cast::<ProbeCollectCtx<'_>>();
        let mut got = None;
        pg_global::result(|| {
            got = conn_slot_code_rs(slot.cast(), ctx.out_att, ctx.km)?;
            Ok(())
        });
        if let Some(k) = got {
            ctx.keys.push(k);
        }
        true
    }
}
pub(crate) unsafe fn sift_r3_scope_probe_key(
    probe: *mut c_void,
    run: *mut c_void,
    out_att: i16,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    val: i64,
    keys: &mut Vec<i64>,
) -> Result<(), sift_host::SiftError> {
    let mut ctx = ProbeCollectCtx { out_att, km, keys };
    unsafe {
        conn_probe_key_rs(
            probe.cast(),
            run.cast(),
            val,
            probe_collect_cb,
            (&raw mut ctx).cast(),
        )
    }
}
pub(crate) unsafe fn sift_r3_scope_probe_close_run(
    run: *mut c_void,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
) -> Result<(), SiftError> {
    unsafe {
        if !km.is_null() {
            pg::run(|err| pg::raw::keymap_release(km, err))?;
        }
        conn_probe_close_rs(run.cast())?;
        crate::table::host_helpers::host_free(run);
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_scope_fill_member_pg(
    kma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    ty: u32,
    datum: usize,
    out: &mut i64,
) -> Result<(), SiftError> {
    if !kma.is_null() {
        let kc = pg::run(|err| unsafe { pg::raw::keymap_code(kma, datum as u64, err) })?;
        *out = if kc.0 != 0 { kc.1 } else { 0 };
    } else {
        *out = unsafe { pg::datum_get_int16(u64::from(ty), datum as u64) as i64 };
    }
    Ok(())
}
pub(crate) unsafe fn sift_r3_scope_keymap_batch_codes(
    kma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    b: *const SiftColBatchC,
    fk_leaf: c_int,
    out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::keymap_batch_codes(kma, b.cast_mut().cast(), i64::from(fk_leaf), out.cast()) }
}
pub(crate) unsafe fn sift_r3_meta_floor_get(
    meta: *const c_void,
    scope: c_int,
    out: *mut SiftConnStampC,
) {
    unsafe { pg::meta_floor_get(out.cast(), meta.cast_mut().cast(), i64::from(scope)) };
}
pub(crate) unsafe fn sift_r3_meta_floor_put(
    meta: *mut c_void,
    scope: c_int,
    stamp: *const SiftConnStampC,
) {
    unsafe { pg::meta_floor_set(meta.cast(), i64::from(scope), stamp.cast_mut().cast()) };
}
pub(crate) unsafe fn sift_r3_dir_read_full(
    index: *mut HostRel,
) -> Result<(*mut c_void, *const c_void), SiftError> {
    let snap = crate::common::host_out(ptr::null_mut(), |snap, err| {
        dir_read_rs(index, true, ptr::null(), snap, err)
    })?;
    Ok((snap.cast(), snap.cast()))
}
#[inline]
pub(crate) unsafe fn sift_r3_dir_segs_raw(
    dir: *const c_void,
    nsegs_out: &mut c_int,
) -> *const SiftSegEntry {
    unsafe {
        let p = dir.cast::<u8>();
        *nsegs_out = c_int::from(ptr::read_unaligned(p.add(4).cast::<u16>()));
        p.add(8).cast()
    }
}
pub(crate) unsafe fn sift_r3_scope_dir_update_put(
    index: *mut HostRel,
    fs: *const SiftScopeStampsC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::put_directory(index.cast(), fs.cast_mut().cast()) }
}
pub(crate) unsafe fn sift_r3_scope_precheck_info(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<(c_int, u32), SiftError> {
    let c = pg::run(|err| unsafe { pg::raw::scope_count(index.cast(), heap, err) })?;
    Ok((c.1 as c_int, c.0 as u32))
}
pub(crate) unsafe fn sift_r3_scope_sample_open(
    heap: *mut HostRel,
) -> Result<(*mut HostSnap, *mut HostSlot), SiftError> {
    let c = pg::run(|err| unsafe { pg::raw::snapshot_slot_create(heap, err) })?;
    Ok((c.0 as usize as *mut HostSnap, c.1.cast()))
}
pub(crate) unsafe fn sift_r3_scope_sample_close(
    snap: *mut HostSnap,
    slot: *mut HostSlot,
) -> Result<(), SiftError> {
    pg::run(|err| unsafe { pg::raw::snapshot_slot_drop(slot.cast(), snap.cast(), err) })
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_scope_sample_run(
    fill: *mut SiftScopeFillHeadC,
    scope: c_int,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut HostSnap,
    slot: *mut HostSlot,
    start: u32,
    nblocks: u32,
    fk: &mut *mut i64,
    nulls: &mut *mut u64,
    cap: &mut u32,
) -> Result<u32, SiftError> {
    unsafe {
        let ac =
            pg::run(|err| pg::raw::scope_attribute(index.cast(), heap, i64::from(scope), err))?;
        let (attno, typid) = (ac.1 as i16, ac.0 as u32);
        let scan = pg::run(|err| {
            pg::raw::heap_scan_begin(heap, snap, u64::from(start), u64::from(nblocks), false, err)
        })?
        .0;
        let res = (|| -> Result<u32, SiftError> {
            let mut n = 0u32;
            loop {
                if pg::run(|err| pg::raw::heap_scan_next(scan, slot.cast(), err))? == 0 {
                    break;
                }
                let dc = pg::run(|err| pg::raw::slot_getattr(slot.cast(), i64::from(attno), err))?;
                let (isnull, datum) = (dc.2, dc.1 as usize);
                if n >= *cap {
                    let ncap = (*cap * 2).max(1024);
                    let fk_bytes = (ncap as usize) * size_of::<i64>();
                    let nl_bytes = ((ncap as usize).div_ceil(64)) * size_of::<u64>();
                    let new_fk = crate::common::host_out(ptr::null_mut(), |p, err| {
                        match crate::leaf::helpers::cpg_grow_huge((*fk).cast(), fk_bytes, err) {
                            Ok(v) => {
                                *p = v;
                                sift_abi::SiftStatus::Ok
                            }
                            Err(st) => st,
                        }
                    })?;
                    let new_nl = crate::common::host_out(ptr::null_mut(), |p, err| {
                        match crate::leaf::helpers::cpg_grow_huge((*nulls).cast(), nl_bytes, err) {
                            Ok(v) => {
                                *p = v;
                                sift_abi::SiftStatus::Ok
                            }
                            Err(st) => st,
                        }
                    })?;
                    *cap = ncap;
                    *fk = new_fk.cast();
                    *nulls = new_nl.cast();
                }
                if n % 64 == 0 {
                    *(*nulls).add((n / 64) as usize) = 0;
                }
                if isnull {
                    *(*nulls).add((n / 64) as usize) |= 1u64 << (n % 64);
                } else {
                    let mut m = 0i64;
                    crate::scope::fill::sift_rs_scope_fill_member(
                        fill, scope, typid, datum, &mut m,
                    )?;
                    *(*fk).add(n as usize) = m;
                }
                n += 1;
            }
            Ok(n)
        })();
        let _ = pg::run(|err| pg::raw::heap_scan_end(ptr::null_mut(), scan, err));
        res
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_scope_sample_check_refuse(
    index: *mut HostRel,
    scope: c_int,
    ratio: f64,
    se: f64,
    sigmas: f64,
    rows: f64,
    n: c_int,
    run_blocks: u32,
    nblocks: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::scope_journal(
            index.cast(),
            i64::from(scope),
            sigmas.to_bits(),
            rows.to_bits(),
            ratio,
            se,
            i64::from(n),
            u64::from(run_blocks),
            u64::from(nblocks),
        )
    }
    .map(|_| ())
}
#[inline]
pub(crate) unsafe fn sift_r3_pg_prng_seed(state: *mut u64, seed: u64) {
    unsafe { pg_prng_seed(state, seed) };
}
#[inline]
pub(crate) unsafe fn sift_r3_pg_prng_range(state: *mut u64, lo: u64, hi: u64) -> u64 {
    unsafe { pg_prng_uint64_range(state, lo, hi) }
}
pub(crate) use crate::conn::pg::fill::*;
pub(crate) use crate::conn::pg::probe::*;
