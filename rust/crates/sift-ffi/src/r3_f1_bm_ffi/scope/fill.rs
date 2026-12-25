//! Format 1 scope fill (`src/col/f1/scope/fill.c` cutover).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::collections::HashMap;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::host_helpers::host_alloc;
use crate::flip2_f1::SiftColBatchC;
use crate::r3_f1_bm_ffi::abi::{SIFT_SCOPE_JOURNALS, SIFT_SCOPE_MAX, SiftConnStampC};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::scope::{SiftColFillC, SiftScopePairC, SiftScopeStampsC};

pub use super::fill_expand::sift_rs_scope_fill_expand;

const PROBE_CACHE_DIVISOR: usize = 4;
const SEEN_ENTRY_BYTES: usize = 48;
const SIFT_CONN_OK: c_int = 0;

/// C-ABI header laid out at offset 0 of every `SiftScopeFill` so `(SiftColFill *) f` works.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeFillHeadC {
    pub hook: SiftColFillC,
    pub conn: *mut c_void,
    pub nconn: c_int,
    pub _pad: u32,
    pub state: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct ScopeSrcC {
    pub rel: *mut c_void,
    pub btree: u32,
    pub a: i16,
    pub b: i16,
    pub km: *mut c_void,
    pub kma: *mut c_void,
}

#[derive(Debug)]
pub(super) struct ScopeProbe {
    pub(super) probe: *mut c_void,
    out_att: i16,
    pub(super) km: *mut c_void,
    seen: HashMap<i64, (usize, usize)>,
    pub(super) pool: Vec<SiftScopePairC>,
}

#[derive(Debug)]
pub(super) struct ScopeMap {
    njournals: usize,
    stamp: [SiftConnStampC; SIFT_SCOPE_JOURNALS],
    fk_leaf: c_int,
    kma: *mut c_void,
    ids: Vec<i64>,
    pub(super) pairs: Option<Vec<SiftScopePairC>>,
    pub(super) hops: bool,
    pub(super) d: Option<ScopeProbe>,
    pub(super) v: Option<ScopeProbe>,
    pub(super) g: Option<ScopeProbe>,
}

#[derive(Debug)]
pub struct ScopeFillState {
    _cx: *mut HostMemCtx,
    snap: *mut c_void,
    pub(super) maps: Vec<ScopeMap>,
}

unsafe extern "C" {
    fn sift_r3_scope_cut_info(
        r: *const c_void,
        scope: c_int,
        scope_leaf_out: *mut c_int,
        time_leaf_out: *mut c_int,
    );
    fn sift_r3_scope_fill_init_hook(head: *mut SiftScopeFillHeadC);
    fn sift_r3_scope_register_drop(
        mcxt: *mut HostMemCtx,
        state: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_snap_begin(
        snap_out: *mut *mut c_void,
        is_par_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_snap_end(snap: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    #[cfg(feature = "testing")]
    fn sift_r3_scope_snap_xmin(snap: *mut c_void) -> u32;
    fn sift_r3_scope_open_all(
        index: *mut c_void,
        mcxt: *mut HostMemCtx,
        snap: *mut c_void,
        n_out: *mut c_int,
        nsrc_out: *mut c_int,
        srcs_out: *mut ScopeSrcC,
        stamps_out: *mut SiftConnStampC,
        fk_leaves_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_close_rel(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_scope_carry_info(
        index: *mut c_void,
        n_out: *mut c_int,
        nj_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_parent_rows(
        rel: *mut c_void,
        out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_maint_work_mem_kb() -> usize;
    pub(super) fn sift_r3_scope_refuse_entries(
        max_entries: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_scan_pairs(
        src: *const ScopeSrcC,
        snap: *mut c_void,
        cb: unsafe extern "C" fn(*mut c_void, i64, i64),
        arg: *mut c_void,
        collect_km: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_probe_begin(
        cx: *mut HostMemCtx,
        src: *const ScopeSrcC,
        by: i16,
        out_att: i16,
        snap: *mut c_void,
        probe_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_scope_probe_open_run(
        probe: *mut c_void,
        km: *mut c_void,
        run_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_probe_key(
        probe: *mut c_void,
        run: *mut c_void,
        out_att: i16,
        km: *mut c_void,
        val: i64,
        cb: unsafe extern "C" fn(*mut c_void, i64),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_scope_probe_close_run(
        run: *mut c_void,
        km: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_fill_member_pg(
        kma: *mut c_void,
        ty: u32,
        datum: usize,
        out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_scope_keymap_batch_codes(
        kma: *mut c_void,
        b: *const SiftColBatchC,
        fk_leaf: c_int,
        out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

unsafe extern "C" fn drop_scope_fill_state(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was created with `Box::into_raw` in `fill_new`.
        unsafe { drop(Box::from_raw(ptr.cast::<ScopeFillState>())) };
    }
}

pub(super) fn pairs_distinct(v: &mut Vec<SiftScopePairC>) {
    v.sort_unstable();
    v.dedup();
}

unsafe extern "C" fn count_pair_cb(arg: *mut c_void, _a: i64, _b: i64) {
    // SAFETY: `arg.cast` is valid and within bounds per caller contract.
    unsafe { *arg.cast::<u64>() += 1 };
}

unsafe extern "C" fn add_pair_cb(arg: *mut c_void, a: i64, b: i64) {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `push`.
    unsafe { (*arg.cast::<Vec<SiftScopePairC>>()).push(SiftScopePairC { member: a, key: b }) };
}

unsafe extern "C" fn add_key_cb(arg: *mut c_void, key: i64) {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `push`.
    unsafe { (*arg.cast::<Vec<i64>>()).push(key) };
}

unsafe fn list_load(
    src: &ScopeSrcC,
    snap: *mut c_void,
    budget: &mut usize,
) -> Result<Option<Vec<SiftScopePairC>>, SiftError> {
    let mut n = 0u64;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_scan_pairs`.
        unsafe {
            sift_r3_scope_scan_pairs(
                src,
                snap,
                count_pair_cb,
                (&mut n as *mut u64).cast(),
                true,
                eb,
            )
        }
    })?;
    let pair_sz = size_of::<SiftScopePairC>();
    if n > (*budget / pair_sz) as u64 {
        return Ok(None);
    }
    *budget -= (n as usize) * pair_sz;
    let mut v: Vec<SiftScopePairC> = Vec::with_capacity(n as usize);
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_scan_pairs`.
        unsafe {
            sift_r3_scope_scan_pairs(
                src,
                snap,
                add_pair_cb,
                (&mut v as *mut Vec<SiftScopePairC>).cast(),
                false,
                eb,
            )
        }
    })?;
    pairs_distinct(&mut v);
    Ok(Some(v))
}

fn walk_join_runs(
    v: &[SiftScopePairC],
    g: &[SiftScopePairC],
    mut on_match: impl FnMut(&[SiftScopePairC], &[SiftScopePairC]),
) {
    let (mut i, mut j) = (0usize, 0usize);
    while i < v.len() && j < g.len() {
        if v[i].member != g[j].member {
            if v[i].member < g[j].member {
                i += 1;
            } else {
                j += 1;
            }
            continue;
        }
        let mut ie = i;
        while ie < v.len() && v[ie].member == v[i].member {
            ie += 1;
        }
        let mut je = j;
        while je < g.len() && g[je].member == g[j].member {
            je += 1;
        }
        on_match(&v[i..ie], &g[j..je]);
        i = ie;
        j = je;
    }
}

fn join_via_count(v: &[SiftScopePairC], g: &[SiftScopePairC]) -> u64 {
    let mut total = 0u64;
    walk_join_runs(v, g, |vs, gs| {
        total += (vs.len() as u64) * (gs.len() as u64);
    });
    total
}

fn join_via_append(v: &[SiftScopePairC], g: &[SiftScopePairC], out: &mut Vec<SiftScopePairC>) {
    walk_join_runs(v, g, |vs, gs| {
        for vx in vs {
            for gy in gs {
                out.push(SiftScopePairC {
                    member: vx.key,
                    key: gy.key,
                });
            }
        }
    });
}

unsafe fn pairs_load(
    srcs: &[ScopeSrcC],
    snap: *mut c_void,
    limit: usize,
) -> Result<Option<Vec<SiftScopePairC>>, SiftError> {
    let mut budget = limit;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `list_load`.
    let Some(mut d) = (unsafe { list_load(&srcs[0], snap, &mut budget)? }) else {
        return Ok(None);
    };
    if srcs.len() == 1 {
        return Ok(Some(d));
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `list_load`.
    let Some(v) = (unsafe { list_load(&srcs[2], snap, &mut budget)? }) else {
        return Ok(None);
    };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `list_load`.
    let Some(g) = (unsafe { list_load(&srcs[1], snap, &mut budget)? }) else {
        return Ok(None);
    };
    let nj = join_via_count(&v, &g);
    let max_pairs = budget / size_of::<SiftScopePairC>();
    if (d.len() as u64) + nj > (max_pairs as u64) {
        return Ok(None);
    }
    d.reserve(nj as usize);
    join_via_append(&v, &g, &mut d);
    pairs_distinct(&mut d);
    Ok(Some(d))
}

unsafe fn probe_begin(
    cx: *mut HostMemCtx,
    src: &ScopeSrcC,
    by: i16,
    out_att: i16,
    snap: *mut c_void,
) -> Result<ScopeProbe, SiftError> {
    let mut probe: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_probe_begin`.
        unsafe { sift_r3_scope_probe_begin(cx, src, by, out_att, snap, &mut probe, eb) }
    })?;
    let km = if out_att == src.b {
        src.km
    } else if out_att == src.a {
        src.kma
    } else {
        ptr::null_mut()
    };
    Ok(ScopeProbe {
        probe,
        out_att,
        km,
        seen: HashMap::with_capacity(1024),
        pool: Vec::new(),
    })
}

unsafe fn map_begin(
    cx: *mut HostMemCtx,
    srcs: &[ScopeSrcC],
    snap: *mut c_void,
    rows: u64,
    stamps: &[SiftConnStampC],
    fk_leaf: c_int,
) -> Result<ScopeMap, SiftError> {
    let mut parent_rows = 0.0f64;
    for s in srcs {
        let mut r = 0.0f64;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_parent_rows`.
            unsafe { sift_r3_scope_parent_rows(s.rel, &mut r, eb) }
        })?;
        parent_rows += r;
    }
    let hops = srcs.len() == 3;
    let mut stamp = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
    let nj = if hops { SIFT_SCOPE_JOURNALS } else { 1 };
    stamp[..nj].copy_from_slice(&stamps[..nj]);

    let limit = crate::r3_f1_bm_ffi::conn::fill_found::sift_fill_list_limit();
    let pairs = if crate::r3_f1_bm_ffi::conn::fill_found::sift_conn_probe_cheaper(rows, parent_rows)
    {
        None
    } else {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pairs_load`.
        unsafe { pairs_load(srcs, snap, limit)? }
    };
    let (d, v, g) = if pairs.is_none() {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `probe_begin`.
        let pd = unsafe { probe_begin(cx, &srcs[0], srcs[0].a, srcs[0].b, snap)? };
        if hops {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `probe_begin`.
            let pv = unsafe { probe_begin(cx, &srcs[2], srcs[2].b, srcs[2].a, snap)? };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `probe_begin`.
            let pg = unsafe { probe_begin(cx, &srcs[1], srcs[1].a, srcs[1].b, snap)? };
            (Some(pd), Some(pv), Some(pg))
        } else {
            (Some(pd), None, None)
        }
    } else {
        (None, None, None)
    };
    Ok(ScopeMap {
        njournals: nj,
        stamp,
        fk_leaf,
        kma: srcs[0].kma,
        ids: Vec::new(),
        pairs,
        hops,
        d,
        v,
        g,
    })
}

unsafe fn alloc_fill(
    mcxt: *mut HostMemCtx,
    state: ScopeFillState,
) -> Result<*mut SiftScopeFillHeadC, SiftError> {
    let head: *mut SiftScopeFillHeadC =
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
        unsafe { host_alloc(mcxt, size_of::<SiftScopeFillHeadC>(), 8, true) }.cast();
    let st_ptr = Box::into_raw(Box::new(state));
    let mut eb = SiftErrBuf::zeroed();
    let st =
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_register_drop`.
        unsafe { sift_r3_scope_register_drop(mcxt, st_ptr.cast(), drop_scope_fill_state, &mut eb) };
    if st != SiftStatus::Ok {
        // SAFETY: Pointer was allocated by `Box::into_raw` and is uniquely owned here.
        unsafe { drop(Box::from_raw(st_ptr)) };
        check_host_st(st, &eb)?;
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_fill_init_hook`.
    unsafe {
        sift_r3_scope_fill_init_hook(head);
        (*head).state = st_ptr.cast();
    }
    Ok(head)
}

pub(super) unsafe fn run_trim(p: &mut ScopeProbe) {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_maint_work_mem_kb`.
    let budget = unsafe { sift_r3_scope_maint_work_mem_kb() } * 1024 / PROBE_CACHE_DIVISOR;
    let used = p.seen.len() * SEEN_ENTRY_BYTES + p.pool.len() * size_of::<SiftScopePairC>();
    if used > budget {
        p.seen.clear();
        p.pool.clear();
    }
}

pub(super) unsafe fn run_answer(
    p: &mut ScopeProbe,
    run: *mut c_void,
    val: i64,
) -> Result<(usize, usize), SiftError> {
    if let Some(&range) = p.seen.get(&val) {
        return Ok(range);
    }
    let start = p.pool.len();
    let mut keys: Vec<i64> = Vec::new();
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_probe_key`.
        unsafe {
            sift_r3_scope_probe_key(
                p.probe,
                run,
                p.out_att,
                p.km,
                val,
                add_key_cb,
                (&mut keys as *mut Vec<i64>).cast(),
                eb,
            )
        }
    })?;
    keys.sort_unstable();
    keys.dedup();
    let cnt = keys.len();
    for k in keys {
        p.pool.push(SiftScopePairC {
            member: val,
            key: k,
        });
    }
    p.seen.insert(val, (start, cnt));
    Ok((start, cnt))
}

/* ---------- FFI entrypoints ---------- */

/// Pure C-ABI export for `sift_scope_cut`.
///
/// # Safety
/// `r` and `cut` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cut(r: *const c_void, scope: c_int, cut: *mut c_int) -> c_int {
    let mut s_leaf = 0;
    let mut t_leaf = -1;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_cut_info`.
    unsafe { sift_r3_scope_cut_info(r, scope, &mut s_leaf, &mut t_leaf) };
    let mut n = 0;
    // SAFETY: `cut.add` is valid and within bounds per caller contract.
    unsafe {
        *cut.add(n) = s_leaf;
        n += 1;
        if t_leaf >= 0 {
            *cut.add(n) = t_leaf;
            n += 1;
        }
    }
    n as c_int
}

/// Pure C-ABI export for `sift_scope_stamp_older`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_stamp_older(a: SiftConnStampC, b: SiftConnStampC) -> SiftConnStampC {
    // TransactionIdIsNormal(x) <=> x >= 3; TransactionIdPrecedes(a, b) <=> (int32)(a - b) < 0
    if a.lineage != b.lineage || a.xmin < 3 || b.xmin < 3 {
        return SiftConnStampC::default();
    }
    if (a.xmin.wrapping_sub(b.xmin) as i32) < 0 {
        a
    } else {
        b
    }
}

/// FFI entrypoint for `sift_scope_fill_begin`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_fill_begin(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    rows: u64,
    out: *mut *mut SiftScopeFillHeadC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut snap: *mut c_void = ptr::null_mut();
        let mut is_par = false;
        let mut eb = SiftErrBuf::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_snap_begin`.
            unsafe { sift_r3_scope_snap_begin(&mut snap, &mut is_par, eb) }
        })?;
        let mut n: c_int = 0;
        let mut nsrc = [0; SIFT_SCOPE_MAX];
        let mut srcs = [ScopeSrcC::default(); SIFT_SCOPE_MAX * 3];
        let mut stamps = [SiftConnStampC::default(); SIFT_SCOPE_MAX * SIFT_SCOPE_JOURNALS];
        let mut fk_leaves = [0; SIFT_SCOPE_MAX];
        let res = (|| -> Result<*mut SiftScopeFillHeadC, SiftError> {
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_open_all`.
                unsafe {
                    sift_r3_scope_open_all(
                        index,
                        mcxt,
                        snap,
                        &mut n,
                        nsrc.as_mut_ptr(),
                        srcs.as_mut_ptr(),
                        stamps.as_mut_ptr(),
                        fk_leaves.as_mut_ptr(),
                        eb,
                    )
                }
            })?;
            if n == 0 {
                if !is_par && !snap.is_null() {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_snap_end`.
                    let _ = unsafe { sift_r3_scope_snap_end(snap, &mut eb) };
                }
                return Ok(ptr::null_mut());
            }
            let mut maps = Vec::with_capacity(n as usize);
            let mut probing = false;
            for i in 0..(n as usize) {
                let ns = nsrc[i] as usize;
                let sslice = &srcs[i * 3..i * 3 + ns];
                let tslice = &stamps[i * SIFT_SCOPE_JOURNALS..(i + 1) * SIFT_SCOPE_JOURNALS];
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `map_begin`.
                let m = unsafe { map_begin(mcxt, sslice, snap, rows, tslice, fk_leaves[i])? };
                probing |= m.d.is_some();
                for src in sslice {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_close_rel`.
                    crate::guard::host_try(|eb| unsafe { sift_r3_scope_close_rel(src.rel, eb) })?;
                }
                maps.push(m);
            }
            if !probing && !is_par && !snap.is_null() {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_snap_end`.
                crate::guard::host_try(|eb| unsafe { sift_r3_scope_snap_end(snap, eb) })?;
            }
            let kept_snap = if !probing || is_par {
                ptr::null_mut()
            } else {
                snap
            };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `alloc_fill`.
            unsafe {
                alloc_fill(
                    mcxt,
                    ScopeFillState {
                        _cx: mcxt,
                        snap: kept_snap,
                        maps,
                    },
                )
            }
        })();
        let head = res?;
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = head };
        let _ = SIFT_CONN_OK;
        Ok(())
    })
}

/// FFI entrypoint for `sift_scope_fill_begin_rel` (testing).
///
/// # Safety
/// All pointers must be valid.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_fill_begin_rel(
    mcxt: *mut HostMemCtx,
    rel: *mut c_void,
    btree: u32,
    member: i16,
    key: i16,
    rows: u64,
    out: *mut *mut SiftScopeFillHeadC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut snap: *mut c_void = ptr::null_mut();
        let mut is_par = false;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_snap_begin`.
            unsafe { sift_r3_scope_snap_begin(&mut snap, &mut is_par, eb) }
        })?;
        let src = ScopeSrcC {
            rel,
            btree,
            a: member,
            b: key,
            km: ptr::null_mut(),
            kma: ptr::null_mut(),
        };
        let stamp = SiftConnStampC {
            lineage: 0,
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_snap_xmin`.
            xmin: unsafe { sift_r3_scope_snap_xmin(snap) },
            reserved: 0,
        };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `map_begin`.
        let m = unsafe { map_begin(mcxt, &[src], snap, rows, &[stamp], 0)? };
        let probing = m.d.is_some();
        if !probing && !is_par && !snap.is_null() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_snap_end`.
            crate::guard::host_try(|eb| unsafe { sift_r3_scope_snap_end(snap, eb) })?;
        }
        let kept_snap = if !probing || is_par {
            ptr::null_mut()
        } else {
            snap
        };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `alloc_fill`.
        let head = unsafe {
            alloc_fill(
                mcxt,
                ScopeFillState {
                    _cx: mcxt,
                    snap: kept_snap,
                    maps: vec![m],
                },
            )?
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = head };
        Ok(())
    })
}

/// FFI entrypoint for `sift_scope_fill_carry`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_fill_carry(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    stamps: *const [SiftConnStampC; SIFT_SCOPE_JOURNALS],
    out: *mut *mut SiftScopeFillHeadC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut n: c_int = 0;
        let mut nj = [0; SIFT_SCOPE_MAX];
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_carry_info`.
            unsafe { sift_r3_scope_carry_info(index, &mut n, nj.as_mut_ptr(), eb) }
        })?;
        let mut maps = Vec::with_capacity(n as usize);
        for (i, &nj_i) in nj.iter().enumerate().take(n as usize) {
            let mut st = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
            let c = nj_i as usize;
            // SAFETY: `stamps.add` is valid and properly aligned per caller contract.
            let src = unsafe { &*stamps.add(i) };
            st[..c].copy_from_slice(&src[..c]);
            maps.push(ScopeMap {
                njournals: c,
                stamp: st,
                fk_leaf: 0,
                kma: ptr::null_mut(),
                ids: Vec::new(),
                pairs: None,
                hops: false,
                d: None,
                v: None,
                g: None,
            });
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `alloc_fill`, `null_mut`.
        let head = unsafe {
            alloc_fill(
                mcxt,
                ScopeFillState {
                    _cx: mcxt,
                    snap: ptr::null_mut(),
                    maps,
                },
            )?
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = head };
        Ok(())
    })
}

/// Pure C-ABI export for `sift_scope_fill_stamps`.
///
/// # Safety
/// `f` and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_fill_stamps(
    f: *const SiftScopeFillHeadC,
    out: *mut SiftScopeStampsC,
) {
    // SAFETY: `f` is valid and non-null per caller contract.
    let st = unsafe { &*(*f).state.cast::<ScopeFillState>() };
    // SAFETY: `out` is valid and properly aligned per caller contract.
    let o = unsafe { &mut *out };
    o.n = st.maps.len() as c_int;
    for (s, m) in st.maps.iter().enumerate() {
        o.nj[s] = m.njournals as c_int;
        o.stamp[s][..m.njournals].copy_from_slice(&m.stamp[..m.njournals]);
    }
}

/// FFI entrypoint for `sift_scope_fill_end`.
///
/// # Safety
/// `f` may be null; `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_fill_end(
    f: *mut SiftScopeFillHeadC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if !f.is_null() {
            // SAFETY: `f` is valid and non-null per caller contract.
            let st = unsafe { &mut *(*f).state.cast::<ScopeFillState>() };
            if !st.snap.is_null() {
                let snap = st.snap;
                st.snap = ptr::null_mut();
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_snap_end`.
                crate::guard::host_try(|eb| unsafe { sift_r3_scope_snap_end(snap, eb) })?;
            }
        }
        Ok(())
    })
}

/// Pure C-ABI export for `sift_scope_fill_fk_leaf`.
///
/// # Safety
/// `f` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_fill_fk_leaf(
    f: *const SiftScopeFillHeadC,
    scope: c_int,
) -> c_int {
    // SAFETY: `f` is valid and non-null per caller contract.
    let st = unsafe { &*(*f).state.cast::<ScopeFillState>() };
    st.maps[scope as usize].fk_leaf
}

/// Pure C-ABI helper for `hook_scope_journals`.
///
/// # Safety
/// `f` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_hook_journals(
    f: *const SiftScopeFillHeadC,
    scope: c_int,
) -> c_int {
    // SAFETY: `f` is valid and non-null per caller contract.
    let st = unsafe { &*(*f).state.cast::<ScopeFillState>() };
    st.maps[scope as usize].njournals as c_int
}

/// Pure C-ABI helper for `hook_scope_stamp`.
///
/// # Safety
/// `f` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_hook_stamp(
    f: *const SiftScopeFillHeadC,
    scope: c_int,
    journal: c_int,
) -> SiftConnStampC {
    // SAFETY: `f` is valid and non-null per caller contract.
    let st = unsafe { &*(*f).state.cast::<ScopeFillState>() };
    st.maps[scope as usize].stamp[journal as usize]
}

/// Pure C-ABI export for `sift_scope_fill_hook`.
///
/// # Safety
/// `f` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_fill_hook(
    f: *mut SiftScopeFillHeadC,
    conn: *mut c_void,
    nconn: c_int,
) -> *mut SiftColFillC {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `mut`.
    unsafe {
        (*f).conn = conn;
        (*f).nconn = nconn;
        &mut (*f).hook
    }
}

/// FFI entrypoint for `sift_scope_fill_member`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_fill_member(
    f: *mut SiftScopeFillHeadC,
    scope: c_int,
    ty: u32,
    datum: usize,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `f` is valid and non-null per caller contract.
        let st = unsafe { &*(*f).state.cast::<ScopeFillState>() };
        let kma = st.maps[scope as usize].kma;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_fill_member_pg`.
            unsafe { sift_r3_scope_fill_member_pg(kma, ty, datum, out, eb) }
        })
    })
}

/// FFI entrypoint for `sift_scope_fill_members`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_fill_members(
    f: *mut SiftScopeFillHeadC,
    scope: c_int,
    b: *const SiftColBatchC,
    out: *mut *const i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `f` is valid and non-null per caller contract.
        let st = unsafe { &mut *(*f).state.cast::<ScopeFillState>() };
        let m = &mut st.maps[scope as usize];
        if m.kma.is_null() {
            // SAFETY: `b` is valid and non-null per caller contract.
            unsafe { *out = (*(*b).col.add(m.fk_leaf as usize)).key };
            return Ok(());
        }
        // SAFETY: `b` is valid and non-null per caller contract.
        let nrows = unsafe { (*b).nrows as usize };
        if m.ids.len() < nrows {
            m.ids.resize(nrows, 0);
        }
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_keymap_batch_codes`.
            unsafe { sift_r3_scope_keymap_batch_codes(m.kma, b, m.fk_leaf, m.ids.as_mut_ptr(), eb) }
        })?;
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = m.ids.as_ptr() };
        Ok(())
    })
}
