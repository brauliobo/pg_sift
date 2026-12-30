use super::layout::{OrderedCursor, OrderedScan, ScanState};
use crate::common::{call_eb, host_alloc_in, host_realloc_ptr, sift_host_pg_mcxt_reset};
use crate::consts::OFF_ORDROW_RET;
use crate::leaf::pg::{
    CF2Batch, sift_f2agg_mcxt_create, sift_f2as_pg_col_rel, sift_f2as_pg_f2_rel,
    sift_f2as_pg_frontier_scan_span, sift_f2as_pg_ord_part_open, sift_f2as_pg_ord_qsort_rows,
    sift_f2as_pg_ord_scan_slab, sift_f2as_pg_ord_sink_fn, sift_f2as_pg_ord_slab_seek,
    sift_f2as_pg_ord_sort_slot_put, sift_f2as_pg_pending_head, sift_f2as_pg_phase,
    sift_f2as_pg_pin_open, sift_f2as_pg_pin_slot_detach, sift_f2as_pg_scan_count,
    sift_f2as_pg_scan_plan_get, sift_f2as_pg_scan_prepare_run, sift_f2as_pg_scan_sort_end_pg,
    sift_f2as_pg_slab_wanted, sift_f2as_pg_stage_plan_init, sift_f2as_pg_tuplesort_op,
    sift_f2as_pg_view_datum_idx,
};
use crate::scan::layout::IndexScanPrefix;
use crate::scan::ord_cursor::{COrdRow, ord_cur_granule, ord_cur_init};
use crate::scan::rescan::{rescan_begin_impl, rescan_granule_impl, rescan_part_ok_impl};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_f2_agg::scan::{OrdWin, push_unique_leaf};
use sift_host::SiftError;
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
pub(crate) unsafe fn ord_sink_impl(
    arg: *mut c_void,
    b_ptr: *const CF2Batch,
) -> Result<(), SiftError> {
    unsafe {
        let c = arg;
        let cursor = &mut *c.cast::<OrderedCursor>();
        let os = cursor.os;
        let ordered = &*os.cast::<OrderedScan>();
        let (s, b) = (ordered.s, &*b_ptr);
        let bv = crate::views::ScanBatchView::from_cf2_with_cols(b, 0);
        let state = &*s.cast::<ScanState>();
        let (sort_ptr, slab_sorting) = (state.sort, cursor.slab_sorting);
        let to_sort = !sort_ptr.is_null() || slab_sorting;
        let masks = bv.live().iter().zip(bv.maybe());
        let nlive = if to_sort {
            1
        } else {
            cursor.nrows
                + masks
                    .clone()
                    .map(|(&a, &b)| (a | b).count_ones() as i32)
                    .sum::<c_int>()
        };
        let stride = ordered.stride;
        if nlive > cursor.cap {
            let old_rows = cursor.rows;
            let bytes = (nlive as usize) * stride;
            cursor.rows = if old_rows.is_null() {
                host_alloc_in(ordered.pcx, bytes, 8, false)
            } else {
                host_realloc_ptr(old_rows.cast(), bytes)
            }
            .cast();
            cursor.cap = nlive;
        }
        let rows_base = cursor.rows;
        let nkey = ordered.nkey.max(0) as usize;
        let nrowcmp = state.nrowcmp.max(0) as usize;
        let nret = state.nret.max(0) as usize;
        let schema = &*ordered.schema;
        for (w, (&live_word, &maybe_word)) in masks.enumerate() {
            let mut bits = live_word | maybe_word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = w * 64 + bit;
                let idx = cursor.nrows;
                cursor.nrows = idx + 1;
                let o_ptr = rows_base.add((idx as usize) * stride);
                let o = &mut *o_ptr.cast::<COrdRow>();
                o.tid = bv.tid(r).unwrap_or(0);
                let mb = (maybe_word >> (r & 63)) & 1;
                o.maybe = u8::from(mb != 0 || state.recheck_all);
                o.row_idx = r as u32;
                o.knull = 0;
                o.retnull = 0;
                for k in 0..nkey {
                    let lf = ordered.key_leaf[k] as usize;
                    let cv = &*b.views.add(lf);
                    let isnull = *cv.isnull.add(r);
                    o.key[k] = if isnull { 0 } else { *cv.i.add(r) };
                    o.knull |= u8::from(isnull) << k;
                }
                let mut acc = true;
                for j in 0..nrowcmp {
                    if !acc {
                        break;
                    }
                    let rb = &state.rowcmp[j];
                    let rb_n = rb.n.max(0) as usize;
                    let mut cmp = 0i32;
                    for k in 0..rb_n {
                        if cmp != 0 {
                            break;
                        }
                        if ((o.knull >> k) & 1) != 0 {
                            acc = false;
                            break;
                        }
                        cmp = o.key[k].cmp(&rb.vals[k].i) as i32;
                    }
                    if acc {
                        acc = match rb.op {
                            SIFT_KEY_PRED_GT => cmp > 0,
                            SIFT_KEY_PRED_GE => cmp >= 0,
                            SIFT_KEY_PRED_LT => cmp < 0,
                            _ => cmp <= 0,
                        };
                    }
                }
                if !acc {
                    cursor.nrows = idx;
                    continue;
                }
                if !sort_ptr.is_null() {
                    sift_f2as_pg_phase(9);
                    let res = call_eb(|eb| {
                        sift_f2as_pg_ord_sort_slot_put(
                            os,
                            c,
                            false,
                            o_ptr.cast(),
                            b_ptr,
                            r as i32,
                            &mut *eb,
                        );
                    });
                    cursor.nrows = 0;
                    res?;
                    continue;
                }
                if slab_sorting {
                    let res = call_eb(|eb| {
                        sift_f2as_pg_ord_sort_slot_put(
                            os,
                            c,
                            true,
                            o_ptr.cast(),
                            b_ptr,
                            r as i32,
                            &mut *eb,
                        );
                    });
                    cursor.slab_nrows += 1;
                    cursor.nrows = 0;
                    res?;
                    continue;
                }
                let ret_arr = o_ptr.add(OFF_ORDROW_RET).cast::<u64>();
                for j in 0..nret {
                    let slot = ordered.ret_slot[j];
                    if slot >= 0 {
                        let lf = state.ret_leaf[j] as usize;
                        let att = state.ret_att[j];
                        let ok = call_eb(|eb| {
                            sift_f2as_pg_view_datum_idx(
                                schema.cols.add(lf).cast(),
                                b.views.add(lf),
                                r as i32,
                                ret_arr.add(slot as usize),
                                state.itupdesc.cast(),
                                att - 1,
                                &mut *eb,
                            )
                        })?;
                        if !ok {
                            o.retnull |= 1u32 << j;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn ord_cur_load_impl(
    os: *mut c_void,
    c: *mut c_void,
    gi: u32,
    lo: u16,
    hi: u16,
    keep: c_int,
    fwd: bool,
) -> Result<(), SiftError> {
    unsafe {
        let cursor = &mut *c.cast::<OrderedCursor>();
        let ordered = &mut *os.cast::<OrderedScan>();
        let s = ordered.s.cast::<sift_abi::HostF2Scan>();
        let state = &mut *s.cast::<ScanState>();
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(state.cx);
        cursor.nrows = 0;
        cursor.win = OrdWin { gi, lo, hi };
        cursor.loaded = true;
        state.sink_arg = c;
        state.part = cursor.d;
        let pin = cursor.pin.cast::<c_void>();
        if pin.is_null() {
            let win_rows = ordered.window_rows as u64;
            let use_slab_sort = state.sort.is_null()
                && (!ordered.itup_ok || (!cursor.tv.is_null() && (*cursor.tv).l0_rows > win_rows));
            if use_slab_sort {
                cursor.slab_sorting = true;
                cursor.slab_fwd = fwd;
                cursor.slab_nrows = 0;
                cursor.slab_pos = 0;
                cursor.slab_cursor = -1;
                cursor.slab_slot_valid = false;
                if !ordered.itup_ok {
                    state.sink_leaves = ordered.all_leaves.as_ptr();
                    state.nsink_leaves = ordered.nall_leaves;
                }
                let scan_res = call_eb(|eb| {
                    sift_f2as_pg_ord_scan_slab(
                        ordered.rel.cast(),
                        s,
                        ordered.f,
                        ordered.schema,
                        cursor.e,
                        cursor.l0_head,
                        cursor.px,
                        ordered.snap,
                        eb,
                    );
                });
                state.sink_leaves = ordered.leaves.as_ptr();
                state.nsink_leaves = ordered.nleaves;
                cursor.slab_sorting = false;
                scan_res?;
                if !cursor.slab_sort.is_null() {
                    call_eb(|eb| sift_f2as_pg_tuplesort_op(cursor.slab_sort, 0, eb))?;
                }
            } else {
                call_eb(|eb| {
                    sift_f2as_pg_ord_scan_slab(
                        ordered.rel.cast(),
                        s,
                        ordered.f,
                        ordered.schema,
                        cursor.e,
                        cursor.l0_head,
                        cursor.px,
                        ordered.snap,
                        eb,
                    );
                })?;
                if state.sort.is_null() && cursor.nrows > 1 {
                    sift_f2as_pg_ord_qsort_rows(
                        cursor.rows.cast(),
                        cursor.nrows as usize,
                        ordered.stride,
                        os,
                    );
                }
            }
        } else if cursor.cached {
            let g = ord_cur_granule(cursor, gi);
            call_eb(|eb| {
                rescan_granule_impl(
                    ordered.rel.cast(),
                    s,
                    ordered.rc,
                    ordered.schema.cast(),
                    pin,
                    cursor.tv.cast(),
                    cursor.manifest_ver,
                    g,
                    cursor.px,
                    ordered.snap,
                    &mut *eb,
                );
            })?;
        } else {
            let g = ord_cur_granule(cursor, gi);
            let pp = (&raw mut cursor.pcx_pp).cast::<c_void>();
            state.cands = cursor.cands;
            state.rowwin_lo = lo;
            state.rowwin_hi = hi;
            state.rowwin_keep = keep as u16;
            state.rowwin_fwd = fwd;
            state.rowwin_end = if fwd { hi } else { lo };
            call_eb(|eb| {
                sift_f2as_pg_frontier_scan_span(
                    ordered.rel.cast(),
                    s,
                    ordered.schema.cast(),
                    pin,
                    pp,
                    g,
                    g + 1,
                    cursor.px,
                    ordered.snap,
                    eb,
                );
            })?;
            if fwd {
                cursor.win.hi = state.rowwin_end;
            } else {
                cursor.win.lo = state.rowwin_end;
            }
            state.rowwin_lo = 0;
            state.rowwin_hi = 0;
            state.rowwin_keep = 0;
            state.rowwin_fwd = false;
            state.rowwin_end = 0;
            state.cands = ptr::null();
        }
        Ok(())
    }
}
pub(crate) unsafe fn ord_slab_restore_impl(
    c: *mut c_void,
    slab_cursor: i64,
) -> Result<(), SiftError> {
    unsafe {
        let cursor = &mut *c.cast::<OrderedCursor>();
        let (op, next) = if slab_cursor >= 0 {
            (3, slab_cursor)
        } else {
            (1, -1)
        };
        call_eb(|eb| sift_f2as_pg_tuplesort_op(cursor.slab_sort, op, eb))?;
        cursor.slab_cursor = next;
        Ok(())
    }
}
pub(crate) unsafe fn ord_slab_seek_impl(
    os: *mut c_void,
    c: *mut c_void,
    want: i64,
) -> Result<(), SiftError> {
    unsafe {
        let cursor = &*c.cast::<OrderedCursor>();
        if cursor.slab_cursor != want || !cursor.slab_slot_valid {
            call_eb(|eb| sift_f2as_pg_ord_slab_seek(os, c, want, &mut *eb))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn ord_end_slabs_impl(os: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let ordered = &*os.cast::<OrderedScan>();
        for i in 0..ordered.ncur.max(0) as usize {
            let cursor = &mut *ordered.cur.add(i);
            let ssort = cursor.slab_sort;
            if !ssort.is_null() {
                let res = call_eb(|eb| {
                    sift_f2as_pg_scan_sort_end_pg(
                        ssort,
                        cursor.slab_put,
                        cursor.slab_get,
                        &mut *eb,
                    );
                });
                cursor.slab_sort = ptr::null_mut();
                res?;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn ord_part_cursors_impl(
    os: *mut c_void,
    idx: c_int,
    first: c_int,
    end: c_int,
) -> Result<(), SiftError> {
    unsafe {
        ord_end_slabs_impl(os)?;
        let ordered = &mut *os.cast::<OrderedScan>();
        ordered.mat_valid = false;
        if !ordered.mat_cx.is_null() {
            sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(ordered.mat_cx, eb))?;
        }
        sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(ordered.pcx, eb))?;
        ordered.ncur = 0;
        ordered.nheap = 0;
        ordered.last = -1;
        let s = ordered.s;
        let state = &mut *s.cast::<ScanState>();
        let Some(plan) = crate::views::PlanView::from_raw(ordered.plan.cast()) else {
            return Ok(());
        };
        let iu = idx as usize;
        let (Some(e_ref), Some(list), Some(tv_ref)) =
            (plan.partition(iu), plan.partlist(iu), plan.tail(iu))
        else {
            return Ok(());
        };
        let (part_id, pd_head, l0_head) = (e_ref.part_id, tv_ref.pd_head, tv_ref.l0_head);
        let e = core::ptr::from_ref(e_ref);
        let (tv, mver, keys) = (
            core::ptr::from_ref(tv_ref),
            plan.manifest_version(),
            (&raw mut state.keys).cast::<c_void>(),
        );
        if !sift_f2_entry_overlaps(e.cast(), keys.cast()) {
            return Ok(());
        }
        let cd_flags = if tv_ref.has_col_delta {
            tv_ref.col_delta.flags
        } else {
            0
        };
        let win = sift_f2_time_window_clean_flags(cd_flags, &raw mut state.time);
        let in_window =
            sift_pg_f2_storage::storage::part::prune::sift_f2_entry_meets_time(e.cast(), &win);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ordered.pcx);
        let (rel, snap, staged_px, rc, pcx) = (
            ordered.rel,
            ordered.snap,
            ordered.staged_px,
            ordered.rc,
            ordered.pcx,
        );
        let win_rows = ordered.window_rows as u64;
        let cap = ((end - first + 1).max(1)) as usize;
        ordered.cur = host_alloc_in(pcx, cap * size_of::<OrderedCursor>(), 8, true).cast();
        ordered.heap = host_alloc_in(pcx, cap * size_of::<c_int>(), 4, false).cast();
        call_eb(|eb| crate::leaf::pg::sift_f2as_pg_ord_reg_release(pcx, os, &mut *eb))?;
        let want_slab = first == 0
            && !(&*s.cast::<ScanState>()).survey
            && call_eb(|eb| sift_f2as_pg_slab_wanted(rel.cast(), s, e, tv, &mut *eb))?;
        if in_window || want_slab {
            let px = call_eb(|eb| {
                sift_f2as_pg_pending_head(rel.cast(), part_id, pd_head, snap, staged_px, eb)
            })?;
            let ordered = os.cast::<OrderedScan>();
            let cur_base = (*ordered).cur;
            if want_slab {
                let ncur = (*ordered).ncur;
                let cursor = cur_base.add(ncur as usize);
                ord_cur_init(ordered, cursor, e, ptr::null(), tv, mver, px);
                (*cursor).l0_head = l0_head;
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
                ord_cur_init(ordered, cursor, e, d.cast(), tv, mver, px);
                (*ordered).ncur = ncur + 1;
                let pin = call_eb(|eb| {
                    sift_f2as_pg_pin_open(rel.cast(), d, part_id as u32, true, false, eb)
                })?;
                if pin.is_null() {
                    break;
                }
                let nspans = call_eb(|eb| {
                    sift_f2as_pg_ord_part_open(os, cursor.cast(), pin, d, pcx, &mut *eb)
                })?;
                let cached = nspans > 0
                    && win_rows >= u64::from((*d).nrows)
                    && !rc.is_null()
                    && call_eb(|eb| {
                        rescan_part_ok_impl(
                            rel.cast(),
                            e.cast(),
                            tv.cast(),
                            mver,
                            pin.cast(),
                            rc,
                            (*ordered).schema.cast(),
                            snap,
                            &mut *eb,
                        )
                    })?;
                (*cursor).cached = cached;
                let mut ngran = 0u32;
                let open_ok = nspans > 0
                    && (cached
                        || call_eb(|eb| {
                            crate::leaf::pg::sift_f2as_pg_ord_part_slot_open(
                                os,
                                cursor.cast(),
                                e,
                                tv,
                                mver,
                                &mut *eb,
                            )
                        })?);
                if open_ok {
                    let cursor = &mut *cursor;
                    let items = cursor.spans.items;
                    let span_ends = if nspans > SIFT_F2_MAX_RANGES as i32 {
                        let se = host_alloc_in(pcx, (nspans as usize) * size_of::<u32>(), 4, false)
                            .cast::<u32>();
                        cursor.span_ends = se;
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
                    let state = &mut *s.cast::<ScanState>();
                    cursor.cands = core::mem::replace(&mut state.cands, ptr::null());
                }
                (*cursor).ngran = ngran;
                if ngran == 0 {
                    sift_f2as_pg_pin_slot_detach(
                        (&raw mut (*cursor).pin_slot).cast(),
                        (*cursor).pin.cast(),
                    );
                    (*ordered).ncur = ncur;
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn ord_begin_init_impl(
    scan: *mut sift_abi::HostF2Scan,
    fwd: bool,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let index_scan = &*scan.cast::<IndexScanPrefix>();
        let s = index_scan.opaque;
        let state = &mut *s.cast::<ScanState>();
        let rel = index_scan.index_rel;
        let scx = state.cx;
        let os = host_alloc_in(scx, size_of::<OrderedScan>(), 8, true);
        let ordered = &mut *os.cast::<OrderedScan>();
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scx);
        call_eb(|eb| sift_f2as_pg_scan_count(scan.cast(), eb))?;
        if !state.prepared {
            call_eb(|eb| sift_f2as_pg_scan_prepare_run(scan.cast(), s, eb))?;
        }
        let f = call_eb(|eb| sift_f2as_pg_f2_rel(rel.cast(), eb))?;
        let cr = call_eb(|eb| sift_f2as_pg_col_rel(rel.cast(), false, ptr::null_mut(), eb))?;
        let pcx =
            call_eb(|eb| sift_f2agg_mcxt_create(scx, c"sift f2 ordered partition".as_ptr(), eb))?;
        let rowcx = call_eb(|eb| sift_f2agg_mcxt_create(scx, c"sift f2 ordered row".as_ptr(), eb))?;
        let schema = (*cr.cast::<crate::scan::batch::bridge::CSiftColRelPrefix>())
            .schema
            .cast::<CSiftColSchema>();
        let snap = if !index_scan.snapshot.is_null() {
            index_scan.snapshot
        } else {
            call_eb(|eb| crate::leaf::pg::sift_f2as_pg_active_snap(eb))?
        };
        let relation = &*f;
        let nkey = relation.nkey;
        ordered.s = s;
        ordered.rel = rel;
        ordered.snap = snap.cast();
        ordered.f = f;
        ordered.schema = schema;
        ordered.fwd = fwd;
        ordered.last = -1;
        ordered.nkey = nkey;
        ordered.pcx = pcx;
        ordered.rowcx = rowcx;
        for k in 0..nkey.max(0) as usize {
            let kl = c_int::from(relation.key_cols[k]);
            let sf = u32::from(relation.spec.sort_flags[k]);
            ordered.key_leaf[k] = kl;
            ordered.desc[k] = (sf & SIFT_KEY_DESC) != 0;
            ordered.nulls_first[k] = (sf & SIFT_KEY_NULLS_FIRST) != 0;
            leaf_add_arr(&mut ordered.leaves, &mut ordered.nleaves, kl);
            leaf_add_arr(&mut ordered.all_leaves, &mut ordered.nall_leaves, kl);
        }
        let nret = state.nret.max(0) as usize;
        let itupdesc = state.itupdesc;
        let mut itup_ok = true;
        let mut nret_byval = 0i32;
        for j in 0..nret {
            let att = state.ret_att[j];
            let lf = state.ret_leaf[j];
            let byval = crate::leaf::pg::sift_f2as_pg_tupdesc_byval(itupdesc.cast(), att - 1);
            leaf_add_arr(&mut ordered.all_leaves, &mut ordered.nall_leaves, lf);
            if byval {
                ordered.ret_slot[j] = nret_byval;
                leaf_add_arr(&mut ordered.leaves, &mut ordered.nleaves, lf);
                nret_byval += 1;
            } else {
                ordered.ret_slot[j] = -1;
                leaf_add_arr(&mut ordered.byref_leaves, &mut ordered.nbyref_leaves, lf);
                itup_ok = false;
            }
        }
        ordered.itup_ok = itup_ok;
        ordered.nret_byval = nret_byval;
        if !itup_ok {
            ordered.mat_cx =
                call_eb(|eb| sift_f2agg_mcxt_create(scx, c"sift f2 ordered mat".as_ptr(), eb))?;
        }
        let stride = OFF_ORDROW_RET + (nret_byval as usize) * size_of::<u64>();
        scan.byte_add(sift_pg_base::sys::pg_layout().iscan_itupdesc)
            .cast::<*mut c_void>()
            .write(itupdesc);
        ordered.stride = stride;
        state.sink = sift_f2as_pg_ord_sink_fn();
        state.sink_leaves = ordered.leaves.as_ptr();
        state.nsink_leaves = ordered.nleaves;
        state.sink_maybe = true;
        if !state.possible {
            ordered.ended = true;
        } else {
            let mut staged_px = ptr::null();
            call_eb(|eb| {
                sift_f2as_pg_stage_plan_init(
                    rel.cast(),
                    snap.cast(),
                    scx,
                    &mut staged_px,
                    ptr::null_mut(),
                    eb,
                );
            })?;
            ordered.staged_px = staged_px;
            if !state.compiled {
                call_eb(|eb| crate::leaf::pg::sift_f2as_pg_compile_preds(s, schema, eb))?;
            }
            ordered.rc = call_eb(|eb| rescan_begin_impl(s, f.cast(), schema.cast(), eb))?;
            let (mut plo, mut phi) = (0i32, -1i32);
            let plan =
                call_eb(|eb| sift_f2as_pg_scan_plan_get(rel.cast(), s, &mut plo, &mut phi, eb))?;
            ordered.plan = plan.cast();
            ordered.plo = plo;
            ordered.phi = phi;
            ordered.part = if fwd { plo - 1 } else { phi + 1 };
        }
        Ok(os.cast())
    }
}
pub(crate) use crate::scan::ord_emit::{
    ord_emit_row_impl, ord_sorted_gettuple_impl, scan_sort_end_impl, scan_sort_put_impl,
};
