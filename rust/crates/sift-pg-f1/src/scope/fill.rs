pub use super::fill_expand::{SiftRsScopeFillExpandArgs, sift_rs_scope_fill_expand};
use crate::abi::bm::{SIFT_SCOPE_JOURNALS, SIFT_SCOPE_MAX, SiftConnStampC};
use crate::common::check_host_st;
use crate::common::host_out;
use crate::core::SiftColBatchC;
use crate::scope::{SiftColFillC, SiftScopePairC, SiftScopeStampsC};
use crate::table::host_helpers::host_alloc;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use std::collections::HashMap;
const PROBE_CACHE_DIVISOR: usize = 4;
const SCOPE_SEEN_ENTRY_BYTES: usize = 48;
use crate::consts::SIFT_CONN_OK;
pub use sift_pg_col::host::types::SiftScopeFillHeadC;
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct ScopeSrcC {
    pub rel: *mut HostRel,
    pub btree: u32,
    pub a: i16,
    pub b: i16,
    pub km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub kma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
}
#[derive(Debug)]
pub(super) struct ScopeProbe {
    pub(super) probe: *mut c_void,
    out_att: i16,
    pub(super) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    seen: HashMap<i64, (usize, usize)>,
    pub(super) pool: Vec<SiftScopePairC>,
}
#[derive(Debug)]
pub(super) struct ScopeMap {
    njournals: usize,
    stamp: [SiftConnStampC; SIFT_SCOPE_JOURNALS],
    fk_leaf: c_int,
    kma: *mut sift_pg_base::abi::engine::CSiftKeyMap,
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
    snap: *mut HostSnap,
    pub(super) maps: Vec<ScopeMap>,
}
#[cfg(feature = "testing")]
use crate::conn::pg::dispatch::sift_r3_scope_snap_xmin;
use crate::conn::pg::dispatch::{
    SiftR3ScopeOpenAllArgs, SiftR3ScopeProbeKeyArgs, sift_r3_scope_carry_info,
    sift_r3_scope_close_rel, sift_r3_scope_cut_info, sift_r3_scope_fill_init_hook,
    sift_r3_scope_fill_member_pg, sift_r3_scope_keymap_batch_codes,
    sift_r3_scope_maint_work_mem_kb, sift_r3_scope_open_all, sift_r3_scope_parent_rows,
    sift_r3_scope_probe_begin, sift_r3_scope_probe_key, sift_r3_scope_register_drop,
    sift_r3_scope_scan_pairs, sift_r3_scope_snap_begin, sift_r3_scope_snap_end,
};
pub(super) use crate::conn::pg::dispatch::{
    sift_r3_scope_probe_close_run, sift_r3_scope_probe_open_run, sift_r3_scope_refuse_entries,
};
unsafe extern "C" fn drop_scope_fill_state(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe { drop(Box::from_raw(ptr.cast::<ScopeFillState>())) };
    }
}
pub(super) fn pairs_distinct(v: &mut Vec<SiftScopePairC>) {
    sift_host::sort::sort_unstable(v);
    v.dedup();
}
unsafe extern "C" fn count_pair_cb(arg: *mut c_void, _a: i64, _b: i64) {
    unsafe { *arg.cast::<u64>() += 1 };
}
unsafe extern "C" fn add_pair_cb(arg: *mut c_void, a: i64, b: i64) {
    unsafe { (*arg.cast::<Vec<SiftScopePairC>>()).push(SiftScopePairC { member: a, key: b }) };
}
unsafe extern "C" fn add_key_cb(arg: *mut c_void, key: i64) {
    unsafe { (*arg.cast::<Vec<i64>>()).push(key) };
}
unsafe fn list_load(
    src: &ScopeSrcC,
    snap: *mut HostSnap,
    budget: &mut usize,
) -> Result<Option<Vec<SiftScopePairC>>, SiftError> {
    let mut n = 0u64;
    unsafe {
        sift_pg_base::host_result!(sift_r3_scope_scan_pairs(
            src,
            snap,
            count_pair_cb,
            (&raw mut n).cast(),
            true
        ))
    }?;
    let pair_sz = size_of::<SiftScopePairC>();
    if n > (*budget / pair_sz) as u64 {
        return Ok(None);
    }
    *budget -= (n as usize) * pair_sz;
    let mut v: Vec<SiftScopePairC> = Vec::with_capacity(n as usize);
    unsafe {
        host_result!(sift_r3_scope_scan_pairs(
            src,
            snap,
            add_pair_cb,
            (&mut v as *mut Vec<SiftScopePairC>).cast(),
            false
        ))
    }?;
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
    snap: *mut HostSnap,
    limit: usize,
) -> Result<Option<Vec<SiftScopePairC>>, SiftError> {
    unsafe {
        let mut budget = limit;
        let Some(mut d) = list_load(&srcs[0], snap, &mut budget)? else {
            return Ok(None);
        };
        if srcs.len() == 1 {
            return Ok(Some(d));
        }
        let Some(v) = list_load(&srcs[2], snap, &mut budget)? else {
            return Ok(None);
        };
        let Some(g) = list_load(&srcs[1], snap, &mut budget)? else {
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
}
unsafe fn probe_begin(
    cx: *mut HostMemCtx,
    src: &ScopeSrcC,
    by: i16,
    out_att: i16,
    snap: *mut HostSnap,
) -> Result<ScopeProbe, SiftError> {
    let probe: *mut c_void = host_out(ptr::null_mut(), |output, err| unsafe {
        sift_r3_scope_probe_begin(cx, src, by, out_att, snap, output, err)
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
    snap: *mut HostSnap,
    rows: u64,
    stamps: &[SiftConnStampC],
    fk_leaf: c_int,
) -> Result<ScopeMap, SiftError> {
    unsafe {
        let mut parent_rows = 0.0f64;
        for s in srcs {
            let r = host_out(0.0f64, |output, eb| {
                sift_r3_scope_parent_rows(s.rel, output, eb)
            })?;
            parent_rows += r;
        }
        let hops = srcs.len() == 3;
        let mut stamp = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
        let nj = if hops { SIFT_SCOPE_JOURNALS } else { 1 };
        stamp[..nj].copy_from_slice(&stamps[..nj]);
        let limit = crate::conn::fill_found::sift_fill_list_limit();
        let pairs = if crate::conn::fill_found::sift_conn_probe_cheaper(rows, parent_rows) {
            None
        } else {
            pairs_load(srcs, snap, limit)?
        };
        let (d, v, g) = if pairs.is_none() {
            let pd = probe_begin(cx, &srcs[0], srcs[0].a, srcs[0].b, snap)?;
            if hops {
                let pv = probe_begin(cx, &srcs[2], srcs[2].b, srcs[2].a, snap)?;
                let pg = probe_begin(cx, &srcs[1], srcs[1].a, srcs[1].b, snap)?;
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
}
unsafe fn alloc_fill(
    mcxt: *mut HostMemCtx,
    state: ScopeFillState,
) -> Result<*mut SiftScopeFillHeadC, SiftError> {
    unsafe {
        let head: *mut SiftScopeFillHeadC =
            (host_alloc(mcxt, size_of::<SiftScopeFillHeadC>(), 8, true)).cast();
        let st_ptr = Box::into_raw(Box::new(state));
        let mut eb = SiftErrBuf::default();
        let st = sift_r3_scope_register_drop(mcxt, st_ptr.cast(), drop_scope_fill_state, &mut eb);
        if st != SiftStatus::Ok {
            drop(Box::from_raw(st_ptr));
            check_host_st(st, &eb)?;
        }
        sift_r3_scope_fill_init_hook(head);
        (*head).state = st_ptr.cast();
        Ok(head)
    }
}
pub(super) fn run_trim(p: &mut ScopeProbe) {
    let budget = sift_r3_scope_maint_work_mem_kb() * 1024 / PROBE_CACHE_DIVISOR;
    let used = p.seen.len() * SCOPE_SEEN_ENTRY_BYTES + p.pool.len() * size_of::<SiftScopePairC>();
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
    unsafe {
        sift_pg_base::guard::call_host(|__err| {
            sift_r3_scope_probe_key(SiftR3ScopeProbeKeyArgs {
                probe: p.probe,
                run,
                out_att: p.out_att,
                km: p.km,
                val,
                cb: add_key_cb,
                arg: (&mut keys as *mut Vec<i64>).cast(),
                err: __err,
            })
        })
    }?;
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
pub unsafe fn sift_scope_cut(r: *const c_void, scope: c_int, cut: *mut c_int) -> c_int {
    unsafe {
        let (mut s_leaf, mut t_leaf) = (0, -1);
        sift_r3_scope_cut_info(r, scope, &mut s_leaf, &mut t_leaf);
        let mut n = 0;
        *cut.add(n) = s_leaf;
        n += 1;
        if t_leaf >= 0 {
            *cut.add(n) = t_leaf;
            n += 1;
        }
        n as i32
    }
}
pub fn sift_scope_stamp_older(a: SiftConnStampC, b: SiftConnStampC) -> SiftConnStampC {
    if a.lineage != b.lineage || a.xmin < 3 || b.xmin < 3 {
        return SiftConnStampC::default();
    }
    if (a.xmin.wrapping_sub(b.xmin) as i32) < 0 {
        a
    } else {
        b
    }
}
pub unsafe fn sift_rs_scope_fill_begin(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    rows: u64,
    out: *mut *mut SiftScopeFillHeadC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let (snap, is_par) = host_out((ptr::null_mut(), false), |(snap, is_par), eb| {
            sift_r3_scope_snap_begin(snap, is_par, eb)
        })?;
        let mut n: c_int = 0;
        let mut nsrc = [0; SIFT_SCOPE_MAX];
        let mut srcs = [ScopeSrcC::default(); SIFT_SCOPE_MAX * 3];
        let mut stamps = [SiftConnStampC::default(); SIFT_SCOPE_MAX * SIFT_SCOPE_JOURNALS];
        let mut fk_leaves = [0; SIFT_SCOPE_MAX];
        let res = (|| -> Result<*mut SiftScopeFillHeadC, SiftError> {
            sift_pg_base::guard::call_host(|__err| {
                sift_r3_scope_open_all(SiftR3ScopeOpenAllArgs {
                    index,
                    mcxt,
                    snap,
                    n_out: &mut n,
                    nsrc_out: nsrc.as_mut_ptr(),
                    srcs_out: srcs.as_mut_ptr(),
                    stamps_out: stamps.as_mut_ptr(),
                    fk_leaves_out: fk_leaves.as_mut_ptr(),
                    err: __err,
                })
            })?;
            if n == 0 {
                if !is_par && !snap.is_null() {
                    let _ = sift_r3_scope_snap_end(snap, &mut eb);
                }
                return Ok(ptr::null_mut());
            }
            let mut maps = Vec::with_capacity(n as usize);
            let mut probing = false;
            for i in 0..(n as usize) {
                let ns = nsrc[i] as usize;
                let sslice = &srcs[i * 3..i * 3 + ns];
                let tslice = &stamps[i * SIFT_SCOPE_JOURNALS..(i + 1) * SIFT_SCOPE_JOURNALS];
                let m = map_begin(mcxt, sslice, snap, rows, tslice, fk_leaves[i])?;
                probing |= m.d.is_some();
                for src in sslice {
                    sift_r3_scope_close_rel(src.rel)?;
                }
                maps.push(m);
            }
            if !probing && !is_par && !snap.is_null() {
                host_result!(sift_r3_scope_snap_end(snap))?;
            }
            let kept_snap = if !probing || is_par {
                ptr::null_mut()
            } else {
                snap
            };
            alloc_fill(
                mcxt,
                ScopeFillState {
                    _cx: mcxt,
                    snap: kept_snap,
                    maps,
                },
            )
        })();
        let head = res?;
        *out = head;
        let _ = SIFT_CONN_OK;
        Ok(())
    }
}
#[cfg(feature = "testing")]
#[derive(Debug)]
pub struct SiftRsScopeFillBeginRelArgs {
    pub mcxt: *mut HostMemCtx,
    pub rel: *mut HostRel,
    pub btree: u32,
    pub member: i16,
    pub key: i16,
    pub rows: u64,
    pub out: *mut *mut SiftScopeFillHeadC,
    pub err: *mut SiftErrBuf,
}
#[cfg(feature = "testing")]
pub unsafe fn sift_rs_scope_fill_begin_rel(
    SiftRsScopeFillBeginRelArgs {
        mcxt,
        rel,
        btree,
        member,
        key,
        rows,
        out,
        err,
    }: SiftRsScopeFillBeginRelArgs,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let mut snap = ptr::null_mut();
            let is_par = host_out(false, |output, err| {
                sift_r3_scope_snap_begin(&mut snap, output, &mut *err)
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
                xmin: sift_r3_scope_snap_xmin(snap),
                reserved: 0,
            };
            let m = map_begin(mcxt, &[src], snap, rows, &[stamp], 0)?;
            let probing = m.d.is_some();
            if !probing && !is_par && !snap.is_null() {
                host_result!(sift_r3_scope_snap_end(snap))?;
            }
            let kept_snap = if !probing || is_par {
                ptr::null_mut()
            } else {
                snap
            };
            let head = alloc_fill(
                mcxt,
                ScopeFillState {
                    _cx: mcxt,
                    snap: kept_snap,
                    maps: vec![m],
                },
            )?;
            *out = head;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_scope_fill_carry(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    stamps: *const [SiftConnStampC; SIFT_SCOPE_JOURNALS],
    out: *mut *mut SiftScopeFillHeadC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let mut n: c_int = 0;
            let mut nj = [0; SIFT_SCOPE_MAX];
            host_result!(sift_r3_scope_carry_info(index, &mut n, nj.as_mut_ptr()))?;
            let mut maps = Vec::with_capacity(n as usize);
            for (i, &nj_i) in nj.iter().enumerate().take(n as usize) {
                let mut st = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
                let c = nj_i as usize;
                let src = &*stamps.add(i);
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
            let head = alloc_fill(
                mcxt,
                ScopeFillState {
                    _cx: mcxt,
                    snap: ptr::null_mut(),
                    maps,
                },
            )?;
            *out = head;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_scope_fill_stamps(f: *const SiftScopeFillHeadC, o: &mut SiftScopeStampsC) {
    let st = unsafe { &*(*f).state.cast::<ScopeFillState>() };
    o.n = st.maps.len() as i32;
    for (s, m) in st.maps.iter().enumerate() {
        o.nj[s] = m.njournals as i32;
        o.stamp[s][..m.njournals].copy_from_slice(&m.stamp[..m.njournals]);
    }
}
pub unsafe fn sift_rs_scope_fill_end(f: *mut SiftScopeFillHeadC) -> Result<(), SiftError> {
    unsafe {
        if !f.is_null() {
            let st = &mut *(*f).state.cast::<ScopeFillState>();
            if !st.snap.is_null() {
                let snap = st.snap;
                st.snap = ptr::null_mut();
                host_result!(sift_r3_scope_snap_end(snap))?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_scope_fill_fk_leaf(f: *const SiftScopeFillHeadC, scope: c_int) -> c_int {
    let st = unsafe { &*(*f).state.cast::<ScopeFillState>() };
    st.maps[scope as usize].fk_leaf
}
pub unsafe extern "C" fn sift_rs_scope_hook_journals(
    f: *const SiftScopeFillHeadC,
    scope: c_int,
) -> c_int {
    let st = unsafe { &*(*f).state.cast::<ScopeFillState>() };
    st.maps[scope as usize].njournals as i32
}
pub unsafe extern "C" fn sift_rs_scope_hook_stamp(
    f: *const SiftScopeFillHeadC,
    scope: c_int,
    journal: c_int,
) -> SiftConnStampC {
    let st = unsafe { &*(*f).state.cast::<ScopeFillState>() };
    st.maps[scope as usize].stamp[journal as usize]
}
pub unsafe fn sift_scope_fill_hook(
    f: *mut SiftScopeFillHeadC,
    conn: *mut c_void,
    nconn: c_int,
) -> *mut SiftColFillC {
    unsafe {
        (*f).conn = conn;
        (*f).nconn = nconn;
        &mut (*f).hook
    }
}
pub unsafe fn sift_rs_scope_fill_member(
    f: *mut SiftScopeFillHeadC,
    scope: c_int,
    ty: u32,
    datum: usize,
    out: &mut i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = &*(*f).state.cast::<ScopeFillState>();
        let kma = st.maps[scope as usize].kma;
        host_result!(sift_r3_scope_fill_member_pg(kma, ty, datum, out))
    }
}
pub unsafe fn sift_rs_scope_fill_members(
    f: *mut SiftScopeFillHeadC,
    scope: c_int,
    b: *const SiftColBatchC,
    out: *mut *const i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let st = &mut *(*f).state.cast::<ScopeFillState>();
            let m = &mut st.maps[scope as usize];
            if m.kma.is_null() {
                *out = (*(*b).col.add(m.fk_leaf as usize)).key;
                return Ok(());
            }
            let nrows = (*b).nrows as usize;
            if m.ids.len() < nrows {
                m.ids.resize(nrows, 0);
            }
            sift_r3_scope_keymap_batch_codes(m.kma, b, m.fk_leaf, m.ids.as_mut_ptr())?;
            *out = m.ids.as_ptr();
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
