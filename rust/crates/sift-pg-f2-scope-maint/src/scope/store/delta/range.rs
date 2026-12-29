use crate::f2::cube::abi::SiftScopeEditC;
use crate::f2::cube::overlay::sift_scope_edit_free;
use crate::pg::externs::sift_f2_invalidator_register;
use crate::scope::store::added_rt::{EmDayMemoKey, ExtraDsets, sift_f2b_hook_delta_em_scope_key};
use crate::scope::store::caches::{CSiftScopeSpan, sift_cache_limit_bytes};
use crate::scope::store::delta::rt::{
    sift_f2b_hook_delta_dset_cand_ids, sift_f2b_hook_delta_em_day_presence,
    sift_f2b_hook_delta_find_root_ord, sift_f2b_hook_delta_range_classify_edits,
    sift_f2b_hook_delta_range_meta_info, sift_f2b_hook_delta_range_patch_edits,
    sift_f2b_hook_delta_read_period_cube,
};
use crate::scope::store::delta::serve::{
    CSiftScopeQueryNeeds, CubeBuf, fold_into, key_cube_impl, query_need_mask, range_bounds,
    range_cube_dims, sift_f2b_hook_delta_added_cube_span, sift_f2b_hook_delta_take_out,
    sift_f2b_hook_scube_flatten_leaves, slice_cube_impl,
};
use crate::scope::store::hot_cache::CSiftScopeNeedMask;
use crate::scope::store::over::core::{CSiftMeasMask, sift_f2b_hook_scube_free};
use crate::scope::store::over::dv::{
    SIFT_GONE_ABORT, SIFT_GONE_MANY, SIFT_GONE_ROWS, sift_f2b_hook_sc_parts,
    sift_f2b_hook_scube_row_count, sift_rs_f2b_gone_span_cube,
};
use crate::scope::store::query_rt::sift_f2b_hook_scube_dset_append;
use crate::scope::store::status_to_err;
use crate::scope::store::unnamed::{sift_scope_xs, xs_on};
use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostScope, SiftErrBuf, SiftStatus};
use sift_f2_cube::em_memo::{EmDayPresenceMemo, EmDayPresenceVal};
use sift_f2_scope_store::delta_plan::{
    RangeDayBounds, RangePeriodStep, decompose_range_periods, distinct_candidate_month_range,
};
const EM_DAY_MEMO_SLOTS: usize = 4;

struct EmDayMemoSlot {
    key: Option<EmDayMemoKey>,
    relhash: u32,
    last_use: u64,
    memo: EmDayPresenceMemo,
}

impl EmDayMemoSlot {
    const fn new() -> Self {
        Self {
            key: None,
            relhash: 0,
            last_use: 0,
            memo: EmDayPresenceMemo::new(),
        }
    }

    fn clear(&mut self) {
        self.memo.clear();
        self.key = None;
        self.relhash = 0;
        self.last_use = 0;
    }
}

struct EmDayMemoCache {
    registered: bool,
    tick: u64,
    slots: [EmDayMemoSlot; EM_DAY_MEMO_SLOTS],
}

impl EmDayMemoCache {
    const fn new() -> Self {
        Self {
            registered: false,
            tick: 0,
            slots: [
                EmDayMemoSlot::new(),
                EmDayMemoSlot::new(),
                EmDayMemoSlot::new(),
                EmDayMemoSlot::new(),
            ],
        }
    }

    fn select_slot(&mut self, key: EmDayMemoKey, relhash: u32) -> usize {
        self.tick = self.tick.wrapping_add(1);
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.key == Some(key) {
                slot.last_use = self.tick;
                return i;
            }
        }
        let mut victim = 0usize;
        let mut best_use = u64::MAX;
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.key.is_none() {
                victim = i;
                break;
            }
            if slot.last_use < best_use {
                best_use = slot.last_use;
                victim = i;
            }
        }
        let slot = &mut self.slots[victim];
        slot.memo.clear();
        slot.key = Some(key);
        slot.relhash = relhash;
        slot.last_use = self.tick;
        victim
    }

    fn invalidate(&mut self, hashvalue: u32) {
        for slot in &mut self.slots {
            if slot.key.is_some()
                && (hashvalue == 0 || slot.relhash == 0 || slot.relhash == hashvalue)
            {
                slot.clear();
            }
        }
    }

    fn clear_all(&mut self) {
        for slot in &mut self.slots {
            if slot.key.is_some() {
                slot.clear();
            }
        }
    }
}

sift_pg_base::pg_backend_local! {
    static EM_DAY_MEMO: RefCell<EmDayMemoCache> = const { RefCell::new(EmDayMemoCache::new()) };
}

unsafe extern "C" fn em_day_memo_invalidate_cb(hashvalue: u32) {
    crate::ffi_catch_or!((), {
        EM_DAY_MEMO.with(|cache| {
            cache.borrow_mut().invalidate(hashvalue);
        });
    });
}

fn ensure_em_day_memo_registered() {
    let need = EM_DAY_MEMO.with(|cache| {
        let mut c = cache.borrow_mut();
        if c.registered {
            false
        } else {
            c.registered = true;
            true
        }
    });
    if need {
        unsafe { sift_f2_invalidator_register(em_day_memo_invalidate_cb) };
    }
}
struct RangeEditGuard(SiftScopeEditC);
impl Drop for RangeEditGuard {
    fn drop(&mut self) {
        unsafe { sift_scope_edit_free(&mut self.0) };
    }
}
fn range_fill_dsets(
    sc: *mut HostScope,
    root_buf: *const c_void,
    found_root: bool,
    key_ord: u32,
    has_excl: bool,
    unfiltered_excl: bool,
    w_dlo: i32,
    w_dhi: i32,
    removed: &[i64],
    out: *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if !found_root {
            return Ok(false);
        }
        let dneed = CSiftScopeNeedMask {
            dset_mask: 1,
            distinct: true,
            ..CSiftScopeNeedMask::default()
        };
        let mut cand = CubeBuf::default();
        let mut have_cand = false;
        let mut eb = SiftErrBuf::default();
        let (mo_lo, mo_hi) = distinct_candidate_month_range(w_dlo, w_dhi);
        let st = crate::status_of(
            &mut eb,
            sift_f2b_hook_delta_read_period_cube(
                sc.cast(),
                3,
                root_buf.cast(),
                key_ord,
                mo_lo,
                mo_hi,
                dneed,
                unfiltered_excl,
                has_excl,
                cand.as_mut_ptr().cast(),
                &mut have_cand,
            ),
        );
        if st != SiftStatus::Ok {
            if have_cand {
                sift_f2b_hook_scube_free(cand.as_mut_ptr());
            }
            status_to_err(st, &eb)?;
        }
        if !have_cand {
            return Ok(false);
        }
        let mut ids = ptr::null();
        let mut nent = 0u32;
        let mut d1m = -1i32;
        let mut cand_ok = false;
        sift_f2b_hook_delta_dset_cand_ids(
            sc.cast(),
            (cand.as_ptr()).cast(),
            out.cast(),
            &mut ids,
            &mut nent,
            &mut d1m,
            &mut cand_ok,
        );
        if !cand_ok {
            sift_f2b_hook_scube_free(cand.as_mut_ptr());
            return Ok(false);
        }
        let meas_mask = if d1m >= 0 {
            CSiftMeasMask::bit(d1m as u32)
        } else {
            CSiftMeasMask::ZERO
        };
        let use_memo = sift_cache_limit_bytes() > 0;
        let memo_ctx = if use_memo {
            ensure_em_day_memo_registered();
            let (memo_key, relhash) = sift_f2b_hook_delta_em_scope_key(
                sc.cast(),
                w_dlo,
                w_dhi,
                unfiltered_excl,
                meas_mask,
            );
            let slot_idx =
                EM_DAY_MEMO.with(|cache| cache.borrow_mut().select_slot(memo_key, relhash));
            Some((slot_idx, memo_key))
        } else {
            EM_DAY_MEMO.with(|cache| cache.borrow_mut().clear_all());
            None
        };
        for ei in 0..(nent as usize) {
            let ci = crate::c::sift_host_check_interrupts(&mut eb);
            if ci != SiftStatus::Ok {
                sift_f2b_hook_scube_free(cand.as_mut_ptr());
                status_to_err(ci, &eb)?;
            }
            let ent_id = *ids.add(ei);
            if !removed.is_empty() && removed.binary_search(&ent_id).is_ok() {
                continue;
            }
            let (mut any_row, mut unknown) = (false, false);
            let (mut present, mut skip) = (CSiftMeasMask::ZERO, CSiftMeasMask::ZERO);
            let cached = memo_ctx.and_then(|(slot_idx, memo_key)| {
                EM_DAY_MEMO.with(|cache| {
                    let mut c = cache.borrow_mut();
                    let slot = &mut c.slots[slot_idx];
                    if slot.key == Some(memo_key) {
                        slot.memo.get(ent_id)
                    } else {
                        None
                    }
                })
            });
            if let Some(v) = cached {
                any_row = v.any_row;
                unknown = v.unknown;
                present.w = v.present;
                skip.w = v.skip;
            } else {
                let stp = crate::status_of(
                    &mut eb,
                    sift_f2b_hook_delta_em_day_presence(
                        sc.cast(),
                        ent_id,
                        w_dlo,
                        w_dhi,
                        unfiltered_excl,
                        meas_mask,
                        &mut any_row,
                        &mut present,
                        &mut skip,
                        &mut unknown,
                    ),
                );
                if stp != SiftStatus::Ok {
                    sift_f2b_hook_scube_free(cand.as_mut_ptr());
                    status_to_err(stp, &eb)?;
                }
                if let Some((slot_idx, memo_key)) = memo_ctx {
                    let val = EmDayPresenceVal {
                        any_row,
                        unknown,
                        present: present.w,
                        skip: skip.w,
                    };
                    EM_DAY_MEMO.with(|cache| {
                        let mut c = cache.borrow_mut();
                        let slot = &mut c.slots[slot_idx];
                        if slot.key == Some(memo_key) {
                            slot.memo.insert(ent_id, val);
                        }
                    });
                }
            }
            if unknown || skip.and(meas_mask).any() {
                sift_f2b_hook_scube_free(cand.as_mut_ptr());
                return Ok(false);
            }
            if any_row {
                let sta0 =
                    crate::status_of(&mut eb, sift_f2b_hook_scube_dset_append(out, 0, ent_id));
                if sta0 != SiftStatus::Ok {
                    sift_f2b_hook_scube_free(cand.as_mut_ptr());
                    status_to_err(sta0, &eb)?;
                }
                if d1m >= 0 && present.test(d1m as u32) {
                    let sta1 =
                        crate::status_of(&mut eb, sift_f2b_hook_scube_dset_append(out, 1, ent_id));
                    if sta1 != SiftStatus::Ok {
                        sift_f2b_hook_scube_free(cand.as_mut_ptr());
                        status_to_err(sta1, &eb)?;
                    }
                }
            }
        }
        sift_f2b_hook_scube_free(cand.as_mut_ptr());
        Ok(true)
    }
}
pub(crate) fn fold_checked(
    out: *mut c_void,
    have: &mut bool,
    res: Result<(), sift_host::SiftError>,
    has: bool,
    src: &mut CubeBuf,
) -> Result<(), sift_host::SiftError> {
    if let Err(e) = res {
        if *have {
            unsafe { sift_f2b_hook_scube_free(out) };
        }
        return Err(e);
    }
    if has {
        fold_into(out.cast(), have, src)?;
    }
    Ok(())
}
pub(crate) fn range_cube_impl(
    sc: *mut HostScope,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    ranged: bool,
    has_lo: bool,
    hi_max: bool,
    lo: i64,
    hi: i64,
    out: *mut c_void,
    served: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut unfiltered_excl = false;
        let mut time_leaf = -1i32;
        let mut has_dayblocks = false;
        let mut want_dist_days_elig = false;
        let mut nchanged = 0u32;
        let mut need_summary_excl = false;
        let mut any_dirty = false;
        let mut has_l2_year = false;
        let mut has_excl = false;
        let mut has_added_cb = false;
        sift_f2b_hook_delta_range_meta_info(
            sc.cast(),
            &mut unfiltered_excl,
            &mut time_leaf,
            &mut has_dayblocks,
            &mut want_dist_days_elig,
            &mut nchanged,
            &mut need_summary_excl,
            &mut any_dirty,
            &mut has_l2_year,
            &mut has_excl,
            &mut has_added_cb,
        );
        let mut qq = *q;
        qq.unfiltered_excl = unfiltered_excl;
        if !ranged {
            let mut exact = true;
            let res = key_cube_impl(sc, key, &qq, out, &mut exact)?;
            *served = exact;
            return Ok(res);
        }
        if q.has_need && q.need.dim_mask != 0 {
            if q.distinct || time_leaf < 0 {
                *served = false;
                return Ok(false);
            }
            return range_cube_dims(sc, key, qq, has_lo, hi_max, lo, hi, out, served);
        }
        let want_dist_days = q.distinct && want_dist_days_elig;
        if (q.distinct && !want_dist_days)
            || need_summary_excl
            || time_leaf < 0
            || !has_dayblocks
        {
            if xs_on() {
                let xs = sift_scope_xs.as_ptr();
                if (*xs).range_why.is_null() {
                    (*xs).range_why = if q.distinct {
                        c"distinct".as_ptr()
                    } else if need_summary_excl {
                        c"null_filter".as_ptr()
                    } else {
                        c"no_dayblocks".as_ptr()
                    };
                }
            }
            *served = false;
            return Ok(false);
        }
        let mut root_buf = [0u64; 16];
        let (found_root, key_ord) =
            sift_pg_base::guard::host_out((false, 0u32), |(found_root, key_ord), eb| {
                crate::status_of(
                    eb,
                    sift_f2b_hook_delta_find_root_ord(
                        sc.cast(),
                        key,
                        found_root,
                        key_ord,
                        root_buf.as_mut_ptr().cast(),
                    ),
                )
            })?;
        let mut edit_guard = RangeEditGuard(SiftScopeEditC::default());
        if nchanged > 0 {
            let mut can_range = false;
            sift_f2b_hook_delta_range_classify_edits(
                sc.cast(),
                key,
                found_root,
                root_buf.as_ptr().cast(),
                any_dirty,
                &mut edit_guard.0,
                &mut can_range,
            )?;
            if !can_range {
                if xs_on() {
                    let xs = sift_scope_xs.as_ptr();
                    if (*xs).range_why.is_null() {
                        (*xs).range_why = c"changed_pairs".as_ptr();
                    }
                }
                *served = false;
                return Ok(false);
            }
        }
        let (mut c_lo, mut c_hi) = (lo, hi);
        if !range_bounds(
            sc, key, qq, has_lo, hi_max, false, &mut c_lo, &mut c_hi, served,
        )? {
            return Ok(false);
        }
        let bounds = RangeDayBounds::from_timestamps(c_lo, c_hi);
        let RangeDayBounds {
            w_dlo,
            w_dhi,
            whole_lo,
            whole_hi,
            ..
        } = bounds;
        if want_dist_days && !bounds.is_whole_days() {
            if xs_on() {
                {
                    let xs = sift_scope_xs.as_ptr();
                    if (*xs).range_why.is_null() {
                        (*xs).range_why = c"distinct".as_ptr();
                    }
                }
            }
            *served = false;
            return Ok(false);
        }
        let mut have = false;
        let mut have_base = false;
        let mut extra_dsets = ExtraDsets::default();
        if w_dlo <= w_dhi {
            if found_root {
                let mut mqq = qq;
                if want_dist_days {
                    mqq.distinct = false;
                    mqq.need.distinct = false;
                    mqq.need.dset_mask = 0;
                }
                let need = query_need_mask(&mqq);
                for step in decompose_range_periods(w_dlo, w_dhi, has_l2_year) {
                    let (kind, a, b) = match step {
                        RangePeriodStep::Year(yr) => {
                            if xs_on() {
                                (*sift_scope_xs.as_ptr()).years += 1;
                            }
                            (0i32, yr, 0i32)
                        }
                        RangePeriodStep::Month(m_id) => {
                            if xs_on() {
                                (*sift_scope_xs.as_ptr()).months += 1;
                            }
                            (1i32, m_id, 0i32)
                        }
                        RangePeriodStep::DayBlock { lo_day, hi_day } => {
                            if xs_on() {
                                (*sift_scope_xs.as_ptr()).dayblocks += 1;
                            }
                            (2i32, lo_day, hi_day)
                        }
                    };
                    let mut c = CubeBuf::default();
                    let mut has_c = false;
                    let res = crate::scope::store::call_eb(|eb| {
                        crate::status_of(
                            eb,
                            sift_f2b_hook_delta_read_period_cube(
                                sc.cast(),
                                kind,
                                root_buf.as_ptr().cast(),
                                key_ord,
                                a,
                                b,
                                need,
                                qq.unfiltered_excl,
                                has_excl,
                                (c.as_mut_ptr()).cast(),
                                &mut has_c,
                            ),
                        )
                    });
                    fold_checked(out, &mut have, res, has_c, &mut c)?;
                }
            }
            have_base = have;
            if have_base && any_dirty {
                let mut gone = CubeBuf::default();
                let wspan = CSiftScopeSpan {
                    lo: whole_lo,
                    hi: whole_hi,
                    all: false,
                    hi_open: false,
                    pad: [0; 6],
                };
                let p = sift_f2b_hook_sc_parts(sc.cast());
                let mut wg = 0i32;
                let r_g = sift_rs_f2b_gone_span_cube(p, key, wspan, gone.as_mut_ptr(), &mut wg);
                if let Err(e) = r_g {
                    sift_f2b_hook_scube_free(out);
                    return Err(e);
                }
                if wg == SIFT_GONE_ABORT as i32 || wg == SIFT_GONE_MANY {
                    sift_f2b_hook_scube_free(out);
                    *served = false;
                    return Ok(false);
                }
                if wg == SIFT_GONE_ROWS {
                    if want_dist_days {
                        sift_f2b_hook_scube_free(gone.as_mut_ptr());
                        sift_f2b_hook_scube_free(out);
                        if xs_on() {
                            let xs = sift_scope_xs.as_ptr();
                            if (*xs).range_why.is_null() {
                                (*xs).range_why = c"distinct".as_ptr();
                            }
                        }
                        *served = false;
                        return Ok(false);
                    }
                    sift_f2b_hook_scube_flatten_leaves(gone.as_mut_ptr());
                    let mut ok = false;
                    let r_sub = sift_f2b_hook_delta_take_out(out, gone.as_ptr(), &qq, &mut ok);
                    sift_f2b_hook_scube_free(gone.as_mut_ptr());
                    r_sub?;
                    if !ok {
                        sift_f2b_hook_scube_free(out);
                        *served = false;
                        return Ok(false);
                    }
                }
            }
            if edit_guard.0.nadded > 0 || edit_guard.0.nremoved > 0 {
                let mut patch_ok = false;
                let r_p = sift_f2b_hook_delta_range_patch_edits(
                    sc.cast(),
                    &edit_guard.0,
                    &qq,
                    whole_lo,
                    whole_hi,
                    want_dist_days,
                    out.cast(),
                    &mut have,
                    &mut extra_dsets,
                    &mut patch_ok,
                );
                if let Err(e) = r_p {
                    if have {
                        sift_f2b_hook_scube_free(out);
                    }
                    return Err(e);
                }
                if !patch_ok {
                    if have {
                        sift_f2b_hook_scube_free(out);
                    }
                    if xs_on() {
                        let xs = sift_scope_xs.as_ptr();
                        if (*xs).range_why.is_null() {
                            (*xs).range_why = c"changed_pairs".as_ptr();
                        }
                    }
                    *served = false;
                    return Ok(false);
                }
            }
            if has_added_cb {
                let mut added = CubeBuf::default();
                let wspan = CSiftScopeSpan {
                    lo: whole_lo,
                    hi: whole_hi,
                    all: false,
                    hi_open: false,
                    pad: [0; 6],
                };
                let mut has_a = false;
                let res_a = crate::scope::store::call_eb(|eb| {
                    crate::status_of(
                        eb,
                        sift_f2b_hook_delta_added_cube_span(
                            sc.cast(),
                            key,
                            wspan,
                            added.as_mut_ptr(),
                            &mut has_a,
                        ),
                    )
                });
                if res_a.is_ok() && has_a && want_dist_days {
                    extra_dsets.collect_from(added.as_ptr().cast());
                }
                fold_checked(out, &mut have, res_a, has_a, &mut added)?;
            }
        }
        if let Some((e_lo, e_hi)) = bounds.leading_edge_slice(c_lo, c_hi) {
            let mut c = CubeBuf::default();
            if slice_cube_impl(sc, key, &qq, e_lo, e_hi, c.as_mut_ptr())? {
                fold_into(out.cast(), &mut have, &mut c)?;
            }
        }
        if let Some((e_lo, e_hi)) = bounds.trailing_edge_slice(c_lo, c_hi) {
            let mut c = CubeBuf::default();
            if slice_cube_impl(sc, key, &qq, e_lo, e_hi, c.as_mut_ptr())? {
                fold_into(out.cast(), &mut have, &mut c)?;
            }
        }
        if have {
            if sift_f2b_hook_scube_row_count(out.cast()) > 0 {
                if want_dist_days {
                    if have_base {
                        let rem_s = sift_pg_base::guard::opt_slice(
                            edit_guard.0.removed,
                            edit_guard.0.nremoved as usize,
                        );
                        if !range_fill_dsets(
                            sc,
                            root_buf.as_ptr().cast(),
                            found_root,
                            key_ord,
                            has_excl,
                            qq.unfiltered_excl,
                            w_dlo,
                            w_dhi,
                            rem_s,
                            out,
                        )? {
                            sift_f2b_hook_scube_free(out);
                            *served = false;
                            return Ok(false);
                        }
                    }
                    extra_dsets.apply_to(sc.cast(), out.cast());
                }
                *served = true;
                return Ok(true);
            }
            sift_f2b_hook_scube_free(out);
        }
        *served = true;
        Ok(false)
    }
}
pub fn sift_rs_f2b_scope_range_cube(
    sc: *mut HostScope,
    key: i64,
    qv: &CSiftScopeQueryNeeds,
    ranged: bool,
    has_lo: bool,
    hi_max: bool,
    lo: i64,
    hi: i64,
    out: *mut c_void,
    served: &mut bool,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut sv = false;
    let has = range_cube_impl(sc, key, qv, ranged, has_lo, hi_max, lo, hi, out, &mut sv)?;
    *served = sv;
    *has_out = has;
    Ok(())
}
