use crate::abi::agg::{CSiftParArenas, SIFT_PAR_MAX_THREADS};
use crate::abi::bridges::{SiftRsParDistinctDirectSlotsArgs, sift_rs_par_distinct_direct_slots};
use crate::abi::spec::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::c::sift_host_limit_get;
use crate::common::{agg_class_of_oid, opt_slice};
use crate::consts::{SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SIFT_PAR_ROWS_K_MAX};
use crate::group::abi::CSiftAggGroup;
use crate::group::cmp::CSiftArena;
use crate::group::rec::{CSiftAggAccIn, CSiftAggStrIn};
use crate::host::{sift_rs_par_distinct_sizes, sift_rs_par_rows_sizes};
use crate::par::derive::CSiftStrRef;
use crate::par::distinct::{
    CSiftParDistinctBatch, CSiftParDistinctHooks, CSiftParDistinctRow, CSiftParDistinctSpec,
    SIFT_KEY_HEAD, sift_par_distinct_create, sift_par_distinct_ops,
};
use crate::par::distinct_emit::{sift_par_distinct_each, sift_par_distinct_each_input};
use crate::par::rows::{
    CSiftParOps, CSiftParRowsBatch, CSiftParRowsHooks, CSiftParRowsRow, SIFT_PAR_ROWS_MAX_KEYS,
    sift_par_rows_create, sift_par_rows_excludes, sift_par_rows_ops,
};
use crate::par::run::{CParShape, par_plain_col, sift_rs_par_dist_shape};
use crate::par::run_fill::{SiftRsParDistFillArgs, sift_rs_par_dist_fill, sift_rs_par_rows_fill};
use crate::par::threads::{
    SiftRsParDecodeDkeysArgs, SiftRsParUnpackDistAccsArgs, sift_rs_par_decode_dkeys,
    sift_rs_par_unpack_dist_accs,
};
use crate::par::tseries::CSiftErr;
use crate::par::wordsink::SIFT_PAR_GROUP_MAX_SUM;
use crate::pg::externs::work_mem;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::externs::sift_f2e_pg_collate_is_c;
use crate::shared::plan::par_compute::CParSizes;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SAGG_COUNT_DISTINCT;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct ParWorkerRowCounter {
    rows: u64,
    pad: [u8; 56],
}
/// C-ABI mirror of `SiftAggParScan` (`src/agg/par/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggParScan {
    pub cx: *mut sift_abi::HostMemCtx,
    pub spec: *const CSiftAggSpec,
    pub g: *mut CSiftAggGroup,
    pub acc: *mut CSiftAggAccIn,
    pub rows: *mut c_void,
    pub stats: *mut c_void,
    pub index: *mut sift_abi::HostRel,
    pub win: *mut c_void,
    pub sh: CParShape,
    pub op: *mut sift_abi::PgNode,
    pub finishing: bool,
    pub next_job: u32,
    pub job_of: *mut u32,
    pub npending: u32,
    pub pending: *mut u32,
    w: [ParWorkerRowCounter; SIFT_PAR_MAX_THREADS],
}
impl CSiftAggParScan {
    #[inline]
    pub fn worker_rows(&self, t: usize) -> u64 {
        self.w[t].rows
    }
    #[inline]
    pub fn worker_rows_mut(&mut self, t: usize) -> *mut u64 {
        &raw mut self.w[t].rows
    }
}
/// C-ABI mirror of `ParKind` (`src/agg/par/ffi.h`).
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
unsafe impl Sync for CParKind {}
use crate::host::{
    sift_pin_win_items, sift_pin_win_job_zone, sift_pin_win_serial_head, sift_pin_win_tid,
    sift_pin_win_track_zone, sift_pin_win_zone_range,
};
use crate::par::threads_run::par_add_leaf;
#[inline]
unsafe fn sift_agg_group_fold_rec(
    g: *mut CSiftAggGroup,
    key: *const i64,
    str_in: *const CSiftAggStrIn,
    key_nulls: u64,
    acc: *const CSiftAggAccIn,
) {
    unsafe { crate::abi::entry::sift_agg_group_fold_rec(g, key, str_in, key_nulls, acc) };
}
#[inline]
unsafe fn sift_agg_rows_put_raw(
    r: *mut sift_abi::handles::SiftAggRows,
    ival: *const i64,
    str_in: *const *const c_char,
    slen: *const u32,
    isnull: *const bool,
    tid: u64,
) {
    unsafe { crate::abi::entry::sift_agg_rows_put_raw(r.cast(), ival, str_in, slen, isnull, tid) };
}
unsafe extern "C" {
    fn sift_par_host_ordering_desc(sortop: u32) -> bool;
}
#[inline]
unsafe fn par_leaf_of(first: *const c_int, c: &CSiftAggCol) -> c_int {
    if first.is_null() {
        0
    } else {
        unsafe { *first.add(c.attno as usize) }
    }
}
/* ---- 3. PAR_KIND_DISTINCT ---- */
unsafe extern "C" fn dist_shape(
    sp: *const CSiftAggSpec,
    first: *const c_int,
    sh: *mut CParShape,
) -> bool {
    unsafe { sift_rs_par_dist_shape(sp, first, sh) }
}
unsafe extern "C" fn dist_sizes(
    sh: *const CParShape,
    ge: u32,
    rows: u64,
    nt: c_int,
    sz: *mut CParSizes,
) {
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
    unsafe {
        let p = &mut *arg.cast::<CSiftAggParScan>();
        sift_rs_par_dist_fill(SiftRsParDistFillArgs {
            sp: p.spec,
            sh: &p.sh,
            win: p.win,
            lo,
            sc,
            b,
            rows_out: &mut p.w[worker as usize].rows,
            err,
        })
    }
}
unsafe extern "C" fn dist_setup(p: *mut CSiftAggParScan) {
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
    unsafe {
        let p_ref = &mut *p;
        let hk = CSiftParDistinctHooks {
            fill: Some(dist_fill),
            overflow: None,
            arg: p.cast(),
        };
        let ds: *mut CSiftParDistinctSpec = &mut p_ref.sh.ds;
        let (mut lo, mut hi, mut has_null) = (0i64, 0i64, false);
        if (*ds).kw == 1
            && !(*ds).kstr
            && p_ref.sh.key_src[0].d.is_null()
            && sift_pin_win_zone_range(p_ref.win, &mut lo, &mut hi)
        {
            let items = sift_pin_win_items(p_ref.win.cast());
            for j in 0..items {
                let (mut a, mut b, mut hn) = (0i64, 0i64, true);
                if !sift_pin_win_job_zone(p_ref.win, j, &mut a, &mut b, &mut hn) || hn {
                    has_null = true;
                    break;
                }
            }
            if sift_rs_par_distinct_direct_slots(SiftRsParDistinctDirectSlotsArgs {
                lo,
                hi,
                has_null,
                state_cap: (*ar).w[crate::abi::agg::CSiftParArenas::LEADER].state.cap as u64,
                key_head_words: SIFT_KEY_HEAD as u64,
                nsum: u32::from((*ds).nsum),
                nmm: u32::from((*ds).nmm),
                direct_n_out: &mut (*ds).direct_n,
            }) {
                (*ds).direct_lo = lo;
                return sift_par_distinct_create(ar.cast(), ds, &hk, err).cast();
            }
        }
        if (*ds).kw > 0 {
            p_ref.sh.dist_knulls = true;
            (*ds).kw += 1;
        }
        sift_par_distinct_create(ar.cast(), ds, &hk, err).cast()
    }
}
unsafe extern "C" fn dist_emit(arg: *mut c_void, row: *const CSiftParDistinctRow) {
    unsafe {
        let p = &*arg.cast::<CSiftAggParScan>();
        let (sp, row) = (&*p.spec, &*row);
        let mut key = [0i64; SIFT_AGG_MAX_KEYS];
        let mut str_in = [CSiftAggStrIn {
            p: ptr::null(),
            len: 0,
        }; SIFT_AGG_MAX_KEYS];
        let mut kinds = [0u32; SIFT_PAR_GROUP_MAX_SUM as usize];
        let nl = sift_rs_par_decode_dkeys(SiftRsParDecodeDkeysArgs {
            nk: p.sh.nk,
            ktext: opt_slice(p.sh.ktext.as_ptr(), p.sh.nk.max(0) as usize),
            dist_knulls: p.sh.dist_knulls,
            ds_kw: c_int::from(p.sh.ds.kw),
            rk: row.key.as_ptr(),
            str_ptr: row.str_p,
            str_len: row.len,
            key_out: key.as_mut_ptr(),
            str_out: opt_slice_mut(str_in.as_mut_ptr(), p.sh.nk.max(0) as usize),
        });
        let aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        for (j, a) in aggs.iter().enumerate() {
            kinds[j] = a.kind;
        }
        sift_rs_par_unpack_dist_accs(SiftRsParUnpackDistAccsArgs {
            naggs: sp.naggs,
            agg_kinds: opt_slice(kinds.as_ptr(), sp.naggs.max(0) as usize),
            row_rows: row.rows,
            row_distinct: row.distinct,
            row_sums: opt_slice(row.sum.as_ptr(), p.sh.nsum.max(0) as usize),
            nsum: p.sh.nsum,
            row_mm: opt_slice(row.mm.as_ptr(), c_int::from(p.sh.ds.nmm).max(0) as usize),
            nmm: c_int::from(p.sh.ds.nmm),
            acc_out: opt_slice_mut(p.acc, sp.naggs.max(0) as usize),
        });
        sift_agg_group_fold_rec(p.g, key.as_ptr(), str_in.as_ptr(), nl, p.acc);
    }
}
unsafe extern "C" fn dist_done(p: *mut CSiftAggParScan) {
    unsafe { sift_par_distinct_each((*p).op.cast(), dist_emit, p.cast()) };
}
unsafe fn dist_val(arg: *mut c_void, ks: *const u64, ks_s: CSiftStrRef, v: u64, vs: CSiftStrRef) {
    unsafe {
        let p = &*arg.cast::<CSiftAggParScan>();
        let sp = &*p.spec;
        let mut wd = [0i64; SIFT_AGG_MAX_KEYS];
        let mut str_in = [CSiftAggStrIn {
            p: ptr::null(),
            len: 0,
        }; SIFT_AGG_MAX_KEYS];
        let nl = sift_rs_par_decode_dkeys(SiftRsParDecodeDkeysArgs {
            nk: p.sh.nk,
            ktext: opt_slice(p.sh.ktext.as_ptr(), p.sh.nk.max(0) as usize),
            dist_knulls: p.sh.dist_knulls,
            ds_kw: c_int::from(p.sh.ds.kw),
            rk: ks,
            str_ptr: ks_s.p,
            str_len: ks_s.len,
            key_out: wd.as_mut_ptr(),
            str_out: opt_slice_mut(str_in.as_mut_ptr(), p.sh.nk.max(0) as usize),
        });
        let mut sl = 0u32;
        let aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        for (j, a) in aggs.iter().enumerate() {
            if a.kind == SAGG_COUNT_DISTINCT {
                sl = *(*p.g).dslot.add(j) as u32;
                break;
            }
        }
        pg_global::call(|eb| {
            crate::group::dist_ops::sift_rs_group_dist_fold_value(
                crate::group::dist_ops::SiftRsGroupDistFoldValueArgs {
                    g: p.g,
                    slot: sl,
                    key: wd.as_ptr(),
                    str_in: str_in.as_ptr().cast(),
                    nulls: nl,
                    value: v,
                    text: vs.p,
                    len: vs.len,
                    is_text: p.sh.ds.vstr,
                    err: eb,
                },
            )
        });
    }
}
unsafe extern "C" fn dist_partial(p: *mut CSiftAggParScan) {
    unsafe { sift_par_distinct_each_input((*p).op.cast(), dist_emit, dist_val, p.cast()) };
}
pub static PAR_KIND_DISTINCT: CParKind = CParKind {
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
/* ---- 4. PAR_KIND_ROWS ---- */
unsafe extern "C" fn rows_shape(
    sp: *const CSiftAggSpec,
    first: *const c_int,
    sh: *mut CParShape,
) -> bool {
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
    unsafe { sift_rs_par_rows_sizes(u32::from((*sh).rs.k), work_mem as u64, nt, sz) };
}
unsafe extern "C" fn rows_setup(p: *mut CSiftAggParScan) {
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
    unsafe {
        let p = &*p;
        let (mut mn, mut mx, mut hn) = (0i64, 0i64, false);
        !p.op.is_null()
            && sift_pin_win_job_zone(p.win, job, &mut mn, &mut mx, &mut hn)
            && sift_par_rows_excludes(p.op.cast(), mn, mx, hn)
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
            p.rows.cast(),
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
    unsafe {
        let hk = CSiftParRowsHooks {
            fill: Some(rows_fill),
            emit: Some(rows_emit),
            arg: p.cast(),
        };
        sift_par_rows_create(ar.cast(), &(*p).sh.rs, &hk, err).cast()
    }
}
pub static PAR_KIND_ROWS: CParKind = CParKind {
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
