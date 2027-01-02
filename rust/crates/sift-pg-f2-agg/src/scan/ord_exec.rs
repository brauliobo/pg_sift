use super::layout::{OrderedCursor, OrderedScan, PartPin, ScanState, scan_state};
use super::verdict::CSiftF2RowWin;
use crate::common::call_eb;
use crate::consts::OFF_ORDROW_RET;
use crate::leaf::pg::{
    CF2Batch, sift_f2agg_mcxt_create, sift_f2as_pg_col_rel, sift_f2as_pg_f2_rel, sift_f2as_pg_frontier_scan_span,
    sift_f2as_pg_ord_part_open, sift_f2as_pg_ord_qsort_rows, sift_f2as_pg_ord_scan_slab, sift_f2as_pg_ord_sink_fn,
    sift_f2as_pg_ord_slab_seek, sift_f2as_pg_ord_sort_slot_put, sift_f2as_pg_pending_head, sift_f2as_pg_phase,
    sift_f2as_pg_pin_open, sift_f2as_pg_pin_slot_detach, sift_f2as_pg_scan_count, sift_f2as_pg_scan_plan_get,
    sift_f2as_pg_scan_prepare_run, sift_f2as_pg_scan_sort_end_pg, sift_f2as_pg_slab_wanted,
    sift_f2as_pg_stage_plan_init, sift_f2as_pg_tuplesort_op, sift_f2as_pg_view_datum_idx,
};
use crate::scan::fill::ColRow;
use crate::scan::ord_cursor::{COrdRow, ord_cur_granule, ord_cur_init};
use crate::scan::rescan::{rescan_begin_impl, rescan_granule_impl, rescan_part_ok_impl};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_f2_agg::scan::{OrdWin, push_unique_leaf};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::gateway::repalloc_checked;
use sift_pg_base::pg::mcxt::host_mcxt_reset;
use sift_pg_base::pg::mem::{alloc_typed_in, palloc_aligned_in_checked};
use sift_pg_f2_storage::consts::{SIFT_F2_MAX_RANGES, SIFT_KEY_PRED_GE, SIFT_KEY_PRED_GT, SIFT_KEY_PRED_LT};
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_pg_f2_storage::storage::part::prune::{
    sift_f2_entry_overlaps, sift_f2_part_meets_time, sift_f2_part_overlaps,
};
use sift_pg_f2_storage::storage::part::pull_prune::sift_f2_time_window_clean_flags;
use sift_pg_sys::pg::IndexScanDescData;
#[inline]
fn leaf_add_arr(leaves: &mut [c_int], nleaves: &mut c_int, leaf: c_int) {
    let mut n = *nleaves as usize;
    push_unique_leaf(leaves, &mut n, leaf);
    *nleaves = n as i32;
}
pub(crate) fn ord_sink_impl(cursor: &mut OrderedCursor, b_ptr: &CF2Batch) -> Result<(), SiftError> {
    unsafe {
        let os = cursor.os;
        let ordered = &*os.cast::<OrderedScan>();
        let b = b_ptr;
        let bv = crate::views::ScanBatchView::from_cf2(b, 0);
        let state = ScanState::of(&*ordered.s.cast());
        let (sort_ptr, slab_sorting) = (state.sort.get(), cursor.slab_sorting);
        let to_sort = !sort_ptr.is_null() || slab_sorting;
        let masks = bv.live().iter().zip(bv.maybe());
        let nlive = if to_sort {
            1
        } else {
            cursor.nrows + masks.clone().map(|(&a, &b)| (a | b).count_ones() as i32).sum::<c_int>()
        };
        let stride = ordered.stride;
        if nlive > cursor.cap {
            let old_rows = cursor.rows;
            let bytes = (nlive as usize) * stride;
            cursor.rows = if old_rows.is_null() {
                palloc_aligned_in_checked(ordered.pcx, bytes, 8, false)?
            } else {
                repalloc_checked(old_rows.cast(), bytes)?
            }
            .cast();
            cursor.cap = nlive;
        }
        let rows_base = cursor.rows;
        let nkey = ordered.nkey.max(0) as usize;
        let nrowcmp = state.nrowcmp.get().max(0) as usize;
        let nret = state.nret.get().max(0) as usize;
        let schema = &*ordered.schema;
        let views = sift_pg_base::guard::opt_slice(b.views, schema.ncols());
        for (w, (&live_word, &maybe_word)) in masks.enumerate() {
            let mut bits = live_word | maybe_word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = w * 64 + bit;
                let idx = cursor.nrows;
                cursor.nrows = idx + 1;
                let row_bytes = &mut opt_slice_mut(rows_base, (idx as usize + 1) * stride)[(idx as usize) * stride..];
                let o_ptr = row_bytes.as_mut_ptr();
                let o = &mut *o_ptr.cast::<COrdRow>();
                o.tid = bv.tid(r).unwrap_or(0);
                let mb = (maybe_word >> (r & 63)) & 1;
                o.maybe = u8::from(mb != 0 || state.recheck_all.get());
                o.row_idx = r as u32;
                o.knull = 0;
                o.retnull = 0;
                for k in 0..nkey {
                    let row = ColRow::at(&views[ordered.key_leaf[k] as usize], r, 0);
                    o.key[k] = row.i;
                    o.knull |= u8::from(row.isnull) << k;
                }
                let mut acc = true;
                for j in 0..nrowcmp {
                    if !acc {
                        break;
                    }
                    let rb = &*state.rowcmp[j].as_ptr();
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
                    let res = sift_f2as_pg_ord_sort_slot_put(ordered, cursor, false, &*o_ptr.cast(), &*b_ptr, r as i32);
                    cursor.nrows = 0;
                    res?;
                    continue;
                }
                if slab_sorting {
                    let res = sift_f2as_pg_ord_sort_slot_put(ordered, cursor, true, &*o_ptr.cast(), &*b_ptr, r as i32);
                    cursor.slab_nrows += 1;
                    cursor.nrows = 0;
                    res?;
                    continue;
                }
                let cols = schema.cols();
                let ret_cap = stride.saturating_sub(OFF_ORDROW_RET) / size_of::<u64>();
                let ret_arr = opt_slice_mut(row_bytes[OFF_ORDROW_RET..].as_mut_ptr().cast::<u64>(), ret_cap);
                for j in 0..nret {
                    let slot = ordered.ret_slot[j];
                    if slot >= 0 {
                        let lf = state.ret_leaf[j].get() as usize;
                        let att = state.ret_att[j].get();
                        let ok = call_eb(|eb| {
                            sift_f2as_pg_view_datum_idx(
                                &cols[lf],
                                &views[lf],
                                r as i32,
                                &mut ret_arr[slot as usize],
                                &*state.itupdesc.get().cast(),
                                att - 1,
                                eb,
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
pub(crate) fn ord_cur_load_impl(
    ordered: &mut OrderedScan,
    idx: usize,
    gi: u32,
    lo: u16,
    hi: u16,
    keep: c_int,
    fwd: bool,
) -> Result<(), SiftError> {
    unsafe {
        let os = ptr::from_mut(ordered).cast::<c_void>();
        let cursor = &mut opt_slice_mut(ordered.cur, ordered.ncur as usize)[idx];
        let c = ptr::from_mut(cursor).cast::<c_void>();
        let s = ordered.s.cast::<sift_abi::HostF2Scan>();
        let state = ScanState::of(&*s.cast());
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(state.cx.get());
        cursor.nrows = 0;
        cursor.win = OrdWin { gi, lo, hi };
        cursor.loaded = true;
        state.sink_arg.set(c);
        state.part.set(cursor.d);
        let Some(pin) = PartPin::new(cursor.pin) else {
            let win_rows = ordered.window_rows as u64;
            let use_slab_sort = state.sort.get().is_null()
                && (!ordered.itup_ok || (!cursor.tv.is_null() && (*cursor.tv).l0_rows > win_rows));
            let scan_slab = || {
                call_eb(|eb| {
                    sift_f2as_pg_ord_scan_slab(
                        &*ordered.rel.cast(),
                        &mut *s,
                        &*ordered.f,
                        &*ordered.schema,
                        &*cursor.e,
                        cursor.l0_head,
                        cursor.px.as_ref(),
                        ordered.snap.as_ref(),
                        eb,
                    );
                })
            };
            if use_slab_sort {
                cursor.slab_sorting = true;
                cursor.slab_fwd = fwd;
                cursor.slab_nrows = 0;
                cursor.slab_pos = 0;
                cursor.slab_cursor = -1;
                cursor.slab_slot_valid = false;
                if !ordered.itup_ok {
                    state.sink_leaves.set(ordered.all_leaves.as_ptr());
                    state.nsink_leaves.set(ordered.nall_leaves);
                }
                let scan_res = scan_slab();
                state.sink_leaves.set(ordered.leaves.as_ptr());
                state.nsink_leaves.set(ordered.nleaves);
                cursor.slab_sorting = false;
                scan_res?;
                if !cursor.slab_sort.is_null() {
                    call_eb(|eb| sift_f2as_pg_tuplesort_op(&mut *cursor.slab_sort, 0, eb))?;
                }
            } else {
                scan_slab()?;
                if state.sort.get().is_null() && cursor.nrows > 1 {
                    sift_f2as_pg_ord_qsort_rows(
                        opt_slice_mut(cursor.rows, cursor.nrows as usize),
                        ordered.stride,
                        &mut *os.cast::<OrderedScan>(),
                    );
                }
            }
            return Ok(());
        };
        if cursor.cached {
            let g = ord_cur_granule(cursor, gi);
            rescan_granule_impl(
                &*ordered.rel.cast(),
                &*s,
                ordered.rc.as_mut().ok_or_else(|| SiftError::invariant("missing ordered rescan cache"))?.as_mut(),
                &*ordered.schema.cast(),
                pin,
                cursor.tv.as_ref(),
                cursor.manifest_ver,
                g,
                cursor.px.as_ref(),
                ordered.snap.as_ref(),
            )?;
        } else {
            let g = ord_cur_granule(cursor, gi);
            let pp = (&raw mut cursor.pcx_pp).cast::<c_void>();
            state.cands.set(cursor.cands);
            state.rowwin.set(CSiftF2RowWin { lo, hi, keep: keep as u16, fwd, end: if fwd { hi } else { lo } });
            call_eb(|eb| {
                sift_f2as_pg_frontier_scan_span(
                    ordered.rel.cast(),
                    s,
                    ordered.schema.cast(),
                    pin.as_ptr().cast(),
                    pp,
                    g,
                    g + 1,
                    cursor.px,
                    ordered.snap,
                    eb,
                );
            })?;
            if fwd {
                cursor.win.hi = state.rowwin.get().end;
            } else {
                cursor.win.lo = state.rowwin.get().end;
            }
            state.rowwin.set(CSiftF2RowWin::default());
            state.cands.set(ptr::null());
        }
        Ok(())
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) ord_slab_restore_impl(cursor: &mut OrderedCursor, slab_cursor: i64) -> Result<(), SiftError> => {
        let (op, next) = if slab_cursor >= 0 { (3, slab_cursor) } else { (1, -1) };
        call_eb(|eb| sift_f2as_pg_tuplesort_op(&mut *cursor.slab_sort, op, eb))?;
        cursor.slab_cursor = next;
        Ok(())
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) ord_slab_seek_impl(ordered: &mut OrderedScan, idx: usize, want: i64) -> Result<(), SiftError> => {
        let cursor = &mut opt_slice_mut(ordered.cur, idx + 1)[idx];
        if cursor.slab_cursor != want || !cursor.slab_slot_valid {
            sift_f2as_pg_ord_slab_seek(ordered, cursor, want)?;
        }
        Ok(())
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) ord_end_slabs_impl(ordered: &mut OrderedScan) -> Result<(), SiftError> => {
        for cursor in ordered.cursors_mut() {
            let ssort = cursor.slab_sort;
            if !ssort.is_null() {
                let res = call_eb(|eb| {
                    sift_f2as_pg_scan_sort_end_pg(
                        &mut *ssort,
                        cursor.slab_put.cast::<u8>().as_mut(),
                        cursor.slab_get.cast::<u8>().as_mut(),
                        eb,
                    );
                });
                cursor.slab_sort = ptr::null_mut();
                res?;
            }
        }
        Ok(())
    };
}
pub(crate) fn ord_part_cursors_impl(
    ordered: &mut OrderedScan,
    idx: c_int,
    first: c_int,
    end: c_int,
) -> Result<(), SiftError> {
    unsafe {
        ord_end_slabs_impl(ordered)?;
        let os = ptr::from_mut(ordered).cast::<c_void>();
        ordered.mat_valid = false;
        if !ordered.mat_cx.is_null() {
            host_mcxt_reset(ordered.mat_cx)?;
        }
        host_mcxt_reset(ordered.pcx)?;
        ordered.ncur = 0;
        ordered.nheap = 0;
        ordered.last = -1;
        let s = ordered.s;
        let state = ScanState::of(&*s.cast());
        let Some(plan) = crate::views::PlanView::from_optional(
            ordered.plan.cast::<crate::preagg::core::abi::CSiftPlanSnapshot>().as_ref(),
        ) else {
            return Ok(());
        };
        let iu = idx as usize;
        let (Some(e_ref), Some(tv_ref)) = (plan.partition(iu), plan.tail(iu)) else {
            return Ok(());
        };
        let (part_id, pd_head, l0_head) = (e_ref.part_id, tv_ref.pd_head, tv_ref.l0_head);
        let e = core::ptr::from_ref(e_ref);
        let (tv, mver, keys) =
            (core::ptr::from_ref(tv_ref), plan.manifest_version(), state.keys.as_ptr().cast::<c_void>());
        if !sift_f2_entry_overlaps(e_ref, &*keys.cast()) {
            return Ok(());
        }
        let cd_flags = if tv_ref.has_col_delta { tv_ref.col_delta.flags } else { 0 };
        let win = sift_f2_time_window_clean_flags(cd_flags, &*state.time.as_ptr());
        let in_window = sift_pg_f2_storage::storage::part::prune::sift_f2_entry_meets_time(e.cast(), &win);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ordered.pcx);
        let (rel, snap, staged_px, rc, pcx) = (ordered.rel, ordered.snap, ordered.staged_px, ordered.rc, ordered.pcx);
        let win_rows = ordered.window_rows as u64;
        let cap = ((end - first + 1).max(1)) as usize;
        ordered.cur = alloc_typed_in::<OrderedCursor>(pcx, cap, true)?.cast();
        ordered.heap = alloc_typed_in::<c_int>(pcx, cap, false)?.cast();
        call_eb(|eb| crate::leaf::pg::sift_f2as_pg_ord_reg_release(pcx.as_mut(), &mut *os.cast::<OrderedScan>(), eb))?;
        let want_slab = first == 0
            && !state.survey.get()
            && call_eb(|eb| sift_f2as_pg_slab_wanted(&*rel.cast(), &*s, &*e, &*tv, eb))?;
        if in_window || want_slab {
            let px = call_eb(|eb| sift_f2as_pg_pending_head(rel.cast(), part_id, pd_head, snap, staged_px, eb))?;
            let ordered = os.cast::<OrderedScan>();
            let cur_base = (*ordered).cur;
            if want_slab {
                let ncur = (*ordered).ncur;
                let cursor = ptr::from_mut(&mut opt_slice_mut(cur_base, ncur as usize + 1)[ncur as usize]);
                ord_cur_init(&mut *ordered, &mut *cursor, e_ref, None, tv_ref, mver, px.as_ref());
                (*cursor).l0_head = l0_head;
                (*ordered).ncur = ncur + 1;
            }
            let count = (end - first) as usize;
            let descs_ptr = alloc_typed_in::<CSiftPartDesc>(pcx, count.max(1), false)?;
            let descs_sl = sift_pg_base::guard::opt_slice_mut(descs_ptr, count);
            let mut at = 0;
            let _ = plan.visit_parts(&*rel.cast::<sift_abi::HostRel>(), iu, |d| {
                if at >= end {
                    return core::ops::ControlFlow::Break(());
                }
                if at >= first {
                    descs_sl[(at - first) as usize] = *d;
                }
                at += 1;
                core::ops::ControlFlow::Continue(())
            })?;
            if at < end {
                return Err(SiftError::invariant("ordered scan exceeds partition part count"));
            }
            for d_ref in descs_sl.iter_mut() {
                let d = ptr::from_mut(d_ref);
                if !in_window
                    || !sift_f2_part_overlaps(d.cast(), keys.cast())
                    || !sift_f2_part_meets_time(d.cast(), &win)
                {
                    continue;
                }
                let ncur = (*ordered).ncur;
                let cursor = ptr::from_mut(&mut opt_slice_mut(cur_base, ncur as usize + 1)[ncur as usize]);
                ord_cur_init(&mut *ordered, &mut *cursor, e_ref, Some(&*d.cast()), tv_ref, mver, px.as_ref());
                (*ordered).ncur = ncur + 1;
                let pin = call_eb(|eb| sift_f2as_pg_pin_open(rel.cast(), d, part_id as u32, true, false, eb))?;
                let Some(pin) = PartPin::new(pin) else { break };
                let nspans = call_eb(|eb| {
                    sift_f2as_pg_ord_part_open(&*os.cast(), &mut *cursor, &mut *pin.as_ptr(), &*d, pcx.as_mut(), eb)
                })?;
                let cached = nspans > 0
                    && win_rows >= u64::from((*d).nrows)
                    && rc.is_some()
                    && rescan_part_ok_impl(
                        &*rel.cast(),
                        &*e.cast(),
                        Some(tv_ref),
                        mver,
                        pin,
                        rc.map(|p| p.as_ref()),
                        (*ordered).schema.cast::<sift_pg_table::col::api::SiftColSchema>().as_ref(),
                        snap.as_ref(),
                    )?;
                (*cursor).cached = cached;
                let mut ngran = 0u32;
                let open_ok = nspans > 0
                    && (cached
                        || call_eb(|eb| {
                            crate::leaf::pg::sift_f2as_pg_ord_part_slot_open(
                                &*os.cast(),
                                &mut *cursor,
                                &*e,
                                &*tv,
                                mver,
                                eb,
                            )
                        })?);
                if open_ok {
                    let cursor = &mut *cursor;
                    let items = cursor.spans.items;
                    let span_ends = if nspans > SIFT_F2_MAX_RANGES as i32 {
                        let se = alloc_typed_in::<u32>(pcx, nspans as usize, false)?;
                        cursor.span_ends = se;
                        sift_pg_base::guard::opt_slice_mut(se, nspans as usize)
                    } else {
                        &mut []
                    };
                    for (i, &sp) in sift_pg_base::guard::opt_slice(items, nspans as usize).iter().enumerate() {
                        ngran += sp[1] - sp[0];
                        if let Some(slot) = span_ends.get_mut(i) {
                            *slot = ngran;
                        }
                    }
                    cursor.cands = state.cands.replace(ptr::null());
                }
                (*cursor).ngran = ngran;
                if ngran == 0 {
                    sift_f2as_pg_pin_slot_detach(
                        Some(&mut *(&raw mut (*cursor).pin_slot).cast()),
                        &mut *(*cursor).pin.cast(),
                    );
                    cursor.write_bytes(0, 1);
                    (*ordered).ncur = ncur;
                }
            }
        }
        Ok(())
    }
}
pub(crate) fn ord_begin_init_impl(
    scan: &sift_abi::HostF2Scan,
    fwd: bool,
) -> Result<ptr::NonNull<OrderedScan>, SiftError> {
    unsafe {
        let index_scan = &*scan.as_ptr().cast::<IndexScanDescData>();
        let state = scan_state(&*scan.as_ptr().cast());
        let rel = index_scan.indexRelation;
        let scx = state.cx.get();
        let os = alloc_typed_in::<OrderedScan>(scx, 1, true)?;
        let ordered = &mut *os.cast::<OrderedScan>();
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scx);
        call_eb(|eb| sift_f2as_pg_scan_count(&*scan.as_ptr().cast(), eb))?;
        if !state.prepared.get() {
            call_eb(|eb| sift_f2as_pg_scan_prepare_run(&*scan.as_ptr().cast(), &*state.host().as_ptr(), eb))?;
        }
        let f = call_eb(|eb| sift_f2as_pg_f2_rel(rel.cast(), eb))?;
        let cr = call_eb(|eb| sift_f2as_pg_col_rel(rel.cast(), false, ptr::null_mut(), eb))?;
        let pcx = call_eb(|eb| sift_f2agg_mcxt_create(scx, c"sift f2 ordered partition".as_ptr(), eb))?;
        let rowcx = call_eb(|eb| sift_f2agg_mcxt_create(scx, c"sift f2 ordered row".as_ptr(), eb))?;
        let schema = (*cr.cast::<crate::scan::batch::bridge::CSiftColRelPrefix>()).schema.cast::<CSiftColSchema>();
        let snap = if !index_scan.xs_snapshot.is_null() {
            index_scan.xs_snapshot.cast()
        } else {
            call_eb(|eb| crate::leaf::pg::sift_f2as_pg_active_snap(eb))?
        };
        let relation = &*f;
        let nkey = relation.nkey() as c_int;
        ordered.s = state.host().as_ptr().cast();
        ordered.rel = rel.cast();
        ordered.snap = snap.cast();
        ordered.f = f;
        ordered.schema = schema;
        ordered.fwd = fwd;
        ordered.last = -1;
        ordered.nkey = nkey;
        ordered.pcx = pcx;
        ordered.rowcx = rowcx;
        for k in 0..nkey.max(0) as usize {
            let kl = c_int::from(relation.key_cols()[k]);
            let sf = u32::from(relation.spec.sort_flags[k]);
            ordered.key_leaf[k] = kl;
            ordered.desc[k] = (sf & SIFT_KEY_DESC) != 0;
            ordered.nulls_first[k] = (sf & SIFT_KEY_NULLS_FIRST) != 0;
            leaf_add_arr(&mut ordered.leaves, &mut ordered.nleaves, kl);
            leaf_add_arr(&mut ordered.all_leaves, &mut ordered.nall_leaves, kl);
        }
        let nret = state.nret.get().max(0) as usize;
        let itupdesc = state.itupdesc.get();
        let mut itup_ok = true;
        let mut nret_byval = 0i32;
        for j in 0..nret {
            let att = state.ret_att[j].get();
            let lf = state.ret_leaf[j].get();
            let byval = crate::leaf::pg::sift_f2as_pg_tupdesc_byval(&*itupdesc.cast(), att - 1);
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
            ordered.mat_cx = call_eb(|eb| sift_f2agg_mcxt_create(scx, c"sift f2 ordered mat".as_ptr(), eb))?;
        }
        let stride = OFF_ORDROW_RET + (nret_byval as usize) * size_of::<u64>();
        scan.as_ptr().byte_add(sift_pg_base::sys::pg_layout().iscan_itupdesc).cast::<*mut c_void>().write(itupdesc);
        ordered.stride = stride;
        state.sink.set(sift_f2as_pg_ord_sink_fn());
        state.sink_leaves.set(ordered.leaves.as_ptr());
        state.nsink_leaves.set(ordered.nleaves);
        state.sink_maybe.set(true);
        if !state.possible.get() {
            ordered.ended = true;
        } else {
            let mut staged_px = ptr::null();
            call_eb(|eb| {
                sift_f2as_pg_stage_plan_init(rel.cast(), snap.cast(), scx, &mut staged_px, ptr::null_mut(), eb);
            })?;
            ordered.staged_px = staged_px;
            if !state.compiled.get() {
                call_eb(|eb| crate::leaf::pg::sift_f2as_pg_compile_preds(&mut *state.host().as_ptr(), &*schema, eb))?;
            }
            ordered.rc =
                rescan_begin_impl(state, relation, schema.cast::<sift_pg_table::col::api::SiftColSchema>().as_ref())?;
            let (mut plo, mut phi) = (0i32, -1i32);
            let plan = call_eb(|eb| {
                sift_f2as_pg_scan_plan_get(&*rel.cast(), &mut *state.host().as_ptr(), &mut plo, &mut phi, eb)
            })?;
            ordered.plan = plan.cast();
            ordered.plo = plo;
            ordered.phi = phi;
            ordered.part = if fwd { plo - 1 } else { phi + 1 };
        }
        Ok(ptr::NonNull::from(ordered))
    }
}
pub(crate) use crate::scan::ord_emit::{
    ord_emit_row_impl, ord_sorted_gettuple_impl, scan_sort_end_impl, scan_sort_put_impl,
};
