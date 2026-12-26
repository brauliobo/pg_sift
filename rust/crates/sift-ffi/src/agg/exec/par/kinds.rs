//! Direct C-ABI exports of `par_kind_distinct` and `par_kind_rows` replacing
//! `src/agg/par/threads_pg_ext.c`.

use crate::pg::externs::work_mem;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SAGG_COUNT_DISTINCT;

use crate::agg::exec::abi::agg::{CSiftParArenas, SIFT_PAR_MAX_THREADS};
use crate::agg::exec::abi::bridges::sift_rs_par_distinct_direct_slots;
use crate::agg::exec::abi::spec::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::agg::exec::common::opt_slice;
use crate::agg::exec::group::abi::CSiftAggGroup;
use crate::agg::exec::group::cmp::CSiftArena;
use crate::agg::exec::group::rec::{CSiftAggAccIn, CSiftAggStrIn};
use crate::agg::exec::par::derive::CSiftStrRef;
use crate::agg::exec::par::distinct::{
    CSiftParDistinctBatch, CSiftParDistinctHooks, CSiftParDistinctRow, CSiftParDistinctSpec,
    SIFT_KEY_HEAD, sift_par_distinct_create, sift_par_distinct_ops,
};
use crate::agg::exec::par::distinct_emit::{sift_par_distinct_each, sift_par_distinct_each_input};
use crate::agg::exec::par::rows::{
    CSiftParOps, CSiftParRowsBatch, CSiftParRowsHooks, CSiftParRowsRow, SIFT_PAR_ROWS_MAX_KEYS,
    sift_par_rows_create, sift_par_rows_excludes, sift_par_rows_ops,
};
use crate::agg::exec::par::run::{CParShape, par_plain_col, sift_rs_par_dist_shape};
use crate::agg::exec::par::run_fill::{sift_rs_par_dist_fill, sift_rs_par_rows_fill};
use crate::agg::exec::par::threads::{sift_rs_par_decode_dkeys, sift_rs_par_unpack_dist_accs};
use crate::agg::exec::par::tseries::CSiftErr;
use crate::agg::exec::par::wordsink::SIFT_PAR_GROUP_MAX_SUM;
use crate::agg::exec::vexpr::expr_str::CSiftAggCol;
use crate::agg::exec::{
    common::agg_class_of_oid,
    consts::{SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT},
};
use crate::c_host::sift_host_limit_get;
use crate::r3_apv_ffi::par_compute::{
    CParSizes, sift_rs_par_distinct_sizes, sift_rs_par_rows_sizes,
};

use crate::agg::exec::consts::SIFT_PAR_ROWS_K_MAX;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct ParWorkerRowCounter {
    rows: u64,
    pad: [u8; 56],
}

/// C-ABI mirror of `SiftAggParScan` (`src/agg/par/run_int.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggParScan {
    pub cx: *mut c_void,
    pub spec: *const CSiftAggSpec,
    pub g: *mut CSiftAggGroup,
    pub acc: *mut CSiftAggAccIn,
    pub rows: *mut c_void,
    pub stats: *mut c_void,
    pub index: *mut c_void,
    pub win: *mut c_void,
    pub sh: CParShape,
    pub op: *mut c_void,
    pub finishing: bool,
    pub next_job: u32,
    pub job_of: *mut u32,
    pub npending: u32,
    pub pending: *mut u32,
    w: [ParWorkerRowCounter; SIFT_PAR_MAX_THREADS],
}

impl CSiftAggParScan {
    #[inline]
    pub(crate) fn worker_rows(&self, t: usize) -> u64 {
        self.w[t].rows
    }

    #[inline]
    pub(crate) fn worker_rows_mut(&mut self, t: usize) -> *mut u64 {
        &raw mut self.w[t].rows
    }
}

/// C-ABI mirror of `ParKind` (`src/agg/par/run_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParKind {
    pub shape:
        Option<unsafe extern "C" fn(*const CSiftAggSpec, *const c_int, *mut CParShape) -> bool>,
    pub sizes: Option<unsafe extern "C" fn(*const CParShape, u32, u64, c_int, *mut CParSizes)>,
    pub create: Option<
        unsafe extern "C" fn(
            *mut CSiftAggParScan,
            *mut CSiftParArenas,
            u64,
            *mut CSiftErr,
        ) -> *mut c_void,
    >,
    pub ops: *const CSiftParOps,
    pub setup: Option<unsafe extern "C" fn(*mut CSiftAggParScan)>,
    pub skip: Option<unsafe extern "C" fn(*mut CSiftAggParScan, u32) -> bool>,
    pub done: Option<unsafe extern "C" fn(*mut CSiftAggParScan)>,
    pub partial: Option<unsafe extern "C" fn(*mut CSiftAggParScan)>,
    pub drains: bool,
    pub merges: bool,
}

// SAFETY: `CParKind` holds immutable static function pointers and static `CSiftParOps` ref.
unsafe impl Sync for CParKind {}

use crate::agg::exec::par::threads_run::par_add_leaf;
use crate::f2d_storage_ffi::f2_root_scan_ffi::pin_win::{
    sift_pin_win_items, sift_pin_win_job_zone, sift_pin_win_serial_head, sift_pin_win_tid,
    sift_pin_win_track_zone, sift_pin_win_zone_range,
};

#[inline]
unsafe fn sift_agg_group_fold_rec(
    g: *mut CSiftAggGroup,
    key: *const i64,
    str_in: *const CSiftAggStrIn,
    key_nulls: u64,
    acc: *const CSiftAggAccIn,
) {
    unsafe {
        crate::agg::exec::abi::entry::sift_agg_group_fold_rec(
            g.cast(),
            key,
            str_in.cast(),
            key_nulls,
            acc.cast(),
        );
    }
}

#[inline]
unsafe fn sift_agg_rows_put_raw(
    r: *mut c_void,
    ival: *const i64,
    str_in: *const *const c_char,
    slen: *const u32,
    isnull: *const bool,
    tid: u64,
) {
    unsafe {
        crate::agg::exec::abi::entry::sift_agg_rows_put_raw(
            r.cast(),
            ival,
            str_in,
            slen,
            isnull,
            tid,
        )
    };
}

unsafe extern "C" {
    fn sift_f2e_pg_collate_is_c(collid: u32) -> bool;
    fn sift_par_host_ordering_desc(sortop: u32) -> bool;
}

#[inline]
unsafe fn par_leaf_of(first: *const c_int, c: &CSiftAggCol) -> c_int {
    if first.is_null() {
        0
    } else {
        // SAFETY: `first` covers `c.attno`.
        unsafe { *first.add(c.attno as usize) }
    }
}

/* ---- 3. par_kind_distinct ---- */

unsafe extern "C" fn dist_shape(
    sp: *const CSiftAggSpec,
    first: *const c_int,
    sh: *mut CParShape,
) -> bool {
    // SAFETY: delegates directly to Rust `sift_rs_par_dist_shape`.
    unsafe { sift_rs_par_dist_shape(sp, first, sh) }
}

unsafe extern "C" fn dist_sizes(
    sh: *const CParShape,
    ge: u32,
    rows: u64,
    nt: c_int,
    sz: *mut CParSizes,
) {
    // SAFETY: `sh` and `sz` are valid.
    unsafe {
        let ds = &(*sh).ds;
        sift_rs_par_distinct_sizes(
            u32::from(ds.kw),
            ds.kstr,
            ds.vstr,
            u32::from(ds.nsum),
            u32::from(ds.nmm),
            ge,
            rows,
            nt,
            sz,
        );
    }
}

unsafe extern "C" fn dist_fill(
    arg: *mut c_void,
    worker: c_int,
    lo: u32,
    _hi: u32,
    sc: *mut CSiftArena,
    b: *mut CSiftParDistinctBatch,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: `arg` points to `CSiftAggParScan`; `worker` is in `0..SIFT_PAR_MAX_THREADS`.
    unsafe {
        let p = &mut *arg.cast::<CSiftAggParScan>();
        sift_rs_par_dist_fill(
            p.spec,
            &p.sh,
            p.win,
            lo,
            sc,
            b,
            &mut p.w[worker as usize].rows,
            err,
        )
    }
}

unsafe extern "C" fn dist_setup(p: *mut CSiftAggParScan) {
    // SAFETY: `p` is valid.
    unsafe {
        let p = &*p;
        if p.sh.ds.kw == 1 && !p.sh.ds.kstr && p.sh.key_src[0].d.is_null() {
            let leaf = *p.sh.leaf.add(p.sh.key_src[0].at as usize);
            sift_pin_win_track_zone(p.win, leaf);
        }
    }
}

unsafe extern "C" fn dist_create(
    p: *mut CSiftAggParScan,
    ar: *mut CSiftParArenas,
    _rows: u64,
    err: *mut CSiftErr,
) -> *mut c_void {
    // SAFETY: `p`, `ar`, and `err` are valid.
    unsafe {
        let p_ref = &mut *p;
        let hk = CSiftParDistinctHooks {
            fill: Some(dist_fill),
            overflow: None,
            arg: p.cast(),
        };
        let ds: *mut CSiftParDistinctSpec = &mut p_ref.sh.ds;
        let mut lo = 0i64;
        let mut hi = 0i64;
        let mut has_null = false;

        if (*ds).kw == 1
            && !(*ds).kstr
            && p_ref.sh.key_src[0].d.is_null()
            && sift_pin_win_zone_range(p_ref.win, &mut lo, &mut hi)
        {
            let items = sift_pin_win_items(p_ref.win);
            for j in 0..items {
                let mut a = 0i64;
                let mut b = 0i64;
                let mut hn = true;
                if !sift_pin_win_job_zone(p_ref.win, j, &mut a, &mut b, &mut hn) || hn {
                    has_null = true;
                    break;
                }
            }
            if sift_rs_par_distinct_direct_slots(
                lo,
                hi,
                has_null,
                (*ar).w[0].state.cap as u64,
                SIFT_KEY_HEAD as u64,
                u32::from((*ds).nsum),
                u32::from((*ds).nmm),
                &mut (*ds).direct_n,
            ) {
                (*ds).direct_lo = lo;
                return sift_par_distinct_create(ar.cast(), ds, &hk, err);
            }
        }
        if (*ds).kw > 0 {
            p_ref.sh.dist_knulls = true;
            (*ds).kw += 1;
        }
        sift_par_distinct_create(ar.cast(), ds, &hk, err)
    }
}

unsafe extern "C" fn dist_emit(arg: *mut c_void, row: *const CSiftParDistinctRow) {
    // SAFETY: `arg` points to `CSiftAggParScan` and `row` is valid.
    unsafe {
        let p = &*arg.cast::<CSiftAggParScan>();
        let sp = &*p.spec;
        let row = &*row;
        let mut key = [0i64; SIFT_AGG_MAX_KEYS];
        let mut str_in = [CSiftAggStrIn {
            p: ptr::null(),
            len: 0,
        }; SIFT_AGG_MAX_KEYS];
        let mut kinds = [0u32; SIFT_PAR_GROUP_MAX_SUM as usize];
        let nl = sift_rs_par_decode_dkeys(
            p.sh.nk,
            p.sh.ktext.as_ptr(),
            p.sh.dist_knulls,
            c_int::from(p.sh.ds.kw),
            row.key.as_ptr(),
            row.str_p,
            row.len,
            key.as_mut_ptr(),
            str_in.as_mut_ptr(),
        );
        let aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        for (j, a) in aggs.iter().enumerate() {
            kinds[j] = a.kind;
        }
        sift_rs_par_unpack_dist_accs(
            sp.naggs,
            kinds.as_ptr(),
            row.rows,
            row.distinct,
            row.sum.as_ptr(),
            p.sh.nsum,
            row.mm.as_ptr().cast(),
            c_int::from(p.sh.ds.nmm),
            p.acc,
        );
        sift_agg_group_fold_rec(p.g, key.as_ptr(), str_in.as_ptr(), nl, p.acc);
    }
}

unsafe extern "C" fn dist_done(p: *mut CSiftAggParScan) {
    // SAFETY: `p` and `p.op` are valid.
    unsafe {
        sift_par_distinct_each((*p).op, dist_emit, p.cast());
    }
}

unsafe extern "C" fn dist_val(
    arg: *mut c_void,
    ks: *const u64,
    ks_s: CSiftStrRef,
    v: u64,
    vs: CSiftStrRef,
) {
    // SAFETY: `arg` points to `CSiftAggParScan` and `ks` is valid.
    unsafe {
        let p = &*arg.cast::<CSiftAggParScan>();
        let sp = &*p.spec;
        let mut wd = [0i64; SIFT_AGG_MAX_KEYS];
        let mut str_in = [CSiftAggStrIn {
            p: ptr::null(),
            len: 0,
        }; SIFT_AGG_MAX_KEYS];
        let nl = sift_rs_par_decode_dkeys(
            p.sh.nk,
            p.sh.ktext.as_ptr(),
            p.sh.dist_knulls,
            c_int::from(p.sh.ds.kw),
            ks,
            ks_s.p,
            ks_s.len,
            wd.as_mut_ptr(),
            str_in.as_mut_ptr(),
        );
        let mut sl = 0u32;
        let aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        for (j, a) in aggs.iter().enumerate() {
            if a.kind == SAGG_COUNT_DISTINCT {
                sl = *(*p.g).dslot.add(j) as u32;
                break;
            }
        }
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            crate::agg::exec::group::dist_ops::sift_rs_group_dist_fold_value(
                p.g,
                sl,
                wd.as_ptr(),
                str_in.as_ptr().cast(),
                nl,
                v,
                vs.p,
                vs.len,
                p.sh.ds.vstr,
                eb,
            )
        });
    }
}

unsafe extern "C" fn dist_partial(p: *mut CSiftAggParScan) {
    // SAFETY: `p` and `p.op` are valid.
    unsafe {
        sift_par_distinct_each_input((*p).op, dist_emit, dist_val, p.cast());
    }
}

#[unsafe(no_mangle)]
pub static par_kind_distinct: CParKind = CParKind {
    shape: Some(dist_shape),
    sizes: Some(dist_sizes),
    create: Some(dist_create),
    ops: &sift_par_distinct_ops,
    setup: Some(dist_setup),
    skip: None,
    done: Some(dist_done),
    partial: Some(dist_partial),
    drains: false,
    merges: false,
};

/* ---- 4. par_kind_rows ---- */

unsafe extern "C" fn rows_shape(
    sp: *const CSiftAggSpec,
    first: *const c_int,
    sh: *mut CParShape,
) -> bool {
    // SAFETY: `sp` and `sh` are valid; `first` may be null.
    unsafe {
        let spec = &*sp;
        let shape = &mut *sh;
        let max_keys =
            sift_host_limit_get(c"par_rows_keys".as_ptr(), SIFT_PAR_ROWS_MAX_KEYS as i64) as c_int;
        let max_k = sift_host_limit_get(c"par_rows_k".as_ptr(), SIFT_PAR_ROWS_K_MAX as i64) as u32;
        if !spec.rows
            || spec.naggs != 0
            || spec.nsets != 0
            || spec.nbins != 0
            || spec.nderive != 0
            || spec.nfcols != 0
            || spec.nfilters != 0
            || spec.lock_k != 0
            || spec.affine
            || spec.nkeys < 1
            || spec.nkeys > max_keys
            || spec.ntopk != spec.nkeys
            || spec.topk_ties
            || spec.topk < 1
            || spec.topk > max_k
        {
            return false;
        }
        let keys = opt_slice(spec.key, spec.nkeys as usize);
        for (i, c) in keys.iter().enumerate() {
            let it = &spec.topk_item[i];
            let cl = agg_class_of_oid(c.typid);
            let is_str = cl == SAGG_C_TEXT;
            shape.rs.is_str[i] = is_str;
            if !par_plain_col(c)
                || it.pos != i as c_int
                || !(cl == SAGG_C_I32
                    || cl == SAGG_C_I64
                    || (is_str && sift_f2e_pg_collate_is_c(it.collid)))
            {
                return false;
            }
            shape.rs.desc[i] = sift_par_host_ordering_desc(it.sortop);
            shape.rs.nulls_first[i] = it.nulls_first;
            let at = par_add_leaf(sh, par_leaf_of(first, c), false);
            if at < 0 {
                return false;
            }
            shape.rkey_at[i] = at;
        }
        shape.rs.nkeys = spec.nkeys as u8;
        shape.rs.k = spec.topk as u16;
        true
    }
}

unsafe extern "C" fn rows_sizes(
    sh: *const CParShape,
    _ge: u32,
    _rows: u64,
    nt: c_int,
    sz: *mut CParSizes,
) {
    // SAFETY: `sh`, `sz`, and PG `work_mem` are valid.
    unsafe {
        sift_rs_par_rows_sizes(u32::from((*sh).rs.k), work_mem as u64, nt, sz);
    }
}

unsafe extern "C" fn rows_setup(p: *mut CSiftAggParScan) {
    // SAFETY: `p` is valid.
    unsafe {
        let p = &*p;
        sift_pin_win_serial_head(p.win, 2);
        if !p.sh.rs.is_str[0] {
            let leaf = *p.sh.leaf.add(p.sh.rkey_at[0] as usize);
            sift_pin_win_track_zone(p.win, leaf);
        }
    }
}

unsafe extern "C" fn rows_skip(p: *mut CSiftAggParScan, job: u32) -> bool {
    // SAFETY: `p` is valid.
    unsafe {
        let p = &*p;
        let mut mn = 0i64;
        let mut mx = 0i64;
        let mut hn = false;
        !p.op.is_null()
            && sift_pin_win_job_zone(p.win, job, &mut mn, &mut mx, &mut hn)
            && sift_par_rows_excludes(p.op, mn, mx, hn)
    }
}

unsafe extern "C" fn rows_fill(
    arg: *mut c_void,
    worker: c_int,
    lo: u32,
    _hi: u32,
    sc: *mut CSiftArena,
    out: *mut CSiftParRowsBatch,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: `arg` points to `CSiftAggParScan`; `worker` is in bounds.
    unsafe {
        let p = &mut *arg.cast::<CSiftAggParScan>();
        sift_rs_par_rows_fill(
            &p.sh,
            p.win,
            lo,
            sc,
            out,
            &mut p.w[worker as usize].rows,
            err,
        )
    }
}

unsafe extern "C" fn rows_emit(arg: *mut c_void, row: *const CSiftParRowsRow) {
    // SAFETY: `arg` points to `CSiftAggParScan` and `row` is valid.
    unsafe {
        let p = &*arg.cast::<CSiftAggParScan>();
        let row = &*row;
        if p.finishing && p.npending > 0 {
            return;
        }
        let mut str_ptrs = [ptr::null::<c_char>(); SIFT_PAR_ROWS_MAX_KEYS];
        let mut sl = [0u32; SIFT_PAR_ROWS_MAX_KEYS];
        let mut nl = [false; SIFT_PAR_ROWS_MAX_KEYS];
        let nkeys = p.sh.rs.nkeys as usize;
        for j in 0..nkeys {
            nl[j] = row.isnull[j];
            str_ptrs[j] = row.str_vals[j].p.cast();
            sl[j] = row.str_vals[j].len;
        }
        let tid = sift_pin_win_tid(p.win, (row.tid >> 16) as u32, (row.tid & 0xFFFF) as u32);
        sift_agg_rows_put_raw(
            p.rows,
            row.key.as_ptr(),
            str_ptrs.as_ptr(),
            sl.as_ptr(),
            nl.as_ptr(),
            tid,
        );
    }
}

unsafe extern "C" fn rows_create(
    p: *mut CSiftAggParScan,
    ar: *mut CSiftParArenas,
    _rows: u64,
    err: *mut CSiftErr,
) -> *mut c_void {
    // SAFETY: `p`, `ar`, and `err` are valid.
    unsafe {
        let hk = CSiftParRowsHooks {
            fill: Some(rows_fill),
            emit: Some(rows_emit),
            arg: p.cast(),
        };
        sift_par_rows_create(ar.cast(), &(*p).sh.rs, &hk, err)
    }
}

#[unsafe(no_mangle)]
pub static par_kind_rows: CParKind = CParKind {
    shape: Some(rows_shape),
    sizes: Some(rows_sizes),
    create: Some(rows_create),
    ops: &sift_par_rows_ops,
    setup: Some(rows_setup),
    skip: Some(rows_skip),
    done: None,
    partial: None,
    drains: false,
    merges: true,
};
