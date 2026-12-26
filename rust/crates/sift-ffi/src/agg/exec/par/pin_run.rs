//! Pinned-window thread-pool drivers (`SiftParStar`, `SiftParUnnest`, `SiftAggPinRun`,
//! time-series & star pin runs) and thread-side qual compiler/evaluator
//! (replaces Part 2 of `src/host_pg/agg_exec_par_pin.c`).

use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use crate::agg::exec::abi::agg::{CSiftParArenas, SIFT_PAR_MAX_THREADS};
use crate::agg::exec::abi::spec::{CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::agg::exec::consts::{DATEOID, INT2OID, INT4OID};
use crate::agg::exec::group::abi::CSiftAggGroup;
use crate::agg::exec::group::cmp::CSiftArena;
use crate::agg::exec::group::rec::{
    CSiftAggAccIn, CSiftAggStrIn, sift_agg_group_bulk_begin, sift_agg_group_bulk_end,
};
use crate::agg::exec::par::derive::{CColView, CParLoad, CSiftStrRef};
use crate::agg::exec::par::exec_bridges::{
    sift_rs_par_apply_int_qual, sift_rs_par_qual_int_types_ok,
};
use crate::agg::exec::par::group::CSiftParGroupBatch as CParGroupBatch;
use crate::agg::exec::par::group_key::CSiftParGroupRow;
use crate::agg::exec::par::group_p2::{sift_par_group_create, sift_par_group_ops};
use crate::agg::exec::par::gsink::sift_agg_gsink_record_bytes;
use crate::agg::exec::par::rows::CSiftParOps;
use crate::agg::exec::par::run::CParShape;
use crate::agg::exec::par::threads::{sift_rs_par_pin_fold_accs, sift_rs_par_pin_fold_word_keys};
use crate::agg::exec::par::tseries::CSiftErr;
use crate::agg::exec::par::wordsink::{CSiftParWordShape, SIFT_PAR_GROUP_MAX_SUM};
use crate::r3_apv_ffi::par_compute::{
    par_arena_full, par_serial, sift_rs_par_cmp_commute, sift_rs_pin_arenas_fit,
    sift_rs_pin_fit_threads,
};
use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_cmp_op_of;
use crate::r3_csys_ffi::par_pool::sift_par_pool_threads;

use crate::agg::exec::abi::{
    par::{
        PG_DEBUG1, PWT_TAG_CONST, PWT_TAG_OPEXPR, PWT_TAG_RELABEL, PWT_TAG_VAR, SCMP_EQ,
        SIFT_AGG_BQ_RELID, SIFT_AGG_IXPR_VATT, SIFT_COLTAG_UNKNOWN, SIFT_PAR_RING,
        SIFT_PAR_WORD_AGGS,
    },
    win_topn::{CParQual, CSiftAggPinCol, CSiftAggPinDesc, CSiftParCfg},
};
use crate::agg::exec::par::threads_run::par_add_leaf;
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::abi::{
        entry::sift_agg_group_fold_rec,
        handles::{
            sift_agg_gsink_drain, sift_agg_gsink_emit, sift_agg_gsink_full, sift_agg_gsink_new,
            sift_agg_gsink_records,
        },
        pg_leaves::{
            c_try, elog_str, get_func_namespace, get_opcode, get_opname, list_len, list_nth_ptr,
            mcxt_cur, mcxt_switch, node_fields, node_tag, palloc, palloc0, pwt_pg_entry, u64_p,
        },
    },
    agg_core::plan::pb::{exports::sift_text_qual_of, misc::sift_text_qual_holds},
    f2::storage::root::scan::{
        pin_slot::{sift_pin_win_end, sift_pin_win_replay},
        pin_win::{
            sift_pin_win_feed, sift_pin_win_items, sift_pin_win_new, sift_pin_win_refused,
            sift_pin_win_release, sift_pin_win_rows, sift_pin_win_slot,
        },
    },
    pg::externs::pfree,
    sys::crt::host::{
        par_host::{sift_par_arenas_create, sift_par_run},
        runtime_ext::sift_mem_allocset_create,
    },
};

use crate::agg::exec::par::pin::*;

/* ---- 4. SiftAggPinRun ---- */

#[repr(C)]
#[derive(Copy, Clone)]
struct PinWorkerRows {
    rows: u64,
    pad: [u8; 56],
}

#[repr(C)]
pub struct CSiftAggPinRun {
    d: CSiftAggPinDesc,
    spec: *const CSiftAggSpec,
    stats: *mut CSiftAggScanStats,
    index: *mut c_void,
    win: *mut c_void,
    grp: *mut c_void,
    sink: *mut c_void,
    fed: u32,
    npending: u32,
    pending: *mut u32,
    w: [PinWorkerRows; SIFT_PAR_MAX_THREADS],
}

unsafe extern "C" fn pin_emit_cb(a: *mut c_void, w: c_int, r: *const CSiftParGroupRow) {
    // SAFETY: worker-thread emit into `SiftAggGSink`.
    unsafe { sift_agg_gsink_emit(((*a.cast::<CSiftAggPinRun>()).sink).cast(), w, r.cast()) };
}

unsafe extern "C" fn pin_fill_cb(
    a: *mut c_void,
    w: c_int,
    lo: u32,
    _hi: u32,
    sc: *mut CSiftArena,
    o: *mut CParGroupBatch,
    e: *mut CSiftErr,
) -> bool {
    // SAFETY: worker-thread fill via `r->d.fill`.
    unsafe {
        let r = &mut *a.cast::<CSiftAggPinRun>();
        let fill_fn = r.d.fill.unwrap_or_else(|| unreachable!());
        if !fill_fn(r.d.arg, w, sift_pin_win_slot(r.win, lo), sc, o.cast(), e) {
            return false;
        }
        r.w[w as usize].rows += u64::from((*o).n);
        true
    }
}

unsafe extern "C" fn pop_feed(v: *mut c_void, it: u32) -> bool {
    // SAFETY: leader-thread ring feed.
    unsafe {
        let r = &mut *v.cast::<CSiftAggPinRun>();
        let f = sift_pin_win_feed(r.win.cast(), it, it);
        r.fed += u32::from(f);
        f
    }
}

unsafe extern "C" fn pop_rel(v: *mut c_void, it: u32) {
    // SAFETY: leader-thread ring release.
    unsafe { sift_pin_win_release(((*v.cast::<CSiftAggPinRun>()).win).cast(), it) };
}

unsafe extern "C" fn pop_fb(v: *mut c_void, it: u32) {
    // SAFETY: leader-thread fallback record.
    unsafe {
        let r = &mut *v.cast::<CSiftAggPinRun>();
        *r.pending.add(r.npending as usize) = it;
        r.npending += 1;
    }
}

unsafe extern "C" fn pop_p1(
    v: *mut c_void,
    t: c_int,
    l: u32,
    h: u32,
    s: *mut CSiftArena,
    d: *mut u32,
    e: *mut CSiftErr,
) -> bool {
    // SAFETY: worker-thread phase 1.
    unsafe {
        (sift_par_group_ops.phase1.unwrap_or_else(|| unreachable!()))(
            (*v.cast::<CSiftAggPinRun>()).grp,
            t,
            l,
            h,
            s,
            d,
            e,
        )
    }
}

unsafe extern "C" fn pop_prep(v: *mut c_void, t: c_int, e: *mut CSiftErr) -> bool {
    // SAFETY: worker-thread prepare.
    unsafe {
        (sift_par_group_ops.prepare.unwrap_or_else(|| unreachable!()))(
            (*v.cast::<CSiftAggPinRun>()).grp,
            t,
            e,
        )
    }
}

unsafe extern "C" fn pop_seal(v: *mut c_void, np: *mut u32, e: *mut CSiftErr) -> bool {
    // SAFETY: leader-thread seal.
    unsafe {
        (sift_par_group_ops.seal.unwrap_or_else(|| unreachable!()))(
            (*v.cast::<CSiftAggPinRun>()).grp,
            np,
            e,
        )
    }
}

unsafe extern "C" fn pop_p2(
    v: *mut c_void,
    t: c_int,
    p: u32,
    w: *mut CSiftArena,
    e: *mut CSiftErr,
) -> bool {
    // SAFETY: worker-thread phase 2.
    unsafe {
        (sift_par_group_ops.phase2.unwrap_or_else(|| unreachable!()))(
            (*v.cast::<CSiftAggPinRun>()).grp,
            t,
            p,
            w,
            e,
        )
    }
}

unsafe extern "C" fn pop_fin(v: *mut c_void) {
    // SAFETY: leader-thread finish.
    unsafe {
        (sift_par_group_ops.finish.unwrap_or_else(|| unreachable!()))(
            (*v.cast::<CSiftAggPinRun>()).grp,
        );
    }
}

unsafe extern "C" fn pop_ovf(v: *mut c_void, l: *const c_void, n: u32) {
    // SAFETY: leader-thread overflow drain.
    unsafe {
        (sift_par_group_ops
            .overflow_drain
            .unwrap_or_else(|| unreachable!()))((*v.cast::<CSiftAggPinRun>()).grp, l, n);
    }
}

static PIN_OPS: CSiftParOps = CSiftParOps {
    feed_slot: pop_feed as *const c_void,
    release_slot: pop_rel as *const c_void,
    may_feed: ptr::null(),
    release_emits: false,
    _pad: [0; 7],
    fallback_item: pop_fb as *const c_void,
    phase1: Some(pop_p1),
    prepare: Some(pop_prep),
    seal: Some(pop_seal),
    phase2: Some(pop_p2),
    finish: Some(pop_fin),
    overflow_drain: Some(pop_ovf),
};

pub(crate) unsafe fn pinrun_new_inner(
    d: *const CSiftAggPinDesc,
    spec: *const CSiftAggSpec,
    st: *mut CSiftAggScanStats,
    idx: *mut c_void,
    snap: *mut c_void,
    ok: *const c_void,
    parg: *mut c_void,
) -> Result<*mut CSiftAggPinRun, SiftError> {
    // SAFETY: checks thread budget and allocates `CSiftAggPinRun` + `SiftPinWin`.
    unsafe {
        let pool = sift_par_pool_threads();
        if sift_rs_pin_fit_threads((*d).scratch_bytes, pool) < 2 {
            return Ok(ptr::null_mut());
        }
        let r = palloc0(size_of::<CSiftAggPinRun>())?.cast::<CSiftAggPinRun>();
        (*r).d = *d;
        (*r).spec = spec;
        (*r).stats = st;
        (*r).index = idx;
        (*r).win = c_try(|| {
            sift_pin_win_new(
                idx,
                snap,
                (*d).leaf,
                (*d).nleaves,
                (2 * pool) as u32,
                ok,
                parg,
            )
        })?
        .cast();
        Ok(r)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pinrun_new(
    d: *const CSiftAggPinDesc,
    spec: *const CSiftAggSpec,
    st: *mut CSiftAggScanStats,
    idx: *mut c_void,
    snap: *mut c_void,
    ok: *const c_void,
    parg: *mut c_void,
) -> *mut CSiftAggPinRun {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe { pwt_pg_entry(|| pinrun_new_inner(d, spec, st, idx, snap, ok, parg)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pinrun_window(r: *mut CSiftAggPinRun) -> *mut c_void {
    // SAFETY: `r` is valid.
    unsafe { (*r).win }
}

unsafe fn pin_replay_from(r: *mut CSiftAggPinRun, first: u32) -> Result<(), SiftError> {
    // SAFETY: replays handed-over granules from `first..items` on leader.
    unsafe {
        let items = sift_pin_win_items((*r).win);
        for i in first..items {
            let win = (*r).win;
            c_try(|| sift_pin_win_replay(win.cast(), i))?;
        }
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pinrun_end(r: *mut CSiftAggPinRun) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let items = sift_pin_win_items((*r).win);
            let mt = sift_par_pool_threads().min((items.max(1)) as i32);
            let nt = sift_rs_pin_fit_threads((*r).d.scratch_bytes, mt);
            let mut state = 0usize;
            let mut sink = 0usize;
            let body_res = (|| -> Result<(), SiftError> {
                let name = CStr::from_ptr((*r).d.name).to_str().unwrap_or("pin");
                if items == 0 {
                    elog_str(
                        PG_DEBUG1,
                        &format!(
                            "sift agg {}: no granule handed over ({} refused)",
                            name,
                            sift_pin_win_refused((*r).win)
                        ),
                    )?;
                } else if nt < 2
                    || !sift_rs_pin_arenas_fit(
                        (*r).d.gs.strs != 0,
                        u32::from((*r).d.gs.nk) + u32::from((*r).d.gs.nsum),
                        sift_pin_win_rows((*r).win),
                        sift_agg_gsink_record_bytes(&raw const (*r).d.gs),
                        (*r).d.scratch_bytes,
                        nt,
                        &raw mut state,
                        &raw mut sink,
                    )
                {
                    elog_str(
                        PG_DEBUG1,
                        &format!(
                            "sift agg {}: {} granules replayed by the scan (the arenas do not fit the hash aggregate memory: {} threads, {} state, {} sink, scratch {})",
                            name,
                            items,
                            mt,
                            state,
                            sink,
                            (*r).d.scratch_bytes
                        ),
                    )?;
                    pin_replay_from(r, 0)?;
                } else {
                    let cx = c_try(|| {
                        sift_mem_allocset_create(mcxt_cur().cast(), c"sift agg pin run".as_ptr())
                    })?;
                    let old = mcxt_switch(cx.cast());
                    let setup_res = (|| -> Result<(*mut CSiftParArenas, bool), SiftError> {
                        let ar = c_try(|| {
                            sift_par_arenas_create(
                                cx,
                                nt as u32,
                                (*r).d.scratch_bytes,
                                state,
                                4usize << 20,
                            )
                        })?;
                        if let Some(prep) = (*r).d.prepare {
                            let a = (*r).d.arg;
                            c_try(|| prep(a, cx.cast(), nt))?;
                        }
                        (*r).pending = palloc(size_of::<u32>() * (items as usize))?.cast();
                        (*r).sink = c_try(|| {
                            sift_agg_gsink_new(cx.cast(), &raw const (*r).d.gs, nt, sink)
                        })?
                        .cast();
                        let hk = crate::agg::exec::par::group::CSiftParGroupHooks {
                            fill: Some(pin_fill_cb),
                            emit: Some(pin_emit_cb),
                            overflow: None,
                            arg: r.cast(),
                        };
                        let mut err: CSiftErr = core::mem::zeroed();
                        (*r).grp = sift_par_group_create(
                            ar.cast(),
                            &raw const (*r).d.gs,
                            false,
                            sift_pin_win_rows((*r).win),
                            &raw const hk,
                            &raw mut err,
                        );
                        if (*r).grp.is_null() {
                            return Ok((ar.cast(), false));
                        }
                        let cfg = CSiftParCfg {
                            mode: SIFT_PAR_RING,
                            nthreads: nt as u32,
                            items: 0,
                            ring_slots: (2 * nt) as u32,
                        };
                        let idx = (*r).index;
                        let done = c_try(|| {
                            sift_par_run(
                                (&raw const cfg).cast(),
                                (&raw const PIN_OPS).cast(),
                                r.cast(),
                                ar,
                                idx,
                            )
                        })?;
                        Ok((ar.cast(), done))
                    })();
                    mcxt_switch(old);
                    match setup_res {
                        Err(e) => {
                            let _ = c_try(|| MemoryContextDelete(cx.cast()));
                            return Err(e);
                        }
                        Ok((_, _)) if (*r).grp.is_null() => {
                            c_try(|| MemoryContextDelete(cx.cast()))?;
                            pin_replay_from(r, 0)?;
                        }
                        Ok((_, done)) => {
                            let kept = !sift_agg_gsink_full(((*r).sink).cast());
                            if kept {
                                let bulk = done
                                    && !(*r).d.bulk.is_null()
                                    && sift_agg_group_bulk_begin(
                                        (*r).d.bulk.cast(),
                                        sift_agg_gsink_records(((*r).sink).cast()),
                                    );
                                let sk = (*r).sink;
                                let fld = (*r).d.fold;
                                let arg = (*r).d.arg;
                                c_try(|| sift_agg_gsink_drain(sk.cast(), fld, arg))?;
                                if bulk {
                                    sift_agg_group_bulk_end((*r).d.bulk.cast());
                                }
                                for t in 0..(nt as usize) {
                                    (*(*r).stats).rows += (*r).w[t].rows;
                                }
                                for i in 0..((*r).npending as usize) {
                                    let job = *(*r).pending.add(i);
                                    let win = (*r).win;
                                    c_try(|| sift_pin_win_replay(win.cast(), job))?;
                                }
                                if !done {
                                    pin_replay_from(r, (*r).fed)?;
                                }
                            } else {
                                pin_replay_from(r, 0)?;
                            }
                            let left = if kept {
                                (*r).npending + if done { 0 } else { items - (*r).fed }
                            } else {
                                items
                            };
                            let msg = if kept {
                                "folded by the threads"
                            } else {
                                "the groups outgrew the stream: replayed by the scan"
                            };
                            elog_str(
                                PG_DEBUG1,
                                &format!(
                                    "sift agg {}: {} granules on {} threads, {} ({} left to the scan)",
                                    name, items, nt, msg, left
                                ),
                            )?;
                            c_try(|| MemoryContextDelete(cx.cast()))?;
                        }
                    }
                }
                Ok(())
            })();
            let win = (*r).win;
            let _ = c_try(|| sift_pin_win_end(win.cast()));
            let _ = c_try(|| pfree(r.cast()));
            body_res
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pin_fold_row(
    g: *mut CSiftAggGroup,
    spec: *const CSiftAggSpec,
    row: *const CSiftParGroupRow,
    key: *const i64,
    str_in: *const CSiftAggStrIn,
    kn: u64,
    sh: *const CSiftParWordShape,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let naggs = (*spec).naggs as usize;
            let mut acc: [CSiftAggAccIn; SIFT_PAR_WORD_AGGS] = core::mem::zeroed();
            let mut kinds = [0u32; SIFT_PAR_WORD_AGGS];
            for j in 0..naggs {
                kinds[j] = (*(*spec).agg.add(j)).kind;
            }
            let (n_slots, v_slots, nsum) = if sh.is_null() {
                (ptr::null(), ptr::null(), SIFT_PAR_GROUP_MAX_SUM as i32)
            } else {
                ((*sh).n_slot.as_ptr(), (*sh).v_slot.as_ptr(), (*sh).nsum)
            };
            sift_rs_par_pin_fold_accs(
                naggs as i32,
                kinds.as_ptr(),
                n_slots,
                v_slots,
                (*row).count,
                (*row).sum.as_ptr(),
                nsum,
                acc.as_mut_ptr(),
            );
            c_try(|| sift_agg_group_fold_rec(g, key, str_in, kn, acc.as_ptr()))
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pin_fold_words(
    g: *mut CSiftAggGroup,
    spec: *const CSiftAggSpec,
    sh: *const CSiftParWordShape,
    row: *const CSiftParGroupRow,
) {
    // SAFETY: unpacks keys & strings then calls `sift_agg_pin_fold_row`.
    unsafe {
        let mut key = [0i64; SIFT_AGG_MAX_KEYS];
        let mut str_in: [CSiftAggStrIn; SIFT_AGG_MAX_KEYS] = core::mem::zeroed();
        let nl = sift_rs_par_pin_fold_word_keys(
            (*sh).nk,
            (*sh).gs.strs,
            (*row).key.as_ptr(),
            (*row).str_vals.as_ptr().cast(),
            key.as_mut_ptr(),
            str_in.as_mut_ptr(),
        );
        sift_agg_pin_fold_row(g, spec, row, key.as_ptr(), str_in.as_ptr(), nl, sh);
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pin_begin(
    sp: *const CSiftAggSpec,
    g: *mut CSiftAggGroup,
    st: *mut CSiftAggScanStats,
    first: *const c_int,
    idx: *mut c_void,
    snap: *mut c_void,
    ok: *const c_void,
    parg: *mut c_void,
    pipe: *const c_void,
    cols: *const CSiftAggPinCol,
    nc: c_int,
) -> *mut CSiftAggPinRun {
    // SAFETY: dispatches to star or tseries pin driver.
    unsafe {
        if sift_par_pool_threads() < 2 || !(*sp).jmembers.is_null() || !(*sp).vqual.is_null() {
            return ptr::null_mut();
        }
        if !(*sp).ext.is_null() {
            sift_agg_star_pin_begin(sp, g, st, idx, snap, ok, parg, pipe, cols, nc)
        } else {
            sift_agg_tseries_begin(sp, g, st, first, idx, snap, ok, parg)
        }
    }
}

/* ---- 5. par_quals_of & par_quals_apply ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn par_quals_of(
    sp: *const CSiftAggSpec,
    first: *const c_int,
    sh: *mut CParShape,
    quals: *mut CParQual,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let nq = list_len((*sp).vqual);
            if nq == 0 {
                return Ok(true);
            }
            if !(*sp).is_table || (*sp).vqual_prune_n != nq {
                return Ok(false);
            }
            let mut tmp: CParQual = core::mem::zeroed();
            for idx in 0..nq {
                let cl = list_nth_ptr((*sp).vqual, idx);
                let q = if !quals.is_null() {
                    quals.add(idx as usize)
                } else {
                    &raw mut tmp
                };
                let mut v_ptr: *const c_void = ptr::null();
                if c_try(|| {
                    sift_text_qual_of(
                        cl,
                        SIFT_AGG_BQ_RELID as u32,
                        (*q).text.as_mut_ptr().cast(),
                        (&raw mut v_ptr).cast(),
                    )
                })? {
                    let vf = node_fields(0, v_ptr)?;
                    let vatt = vf[1] as i64 as i16;
                    if vatt <= 0 || vatt >= SIFT_AGG_IXPR_VATT {
                        return Ok(false);
                    }
                    (*q).kind = PQK_TEXT;
                    let leaf = if !first.is_null() {
                        *first.add(vatt as usize)
                    } else {
                        0
                    };
                    (*q).at = par_add_leaf(sh, leaf, true);
                    if (*q).at < 0 {
                        return Ok(false);
                    }
                } else {
                    if node_tag(cl) != PWT_TAG_OPEXPR {
                        return Ok(false);
                    }
                    let of = node_fields(3, cl)?;
                    let opno = of[0] as u32;
                    let args: *mut c_void = u64_p(of[1]);
                    if list_len(args) != 2 {
                        return Ok(false);
                    }
                    let ns = c_try(|| get_func_namespace(get_opcode(opno)))?;
                    if ns != PG_CATALOG_NAMESPACE {
                        return Ok(false);
                    }
                    let name = c_try(|| get_opname(opno))?;
                    if name.is_null() {
                        return Ok(false);
                    }
                    let mut l = list_nth_ptr(args, 0);
                    while !l.is_null() && node_tag(l) == PWT_TAG_RELABEL {
                        l = u64_p(node_fields(22, l)?[0]);
                    }
                    let mut r = list_nth_ptr(args, 1);
                    while !r.is_null() && node_tag(r) == PWT_TAG_RELABEL {
                        r = u64_p(node_fields(22, r)?[0]);
                    }
                    let mut sw = false;
                    if !l.is_null() && node_tag(l) == PWT_TAG_CONST {
                        core::mem::swap(&mut l, &mut r);
                        sw = true;
                    }
                    if l.is_null()
                        || r.is_null()
                        || node_tag(l) != PWT_TAG_VAR
                        || node_tag(r) != PWT_TAG_CONST
                    {
                        return Ok(false);
                    }
                    let vf = node_fields(0, l)?;
                    let cf = node_fields(1, r)?;
                    let varno = vf[0] as i32;
                    let vatt = vf[1] as i64 as i16;
                    let vtype = vf[3] as u32;
                    let ctype = cf[0] as u32;
                    let cisnull = cf[1] != 0;
                    let cval = cf[2];
                    if varno != SIFT_AGG_BQ_RELID
                        || vatt <= 0
                        || vatt >= SIFT_AGG_IXPR_VATT
                        || cisnull
                    {
                        return Ok(false);
                    }
                    let mut cmp = SCMP_EQ;
                    if !sift_agg_cmp_op_of(name, &raw mut cmp)
                        || !sift_rs_par_qual_int_types_ok(vtype, ctype)
                    {
                        return Ok(false);
                    }
                    (*q).kind = PQK_INT;
                    (*q).op = if sw {
                        sift_rs_par_cmp_commute(cmp as u32) as i32
                    } else {
                        cmp
                    };
                    (*q).ival = if ctype == INT2OID {
                        i64::from(cval as i16)
                    } else if ctype == INT4OID || ctype == DATEOID {
                        i64::from(cval as i32)
                    } else {
                        cval as i64
                    };
                    let leaf = if !first.is_null() {
                        *first.add(vatt as usize)
                    } else {
                        0
                    };
                    (*q).at = par_add_leaf(sh, leaf, false);
                    if (*q).at < 0 {
                        return Ok(false);
                    }
                }
            }
            (*sh).q = quals.cast();
            (*sh).nq = nq;
            Ok(true)
        })
    }
}

#[inline]
unsafe fn par_str_at(cv: &CColView, r: usize) -> CSiftStrRef {
    // SAFETY: reads dictionary or flat string slice for row `r`.
    unsafe {
        if !cv.dcode.is_null() {
            let code = *cv.dcode.add(r) as usize;
            let dict = &*cv.dict;
            let off0 = *dict.off.add(code);
            let off1 = *dict.off.add(code + 1);
            CSiftStrRef {
                p: dict.bytes.add(off0 as usize).cast(),
                len: off1 - off0,
            }
        } else {
            CSiftStrRef {
                p: (*cv.s.add(r)).cast(),
                len: *cv.slen.add(r),
            }
        }
    }
}

/// Pure worker-thread safe qual evaluator (NO PG calls).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn par_quals_apply(
    sh: *const CParShape,
    ld: *mut CParLoad,
    sc: *mut CSiftArena,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: pure arena + slice operations on compute worker thread.
    unsafe {
        let mark = (*sc).used;
        let quals = (*sh).q.cast::<CParQual>();
        for k in 0..((*sh).nq as usize) {
            if (*ld).nact == 0 {
                break;
            }
            let q = &*quals.add(k);
            let cv = &*(*ld).cv.add(q.at as usize);
            if q.kind == PQK_INT {
                if !sift_rs_par_apply_int_qual(
                    (*ld).n,
                    (*ld).active,
                    cv.isnull.cast(),
                    cv.tag,
                    cv.i,
                    q.op as u32,
                    q.ival,
                    &raw mut (*ld).nact,
                ) {
                    return par_serial(
                        err,
                        c"a value the leaf holds out of line in a qual".as_ptr(),
                    );
                }
                continue;
            }
            let memo: *mut u8 = if !cv.dcode.is_null() {
                let n = (*cv.dict).n as usize;
                let p = crate::agg::exec::par::pin_workers::arena_alloc(sc, n, 1);
                if p.is_null() {
                    return par_arena_full(sc, err);
                }
                ptr::write_bytes(p, 0, n);
                p
            } else {
                ptr::null_mut()
            };
            (*ld).nact = 0;
            let nwords = ((*ld).n as usize).div_ceil(64);
            for w in 0..nwords {
                let mut b = *(*ld).active.add(w);
                while b != 0 {
                    let bit = b.trailing_zeros() as usize;
                    let r = w * 64 + bit;
                    b &= b - 1;
                    let isnull = *cv.isnull.add(r) != 0;
                    if isnull && !cv.tag.is_null() && *cv.tag.add(r) != SIFT_COLTAG_UNKNOWN {
                        return par_serial(
                            err,
                            c"a value the leaf holds out of line in a qual".as_ptr(),
                        );
                    }
                    let mut ok = false;
                    if !isnull {
                        if !memo.is_null() {
                            let cd = *cv.dcode.add(r) as usize;
                            if *memo.add(cd) == 0 {
                                let s = par_str_at(cv, r);
                                *memo.add(cd) = 1 + u8::from(sift_text_qual_holds(
                                    q.text.as_ptr().cast(),
                                    s.p,
                                    s.len,
                                ));
                            }
                            ok = *memo.add(cd) == 2;
                        } else {
                            let s = par_str_at(cv, r);
                            ok = sift_text_qual_holds(q.text.as_ptr().cast(), s.p, s.len);
                        }
                    }
                    if !ok {
                        *(*ld).active.add(w) &= !(1u64 << (r & 63));
                    }
                }
                (*ld).nact += (*(*ld).active.add(w)).count_ones();
            }
            (*sc).used = mark;
        }
        true
    }
}
