//! Direct Rust orchestration and C-ABI entrypoints for Format 1 table core
//! lifecycle, relcache, version-map (`SiftTblVers`), row fetch, and DML
//! (`sift_tbl_rel*`, `sift_tbl_vers_*`, `sift_tbl_f1_chain_end`, `sift_tbl_fetch_*`,
//! `sift_tbl_f1_{insert,delete,update,lock}*`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::ffi::CItemPointerData;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_limit_get;
use crate::f1_tbl_dml_ffi::f1_core_gscan_ffi::{
    sift_rs_f1_chain_end_step, sift_rs_f1_tomb_claim_eval,
};
use crate::f1_tbl_dml_ffi::f1_gcache_ffi::{
    CSiftColVerSum as GcColVerSum, sift_rs_f1_gcache_vg_copy, sift_rs_f1_gcache_vg_get,
    sift_rs_f1_gcache_vg_put, sift_rs_f1_gcache_vg_retain,
};
use crate::f1_tbl_dml_ffi::f1_table::{
    CSiftTblVerPage, sift_rs_f1_relcache_evict, sift_rs_f1_relcache_exit_begin,
    sift_rs_f1_relcache_install, sift_rs_f1_relcache_lookup, sift_rs_f1_relcache_mark_invalid,
    sift_rs_f1_relcache_oldest, sift_rs_f1_relcache_pop_delete, sift_rs_f1_relcache_pop_keep,
    sift_rs_f1_relcache_xact_begin, sift_rs_f1_tbl_page_rec, sift_rs_f1_vers_rowver,
};
use crate::r3_core_ffi::cachebudget_evict::{sift_cache_tick, sift_cache_used_in_xact};
use crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context;
use crate::r3_f1_ct_ffi::tbl_mvcc::{
    CSiftColVerSum, CSiftTblDel, CSiftTblRowVer, sift_rs_f1_tbl_vers_bsearch, sift_tbl_del_state,
    sift_tbl_ver_state, sift_tbl_visible,
};
use crate::r3_f1_ct_ffi::tbl_wbuf::sift_rs_f1_tbl_ovf_piece;
use crate::r3_tbl2_ffi::tbl_f2_api_dml_scan::item_ptr_bound_pack;
use crate::r3_tbl2_ffi::{
    R3_ERR_FEATURE_NOT_SUPPORTED, R3_ERR_LOCK_NOT_AVAILABLE, cstr_str, raise_pg_err, rs_out,
    tbl_pg_val, tbl_pg_void,
};

const SIFT_SB_PAGES: u32 = 256;
const SIFT_TBL_VER_ALL: c_int = 0;
pub(super) const SIFT_TBL_OP_INSERT: c_int = 0;
const SIFT_TBL_OP_UPDATE: c_int = 1;
const SIFT_TBL_OP_DELETE: c_int = 2;
const SIFT_TOMB_DELETE: c_int = 1;
const SIFT_TOMB_UPDATE: c_int = 2;
pub(super) const SIFT_TOMB_LOCK: c_int = 3;
const SIFT_TOMB_HOT: u16 = 1;
pub(super) const SIFT_TBL_REC_DEAD: u16 = 0x0001;
pub(super) const SIFT_TBL_REC_SPEC: u16 = 0x0002;
pub(super) const TM_OK: c_int = 0;
pub(super) const TM_UPDATED: c_int = 3;
const TM_DELETED: c_int = 4;
const LOCK_TUPLE_EXCLUSIVE: c_int = 3;
const LOCK_WAIT_BLOCK: c_int = 0;
const TU_NONE: c_int = 0;
const TU_ALL: c_int = 1;
pub(super) const TUPLE_LOCK_FLAG_FIND_LAST_VERSION: u8 = 1 << 1;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF1CoreOp {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub u64_0: u64,
    pub u64_1: u64,
    pub u32_0: u32,
    pub u32_1: u32,
    pub i0: c_int,
    pub i1: c_int,
    pub b0: bool,
    pub b1: bool,
    pub _pad: [u8; 2],
}

impl Default for CF1CoreOp {
    fn default() -> Self {
        Self {
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            p3: ptr::null_mut(),
            u64_0: 0,
            u64_1: 0,
            u32_0: 0,
            u32_1: 0,
            i0: 0,
            i1: 0,
            b0: false,
            b1: false,
            _pad: [0; 2],
        }
    }
}

unsafe extern "C" {
    fn sift_r3_host_rel_name(rel: *mut c_void) -> *const c_char;
    fn sift_r3_host_rel_oid(rel: *mut c_void) -> u32;
}

#[inline]
pub(super) fn zero_row_ver() -> CSiftTblRowVer {
    CSiftTblRowVer {
        key: 0,
        wbuf: false,
        _pad0: [0; 3],
        xmin: 0,
        cmin: 0,
        flags: 0,
        _pad1: [0; 2],
        token: 0,
        _pad2: 0,
        tuple: ptr::null_mut(),
    }
}

#[inline]
pub(super) fn core_op(op: c_int, io: &mut CF1CoreOp) -> Result<(), SiftError> {
    crate::f1_tbl_dml_ffi::f1_core_dml::core_op_impl(op, io)
}

static TBL_CACHE_REG: AtomicBool = AtomicBool::new(false);

unsafe fn drain_f1_delete_queue() {
    let mut p: *mut c_void = ptr::null_mut();
    // SAFETY: pops contexts owned by the F1 relcache.
    unsafe {
        while sift_rs_f1_relcache_pop_delete(&mut p) {
            let mut io = CF1CoreOp {
                p0: p,
                ..Default::default()
            };
            let _ = core_op(1, &mut io);
        }
    }
}

/// Transaction-end callback registered for the Format 1 relcache.
///
/// # Safety
/// Called by PostgreSQL xact callback machinery.
pub(crate) unsafe extern "C" fn sift_f1_tbl_cache_xact_cb(ev: c_int, _arg: *mut c_void) {
    // XACT_EVENT_COMMIT=0, ABORT=1, PREPARE=2
    if ev != 0 && ev != 1 && ev != 2 {
        return;
    }
    sift_rs_f1_relcache_xact_begin();
    let mut p: *mut c_void = ptr::null_mut();
    // SAFETY: pops contexts and live stores owned by the F1 relcache.
    unsafe {
        drain_f1_delete_queue();
        while sift_rs_f1_relcache_pop_keep(&mut p) {
            let mut io = CF1CoreOp {
                p0: p,
                ..Default::default()
            };
            let _ = core_op(2, &mut io);
        }
    }
}

/// Process-exit callback registered for the Format 1 relcache.
pub(crate) extern "C" fn sift_f1_tbl_cache_exit_cb(_code: c_int, _arg: usize) {
    sift_rs_f1_relcache_exit_begin();
    // SAFETY: drains contexts owned by the F1 relcache at backend exit.
    unsafe { drain_f1_delete_queue() };
}

/// Cache-budget oldest-tick callback for `table_f1_store`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_tbl_cache_oldest_cb(_ctx: *mut c_void) -> u64 {
    // SAFETY: passes safe Rust callback with C ABI.
    unsafe { sift_rs_f1_relcache_oldest(Some(sift_cache_used_in_xact)) }
}

/// Cache-budget evict-one callback for `table_f1_store`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_tbl_cache_evict_cb(_ctx: *mut c_void) -> bool {
    let mut cxt: *mut c_void = ptr::null_mut();
    // SAFETY: evicts one unused context and frees it via cache budget helper.
    unsafe {
        if !sift_rs_f1_relcache_evict(Some(sift_cache_used_in_xact), &mut cxt) {
            return false;
        }
        sift_cache_delete_context(cxt);
    }
    true
}

/* ---- Direct C-ABI page/record helpers ---- */

/// Direct C-ABI entrypoint `sift_tbl_ovf_piece`.
///
/// # Safety
/// `page` must point to a `BLCKSZ`-byte page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_ovf_piece(page: *const u8, gen_id: u64) -> u32 {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(ptr::null_mut(), 0u32, |out, eb| {
            sift_rs_f1_tbl_ovf_piece(page, gen_id, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_page_rec`.
///
/// # Safety
/// `page` must point to a `BLCKSZ`-byte page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_page_rec(
    page: *const u8,
    gen_id: u64,
    off: u32,
) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null::<u8>(), |out, eb| {
            sift_rs_f1_tbl_page_rec(page, gen_id, off, out, eb)
        })
        .cast()
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vers_rowver`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vers_rowver(
    vp: *const CSiftTblVerPage,
    off: u32,
    xmin: *mut u32,
    cmin: *mut u32,
) {
    // SAFETY: forwards to infallible Rust rowver reader.
    unsafe { sift_rs_f1_vers_rowver(vp, off, xmin, cmin) }
}

/* ---- Relcache & relation lifecycle ---- */

/// Direct C-ABI entrypoint `sift_tbl_rel_invalidate`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rel_invalidate(rel: *mut c_void) {
    // SAFETY: invalidates cached F1 store state for `rel`.
    unsafe {
        tbl_pg_void(rel, || {
            let st = tbl_rel_impl(rel)?;
            let mut io = CF1CoreOp {
                p0: st,
                ..Default::default()
            };
            core_op(3, &mut io)?;
            sift_rs_f1_relcache_mark_invalid(sift_r3_host_rel_oid(rel));
            Ok(())
        });
    }
}

pub(super) fn tbl_rel_impl(rel: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut io = CF1CoreOp {
        p0: rel,
        ..Default::default()
    };
    core_op(4, &mut io)?;
    if !io.b0 {
        // SAFETY: returns valid NUL-terminated relation name.
        let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
        return Err(raise_pg_err(
            R3_ERR_FEATURE_NOT_SUPPORTED,
            &format!(
                "sift_table \"{rname}\" is a table of Format {}.0, which this function does not read",
                io.u32_0
            ),
            Some("The function reads the segments of a sift_table of Format 1."),
            Some("sift.parts, sift.space and sift.check describe a table of any format."),
        ));
    }
    if !TBL_CACHE_REG.swap(true, Ordering::Relaxed) {
        let mut reg_io = CF1CoreOp::default();
        core_op(5, &mut reg_io)?;
    }
    let tick = sift_cache_tick();
    let relid = io.u32_0;
    let relnumber = io.u32_1;
    let had_amcache = io.b1;
    let mut stp: *mut c_void = ptr::null_mut();
    // SAFETY: looks up existing relcache entry.
    if unsafe { sift_rs_f1_relcache_lookup(relid, relnumber, had_amcache, tick, &mut stp) } {
        return Ok(stp);
    }
    let mut alloc_io = CF1CoreOp {
        p0: rel,
        u32_0: relid,
        u32_1: relnumber,
        ..Default::default()
    };
    core_op(6, &mut alloc_io)?;
    sift_rs_f1_relcache_install(relid, relnumber, tick, alloc_io.p1, alloc_io.p2);
    Ok(alloc_io.p1)
}

/// Direct C-ABI entrypoint `sift_tbl_rel`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rel(rel: *mut c_void) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(rel, || tbl_rel_impl(rel)) }
}

/// Direct C-ABI entrypoint `sift_tbl_f1_chain_end`.
///
/// # Safety
/// All output pointers must be writable and `rel` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_chain_end(
    rel: *mut c_void,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    xmax: *mut u32,
    cmax: *mut u32,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            let st = tbl_rel_impl(rel)?;
            let mut key = tid;
            let mut have = false;
            *xmin = 0;
            *cmin = 0;
            *xmax = 0;
            *cmax = 0;
            let mut sync_io = CF1CoreOp {
                p0: rel,
                p1: st,
                ..Default::default()
            };
            core_op(7, &mut sync_io)?;
            let max_tries = sift_host_limit_get(c"chain_tries".as_ptr(), 1_048_576).max(1) as u64;
            for _ in 0..max_tries {
                let mut rv = zero_row_ver();
                let mut fio = CF1CoreOp {
                    p0: rel,
                    p1: st,
                    p2: (&raw mut rv).cast(),
                    u64_0: key,
                    b0: true,
                    ..Default::default()
                };
                core_op(8, &mut fio)?;
                if !fio.b1 {
                    return Ok(have);
                }
                if !have {
                    *xmin = if rv.xmin != 0 { rv.xmin } else { 2 }; // FrozenTransactionId = 2
                    *cmin = rv.cmin;
                    have = true;
                }
                let mut free_io = CF1CoreOp {
                    p0: (&raw mut rv).cast(),
                    ..Default::default()
                };
                core_op(9, &mut free_io)?;
                let mut del = CSiftTblDel::default();
                sift_tbl_del_state(st, key, &mut del);
                if sift_rs_f1_chain_end_step(
                    del.state, del.hot, del.xid, del.cid, del.succ, &mut key, xmax, cmax,
                ) {
                    continue;
                }
                return Ok(true);
            }
            Err(raise_pg_err(
                0,
                "sift_tbl_f1_chain_end retry limit exceeded",
                None,
                None,
            ))
        })
    }
}

/* ---- SiftTblVers owned in Rust ---- */

struct F1VerGroup {
    sbs: Vec<u32>,
    sums: Vec<CSiftColVerSum>,
}

struct F1TblVersRs {
    rel: *mut c_void,
    cxt: *mut c_void,
    seg_indices: Vec<i32>,
    seg_entries_buf: *mut c_void,
    groups: Vec<F1VerGroup>,
    seg_g: i32,
    seg: *mut c_void,
    cu_g: i32,
    cu_u: u32,
    xm: Vec<u32>,
    cm: Vec<u32>,
}

unsafe extern "C" fn f1_vers_drop_cb(arg: *mut c_void) {
    if !arg.is_null() {
        // SAFETY: `arg` was allocated via `Box::into_raw` in `sift_tbl_vers_build`.
        let v = unsafe { Box::from_raw(arg.cast::<F1TblVersRs>()) };
        if !v.seg.is_null() {
            let _ = crate::f1_tbl_dml_ffi::f1_c_prims::f1_stor_b(11, &[v.seg], &[], 0);
        }
        drop(v);
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vers_build`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vers_build(
    rel: *mut c_void,
    st: *mut c_void,
    dir: *const c_void,
    cxt: *mut c_void,
) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            let mut io = CF1CoreOp {
                p0: rel,
                p1: st,
                p2: dir.cast_mut(),
                p3: cxt,
                ..Default::default()
            };
            core_op(10, &mut io)?;
            let n_unfrozen = io.i0.max(0) as usize;
            let entries_buf = io.p0;
            let gens_ptr = io.p1.cast::<u64>();
            let live_ptr = io.p2.cast::<u64>();
            let n_live = io.i1.max(0);
            let mut groups = Vec::with_capacity(n_unfrozen);
            let mut seg_indices = Vec::with_capacity(n_unfrozen);
            for i in 0..n_unfrozen {
                let gen_id = *gens_ptr.add(i);
                let mut nsb = 0u32;
                if !sift_rs_f1_gcache_vg_get(st, gen_id, &mut nsb, ptr::null_mut(), ptr::null_mut())
                {
                    let mut load_io = CF1CoreOp {
                        p0: rel,
                        p1: entries_buf,
                        i0: i as c_int,
                        ..Default::default()
                    };
                    core_op(11, &mut load_io)?;
                    nsb = load_io.u32_0;
                    let sbs_p = load_io.p2.cast::<u32>();
                    let sums_p = load_io.p3.cast::<GcColVerSum>();
                    sift_rs_f1_gcache_vg_put(st, gen_id, sbs_p, sums_p, nsb);
                    if !sbs_p.is_null() {
                        crate::c_host::sift_host_free(sbs_p.cast());
                    }
                    if !sums_p.is_null() {
                        crate::c_host::sift_host_free(sums_p.cast());
                    }
                }
                let mut sbs = vec![0u32; (nsb as usize).max(1)];
                let mut sums = vec![CSiftColVerSum::default(); (nsb as usize).max(1)];
                let _ = sift_rs_f1_gcache_vg_copy(
                    st,
                    gen_id,
                    sbs.as_mut_ptr(),
                    sums.as_mut_ptr().cast::<GcColVerSum>(),
                    nsb,
                );
                sbs.truncate(nsb as usize);
                sums.truncate(nsb as usize);
                groups.push(F1VerGroup { sbs, sums });
                seg_indices.push(i as i32);
            }
            sift_rs_f1_gcache_vg_retain(st, live_ptr, n_live);
            if !gens_ptr.is_null() {
                crate::c_host::sift_host_free(gens_ptr.cast());
            }
            if !live_ptr.is_null() {
                crate::c_host::sift_host_free(live_ptr.cast());
            }
            let boxed = Box::into_raw(Box::new(F1TblVersRs {
                rel,
                cxt,
                seg_indices,
                seg_entries_buf: entries_buf,
                groups,
                seg_g: -1,
                seg: ptr::null_mut(),
                cu_g: -1,
                cu_u: 0,
                xm: Vec::new(),
                cm: Vec::new(),
            }))
            .cast::<c_void>();
            let mut eb = SiftErrBuf::zeroed();
            let reg_st = crate::r3_aex_ffi::sift_host_mcxt_register_cb(
                cxt.cast(),
                f1_vers_drop_cb,
                boxed,
                &mut eb,
            );
            if reg_st != SiftStatus::Ok {
                drop(Box::from_raw(boxed.cast::<F1TblVersRs>()));
                return Err(crate::r3_tbl2_ffi::err_from_buf(reg_st, &eb));
            }
            Ok(boxed)
        })
    }
}

fn vers_find(v: &F1TblVersRs, sb: u32) -> Option<(usize, u32)> {
    for (i, grp) in v.groups.iter().enumerate() {
        let mut u = 0u32;
        // SAFETY: `grp.sbs` has `grp.sbs.len()` sorted elements.
        if unsafe {
            sift_rs_f1_tbl_vers_bsearch(grp.sbs.as_ptr(), grp.sbs.len() as u32, sb, &mut u)
        } {
            return Some((i, u));
        }
    }
    None
}

/// Direct C-ABI entrypoint `sift_tbl_vers_sb`.
///
/// # Safety
/// `rel` and `snap` must be valid; `vers` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vers_sb(
    rel: *mut c_void,
    snap: *mut c_void,
    vers: *mut c_void,
    sb: u32,
) -> c_int {
    if vers.is_null() {
        return SIFT_TBL_VER_ALL;
    }
    // SAFETY: `vers` was allocated by `sift_tbl_vers_build`.
    let v = unsafe { &*vers.cast::<F1TblVersRs>() };
    match vers_find(v, sb) {
        Some((g, u)) => {
            // SAFETY: delegates to Rust version-state evaluator.
            unsafe { sift_tbl_ver_state(rel, snap, &v.groups[g].sums[u as usize]) }
        }
        None => SIFT_TBL_VER_ALL,
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vers_page`.
///
/// # Safety
/// `vers` may be null; `vp` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vers_page(
    vers: *mut c_void,
    vblock: u32,
    vp: *mut CSiftTblVerPage,
) {
    // SAFETY: zeroes output `vp` and reads version page via C leaf primitives.
    unsafe {
        ptr::write_bytes(vp, 0, 1);
        if vers.is_null() {
            return;
        }
        let v = &mut *vers.cast::<F1TblVersRs>();
        let Some((g, u)) = vers_find(v, vblock / SIFT_SB_PAGES) else {
            return;
        };
        if !v.groups[g].sums[u as usize].any {
            return;
        }
        tbl_pg_void(v.rel, || {
            let g_i32 = g as i32;
            if v.cu_g != g_i32 || v.cu_u != u {
                if v.seg_g != g_i32 {
                    let mut open_io = CF1CoreOp {
                        p0: v.rel,
                        p1: v.seg,
                        p2: v.seg_entries_buf,
                        p3: v.cxt,
                        i0: v.seg_indices[g],
                        ..Default::default()
                    };
                    core_op(12, &mut open_io)?;
                    v.seg = open_io.p1;
                    v.seg_g = g_i32;
                }
                let mut nrow_io = CF1CoreOp {
                    p0: v.seg,
                    u32_0: u,
                    ..Default::default()
                };
                core_op(13, &mut nrow_io)?;
                let nrows = nrow_io.u32_1 as usize;
                if v.xm.len() < nrows {
                    v.xm.resize(nrows, 0);
                    v.cm.resize(nrows, 0);
                }
                let mut rd_io = CF1CoreOp {
                    p0: v.seg,
                    p1: v.xm.as_mut_ptr().cast(),
                    p2: v.cm.as_mut_ptr().cast(),
                    u32_0: u,
                    ..Default::default()
                };
                core_op(14, &mut rd_io)?;
                v.cu_g = g_i32;
                v.cu_u = u;
            }
            let mut pg_io = CF1CoreOp {
                p0: v.seg,
                p1: vp.cast(),
                u32_0: u,
                u32_1: vblock,
                ..Default::default()
            };
            core_op(15, &mut pg_io)?;
            if pg_io.b0 {
                (*vp).xmin = v.xm.as_ptr();
                (*vp).cmin = v.cm.as_ptr();
            }
            Ok(())
        });
    }
}

/* ---- F1 DML orchestration (insert, delete, update, lock, new_loc, trunc) ---- */

pub(super) fn tomb_claim_rs(
    rel: *mut c_void,
    st: *mut c_void,
    tid: *const CItemPointerData,
    cid: u32,
    wait: bool,
    pol: c_int,
    locking: bool,
    tmfd: *mut c_void,
    del: &mut CSiftTblDel,
    rv: &mut CSiftTblRowVer,
) -> Result<c_int, SiftError> {
    let mut defrag_io = CF1CoreOp {
        p0: rel,
        p1: st,
        ..Default::default()
    };
    core_op(16, &mut defrag_io)?;
    loop {
        let mut lio = CF1CoreOp {
            p0: rel,
            p1: st,
            p2: tid.cast_mut().cast(),
            p3: (rv as *mut CSiftTblRowVer).cast(),
            b0: locking,
            ..Default::default()
        };
        core_op(17, &mut lio)?;
        if !lio.b1 {
            if locking {
                let mut tio = CF1CoreOp {
                    p0: tmfd,
                    p1: tid.cast_mut().cast(),
                    u32_0: 0,
                    u32_1: 0,
                    ..Default::default()
                };
                core_op(18, &mut tio)?;
                return Ok(TM_DELETED);
            }
            // SAFETY: reads relation name and target TID for error message.
            let (rname, t) = unsafe { (cstr_str(sift_r3_host_rel_name(rel)), *tid) };
            return Err(raise_pg_err(
                0,
                &format!(
                    "attempted to modify invisible tuple ({},{}) of \"{rname}\"",
                    t.block(),
                    t.ip_posid
                ),
                None,
                None,
            ));
        }
        // SAFETY: reads tombstone state for `rv.key`.
        unsafe { sift_tbl_del_state(st, rv.key, del) };
        let mut tio = CF1CoreOp {
            p0: tmfd,
            p1: tid.cast_mut().cast(),
            u32_0: del.xid,
            u32_1: del.cid,
            ..Default::default()
        };
        core_op(18, &mut tio)?;
        let mut tm = 0;
        let mut succ = 0u64;
        let mut wx = 0u32;
        // SAFETY: pure Rust claim decision.
        let act = unsafe {
            sift_rs_f1_tomb_claim_eval(
                del.state,
                del.xid,
                del.cid,
                del.succ,
                del.lockxid,
                cid,
                wait,
                pol,
                locking,
                &mut tm,
                &mut succ,
                &mut wx,
            )
        };
        if act == 0 {
            return Ok(TM_OK);
        }
        let mut uio = CF1CoreOp {
            p0: rel,
            p1: tid.cast_mut().cast(),
            p2: (rv as *mut CSiftTblRowVer).cast(),
            ..Default::default()
        };
        core_op(19, &mut uio)?;
        if act == 1 {
            return Ok(tm);
        }
        if act == 2 {
            let mut sio = CF1CoreOp {
                p0: tmfd,
                u64_0: succ,
                ..Default::default()
            };
            core_op(20, &mut sio)?;
            return Ok(TM_UPDATED);
        }
        if act == 3 {
            // SAFETY: reads relation name.
            let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
            return Err(raise_pg_err(
                R3_ERR_LOCK_NOT_AVAILABLE,
                &format!("could not obtain lock on row in relation \"{rname}\""),
                None,
                None,
            ));
        }
        if act == 5 {
            // SAFETY: reads relation name.
            let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
            return Err(raise_pg_err(
                0,
                &format!(
                    "attempted to modify a tuple deleted by an earlier command of \"{rname}\""
                ),
                None,
                None,
            ));
        }
        let mut wio = CF1CoreOp {
            p0: rel,
            p1: tid.cast_mut().cast(),
            p2: tmfd,
            u32_0: wx,
            b0: locking,
            ..Default::default()
        };
        core_op(21, &mut wio)?;
    }
}

fn prepare_modify_claim(
    rel: *mut c_void,
    tid: *const CItemPointerData,
    cid: u32,
    cc: *mut c_void,
    wait: bool,
    tmfd: *mut c_void,
) -> Result<(*mut c_void, bool, c_int, CSiftTblRowVer), SiftError> {
    let st = tbl_rel_impl(rel)?;
    let mut pio = CF1CoreOp {
        p0: rel,
        ..Default::default()
    };
    core_op(30, &mut pio)?;
    let mut del = CSiftTblDel::default();
    let mut rv = zero_row_ver();
    let mut res = tomb_claim_rs(
        rel,
        st,
        tid,
        cid,
        wait,
        LOCK_WAIT_BLOCK,
        false,
        tmfd,
        &mut del,
        &mut rv,
    )?;
    if res == TM_OK && !cc.is_null() {
        // SAFETY: `rel`, `st`, `cc`, and `rv` are valid pointers.
        if !unsafe { sift_tbl_visible(rel, st, cc, &rv) } {
            let mut uio = CF1CoreOp {
                p0: rel,
                p1: tid.cast_mut().cast(),
                p2: (&raw mut rv).cast(),
                ..Default::default()
            };
            core_op(19, &mut uio)?;
            res = TM_UPDATED;
        }
    }
    Ok((st, pio.b0, res, rv))
}

/// Direct Rust implementation for `tbl_tuple_delete`.
///
/// # Safety
/// All required pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_tuple_delete_rs(
    rel: *mut c_void,
    tid: *const CItemPointerData,
    cid: u32,
    _snap: *mut c_void,
    cc: *mut c_void,
    wait: bool,
    tmfd: *mut c_void,
    cp: bool,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            let (st, log, res, mut rv) = prepare_modify_claim(rel, tid, cid, cc, wait, tmfd)?;
            if res != TM_OK {
                return Ok(res);
            }
            let mut dio = CF1CoreOp {
                p0: rel,
                p1: st,
                p2: tid.cast_mut().cast(),
                p3: (&raw mut rv).cast(),
                u32_0: cid,
                i0: if cp {
                    SIFT_TOMB_UPDATE
                } else {
                    SIFT_TOMB_DELETE
                },
                i1: SIFT_TBL_OP_DELETE,
                b0: cp,
                b1: log,
                ..Default::default()
            };
            core_op(22, &mut dio)?;
            let mut uio = CF1CoreOp {
                p0: rel,
                p1: tid.cast_mut().cast(),
                p2: (&raw mut rv).cast(),
                ..Default::default()
            };
            core_op(19, &mut uio)?;
            Ok(res)
        })
    }
}

/// Direct Rust implementation for `tbl_tuple_update`.
///
/// # Safety
/// All required pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_tuple_update_rs(
    rel: *mut c_void,
    otid: *const CItemPointerData,
    slot: *mut c_void,
    cid: u32,
    _snap: *mut c_void,
    cc: *mut c_void,
    wait: bool,
    tmfd: *mut c_void,
    lm: *mut c_int,
    ui: *mut c_int,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            let old = *otid;
            *lm = LOCK_TUPLE_EXCLUSIVE;
            *ui = TU_ALL;
            let (st, log, res, mut rv) = prepare_modify_claim(rel, &old, cid, cc, wait, tmfd)?;
            if res != TM_OK {
                return Ok(res);
            }
            let mut uo = CF1CoreOp {
                p0: rel,
                p1: st,
                p2: slot,
                p3: (&raw mut rv).cast(),
                u64_0: item_ptr_bound_pack(old),
                u32_0: cid,
                i0: SIFT_TOMB_UPDATE,
                i1: SIFT_TBL_OP_UPDATE,
                b0: log,
                b1: SIFT_TOMB_HOT != 0,
                ..Default::default()
            };
            core_op(23, &mut uo)?;
            if uo.b0 {
                *ui = TU_NONE;
            }
            let mut uio = CF1CoreOp {
                p0: rel,
                p1: (&raw const old).cast_mut().cast(),
                p2: (&raw mut rv).cast(),
                ..Default::default()
            };
            core_op(19, &mut uio)?;
            Ok(res)
        })
    }
}
