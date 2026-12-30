use crate::abi::agg::CSiftParArenas;
use crate::abi::par::SIFT_PAR_RING;
use crate::abi::pg_leaves::c_try;
use crate::abi::win_topn::CSiftParCfg;
use crate::c::sift_host_limit_get;
use crate::group::cmp::CSiftArena;
use crate::host::sift_par_run;
use crate::par::derive::CSiftStrRef;
use crate::par::distinct::SIFT_ERR_WORK_MEM;
use crate::par::group::{SIFT_ARENA_ALIGN, SIFT_ERR_INVALID_PARAM};
use crate::par::tseries::CSiftErr;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::agg::SIFT_STR_NULL;
use sift_abi::handles::SiftParArenas;
use sift_host::SiftError;
use sift_pg_core::sys::runtime::shm_par::{
    sift_bound_init, sift_bound_key_i64, sift_bound_load, sift_bound_raise, sift_err_fill,
    sift_par_topk_init, sift_par_topk_offer,
};
pub const SIFT_PAR_ROWS_MAX_KEYS: usize = 12;
use crate::consts::SIFT_PAR_ROWS_K_MAX;
const STR_BYTES_MAX: usize = 64 << 10;
type FillFn = unsafe fn(
    arg: *mut c_void,
    t: c_int,
    lo: u32,
    hi: u32,
    scratch: *mut CSiftArena,
    batch: *mut CSiftParRowsBatch,
    err: *mut CSiftErr,
) -> bool;
type EmitFn = unsafe fn(arg: *mut c_void, row: *const CSiftParRowsRow);
type TopKBetterFn = unsafe extern "C" fn(*const c_void, *const c_void, *const c_void) -> bool;
type TopKStoreFn = unsafe extern "C" fn(*mut c_void, *const c_void, *mut CSiftParTopK) -> bool;
pub(crate) unsafe fn par_run_ring<T>(
    nthreads: u32,
    ring_slots: u32,
    ops: &CSiftParOps,
    ctx: *mut T,
    arenas: *mut SiftParArenas,
    rel: *mut HostRel,
) -> Result<bool, SiftError> {
    let cfg = CSiftParCfg {
        mode: SIFT_PAR_RING,
        nthreads,
        items: 0,
        ring_slots,
    };
    unsafe {
        c_try(|| {
            sift_par_run(
                (&raw const cfg).cast(),
                ptr::from_ref(ops).cast(),
                ctx.cast(),
                arenas,
                rel,
            )
        })
    }
}
/// C-ABI mirror of `SiftParTopK` (`src/core/sift.h`, size 80).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParTopK {
    pub slot: *mut u8,
    pub elem_size: usize,
    pub k: u32,
    pub n: u32,
    pub str_arena: CSiftArena,
    pub better: Option<TopKBetterFn>,
    pub store: Option<TopKStoreFn>,
    pub ctx: *const c_void,
}
/// C-ABI mirror of `SiftParRowsSpec` (`src/agg/par/ffi.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParRowsSpec {
    pub nkeys: u8,
    pub is_str: [bool; SIFT_PAR_ROWS_MAX_KEYS],
    pub desc: [bool; SIFT_PAR_ROWS_MAX_KEYS],
    pub nulls_first: [bool; SIFT_PAR_ROWS_MAX_KEYS],
    pub _pad: u8,
    pub k: u16,
}
/// C-ABI mirror of `SiftParRowsHooks` (`src/agg/par/ffi.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParRowsHooks {
    pub fill: Option<FillFn>,
    pub emit: Option<EmitFn>,
    pub arg: *mut c_void,
}
/// C-ABI mirror of `SiftParRowsBatch` (`src/agg/par/ffi.h`, size 304).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParRowsBatch {
    pub n: u32,
    pub _pad: u32,
    pub tid: *const u64,
    pub key: [*const i64; SIFT_PAR_ROWS_MAX_KEYS],
    pub isnull: [*const u8; SIFT_PAR_ROWS_MAX_KEYS],
    pub str_vals: [*const CSiftStrRef; SIFT_PAR_ROWS_MAX_KEYS],
}
/// C-ABI mirror of `SiftParRowsRow` (`src/agg/par/ffi.h`, size 312).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParRowsRow {
    pub tid: u64,
    pub key: [i64; SIFT_PAR_ROWS_MAX_KEYS],
    pub str_vals: [CSiftStrRef; SIFT_PAR_ROWS_MAX_KEYS],
    pub isnull: [bool; SIFT_PAR_ROWS_MAX_KEYS],
}
/// C-ABI mirror of `SiftParOps` (`src/core/scan_types.h`, size 88).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParOps {
    pub feed_slot: *const c_void,
    pub release_slot: *const c_void,
    pub may_feed: *const c_void,
    pub release_emits: bool,
    pub _pad: [u8; 7],
    pub fallback_item: *const c_void,
    pub phase1: Option<
        unsafe extern "C" fn(
            *mut c_void,
            c_int,
            u32,
            u32,
            *mut CSiftArena,
            *mut u32,
            *mut CSiftErr,
        ) -> bool,
    >,
    pub prepare: Option<unsafe extern "C" fn(*mut c_void, c_int, *mut CSiftErr) -> bool>,
    pub seal: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut CSiftErr) -> bool>,
    pub phase2: Option<
        unsafe extern "C" fn(*mut c_void, c_int, u32, *mut CSiftArena, *mut CSiftErr) -> bool,
    >,
    pub finish: Option<unsafe extern "C" fn(*mut c_void)>,
    pub overflow_drain: Option<unsafe extern "C" fn(*mut c_void, *const c_void, u32)>,
}
unsafe impl Sync for CSiftParOps {}
#[repr(C)]
#[derive(Copy, Clone)]
union RowKeyVal {
    word: i64,
    str_ref: CSiftStrRef,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct RowKey {
    v: RowKeyVal,
    isnull: bool,
}
#[repr(C)]
struct RowEnt {
    tid: u64,
    candidate: *const RowKey,
    buf: *mut u8,
    cap: usize,
    len: usize,
    keys: [RowKey; 0],
}
#[repr(C)]
struct CSiftParRows {
    sp: CSiftParRowsSpec,
    hooks: CSiftParRowsHooks,
    ar: *mut CSiftParArenas,
    nw: c_int,
    bound: u64,
    merge: CSiftArena,
    tk: *mut CSiftParTopK,
}
#[inline]
fn cmp_str_ref(a: &CSiftStrRef, b: &CSiftStrRef) -> i32 {
    let n = a.len.min(b.len) as usize;
    if n > 0 {
        let (sa, sb) = unsafe {
            (
                crate::guard::opt_slice(a.p, n),
                crate::guard::opt_slice(b.p, n),
            )
        };
        match sa.cmp(sb) {
            core::cmp::Ordering::Less => return -1,
            core::cmp::Ordering::Greater => return 1,
            core::cmp::Ordering::Equal => {}
        }
    }
    match a.len.cmp(&b.len) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Greater => 1,
        core::cmp::Ordering::Equal => 0,
    }
}
unsafe extern "C" fn row_better(va: *const c_void, vb: *const c_void, ctx: *const c_void) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        unsafe {
            let (sp, a, b) = (
                &*ctx.cast::<CSiftParRowsSpec>(),
                &*va.cast::<RowEnt>(),
                &*vb.cast::<RowEnt>(),
            );
            let ak = if !a.candidate.is_null() {
                a.candidate
            } else {
                a.keys.as_ptr()
            };
            let bk = if !b.candidate.is_null() {
                b.candidate
            } else {
                b.keys.as_ptr()
            };
            for j in 0..usize::from(sp.nkeys) {
                let (x, y) = (&*ak.add(j), &*bk.add(j));
                if x.isnull != y.isnull {
                    return x.isnull == sp.nulls_first[j];
                }
                if x.isnull {
                    continue;
                }
                let c = if sp.is_str[j] {
                    cmp_str_ref(&x.v.str_ref, &y.v.str_ref)
                } else {
                    let xv = x.v.word;
                    let yv = y.v.word;
                    if xv < yv { -1 } else { i32::from(xv > yv) }
                };
                if c != 0 {
                    return if sp.desc[j] { c > 0 } else { c < 0 };
                }
            }
            a.tid < b.tid
        }
    })
}
unsafe fn rebase_text(sp: &CSiftParRowsSpec, e: &mut RowEnt, mut buf: *mut u8) {
    unsafe {
        e.buf = buf;
        let keys = e.keys.as_mut_ptr();
        for j in 0..usize::from(sp.nkeys) {
            let k = &mut *keys.add(j);
            if sp.is_str[j] && !k.isnull {
                let len = k.v.str_ref.len;
                k.v.str_ref.p = if len > 0 {
                    buf.cast_const()
                } else {
                    b"".as_ptr()
                };
                if len > 0 {
                    buf = buf.add(len as usize);
                }
            }
        }
    }
}
unsafe fn compact_text(tk: &mut CSiftParTopK, dst: *const RowEnt, need: usize) -> *mut u8 {
    unsafe {
        let sp = &*tk.ctx.cast::<CSiftParRowsSpec>();
        let mut live = [ptr::null_mut::<RowEnt>(); SIFT_PAR_ROWS_K_MAX];
        let mut n = 0usize;
        let mut bytes = need;
        for i in 0..(tk.n as usize) {
            let e = tk.slot.add(i * tk.elem_size).cast::<RowEnt>();
            let elen = (*e).len;
            if e.cast_const() != dst && elen > 0 {
                live[n] = e;
                n += 1;
                bytes += elen;
            }
        }
        if bytes > tk.str_arena.cap {
            return ptr::null_mut();
        }
        live[..n].sort_by_key(|&e| (*e).buf as usize);
        tk.str_arena.used = 0;
        for &e_ptr in &live[..n] {
            let e = &mut *e_ptr;
            let buf = tk.str_arena.alloc(e.len, 1, false).cast::<u8>();

            ptr::copy(e.buf, buf, e.len);

            rebase_text(sp, e, buf);
            e.cap = e.len;
        }
        for i in 0..(tk.n as usize) {
            let e = tk.slot.add(i * tk.elem_size).cast::<RowEnt>();

            if e.cast_const() != dst && (*e).len == 0 {
                (*e).buf = ptr::null_mut();
                (*e).cap = 0;
            }
        }
        tk.str_arena.alloc(need, 1, false).cast::<u8>()
    }
}
unsafe extern "C" fn row_store(
    dst: *mut c_void,
    cand: *const c_void,
    tk_ptr: *mut sift_pg_core::sys::runtime::shm_par::CParTopK,
) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        unsafe {
            let tk_ptr = tk_ptr.cast::<CSiftParTopK>();
            let tk = &mut *tk_ptr;
            let (sp, r, e) = (
                &*tk.ctx.cast::<CSiftParRowsSpec>(),
                &*cand.cast::<RowEnt>(),
                &mut *dst.cast::<RowEnt>(),
            );
            let nkeys = usize::from(sp.nkeys);
            let mut len = 0usize;
            for (j, rk) in { sift_pg_base::guard::opt_slice(r.candidate, nkeys) }
                .iter()
                .enumerate()
            {
                if sp.is_str[j] && !rk.isnull {
                    len += rk.v.str_ref.len as usize;
                }
            }
            if len > e.cap {
                let mut buf = tk.str_arena.alloc(len, 1, false).cast::<u8>();
                if buf.is_null() {
                    buf = compact_text(tk, ptr::from_ref(e), len);
                    if buf.is_null() {
                        return false;
                    }
                }
                e.buf = buf;
                e.cap = len;
            }
            e.tid = r.tid;
            e.candidate = ptr::null();

            sift_pg_base::guard::copy_opt(r.candidate, e.keys.as_mut_ptr(), nkeys);
            e.len = len;

            rebase_text(sp, e, e.buf);
            for j in 0..nkeys {
                {
                    let rk = &*r.candidate.add(j);
                    if sp.is_str[j] && !rk.isnull && rk.v.str_ref.len > 0 {
                        let ek = &*e.keys.as_ptr().add(j);
                        sift_pg_base::guard::copy_opt(
                            rk.v.str_ref.p,
                            ek.v.str_ref.p.cast_mut(),
                            rk.v.str_ref.len as usize,
                        );
                    }
                }
            }
            true
        }
    })
}
#[inline]
fn beaten(sp: &CSiftParRowsSpec, bound: u64, b: &CSiftParRowsBatch, i: usize) -> bool {
    if sp.is_str[0] || bound == 0 {
        return false;
    }
    if !b.isnull[0].is_null() && unsafe { *b.isnull[0].add(i) } != 0 {
        return !sp.nulls_first[0];
    }
    let k0 = unsafe { *b.key[0].add(i) };
    sift_bound_key_i64(k0, sp.desc[0]) < bound
}
unsafe extern "C" fn rows_phase1(
    vr: *mut c_void,
    t: c_int,
    lo: u32,
    hi: u32,
    scratch: *mut CSiftArena,
    done: *mut u32,
    err: *mut CSiftErr,
) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        unsafe {
            let r = &mut *vr.cast::<CSiftParRows>();

            *done = 0;
            let tk = &mut *r.tk.add(t as usize);
            let mut b = CSiftParRowsBatch {
                n: 0,
                _pad: 0,
                tid: ptr::null(),
                key: [ptr::null(); SIFT_PAR_ROWS_MAX_KEYS],
                isnull: [ptr::null(); SIFT_PAR_ROWS_MAX_KEYS],
                str_vals: [ptr::null(); SIFT_PAR_ROWS_MAX_KEYS],
            };
            let Some(fill) = r.hooks.fill else {
                return false;
            };
            if !{ fill(r.hooks.arg, t, lo, hi, scratch, &mut b, err) } {
                return false;
            }
            let bound = sift_bound_load((&raw const r.bound).cast());
            let nkeys = usize::from(r.sp.nkeys);
            for i in 0..(b.n as usize) {
                if beaten(&r.sp, bound, &b, i) {
                    continue;
                }
                let mut keys = [RowKey {
                    v: RowKeyVal { word: 0 },
                    isnull: false,
                }; SIFT_PAR_ROWS_MAX_KEYS];
                for (j, slot) in keys.iter_mut().enumerate().take(nkeys) {
                    if r.sp.is_str[j] {
                        let sr = *b.str_vals[j].add(i);
                        *slot = RowKey {
                            v: RowKeyVal { str_ref: sr },
                            isnull: sr.len == SIFT_STR_NULL,
                        };
                    } else {
                        let w = *b.key[j].add(i);
                        let isnull = !b.isnull[j].is_null() && (*b.isnull[j].add(i)) != 0;
                        *slot = RowKey {
                            v: RowKeyVal { word: w },
                            isnull,
                        };
                    }
                }
                let tid = *b.tid.add(i);
                let cand = RowEnt {
                    tid,
                    candidate: keys.as_ptr(),
                    buf: ptr::null_mut(),
                    cap: 0,
                    len: 0,
                    keys: [],
                };
                if !{
                    sift_par_topk_offer(core::ptr::from_mut(tk).cast(), ptr::from_ref(&cand).cast())
                } {
                    sift_err_fill(
                        err.cast(),
                        SIFT_ERR_WORK_MEM,
                        0,
                        0,
                        c"parallel Top-N: the arena of the K best has no room for the text keys"
                            .as_ptr(),
                    );

                    return false;
                }
            }
            if tk.n == tk.k && !r.sp.is_str[0] {
                let worst = &*tk.slot.cast::<RowEnt>();
                let k0 = &*worst.keys.as_ptr();
                if !k0.isnull {
                    sift_bound_raise(
                        (&raw mut r.bound).cast(),
                        sift_bound_key_i64(k0.v.word, r.sp.desc[0]),
                    );
                }
            }
            true
        }
    })
}
unsafe extern "C" fn rows_finish(vr: *mut c_void) {
    sift_pg_base::ffi_catch_or!((), {
        unsafe {
            let r = &mut *vr.cast::<CSiftParRows>();
            let Some((sorted, n)) =
                crate::par::group_p2::merge_worker_topk(r.nw, &mut r.merge, |t| r.tk.add(t))
            else {
                return;
            };
            let Some(emit) = r.hooks.emit else {
                return;
            };
            let nkeys = usize::from(r.sp.nkeys);
            for i in 0..(n as usize) {
                let e = &*(*sorted.add(i)).cast::<RowEnt>();
                let mut row = CSiftParRowsRow {
                    tid: e.tid,
                    key: [0; SIFT_PAR_ROWS_MAX_KEYS],
                    str_vals: [CSiftStrRef {
                        p: ptr::null(),
                        len: 0,
                    }; SIFT_PAR_ROWS_MAX_KEYS],
                    isnull: [false; SIFT_PAR_ROWS_MAX_KEYS],
                };
                for j in 0..nkeys {
                    let k = &*e.keys.as_ptr().add(j);
                    row.isnull[j] = k.isnull;
                    if r.sp.is_str[j] {
                        row.str_vals[j] = k.v.str_ref;
                    } else {
                        row.key[j] = k.v.word;
                    }
                }

                emit(r.hooks.arg, &row);
            }
        }
    })
}
#[unsafe(no_mangle)]
pub static sift_par_rows_ops: CSiftParOps = CSiftParOps {
    feed_slot: ptr::null(),
    release_slot: ptr::null(),
    may_feed: ptr::null(),
    release_emits: false,
    _pad: [0; 7],
    fallback_item: ptr::null(),
    phase1: Some(rows_phase1),
    prepare: None,
    seal: None,
    phase2: None,
    finish: Some(rows_finish),
    overflow_drain: None,
};
pub unsafe fn sift_par_rows_excludes(
    r_raw: *const c_void,
    min: i64,
    max: i64,
    has_null: bool,
) -> bool {
    unsafe {
        let r = &*r_raw.cast::<CSiftParRows>();
        let bound = sift_bound_load((&raw const r.bound).cast());
        if r.sp.is_str[0] || bound == 0 || (has_null && r.sp.nulls_first[0]) {
            return false;
        }
        let best = if r.sp.desc[0] { max } else { min };
        sift_bound_key_i64(best, r.sp.desc[0]) < bound
    }
}
pub unsafe extern "C" fn sift_par_rows_create(
    ar_raw: *mut sift_abi::handles::SiftParArenas,
    spec: *const CSiftParRowsSpec,
    hooks: *const CSiftParRowsHooks,
    err: *mut CSiftErr,
) -> *mut sift_abi::handles::SiftParRows {
    unsafe {
        let ar = ar_raw.cast::<CSiftParArenas>();
        let (sp, arenas) = (&*spec, &mut *ar);
        let nw = arenas.n as usize;
        let boot = &mut arenas.w[crate::abi::agg::CSiftParArenas::LEADER].state;
        let max_keys =
            sift_host_limit_get(c"par_rows_keys".as_ptr(), SIFT_PAR_ROWS_MAX_KEYS as i64);
        let max_k = sift_host_limit_get(c"par_rows_k".as_ptr(), SIFT_PAR_ROWS_K_MAX as i64);
        if sp.nkeys < 1 || i64::from(sp.nkeys) > max_keys || sp.k < 1 || i64::from(sp.k) > max_k {
            sift_err_fill(
                err.cast(),
                SIFT_ERR_INVALID_PARAM,
                0,
                0,
                c"parallel Top-N: the sort columns or K".as_ptr(),
            );

            return ptr::null_mut();
        }
        let ent_bytes = offset_of!(RowEnt, keys) + usize::from(sp.nkeys) * size_of::<RowKey>();
        let merge_bytes = 2 * nw * usize::from(sp.k) * size_of::<*const c_void>();
        let r_ptr = boot
            .alloc(size_of::<CSiftParRows>(), SIFT_ARENA_ALIGN, true)
            .cast::<CSiftParRows>();
        let tk_ptr = if !r_ptr.is_null() {
            boot.alloc(size_of::<CSiftParTopK>() * nw, SIFT_ARENA_ALIGN, true)
                .cast::<CSiftParTopK>()
        } else {
            ptr::null_mut()
        };
        let merge_ptr = if !tk_ptr.is_null() {
            boot.alloc(merge_bytes, SIFT_ARENA_ALIGN, false)
                .cast::<u8>()
        } else {
            ptr::null_mut()
        };
        if merge_ptr.is_null() {
            sift_err_fill(
                err.cast(),
                SIFT_ERR_WORK_MEM,
                0,
                0,
                c"parallel Top-N: no room for the state".as_ptr(),
            );

            return ptr::null_mut();
        }
        let r = &mut *r_ptr;
        r.sp = *sp;
        r.hooks = *hooks;
        r.ar = ar;
        r.nw = nw as i32;
        r.tk = tk_ptr;
        r.merge = CSiftArena {
            base: merge_ptr,
            cap: merge_bytes,
            used: 0,
            high_water: 0,
        };

        sift_bound_init((&raw mut r.bound).cast(), 0);
        let has_text = sp.is_str[..usize::from(sp.nkeys)].iter().any(|&b| b);
        for t in 0..nw {
            let work = &mut (*ar).w[t].work;
            let str_bytes = if has_text {
                (STR_BYTES_MAX * usize::from(sp.k)).min(work.cap / 2)
            } else {
                0
            };
            let ok = sift_par_topk_init(
                tk_ptr.add(t).cast(),
                (work as *mut CSiftArena).cast(),
                u32::from(sp.k),
                ent_bytes,
                str_bytes,
                Some(row_better),
                Some(row_store),
                ptr::from_ref(&r.sp).cast(),
            );
            if !ok {
                sift_err_fill(
                    err.cast(),
                    SIFT_ERR_WORK_MEM,
                    0,
                    0,
                    c"parallel Top-N: an arena is too small for its K best".as_ptr(),
                );

                return ptr::null_mut();
            }
        }
        r_ptr.cast()
    }
}
