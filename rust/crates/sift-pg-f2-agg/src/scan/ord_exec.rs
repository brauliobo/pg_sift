use super::layout::{OrderedCursor, OrderedScan, ScanState};
use crate::common::{err_failed, host_alloc_in, host_realloc_ptr, sift_host_pg_mcxt_reset};
use crate::consts::OFF_ORDROW_RET;
use crate::leaf::pg::{
    CF2Batch, CSiftPlanPartList, SiftF2asPgFrontierScanSpanArgs, SiftF2asPgOrdScanSlabArgs,
    sift_f2agg_mcxt_create, sift_f2as_pg_col_rel, sift_f2as_pg_f2_rel,
    sift_f2as_pg_frontier_scan_span, sift_f2as_pg_ord_part_open, sift_f2as_pg_ord_qsort_rows,
    sift_f2as_pg_ord_scan_slab, sift_f2as_pg_ord_sink_fn, sift_f2as_pg_ord_slab_seek,
    sift_f2as_pg_ord_sort_slot_put, sift_f2as_pg_pending_head, sift_f2as_pg_phase,
    sift_f2as_pg_pin_open, sift_f2as_pg_pin_slot_detach, sift_f2as_pg_scan_count,
    sift_f2as_pg_scan_plan_get, sift_f2as_pg_scan_prepare_run, sift_f2as_pg_scan_sort_end_pg,
    sift_f2as_pg_slab_wanted, sift_f2as_pg_stage_plan_init, sift_f2as_pg_tuplesort_op,
    sift_f2as_pg_view_datum_idx, sift_r3_pg_mcxt_switch,
};
use crate::scan::layout::IndexScanPrefix;
use crate::scan::ord_cursor::{COrdRow, ord_cur_granule, ord_cur_init};
use crate::scan::rescan::{
    RescanGranuleImplArgs, rescan_begin_impl, rescan_granule_impl, rescan_part_ok_impl,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_f2_agg::scan::{OrdWin, push_unique_leaf};
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::consts::{
    SIFT_F2_MAX_RANGES, SIFT_KEY_PRED_GE, SIFT_KEY_PRED_GT, SIFT_KEY_PRED_LT,
};
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_pg_f2_storage::storage::part::prune::{
    sift_f2_entry_overlaps, sift_f2_part_meets_time, sift_f2_part_overlaps,
};
use sift_pg_f2_storage::storage::part::pull_prune::sift_f2_time_window_clean_flags;
#[inline]
fn leaf_add_arr(leaves: &mut [c_int], nleaves: &mut c_int, leaf: c_int) {
    let mut n = *nleaves as usize;
    push_unique_leaf(leaves, &mut n, leaf);
    *nleaves = n as i32;
}
pub(crate) unsafe fn ord_sink_impl(arg: *mut c_void, b_ptr: *const CF2Batch, err: *mut SiftErrBuf) {
    unsafe {
        let c = arg;
        let cursor = c.cast::<OrderedCursor>();
        let os = (*cursor).os;
        let ordered = os.cast::<OrderedScan>();
        let (s, b) = ((*ordered).s, &*b_ptr);
        let state = s.cast::<ScanState>();
        let (sort_ptr, slab_sorting) = ((*state).sort, (*cursor).slab_sorting);
        let to_sort = !sort_ptr.is_null() || slab_sorting;
        let cur_nrows = (*cursor).nrows;
        let words = (b.n.max(0) as usize).div_ceil(64);
        let live = opt_slice(b.live, words);
        let maybe = opt_slice(b.maybe, words);
        let masks = live.iter().zip(maybe);
        let nlive = if to_sort {
            1
        } else {
            cur_nrows
                + masks
                    .clone()
                    .map(|(&a, &b)| (a | b).count_ones() as i32)
                    .sum::<c_int>()
        };
        let cap = (*cursor).cap;
        let stride = (*ordered).stride;
        if nlive > cap {
            let old_rows = (*cursor).rows.cast::<c_void>();
            let pcx = (*ordered).pcx;
            let bytes = (nlive as usize) * stride;
            let new_rows = if old_rows.is_null() {
                host_alloc_in(pcx, bytes, 8, false)
            } else {
                host_realloc_ptr(old_rows.cast(), bytes)
            };
            (*cursor).rows = new_rows.cast();
            (*cursor).cap = nlive;
        }
        let rows_base = (*cursor).rows;
        let recheck_all = (*state).recheck_all;
        let nkey = (*ordered).nkey.max(0) as usize;
        let nrowcmp = (*state).nrowcmp.max(0) as usize;
        let nret = (*state).nret.max(0) as usize;
        let schema = &*(*ordered).schema;
        let itupdesc = (*state).itupdesc;
        for (w, (&live_word, &maybe_word)) in masks.enumerate() {
            let mut bits = live_word | maybe_word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = w * 64 + bit;
                let idx = (*cursor).nrows;
                (*cursor).nrows = idx + 1;
                let o_ptr = rows_base.add((idx as usize) * stride);
                let o = o_ptr.cast::<COrdRow>();
                (*o).tid = *b.tid.add(r);
                let mb = (maybe_word >> (r & 63)) & 1;
                (*o).maybe = u8::from(mb != 0 || recheck_all);
                (*o).row_idx = r as u32;
                (*o).knull = 0;
                (*o).retnull = 0;
                for k in 0..nkey {
                    let lf = (*ordered).key_leaf[k] as usize;
                    let cv = &*b.views.add(lf);
                    let isnull = *cv.isnull.add(r);
                    (*o).key[k] = if isnull { 0 } else { *cv.i.add(r) };
                    (*o).knull |= u8::from(isnull) << k;
                }
                let mut acc = true;
                for j in 0..nrowcmp {
                    if !acc {
                        break;
                    }
                    let rb = &raw const (*state).rowcmp[j];
                    let rb_op = (*rb).op;
                    let rb_n = (*rb).n.max(0) as usize;
                    let mut cmp = 0i32;
                    for k in 0..rb_n {
                        if cmp != 0 {
                            break;
                        }
                        if (((*o).knull >> k) & 1) != 0 {
                            acc = false;
                            break;
                        }
                        let rv = (*rb).vals[k].i;
                        cmp = if (*o).key[k] < rv {
                            -1
                        } else if (*o).key[k] > rv {
                            1
                        } else {
                            0
                        };
                    }
                    if acc {
                        let pass = match rb_op {
                            SIFT_KEY_PRED_GT => cmp > 0,
                            SIFT_KEY_PRED_GE => cmp >= 0,
                            SIFT_KEY_PRED_LT => cmp < 0,
                            _ => cmp <= 0,
                        };
                        if !pass {
                            acc = false;
                        }
                    }
                }
                if !acc {
                    (*cursor).nrows = idx;
                    continue;
                }
                if !sort_ptr.is_null() {
                    sift_f2as_pg_phase(9);
                    sift_f2as_pg_ord_sort_slot_put(
                        os,
                        c,
                        false,
                        o_ptr.cast(),
                        b_ptr,
                        r as i32,
                        &mut *err,
                    );
                    (*cursor).nrows = 0i32;
                    return_on_error!(err);
                    continue;
                }
                if slab_sorting {
                    sift_f2as_pg_ord_sort_slot_put(
                        os,
                        c,
                        true,
                        o_ptr.cast(),
                        b_ptr,
                        r as i32,
                        &mut *err,
                    );
                    let sn = (*cursor).slab_nrows;
                    (*cursor).slab_nrows = sn + 1;
                    (*cursor).nrows = 0i32;
                    return_on_error!(err);
                    continue;
                }
                let ret_arr = o_ptr.add(OFF_ORDROW_RET).cast::<u64>();
                for j in 0..nret {
                    let slot = (*ordered).ret_slot[j];
                    if slot >= 0 {
                        let lf = ((*state).ret_leaf[j]) as usize;
                        let att = (*state).ret_att[j];
                        let ok = sift_f2as_pg_view_datum_idx(
                            schema.cols.add(lf).cast(),
                            b.views.add(lf),
                            r as i32,
                            ret_arr.add(slot as usize),
                            itupdesc.cast(),
                            att - 1,
                            &mut *err,
                        );
                        return_on_error!(err);
                        if !ok {
                            (*o).retnull |= 1u32 << j;
                        }
                    }
                }
            }
        }
    }
}
pub(crate) struct OrdCurLoadImplArgs<'a0> {
    pub(crate) os: *mut c_void,
    pub(crate) c: *mut c_void,
    pub(crate) gi: u32,
    pub(crate) lo: u16,
    pub(crate) hi: u16,
    pub(crate) keep: c_int,
    pub(crate) fwd: bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn ord_cur_load_impl(
    OrdCurLoadImplArgs {
        os,
        c,
        gi,
        lo,
        hi,
        keep,
        fwd,
        err,
    }: OrdCurLoadImplArgs<'_>,
) {
    let cursor = c.cast::<OrderedCursor>();
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        let s = (*ordered).s.cast::<sift_abi::HostF2Scan>();
        let state = s.cast::<ScanState>();
        let scx = (*state).cx;
        let old = sift_r3_pg_mcxt_switch(scx);
        (*cursor).nrows = 0i32;
        (*cursor).win = OrdWin { gi, lo, hi };
        (*cursor).loaded = true;
        (*state).sink_arg = c;
        (*state).part = (*cursor).d;
        let (pin, rel, f, schema) = (
            (*cursor).pin.cast::<c_void>(),
            (*ordered).rel,
            (*ordered).f,
            (*ordered).schema,
        );
        let (snap, e, px) = ((*ordered).snap, (*cursor).e, (*cursor).px);
        if pin.is_null() {
            let (sort_ptr, itup_ok, tv) = ((*state).sort, (*ordered).itup_ok, (*cursor).tv);
            let win_rows = ((*ordered).window_rows) as u64;
            let l0_head = (*cursor).l0_head;
            let use_slab_sort =
                sort_ptr.is_null() && (!itup_ok || (!tv.is_null() && (*tv).l0_rows > win_rows));
            if use_slab_sort {
                (*cursor).slab_sorting = true;
                (*cursor).slab_fwd = fwd;
                (*cursor).slab_nrows = 0i64;
                (*cursor).slab_pos = 0i64;
                (*cursor).slab_cursor = -1i64;
                (*cursor).slab_slot_valid = false;
                if !itup_ok {
                    (*state).sink_leaves = (&raw mut (*ordered).all_leaves).cast::<c_int>();
                    (*state).nsink_leaves = (*ordered).nall_leaves;
                }
                sift_f2as_pg_ord_scan_slab(SiftF2asPgOrdScanSlabArgs {
                    rel: rel.cast(),
                    s,
                    f,
                    schema,
                    e,
                    l0_head,
                    px,
                    snap,
                    err,
                });
                (*state).sink_leaves = (&raw mut (*ordered).leaves).cast::<c_int>();
                (*state).nsink_leaves = (*ordered).nleaves;
                (*cursor).slab_sorting = false;
                if !err_failed(err) {
                    let ssort = (*cursor).slab_sort;
                    if !ssort.is_null() {
                        sift_f2as_pg_tuplesort_op(ssort, 0, err);
                    }
                }
            } else {
                sift_f2as_pg_ord_scan_slab(SiftF2asPgOrdScanSlabArgs {
                    rel: rel.cast(),
                    s,
                    f,
                    schema,
                    e,
                    l0_head,
                    px,
                    snap,
                    err,
                });
                if !err_failed(err) && sort_ptr.is_null() {
                    let nr = (*cursor).nrows;
                    if nr > 1 {
                        let rows = (*cursor).rows.cast::<c_void>();
                        let stride = (*ordered).stride;
                        sift_f2as_pg_ord_qsort_rows(rows, nr as usize, stride, os);
                    }
                }
            }
        } else if (*cursor).cached {
            let (rc, tv, mver) = (
                (*ordered).rc,
                (*cursor).tv.cast::<c_void>(),
                (*cursor).manifest_ver,
            );
            let g = ord_cur_granule(&*cursor, gi);
            rescan_granule_impl(RescanGranuleImplArgs {
                rel: rel.cast(),
                s,
                sc_ptr: rc,
                schema: schema.cast(),
                pin,
                tv,
                snap_manifest_ver: mver,
                g,
                px,
                snap,
                err,
            });
        } else {
            let g = ord_cur_granule(&*cursor, gi);
            let pp = (&raw mut (*cursor).pcx_pp).cast::<c_void>();
            (*state).cands = (*cursor).cands;
            (*state).rowwin_lo = lo;
            (*state).rowwin_hi = hi;
            (*state).rowwin_keep = keep as u16;
            (*state).rowwin_fwd = fwd;
            (*state).rowwin_end = if fwd { hi } else { lo };
            sift_f2as_pg_frontier_scan_span(SiftF2asPgFrontierScanSpanArgs {
                rel: rel.cast(),
                s,
                schema: schema.cast(),
                pin,
                pp,
                lo: g,
                hi: g + 1,
                px,
                snap,
                err,
            });
            if !err_failed(err) {
                let end = (*state).rowwin_end;
                let mut win = (*cursor).win;
                if fwd {
                    win.hi = end;
                } else {
                    win.lo = end;
                }
                (*cursor).win = win;
                (*state).rowwin_lo = 0u16;
                (*state).rowwin_hi = 0u16;
                (*state).rowwin_keep = 0u16;
                (*state).rowwin_fwd = false;
                (*state).rowwin_end = 0u16;
                (*state).cands = ptr::null::<c_void>();
            }
        }
        sift_r3_pg_mcxt_switch(old);
    }
}
pub(crate) unsafe fn ord_slab_restore_impl(c: *mut c_void, slab_cursor: i64, err: &mut SiftErrBuf) {
    unsafe {
        let cursor = c.cast::<OrderedCursor>();
        let ssort = (*cursor).slab_sort;
        if slab_cursor >= 0 {
            sift_f2as_pg_tuplesort_op(ssort, 3, err);
            if !err_failed(err) {
                (*cursor).slab_cursor = slab_cursor;
            }
        } else {
            sift_f2as_pg_tuplesort_op(ssort, 1, err);
            if !err_failed(err) {
                (*cursor).slab_cursor = -1i64;
            }
        }
    }
}
pub(crate) unsafe fn ord_slab_seek_impl(
    os: *mut c_void,
    c: *mut c_void,
    want: i64,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let cursor = c.cast::<OrderedCursor>();
        let cur = (*cursor).slab_cursor;
        let valid = (*cursor).slab_slot_valid;
        if cur != want || !valid {
            sift_f2as_pg_ord_slab_seek(os, c, want, err);
        }
    }
}
pub(crate) unsafe fn ord_end_slabs_impl(os: *mut c_void, err: *mut SiftErrBuf) {
    unsafe {
        let ordered = os.cast::<OrderedScan>();
        let ncur = (*ordered).ncur.max(0) as usize;
        let base = (*ordered).cur;
        for i in 0..ncur {
            let cursor = base.add(i);
            let ssort = (*cursor).slab_sort;
            if !ssort.is_null() {
                let sput = (*cursor).slab_put;
                let sget = (*cursor).slab_get;
                {
                    sift_f2as_pg_scan_sort_end_pg(ssort, sput, sget, &mut *err);
                    (*cursor).slab_sort = ptr::null_mut::<c_void>();
                }
                return_on_error!(err);
            }
        }
    }
}
pub(crate) unsafe fn ord_part_cursors_impl(
    os: *mut c_void,
    idx: c_int,
    first: c_int,
    end: c_int,
    err: *mut SiftErrBuf,
) {
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        ord_end_slabs_impl(os, err);
        return_on_error!(err);
        (*ordered).mat_valid = false;
        let mat_cx = (*ordered).mat_cx;
        if !mat_cx.is_null() {
            sift_host_pg_mcxt_reset(mat_cx, err);
            return_on_error!(err);
        }
        let pcx = (*ordered).pcx;
        sift_host_pg_mcxt_reset(pcx, err);
        return_on_error!(err);
        (*ordered).ncur = 0i32;
        (*ordered).nheap = 0i32;
        (*ordered).last = -1i32;
        let s = (*ordered).s;
        let state = s.cast::<ScanState>();
        let plan = (*ordered).plan;
        let iu = idx as usize;
        let (e, list) = (
            (*plan).partitions.add(iu),
            &*(*plan).partlists.cast::<CSiftPlanPartList>().add(iu),
        );
        let (tv, mver, keys) = (
            (*plan).tails.add(iu),
            (*plan).manifest_version,
            (&raw mut (*state).keys).cast::<c_void>(),
        );
        if !sift_f2_entry_overlaps(e.cast(), keys.cast()) {
            return;
        }
        let cd_flags = if (*tv).has_col_delta {
            (*tv).col_delta.magic as u16
        } else {
            0
        };
        let time_ptr = &raw mut (*state).time;
        let win = sift_f2_time_window_clean_flags(cd_flags, time_ptr);
        let in_window =
            sift_pg_f2_storage::storage::part::prune::sift_f2_entry_meets_time(e.cast(), &win);
        let old = sift_r3_pg_mcxt_switch(pcx);
        let (rel, snap, staged_px, rc) = (
            (*ordered).rel,
            (*ordered).snap,
            (*ordered).staged_px,
            (*ordered).rc,
        );
        let win_rows = ((*ordered).window_rows) as u64;
        let cap = ((end - first + 1).max(1)) as usize;
        let cur = host_alloc_in(pcx, cap * size_of::<OrderedCursor>(), 8, true);
        let heap = host_alloc_in(pcx, cap * size_of::<c_int>(), 4, false);
        (*ordered).cur = cur.cast();
        (*ordered).heap = heap.cast();
        crate::leaf::pg::sift_f2as_pg_ord_reg_release(pcx, os, &mut *err);
        if err_failed(err) {
            sift_r3_pg_mcxt_switch(old);
            return;
        }
        let survey = (*state).survey;
        let want_slab =
            first == 0 && !survey && sift_f2as_pg_slab_wanted(rel.cast(), s, e, tv, &mut *err);
        if err_failed(err) {
            sift_r3_pg_mcxt_switch(old);
            return;
        }
        if in_window || want_slab {
            let px = sift_f2as_pg_pending_head(
                rel.cast(),
                (*e).part_id,
                (*tv).pd_head,
                snap,
                staged_px,
                err,
            );
            if err_failed(err) {
                sift_r3_pg_mcxt_switch(old);
                return;
            }
            let cur_base = (*ordered).cur;
            if want_slab {
                let ncur = (*ordered).ncur;
                let cursor = cur_base.add(ncur as usize);
                ord_cur_init(ordered, cursor, e, ptr::null(), px);
                (*cursor).tv = tv;
                (*cursor).manifest_ver = mver;
                (*cursor).l0_head = (*tv).l0_head;
                (*ordered).ncur = ncur + 1;
            }
            for p in first..end {
                let d = list.parts.add(p as usize);
                if !in_window
                    || !sift_f2_part_overlaps(d.cast(), keys.cast())
                    || !sift_f2_part_meets_time(d.cast(), &win)
                {
                    continue;
                }
                let ncur = (*ordered).ncur;
                let cursor = cur_base.add(ncur as usize);
                ord_cur_init(ordered, cursor, e, d.cast(), px);
                (*cursor).tv = tv;
                (*cursor).manifest_ver = mver;
                (*ordered).ncur = ncur + 1;
                let pin =
                    sift_f2as_pg_pin_open(rel.cast(), d, (*e).part_id as u32, true, false, err);
                if err_failed(err) || pin.is_null() {
                    break;
                }
                let nspans = sift_f2as_pg_ord_part_open(os, cursor.cast(), pin, d, pcx, &mut *err);
                if err_failed(err) {
                    break;
                }
                let cached = nspans > 0
                    && win_rows >= u64::from((*d).nrows)
                    && !rc.is_null()
                    && rescan_part_ok_impl(rel.cast(), e.cast(), tv.cast(), mver, pin.cast(), err);
                if err_failed(err) {
                    break;
                }
                (*cursor).cached = cached;
                let mut ngran = 0u32;
                let open_ok = nspans > 0
                    && (cached
                        || crate::leaf::pg::sift_f2as_pg_ord_part_slot_open(
                            os,
                            cursor.cast(),
                            e,
                            tv,
                            mver,
                            &mut *err,
                        ));
                if err_failed(err) {
                    break;
                }
                if open_ok {
                    let items = (*cursor).spans.items;
                    let span_ends = if nspans > SIFT_F2_MAX_RANGES as i32 {
                        let se = host_alloc_in(pcx, (nspans as usize) * size_of::<u32>(), 4, false)
                            .cast::<u32>();
                        (*cursor).span_ends = se;
                        se
                    } else {
                        ptr::null_mut()
                    };
                    for (i, &sp) in sift_pg_base::guard::opt_slice(items, nspans as usize)
                        .iter()
                        .enumerate()
                    {
                        ngran += sp[1] - sp[0];
                        if !span_ends.is_null() {
                            *span_ends.add(i) = ngran;
                        }
                    }
                    (*cursor).cands = (*state).cands;
                    (*state).cands = ptr::null::<c_void>();
                }
                (*cursor).ngran = ngran;
                if ngran == 0 {
                    sift_f2as_pg_pin_slot_detach(
                        ((&raw mut (*cursor).pin_slot).cast::<c_void>()).cast(),
                        (*cursor).pin.cast::<c_void>(),
                    );
                    (*ordered).ncur = ncur;
                }
            }
        }
        sift_r3_pg_mcxt_switch(old);
    }
}
pub(crate) unsafe fn ord_begin_init_impl(
    scan: *mut sift_abi::HostF2Scan,
    fwd: bool,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let index_scan = scan.cast::<IndexScanPrefix>();
    unsafe {
        let s = (*index_scan).opaque;
        let state = s.cast::<ScanState>();
        let rel = (*index_scan).index_rel;
        let scx = (*state).cx;
        let os = host_alloc_in(scx, size_of::<OrderedScan>(), 8, true);
        let ordered = os.cast::<OrderedScan>();
        let old = sift_r3_pg_mcxt_switch(scx);
        sift_f2as_pg_scan_count(scan.cast(), err);
        if !err_failed(err) && !(*state).prepared {
            sift_f2as_pg_scan_prepare_run(scan.cast(), s, err);
        }
        if err_failed(err) {
            sift_r3_pg_mcxt_switch(old);
            return ptr::null_mut();
        }
        let f = sift_f2as_pg_f2_rel(rel.cast(), err);
        let cr = if !err_failed(err) {
            sift_f2as_pg_col_rel(rel.cast(), false, ptr::null_mut(), err)
        } else {
            ptr::null()
        };
        let pcx = if !err_failed(err) {
            sift_f2agg_mcxt_create(scx, c"sift f2 ordered partition".as_ptr(), err)
        } else {
            ptr::null_mut()
        };
        let rowcx = if !err_failed(err) {
            sift_f2agg_mcxt_create(scx, c"sift f2 ordered row".as_ptr(), err)
        } else {
            ptr::null_mut()
        };
        if err_failed(err) {
            sift_r3_pg_mcxt_switch(old);
            return ptr::null_mut();
        }
        let schema = {
            (*cr.cast::<crate::scan::batch::bridge::CSiftColRelPrefix>())
                .schema
                .cast::<CSiftColSchema>()
        };
        let snap = {
            let sn = (*index_scan).snapshot;
            if !sn.is_null() {
                sn
            } else {
                crate::leaf::pg::sift_f2as_pg_active_snap(err)
            }
        };
        if err_failed(err) {
            sift_r3_pg_mcxt_switch(old);
            return ptr::null_mut();
        }
        let nkey = (*f).nkey;
        (*ordered).s = s;
        (*ordered).rel = rel;
        (*ordered).snap = snap.cast();
        (*ordered).f = f;
        (*ordered).schema = schema;
        (*ordered).fwd = fwd;
        (*ordered).last = -1i32;
        (*ordered).nkey = nkey;
        (*ordered).pcx = pcx;
        (*ordered).rowcx = rowcx;
        for k in 0..nkey.max(0) as usize {
            let kl = c_int::from((*f).key_cols[k]);
            let sf = u32::from((*f).spec.sort_flags[k]);
            (*ordered).key_leaf[k] = kl;
            (*ordered).desc[k] = (sf & SIFT_KEY_DESC) != 0;
            (*ordered).nulls_first[k] = (sf & SIFT_KEY_NULLS_FIRST) != 0;
            leaf_add_arr(&mut (*ordered).leaves, &mut (*ordered).nleaves, kl);
            leaf_add_arr(&mut (*ordered).all_leaves, &mut (*ordered).nall_leaves, kl);
        }
        let nret = (*state).nret.max(0) as usize;
        let itupdesc = (*state).itupdesc;
        let mut itup_ok = true;
        let mut nret_byval = 0i32;
        for j in 0..nret {
            let att = (*state).ret_att[j];
            let lf = (*state).ret_leaf[j];
            let byval = crate::leaf::pg::sift_f2as_pg_tupdesc_byval(itupdesc.cast(), att - 1);
            leaf_add_arr(&mut (*ordered).all_leaves, &mut (*ordered).nall_leaves, lf);
            if byval {
                (*ordered).ret_slot[j] = nret_byval;
                leaf_add_arr(&mut (*ordered).leaves, &mut (*ordered).nleaves, lf);
                nret_byval += 1;
            } else {
                (*ordered).ret_slot[j] = -1;
                leaf_add_arr(
                    &mut (*ordered).byref_leaves,
                    &mut (*ordered).nbyref_leaves,
                    lf,
                );
                itup_ok = false;
            }
        }
        (*ordered).itup_ok = itup_ok;
        (*ordered).nret_byval = nret_byval;
        if !itup_ok {
            let mcx = sift_f2agg_mcxt_create(scx, c"sift f2 ordered mat".as_ptr(), err);
            if err_failed(err) {
                sift_r3_pg_mcxt_switch(old);
                return ptr::null_mut();
            }
            (*ordered).mat_cx = mcx;
        }
        let stride = OFF_ORDROW_RET + (nret_byval as usize) * size_of::<u64>();
        scan.byte_add(sift_pg_table::leaf::dispatch::pg_off::get(
            sift_pg_table::leaf::dispatch::pg_off::ISCAN_ITUPDESC,
        ))
        .cast::<*mut c_void>()
        .write(itupdesc);
        (*ordered).stride = stride;
        (*state).sink = sift_f2as_pg_ord_sink_fn();
        (*state).sink_leaves = (&raw const (*ordered).leaves).cast();
        (*state).nsink_leaves = (*ordered).nleaves;
        (*state).sink_maybe = true;
        if !((*state).possible) {
            (*ordered).ended = true;
        } else {
            let mut staged_px = ptr::null();
            sift_f2as_pg_stage_plan_init(
                rel.cast(),
                snap.cast(),
                scx,
                &mut staged_px,
                ptr::null_mut(),
                err,
            );
            if err_failed(err) {
                sift_r3_pg_mcxt_switch(old);
                return ptr::null_mut();
            }
            (*ordered).staged_px = staged_px;
            if !((*state).compiled) {
                crate::leaf::pg::sift_f2as_pg_compile_preds(s, schema, err);
                if err_failed(err) {
                    sift_r3_pg_mcxt_switch(old);
                    return ptr::null_mut();
                }
            }
            let rc = rescan_begin_impl(s, f.cast(), schema.cast(), err);
            if err_failed(err) {
                sift_r3_pg_mcxt_switch(old);
                return ptr::null_mut();
            }
            let mut plo = 0i32;
            let mut phi = -1i32;
            let plan = sift_f2as_pg_scan_plan_get(rel.cast(), s, &mut plo, &mut phi, err);
            if err_failed(err) {
                sift_r3_pg_mcxt_switch(old);
                return ptr::null_mut();
            }
            (*ordered).rc = rc;
            (*ordered).plan = plan.cast();
            (*ordered).plo = plo;
            (*ordered).phi = phi;
            (*ordered).part = if fwd { plo - 1 } else { phi + 1 };
        }
        sift_r3_pg_mcxt_switch(old);
        os.cast()
    }
}
pub(crate) use crate::scan::ord_emit::{
    ord_emit_row_impl, ord_sorted_gettuple_impl, scan_sort_end_impl, scan_sort_put_impl,
};
