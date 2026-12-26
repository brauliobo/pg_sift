//! Rust orchestration for Format 1 scope/conn PG hooks (`sift_conn_scan_pairs`,
//! `sift_conn_probe_*`, `sift_conn_fill_*`, `sift_conn_stale_*`, `sift_r3_scope_*`)
//! moved out of `f1_pg_scope.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::pg_prim::sift_cpg_palloc;
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_bm_ffi::abi::{
    SIFT_CONN_MAX_CONNECTIONS, SIFT_SCOPE_JOURNALS, SiftColFillC, SiftConnStampC,
};
use crate::r3_f1_bm_ffi::leaf_b1::{
    b1_op, b1_q, maintenance_work_mem, pg_prng_seed, pg_prng_uint64_range,
};
use crate::r3_f1_bm_ffi::scope::SiftScopeStampsC;
use crate::r3_f1_bm_ffi::scope::fill::{ScopeSrcC, SiftScopeFillHeadC};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_ct_ffi::core_f1_store_ops::{CSiftDirSnapshot, dir_read_rs};

use sift_abi::pg::{INT2OID, INT4OID, TEXTOID, UUIDOID};

pub(crate) type SiftConnKeyFn = unsafe extern "C" fn(*mut c_void, i64, i64);
pub(crate) type SiftConnProbeFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;

#[repr(C)]
pub struct SiftConnProbeC {
    pub parent: u32,
    pub index: u32,
    pub keytype: u32,
    pub _pad0: u32,
    pub km: *mut c_void,
    pub pos: i16,
    pub reads: [i16; 2],
    pub _pad1: i16,
    pub nreads: c_int,
    pub _pad2: u32,
    pub snap: *mut c_void,
    pub cx: *mut HostMemCtx,
    pub seen: *mut c_void,
}

#[repr(C)]
pub struct SiftConnProbeScanC {
    pub heap: *mut c_void,
    pub idx: *mut c_void,
    pub ix: [u64; 14],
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
    pub(super) snap: *mut c_void,
    pub(super) c: [FillConnC; SIFT_CONN_MAX_CONNECTIONS],
}

#[repr(C)]
pub struct SiftConnStaleC {
    pub(super) n: c_int,
    pub(super) _pad0: u32,
    pub(super) snap: *mut c_void,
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
    scope_leaf_out: *mut c_int,
    time_leaf_out: *mut c_int,
) {
    let mut c = CpgCall::default();
    c.p[0] = r.cast_mut();
    c.i[0] = i64::from(scope);
    // SAFETY: non-throwing accessor.
    let tl = unsafe { b1_q(11, &mut c) } as i64 as c_int;
    // SAFETY: valid out pointers.
    unsafe {
        *scope_leaf_out = c.i[1] as c_int;
        *time_leaf_out = tl;
    }
}

pub(crate) unsafe fn sift_r3_scope_fill_init_hook(head: *mut SiftScopeFillHeadC) {
    let mut c = CpgCall::default();
    c.p[0] = head.cast();
    // SAFETY: non-throwing callback table setup.
    unsafe { b1_q(12, &mut c) };
}

pub(crate) unsafe fn sift_r3_scope_register_drop(
    mcxt: *mut HostMemCtx,
    state: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct call to `sift_host_mcxt_register_cb`.
    unsafe { crate::r3_aex_ffi::sift_host_mcxt_register_cb(mcxt, drop_fn, state, err) }
}

pub(crate) unsafe fn sift_r3_scope_snap_begin(
    snap_out: *mut *mut c_void,
    is_par_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(60, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *snap_out = c.u[0] as usize as *mut c_void;
            *is_par_out = c.b[0];
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_scope_snap_end(snap: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = snap;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(60, &mut c, err) }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_r3_scope_snap_xmin(snap: *mut c_void) -> u32 {
    let mut c = CpgCall::default();
    c.p[0] = snap;
    // SAFETY: non-throwing snapshot field read.
    unsafe { b1_q(13, &mut c) as u32 }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_scope_open_all(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    snap: *mut c_void,
    n_out: *mut c_int,
    nsrc_out: *mut c_int,
    srcs_out: *mut ScopeSrcC,
    stamps_out: *mut SiftConnStampC,
    fk_leaves_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initialize count.
    unsafe { *n_out = 0 };
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = index;
    c.p[1] = mcxt.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(61, &mut c, err) };
    if st != SiftStatus::Ok || c.u[0] == 0 {
        return st;
    }
    let n = c.i[0] as usize;
    let specs = c.p[2];
    let rel_p = c.p[3];
    let indrelid = c.u[1] as u32;
    let mut hc = CpgCall::default();
    hc.i[0] = 0;
    hc.u[0] = u64::from(indrelid);
    // SAFETY: opens heap relation.
    let st = unsafe { b1_op(62, &mut hc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let heap = hc.u[0] as usize as *mut c_void;
    let snap_xmin = {
        let mut sc = CpgCall::default();
        sc.p[0] = snap;
        // SAFETY: non-throwing snapshot xmin read.
        unsafe { b1_q(13, &mut sc) as u32 }
    };
    let mut out_st = SiftStatus::Ok;
    // SAFETY: valid out pointer.
    unsafe { *n_out = n as c_int };
    for i in 0..n {
        // SAFETY: caller provides space for `n * 3` ScopeSrcC and `n * SIFT_SCOPE_JOURNALS` stamps.
        let src0 = unsafe { srcs_out.add(i * 3) };
        let stamp0 = unsafe { stamps_out.add(i * SIFT_SCOPE_JOURNALS) };
        let mut s0 = CpgCall::default();
        s0.i[0] = 1;
        s0.i[1] = i as i64;
        s0.i[2] = 0;
        s0.p[0] = index;
        s0.p[1] = heap;
        s0.p[2] = specs;
        s0.p[3] = mcxt.cast();
        s0.p[4] = src0.cast();
        s0.p[5] = rel_p;
        // SAFETY: opens base scope relation + keymaps.
        let st = unsafe { b1_op(61, &mut s0, err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        let nsrc = s0.u[0] as usize;
        // SAFETY: valid out pointers.
        unsafe {
            *nsrc_out.add(i) = nsrc as c_int;
            *fk_leaves_out.add(i) = s0.i[1] as c_int;
        }
        for h in 1..nsrc {
            let srch = unsafe { src0.add(h) };
            let mut sh = CpgCall::default();
            sh.i[0] = 1;
            sh.i[1] = i as i64;
            sh.i[2] = h as i64;
            sh.p[0] = index;
            sh.p[1] = heap;
            sh.p[2] = specs;
            sh.p[4] = srch.cast();
            // SAFETY: opens hop relation.
            let st = unsafe { b1_op(61, &mut sh, err) };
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
        let mut tc = CpgCall::default();
        tc.i[0] = 2;
        tc.i[1] = i as i64;
        tc.p[0] = index;
        tc.p[1] = snap;
        tc.p[2] = stamp0.cast();
        // SAFETY: runs `sift_scope_take`.
        let st = unsafe { b1_op(61, &mut tc, err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        if (tc.u[0] as i64) != 0 {
            for j in 0..nsrc {
                // SAFETY: sets fallback xmin on non-OK take.
                unsafe { (*stamp0.add(j)).xmin = snap_xmin };
            }
        }
    }
    let mut cc = CpgCall::default();
    cc.i[0] = 1;
    cc.p[0] = heap;
    let mut eb2 = SiftErrBuf::zeroed();
    // SAFETY: closes heap relation.
    let _ = unsafe { b1_op(62, &mut cc, &mut eb2) };
    out_st
}

pub(crate) unsafe fn sift_r3_scope_close_rel(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = rel;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(62, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_scope_carry_info(
    index: *mut c_void,
    n_out: *mut c_int,
    nj_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = index;
    c.p[1] = nj_out.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(61, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *n_out = c.u[0] as c_int };
    }
    st
}

pub(crate) unsafe fn sift_r3_scope_parent_rows(
    rel: *mut c_void,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = rel;
    c.b[1] = true;
    // SAFETY: `table_relation_estimate_size` via `op 6`.
    let st = unsafe { b1_op(6, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.d[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_scope_maint_work_mem_kb() -> usize {
    // SAFETY: reads PG global `maintenance_work_mem`.
    unsafe { maintenance_work_mem as usize }
}

pub(crate) unsafe fn sift_r3_scope_refuse_entries(
    max_entries: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.u[0] = u64::from(max_entries);
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(63, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_scope_scan_pairs(
    src: *const ScopeSrcC,
    snap: *mut c_void,
    cb: SiftConnKeyFn,
    arg: *mut c_void,
    collect_km: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: valid `ScopeSrcC` pointer.
    let s = unsafe { &*src };
    if collect_km && !s.km.is_null() {
        let mut kc = CpgCall::default();
        kc.i[0] = 0;
        kc.p[0] = s.km;
        let st = unsafe { b1_op(64, &mut kc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let st =
        unsafe { conn_scan_pairs_rs(s.rel, s.btree, s.a, s.kma, s.b, s.km, snap, cb, arg, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if collect_km && !s.km.is_null() {
        let mut kc = CpgCall::default();
        kc.i[0] = 1;
        kc.p[0] = s.km;
        return unsafe { b1_op(64, &mut kc, err) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_scope_probe_begin(
    cx: *mut HostMemCtx,
    src: *const ScopeSrcC,
    by: i16,
    out_att: i16,
    snap: *mut c_void,
    probe_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: valid `ScopeSrcC` pointer.
    let s = unsafe { &*src };
    let mut p: *mut SiftConnProbeC = ptr::null_mut();
    let st = unsafe { conn_probe_begin_on_rs(cx, s.rel, s.btree, by, snap, &mut p, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: `p` freshly allocated.
    unsafe { conn_probe_reads_rs(p, out_att, 0) };
    if by == s.b && !s.km.is_null() {
        let st = unsafe { conn_probe_codec_rs(p, s.km, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    if by == s.a && !s.kma.is_null() {
        let st = unsafe { conn_probe_codec_rs(p, s.kma, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    // SAFETY: valid out pointer.
    unsafe { *probe_out = p.cast() };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_scope_probe_open_run(
    probe: *mut c_void,
    km: *mut c_void,
    run_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `SiftConnProbeScanC` in CurrentMemoryContext.
    let mut raw = ptr::null_mut();
    let st = unsafe {
        sift_cpg_palloc(
            ptr::null_mut(),
            size_of::<SiftConnProbeScanC>(),
            true,
            &mut raw,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let s = raw.cast::<SiftConnProbeScanC>();
    let st = unsafe { conn_probe_open_rs(probe.cast(), s, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !km.is_null() {
        let mut kc = CpgCall::default();
        kc.i[0] = 2;
        kc.p[0] = km;
        let st = unsafe { b1_op(64, &mut kc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    // SAFETY: valid out pointer.
    unsafe { *run_out = s.cast() };
    SiftStatus::Ok
}

struct ProbeCollectCtx {
    pub(super) out_att: i16,
    pub(super) km: *mut c_void,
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
            conn_slot_code_rs(slot, ctx.out_att, ctx.km, &mut k, &mut ok, eb)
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
    km: *mut c_void,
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
    km: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !km.is_null() {
        let mut kc = CpgCall::default();
        kc.i[0] = 3;
        kc.p[0] = km;
        let st = unsafe { b1_op(64, &mut kc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let st = unsafe { conn_probe_close_rs(run.cast(), err) };
    if st == SiftStatus::Ok {
        // SAFETY: `run` was palloc'd in `sift_r3_scope_probe_open_run`.
        unsafe { crate::am_table_ffi::host_helpers::host_free(run) };
    }
    st
}

pub(crate) unsafe fn sift_r3_scope_fill_member_pg(
    kma: *mut c_void,
    ty: u32,
    datum: usize,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !kma.is_null() {
        let mut kc = CpgCall::default();
        kc.i[0] = 4;
        kc.p[0] = kma;
        kc.u[0] = datum as u64;
        let st = unsafe { b1_op(64, &mut kc, err) };
        if st == SiftStatus::Ok {
            // SAFETY: valid out pointer.
            unsafe { *out = if kc.u[0] != 0 { kc.i[0] } else { 0 } };
        }
        return st;
    }
    let mut dc = CpgCall::default();
    dc.i[0] = 3;
    dc.u[0] = u64::from(ty);
    dc.u[1] = datum as u64;
    let st = unsafe { b1_op(66, &mut dc, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = dc.u[0] as i64 };
    }
    st
}

pub(crate) unsafe fn sift_r3_scope_keymap_batch_codes(
    kma: *mut c_void,
    b: *const SiftColBatchC,
    fk_leaf: c_int,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 5;
    c.i[1] = i64::from(fk_leaf);
    c.p[0] = kma;
    c.p[1] = b.cast_mut().cast();
    c.p[2] = out.cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(64, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_meta_floor_get(
    meta: *const c_void,
    scope: c_int,
    out: *mut SiftConnStampC,
) {
    let mut c = CpgCall::default();
    c.p[0] = meta.cast_mut();
    c.p[1] = out.cast();
    c.i[0] = i64::from(scope);
    // SAFETY: non-throwing memcpy.
    unsafe { b1_q(15, &mut c) };
}

pub(crate) unsafe fn sift_r3_meta_floor_put(
    meta: *mut c_void,
    scope: c_int,
    stamp: *const SiftConnStampC,
) {
    let mut c = CpgCall::default();
    c.p[0] = meta;
    c.p[1] = stamp.cast_mut().cast();
    c.i[0] = i64::from(scope);
    // SAFETY: non-throwing memcpy + scope_paid clear.
    unsafe { b1_q(16, &mut c) };
}

pub(crate) unsafe fn sift_r3_dir_read_full(
    index: *mut c_void,
    dir_out: *mut *mut c_void,
    meta_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut snap: *mut CSiftDirSnapshot = ptr::null_mut();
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
    nsegs_out: *mut c_int,
) -> *const SiftSegEntry {
    // SAFETY: `SiftDirectoryData`: `nsegs` (u16) @ offset 4, `segs[]` @ offset 8.
    unsafe {
        let p = dir.cast::<u8>();
        *nsegs_out = c_int::from(ptr::read_unaligned(p.add(4).cast::<u16>()));
        p.add(8).cast()
    }
}

pub(crate) unsafe fn sift_r3_scope_dir_update_lower(
    index: *mut c_void,
    mine: *const SiftScopeStampsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = index;
    c.p[1] = mine.cast_mut().cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(65, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_scope_dir_update_put(
    index: *mut c_void,
    fs: *const SiftScopeStampsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[0] = index;
    c.p[1] = fs.cast_mut().cast();
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(65, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_scope_precheck_info(
    heap: *mut c_void,
    index: *mut c_void,
    n_out: *mut c_int,
    nblocks_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 4;
    c.p[0] = index;
    c.p[1] = heap;
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(61, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *n_out = c.i[0] as c_int;
            *nblocks_out = c.u[0] as u32;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_scope_precheck_minor_err(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = index;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(63, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_scope_sample_open(
    heap: *mut c_void,
    snap_out: *mut *mut c_void,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[1] = heap;
    // SAFETY: guarded in `sift_f1b1_op`.
    let st = unsafe { b1_op(60, &mut c, err) };
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *snap_out = c.u[0] as usize as *mut c_void;
            *slot_out = c.p[1];
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_scope_sample_close(
    snap: *mut c_void,
    slot: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = snap;
    c.p[1] = slot;
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(60, &mut c, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_scope_sample_run(
    fill: *mut SiftScopeFillHeadC,
    scope: c_int,
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    slot: *mut c_void,
    start: u32,
    nblocks: u32,
    fk: *mut *mut i64,
    nulls: *mut *mut u64,
    cap: *mut u32,
    nrows_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ac = CpgCall::default();
    ac.i[0] = 5;
    ac.i[1] = i64::from(scope);
    ac.p[0] = index;
    ac.p[1] = heap;
    let st = unsafe { b1_op(61, &mut ac, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let attno = ac.i[0] as i16;
    let typid = ac.u[0] as u32;
    let mut sc = CpgCall::default();
    sc.i[0] = 0;
    sc.p[0] = heap;
    sc.p[1] = snap;
    sc.u[0] = u64::from(start);
    sc.u[1] = u64::from(nblocks);
    sc.b[0] = false;
    let st = unsafe { b1_op(19, &mut sc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let scan = sc.u[0] as usize as *mut c_void;
    let mut n = 0u32;
    let mut out_st = SiftStatus::Ok;
    loop {
        let mut nc = CpgCall::default();
        nc.i[0] = 1;
        nc.p[0] = scan;
        nc.p[1] = slot;
        let st = unsafe { b1_op(19, &mut nc, err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        if nc.u[0] == 0 {
            break;
        }
        let mut dc = CpgCall::default();
        dc.i[0] = 0;
        dc.i[1] = i64::from(attno);
        dc.p[0] = slot;
        let st = unsafe { b1_op(66, &mut dc, err) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        let isnull = dc.b[0];
        let datum = dc.u[1] as usize;
        // SAFETY: grows `fk` and `nulls` buffers in CurrentMemoryContext as needed.
        unsafe {
            if n >= *cap {
                let ncap = (*cap * 2).max(1024);
                let fk_bytes = (ncap as usize) * size_of::<i64>();
                let nl_bytes = ((ncap as usize).div_ceil(64)) * size_of::<u64>();
                let new_fk = if (*fk).is_null() {
                    let mut raw = ptr::null_mut();
                    let st = sift_cpg_palloc(ptr::null_mut(), fk_bytes, false, &mut raw, err);
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break;
                    }
                    raw
                } else {
                    let raw =
                        crate::flip5_agg_exec::sift_host_realloc_huge((*fk).cast(), fk_bytes, err);
                    if raw.is_null() {
                        out_st = SiftStatus::ErrOom;
                        break;
                    }
                    raw
                };
                let new_nl = if (*nulls).is_null() {
                    let mut raw = ptr::null_mut();
                    let st = sift_cpg_palloc(ptr::null_mut(), nl_bytes, false, &mut raw, err);
                    if st != SiftStatus::Ok {
                        out_st = st;
                        break;
                    }
                    raw
                } else {
                    let raw = crate::flip5_agg_exec::sift_host_realloc_huge(
                        (*nulls).cast(),
                        nl_bytes,
                        err,
                    );
                    if raw.is_null() {
                        out_st = SiftStatus::ErrOom;
                        break;
                    }
                    raw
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
                let st = crate::r3_f1_bm_ffi::scope::fill::sift_rs_scope_fill_member(
                    fill, scope, typid, datum, &mut m, err,
                );
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
                *(*fk).add(n as usize) = m;
            }
        }
        n += 1;
    }
    let mut cc = CpgCall::default();
    cc.i[0] = 2;
    cc.p[0] = scan;
    let mut eb2 = SiftErrBuf::zeroed();
    let _ = unsafe { b1_op(19, &mut cc, &mut eb2) };
    if out_st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *nrows_out = n };
    }
    out_st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_scope_sample_check_refuse(
    index: *mut c_void,
    scope: c_int,
    ratio: f64,
    se: f64,
    sigmas: f64,
    rows: f64,
    n: c_int,
    run_blocks: u32,
    nblocks: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 6;
    c.i[1] = i64::from(scope);
    c.i[2] = i64::from(n);
    c.p[0] = index;
    c.d[0] = ratio;
    c.d[1] = se;
    c.u[0] = sigmas.to_bits();
    c.u[1] = rows.to_bits();
    c.u[2] = u64::from(run_blocks);
    c.u[3] = u64::from(nblocks);
    // SAFETY: guarded in `sift_f1b1_op`.
    unsafe { b1_op(61, &mut c, err) }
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
