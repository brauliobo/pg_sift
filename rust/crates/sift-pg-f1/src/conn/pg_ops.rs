//! Rust orchestration for Format 1 scope/conn PG hooks (`sift_conn_scan_pairs`,
//! `sift_conn_probe_*`, `sift_conn_fill_*`, `sift_conn_stale_*`, `sift_r3_scope_*`)
//! moved out of `f1_pg_scope.c`.

use crate::leaf::helpers::cpg_out;
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, HostRel, HostSlot, HostSnap, SiftErrBuf, SiftStatus};

use crate::abi::bm::{
    SIFT_CONN_MAX_CONNECTIONS, SIFT_SCOPE_JOURNALS, SiftColFillC, SiftConnStampC,
};
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_palloc;
use crate::core::SiftColBatchC;
use crate::leaf::segment_callbacks::{maintenance_work_mem, pg_prng_seed, pg_prng_uint64_range};
use crate::scope::SiftScopeStampsC;
use crate::scope::fill::{ScopeSrcC, SiftScopeFillHeadC};
use crate::store::store_ops::dir_read_rs;
use sift_pg_base::pg::frame::pg_rs_call;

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
    pub seen: *mut c_void,
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftConnProbeScanC {
    pub heap: *mut HostRel,
    pub idx: *mut HostRel,
    pub ix: [u64; 10],
}

#[repr(C)]
pub(super) struct FillConnC {
    pub(super) found: c_int,
    pub(super) fk_leaf: c_int,
    pub(super) stamp: SiftConnStampC,
    pub(super) keys: *mut c_void,
    pub(super) probe: *mut SiftConnProbeC,
    pub(super) one: *mut bool,
    pub(super) one_cap: u32,
    pub(super) orphans: bool,
}

#[repr(C)]
pub(super) struct SiftConnFillC {
    pub(super) hook: SiftColFillC,
    pub(super) cx: *mut HostMemCtx,
    pub(super) nconn: c_int,
    pub(super) _pad0: u32,
    pub(super) snap: *mut HostSnap,
    pub(super) c: [FillConnC; SIFT_CONN_MAX_CONNECTIONS],
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftConnStaleC {
    pub(super) n: c_int,
    pub(super) _pad0: u32,
    pub(super) snap: *mut HostSnap,
    pub(super) heap: [*mut c_void; SIFT_CONN_MAX_CONNECTIONS],
    pub(super) index: [*mut c_void; SIFT_CONN_MAX_CONNECTIONS],
    pub(super) lineage: [u64; SIFT_CONN_MAX_CONNECTIONS],
    pub(super) horizon: [u32; SIFT_CONN_MAX_CONNECTIONS],
    pub(super) vouches: [bool; SIFT_CONN_MAX_CONNECTIONS],
    pub(super) rows: [f64; SIFT_CONN_MAX_CONNECTIONS],
}

// =========================================================================
// Scope PG hooks (replacing `sift_r3_scope_*` in `f1_pg_scope.c`)
// =========================================================================

pub(crate) unsafe fn sift_r3_scope_cut_info(
    r: *const c_void,
    scope: c_int,
    scope_leaf_out: &mut c_int,
    time_leaf_out: &mut c_int,
) {
    // SAFETY: non-throwing accessor.
    let c = unsafe { pg::scope_time_leaf(r.cast_mut(), i64::from(scope)) };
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct call to `sift_host_mcxt_register_cb`.
    unsafe { crate::execution_kernels::sift_host_mcxt_register_cb(mcxt, drop_fn, state, err) }
}

pub(crate) unsafe fn sift_r3_scope_snap_begin(
    snap_out: *mut *mut HostSnap,
    is_par_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::latest_snapshot(err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *snap_out = c.0 as usize as *mut HostSnap;
            *is_par_out = c.1;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_scope_snap_end(
    snap: *mut HostSnap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::unregister_snapshot(snap, err) }.0
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_r3_scope_snap_xmin(snap: *mut HostSnap) -> u32 {
    // SAFETY: non-throwing snapshot field read.
    unsafe { pg::xmin(snap) as u32 }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_scope_open_all(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    snap: *mut HostSnap,
    n_out: *mut c_int,
    nsrc_out: *mut c_int,
    srcs_out: *mut ScopeSrcC,
    stamps_out: *mut SiftConnStampC,
    fk_leaves_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initialize count.
    unsafe { *n_out = 0 };
    let (st, c) = unsafe { pg::raw::scope_info(index.cast(), mcxt, err) };
    if st != SiftStatus::Ok || c.0 == 0 {
        return st;
    }
    let n = c.1 as usize;
    let specs = c.2;
    let rel_p = c.3;
    let indrelid = c.4 as u32;
    let hc = crate::pg_value!(unsafe { pg::raw::table_open(u64::from(indrelid), err) });
    let heap = hc;
    let snap_xmin = {
        // SAFETY: non-throwing snapshot xmin read.
        unsafe { pg::xmin(snap) as u32 }
    };
    let mut out_st = SiftStatus::Ok;
    // SAFETY: valid out pointer.
    unsafe { *n_out = n as c_int };
    for i in 0..n {
        // SAFETY: caller provides space for `n * 3` ScopeSrcC and `n * SIFT_SCOPE_JOURNALS` stamps.
        let (src0, stamp0) =
            unsafe { (srcs_out.add(i * 3), stamps_out.add(i * SIFT_SCOPE_JOURNALS)) };
        let (st, s0) = unsafe {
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
        };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        let nsrc = s0.0 as usize;
        // SAFETY: valid out pointers.
        unsafe {
            *nsrc_out.add(i) = nsrc as c_int;
            *fk_leaves_out.add(i) = s0.1 as c_int;
        }
        for h in 1..nsrc {
            let srch = unsafe { src0.add(h) };
            let (st, _) = unsafe {
                pg::raw::scope_relation(
                    index,
                    specs,
                    i as i64,
                    srch.cast(),
                    h as i64,
                    core::ptr::null_mut(),
                    heap.cast(),
                    core::ptr::null_mut(),
                    err,
                )
            };
            if st != SiftStatus::Ok {
                out_st = st;
                break;
            }
            // SAFETY: sets hop keymap pointers matching `f1_pg_scope.c`.
            unsafe {
                (*srch).km = if h == 1 { (*src0).km } else { (*src0).kma };
                (*srch).kma = ptr::null_mut();
            }
        }
        if out_st != SiftStatus::Ok {
            break;
        }
        let (st, tc) =
            unsafe { pg::raw::scope_take(index.cast(), i as i64, snap, stamp0.cast(), err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        if (tc as i64) != 0 {
            for j in 0..nsrc {
                // SAFETY: sets fallback xmin on non-OK take.
                unsafe { (*stamp0.add(j)).xmin = snap_xmin };
            }
        }
    }

    let mut eb2 = SiftErrBuf::zeroed();
    // SAFETY: closes heap relation.
    let _ = unsafe { pg::raw::table_close(heap.cast(), &mut eb2).0 };
    out_st
}

pub(crate) unsafe fn sift_r3_scope_close_rel(
    rel: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::table_close(rel) }
}

pub(crate) unsafe fn sift_r3_scope_carry_info(
    index: *mut HostRel,
    n_out: &mut c_int,
    nj_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::scope_config(index.cast(), nj_out.cast(), err) };
    if st == SiftStatus::Ok {
        *n_out = c as c_int;
    }
    st
}

pub(crate) unsafe fn sift_r3_scope_parent_rows(
    rel: *mut HostRel,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let call = unsafe { pg::raw::table_relation_estimate_size(rel.cast(), true, err) };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c.2) }
}

#[inline]
pub(crate) unsafe fn sift_r3_scope_maint_work_mem_kb() -> usize {
    // SAFETY: reads PG global `maintenance_work_mem`.
    unsafe { maintenance_work_mem as usize }
}

pub(crate) unsafe fn sift_r3_scope_refuse_entries(
    max_entries: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::scope_limit_error(u64::from(max_entries), core::ptr::null_mut()) }
}

pub(crate) unsafe fn sift_r3_scope_scan_pairs(
    src: *const ScopeSrcC,
    snap: *mut HostSnap,
    cb: SiftConnKeyFn,
    arg: *mut c_void,
    collect_km: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: valid `ScopeSrcC` pointer.
    let s = unsafe { &*src };
    if collect_km && !s.km.is_null() {
        crate::pg_value!(unsafe { pg::raw::keymap_collect_begin(s.km, err) });
    }
    let st =
        unsafe { conn_scan_pairs_rs(s.rel, s.btree, s.a, s.kma, s.b, s.km, snap, cb, arg, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if collect_km && !s.km.is_null() {
        return unsafe { pg::raw::keymap_collect_end(s.km, err).0 };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_scope_probe_begin(
    cx: *mut HostMemCtx,
    src: *const ScopeSrcC,
    by: i16,
    out_att: i16,
    snap: *mut HostSnap,
    probe_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: valid `ScopeSrcC` pointer.
    let s = unsafe { &*src };
    let mut p = ptr::null_mut();
    crate::try_status!(unsafe {
        conn_probe_begin_on_rs(cx, s.rel.cast(), s.btree, by, snap, &mut p, err)
    });
    // SAFETY: `p` freshly allocated.
    unsafe { conn_probe_reads_rs(p, out_att, 0) };
    if by == s.b && !s.km.is_null() {
        crate::try_status!(unsafe { conn_probe_codec_rs(p, s.km, err) });
    }
    if by == s.a && !s.kma.is_null() {
        crate::try_status!(unsafe { conn_probe_codec_rs(p, s.kma, err) });
    }
    // SAFETY: valid out pointer.
    unsafe { *probe_out = p.cast() };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_scope_probe_open_run(
    probe: *mut c_void,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    run_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `SiftConnProbeScanC` in CurrentMemoryContext.
    let mut raw = ptr::null_mut();
    crate::try_status!(unsafe {
        sift_cpg_palloc(
            ptr::null_mut(),
            size_of::<SiftConnProbeScanC>(),
            true,
            &mut raw,
            err,
        )
    });
    let s = raw.cast::<SiftConnProbeScanC>();
    crate::try_status!(unsafe { conn_probe_open_rs(probe.cast(), s, err) });
    if !km.is_null() {
        crate::pg_value!(unsafe { pg::raw::keymap_hold(km, err) });
    }
    // SAFETY: valid out pointer.
    unsafe { *run_out = s.cast() };
    SiftStatus::Ok
}

struct ProbeCollectCtx {
    pub(super) out_att: i16,
    pub(super) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(super) cb: unsafe extern "C" fn(*mut c_void, i64),
    pub(super) arg: *mut c_void,
}

unsafe extern "C" fn probe_collect_cb(arg: *mut c_void, slot: *mut c_void) -> bool {
    // SAFETY: `arg` points to stack `ProbeCollectCtx`.
    let ctx = unsafe { &*arg.cast::<ProbeCollectCtx>() };
    let mut k = 0i64;
    let mut ok = false;
    // SAFETY: runs `conn_slot_code_rs` via `pg_rs_call` (zero live Drops).
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            conn_slot_code_rs(slot.cast(), ctx.out_att, ctx.km, &mut k, &mut ok, eb)
        })
    };
    if ok {
        // SAFETY: forwards matched key to callback.
        unsafe { (ctx.cb)(ctx.arg, k) };
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_scope_probe_key(
    probe: *mut c_void,
    run: *mut c_void,
    out_att: i16,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    val: i64,
    cb: unsafe extern "C" fn(*mut c_void, i64),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ctx = ProbeCollectCtx {
        out_att,
        km,
        cb,
        arg,
    };
    // SAFETY: invokes `conn_probe_key_rs`.
    unsafe {
        conn_probe_key_rs(
            probe.cast(),
            run.cast(),
            val,
            probe_collect_cb,
            (&raw mut ctx).cast(),
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_scope_probe_close_run(
    run: *mut c_void,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !km.is_null() {
        crate::pg_value!(unsafe { pg::raw::keymap_release(km, err) });
    }
    let st = unsafe { conn_probe_close_rs(run.cast(), err) };
    if st == SiftStatus::Ok {
        // SAFETY: `run` was palloc'd in `sift_r3_scope_probe_open_run`.
        unsafe { crate::table::host_helpers::host_free(run) };
    }
    st
}

pub(crate) unsafe fn sift_r3_scope_fill_member_pg(
    kma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    ty: u32,
    datum: usize,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !kma.is_null() {
        let (st, kc) = unsafe { pg::raw::keymap_code(kma, datum as u64, err) };
        if st == SiftStatus::Ok {
            // SAFETY: valid out pointer.
            unsafe { *out = if kc.0 != 0 { kc.1 } else { 0 } };
        }
        return st;
    }
    let call = (sift_abi::SiftStatus::Ok, unsafe {
        pg::datum_get_int16(u64::from(ty), datum as u64)
    });
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c as i64) }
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
    unsafe { pg::meta_floor_get(out.cast(), meta.cast_mut(), i64::from(scope)) };
}

pub(crate) unsafe fn sift_r3_meta_floor_put(
    meta: *mut c_void,
    scope: c_int,
    stamp: *const SiftConnStampC,
) {
    unsafe { pg::meta_floor_set(meta, i64::from(scope), stamp.cast_mut().cast()) };
}

pub(crate) unsafe fn sift_r3_dir_read_full(
    index: *mut HostRel,
    dir_out: &mut *mut c_void,
    meta_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut snap = ptr::null_mut();
    let st = dir_read_rs(index, true, ptr::null(), &mut snap, err);
    if st == SiftStatus::Ok {
        // SAFETY: `meta` is at offset 0 of `CSiftDirSnapshot`.
        unsafe {
            *dir_out = snap.cast();
            *meta_out = snap.cast();
        }
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_dir_segs_raw(
    dir: *const c_void,
    nsegs_out: &mut c_int,
) -> *const SiftSegEntry {
    // SAFETY: `SiftDirectoryData`: `nsegs` (u16) @ offset 4, `segs[]` @ offset 8.
    unsafe {
        let p = dir.cast::<u8>();
        *nsegs_out = c_int::from(ptr::read_unaligned(p.add(4).cast::<u16>()));
        p.add(8).cast()
    }
}

pub(crate) unsafe fn sift_r3_scope_dir_update_lower(
    index: *mut HostRel,
    mine: *const SiftScopeStampsC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::lower_directory(index.cast(), mine.cast_mut().cast()) }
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
    n_out: &mut c_int,
    nblocks_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::scope_count(index.cast(), heap, err) };
    if st == SiftStatus::Ok {
        *n_out = c.1 as c_int;
        *nblocks_out = c.0 as u32;
    }
    st
}

pub(crate) unsafe fn sift_r3_scope_precheck_minor_err(
    index: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::scope_index_error(index.cast()) }
}

pub(crate) unsafe fn sift_r3_scope_sample_open(
    heap: *mut HostRel,
    snap_out: &mut *mut HostSnap,
    slot_out: *mut *mut HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::snapshot_slot_create(heap, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *snap_out = c.0 as usize as *mut HostSnap;
            *slot_out = c.1.cast();
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_scope_sample_close(
    snap: *mut HostSnap,
    slot: *mut HostSlot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::snapshot_slot_drop(slot.cast(), snap.cast(), err) }.0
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
    nrows_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ac = crate::pg_value!(unsafe {
        pg::raw::scope_attribute(index.cast(), heap, i64::from(scope), err)
    });
    let attno = ac.1 as i16;
    let typid = ac.0 as u32;
    let sc = crate::pg_value!(unsafe {
        pg::raw::heap_scan_begin(heap, snap, u64::from(start), u64::from(nblocks), false, err)
    });
    let scan = sc.0;
    let mut n = 0u32;
    let mut out_st = SiftStatus::Ok;
    loop {
        let (st, nc) = unsafe { pg::raw::heap_scan_next(scan, slot.cast(), err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        if nc == 0 {
            break;
        }
        let (st, dc) = unsafe { pg::raw::slot_getattr(slot.cast(), i64::from(attno), err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        let isnull = dc.2;
        let datum = dc.1 as usize;
        // SAFETY: grows `fk` and `nulls` buffers in CurrentMemoryContext as needed.
        unsafe {
            if n >= *cap {
                let ncap = (*cap * 2).max(1024);
                let fk_bytes = (ncap as usize) * size_of::<i64>();
                let nl_bytes = ((ncap as usize).div_ceil(64)) * size_of::<u64>();
                let new_fk = match crate::leaf::helpers::cpg_grow_huge((*fk).cast(), fk_bytes, err)
                {
                    Ok(p) => p,
                    Err(st) => {
                        out_st = st;
                        break;
                    }
                };
                let new_nl =
                    match crate::leaf::helpers::cpg_grow_huge((*nulls).cast(), nl_bytes, err) {
                        Ok(p) => p,
                        Err(st) => {
                            out_st = st;
                            break;
                        }
                    };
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
                let st = sift_pg_base::guard::run_ffi(err, || {
                    crate::scope::fill::sift_rs_scope_fill_member(fill, scope, typid, datum, &mut m)
                });
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
                *(*fk).add(n as usize) = m;
            }
        }
        n += 1;
    }

    let mut eb2 = SiftErrBuf::zeroed();
    let _ = unsafe { pg::raw::heap_scan_end(core::ptr::null_mut(), scan, &mut eb2).0 };
    if out_st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *nrows_out = n };
    }
    out_st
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
    // SAFETY: direct non-throwing PG libpgcommon math helper.
    unsafe { pg_prng_seed(state, seed) };
}

#[inline]
pub(crate) unsafe fn sift_r3_pg_prng_range(state: *mut u64, lo: u64, hi: u64) -> u64 {
    // SAFETY: direct non-throwing PG libpgcommon math helper.
    unsafe { pg_prng_uint64_range(state, lo, hi) }
}

pub(crate) use super::pg_fill::*;
pub(crate) use super::pg_probe::*;
