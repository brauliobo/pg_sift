use crate::f2::consts::INVALID_BLK;
use crate::f2::manifest::col_delta_idx::CColView;
use crate::f2::manifest::core::sift_manifest_overlaps;
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPartDesc, CSiftPartTailView,
    CSiftPartitionEntry, CSiftRowBuf,
};
use crate::f2::storage::build::scan::exec_gran::{
    PartOpenSlotImplArgs, ScanSpanImplArgs, part_open_slot_impl, scan_span_impl,
};
use crate::f2::storage::build::scan::sparse_part::{SparsePartScanImplArgs, sparse_part_scan_impl};
use crate::f2::storage::build::scan::sparse_run::slab_wanted_impl;
use crate::f2::storage::build::scan::types::{
    CF2Unit, COL_CMP_KEY_EXISTS, CPartCx, CScanBatchView, CScanOp, CScanPgInfo, CSiftF2Spans,
    CSiftUniqLookup, FLG_COMPILED, FLG_FRONTIER_READY, FLG_HAS_GRAN_SINK, FLG_HAS_PART_SINK,
    FLG_HAS_PINWIN, FLG_HAS_SINK, FLG_POSSIBLE, FLG_SURVEY, FLG_TIDS_UNNEEDED, FLG_WHOLE_PARTS,
    GSTAT_L0_SLABS, GSTAT_PRUNED_DICT, STAT_PARTITIONS_TIME_SKIPPED, STAT_PARTS_READ,
    STAT_PARTS_TIME_SKIPPED, V_MAYBE, V_NO, ensure_part_cx_guard, pg_op, rel_key_sig,
    sift_scan_pg_gran_stat, sift_scan_pg_misc_cb, sift_scan_pg_pdel_has, sift_scan_pg_set,
    sift_scan_pg_stat,
};
use crate::f2::storage::build::scan::{
    cur_mcxt, scan_emit_impl, sift_f2_first_reaching, sift_f2_part_wanted, sift_f2_select_entry,
};
use crate::f2::storage::col_delta::{
    CPlanSnapshotPrefix, McxtRestoreGuard, check_interrupts, run_pg, sift_r3_host_alloc_exact_cx,
};
use crate::f2::storage::common::{pg_alloc_in, pg_mcxt_delete, pg_mcxt_reset};
use crate::f2::storage::cube::scope::sift_scope_router_filter_spans;
use crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_release;
use crate::f2::storage::l0::ops::stage_exports::sift_r3_stage_dead;
use crate::f2::storage::part::prune::{
    CF2TimeWin, sift_f2_entry_meets_time, sift_f2_l0_bounds_wanted, sift_f2_part_meets_time,
};
use crate::f2::storage::root::entry::sift_f2_staged_index;
use crate::host::{sift_f2_row_verdict, sift_f2_scan_used_cols};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostF2Scan, HostPendingIndex, HostRel, HostSnap, SiftErrBuf};
use sift_f2_l0::scan_algo::{build_keyp_from_rowbuf, filter_slab_live_rows};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
struct ScanPinnedArgs {
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    f: *const CSiftF2Rel,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    pin: *mut CSiftF2PartPin,
    px: *const HostPendingIndex,
    snap: *mut HostSnap,
}
unsafe fn scan_pinned(
    ScanPinnedArgs {
        rel,
        s,
        f,
        schema,
        e,
        tv,
        ver,
        pin,
        px,
        snap,
    }: ScanPinnedArgs,
) -> Result<(), SiftError> {
    unsafe {
        let has_cd = !tv.is_null() && (*tv).has_col_delta;
        let mut dop = CScanOp {
            rel,
            s,
            e,
            pin,
            px,
            b1: has_cd,
            b2: true,
            ..Default::default()
        };
        pg_op(24, &mut dop)?;
        if dop.b0 {
            return Ok(());
        }
        let mut spans: CSiftF2Spans = FromZeros::new_zeroed();
        let mut gop = CScanOp {
            rel,
            s,
            f: f.cast(),
            pin,
            p0: (&raw mut spans).cast(),
            ..Default::default()
        };
        pg_op(25, &mut gop)?;
        struct SpansGuard(*mut CSiftF2Spans);
        impl Drop for SpansGuard {
            fn drop(&mut self) {
                let mut mop = CScanOp {
                    p0: self.0.cast(),
                    ..Default::default()
                };
                unsafe { sift_scan_pg_misc_cb(3, &mut mop) };
            }
        }
        let _sg = SpansGuard(&raw mut spans);
        let info = CScanPgInfo::load(s);
        let mut nspans = gop.n;
        if !info.router.is_null() {
            nspans = sift_scope_router_filter_spans(
                info.router.cast(),
                (*pin).desc.part_gen,
                spans.items,
                nspans,
            );
        }
        sift_scan_pg_stat(STAT_PARTS_READ, 1);
        let only_g = if has_cd && nspans == 1 {
            let sp0 = *spans.items;
            if sp0[1] == sp0[0] + 1 {
                sp0[0]
            } else {
                u32::MAX
            }
        } else {
            u32::MAX
        };
        if nspans > 0 {
            let mut cx: CPartCx = FromZeros::new_zeroed();
            if part_open_slot_impl(PartOpenSlotImplArgs {
                rel,
                s,
                slot: ptr::null_mut(),
                schema,
                e,
                tv,
                ver,
                pin,
                snap,
                only_g,
                cx: &raw mut cx,
            })? {
                if nspans > 1
                    && !info.router.is_null()
                    && !info.flag(FLG_SURVEY)
                    && !info.flag(FLG_HAS_GRAN_SINK)
                {
                    let mut pfop = CScanOp {
                        rel,
                        pin,
                        p0: spans.items.cast(),
                        n: nspans.min(32),
                        b0: false,
                        ..Default::default()
                    };
                    pg_op(26, &mut pfop)?;
                }
                if info.flag(FLG_FRONTIER_READY) && info.preloaded.is_null() {
                    let mut fop = CScanOp {
                        rel,
                        s,
                        schema,
                        pin,
                        pp: &raw mut cx.pp,
                        p0: (&raw mut spans).cast(),
                        n: nspans,
                        px,
                        snap,
                        b0: true,
                        ..Default::default()
                    };
                    pg_op(26, &mut fop)?;
                } else {
                    for &sp in sift_pg_base::guard::opt_slice(spans.items, nspans as usize) {
                        scan_span_impl(ScanSpanImplArgs {
                            rel,
                            s,
                            schema,
                            pin,
                            pp: &cx.pp,
                            lo: sp[0],
                            hi: sp[1],
                            px,
                            snap,
                        })?;
                    }
                }
            } else {
                let mut total = 0u64;
                for &sp in sift_pg_base::guard::opt_slice(spans.items, nspans as usize) {
                    total += u64::from(sp[1] - sp[0]);
                }
                sift_scan_pg_gran_stat(s, GSTAT_PRUNED_DICT, total);
            }
        }
        sift_scan_pg_set(s, 3, 0);
        Ok(())
    }
}
struct ScanPartArgs {
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    f: *const CSiftF2Rel,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    d: *const CSiftPartDesc,
    px: *const HostPendingIndex,
    snap: *mut HostSnap,
}
unsafe fn scan_part(
    ScanPartArgs {
        rel,
        s,
        f,
        schema,
        e,
        tv,
        ver,
        d,
        px,
        snap,
    }: ScanPartArgs,
) -> Result<(), SiftError> {
    unsafe {
        if sparse_part_scan_impl(SparsePartScanImplArgs {
            rel,
            s,
            f,
            schema,
            e,
            tv,
            ver,
            d,
            px,
            snap,
        })? {
            return Ok(());
        }
        let has_cd = !tv.is_null() && (*tv).has_col_delta;
        let mut pop = CScanOp {
            rel,
            desc: d,
            e,
            ..Default::default()
        };
        pg_op(27, &mut pop)?;
        struct PinGuard(*mut CSiftF2PartPin);
        impl Drop for PinGuard {
            fn drop(&mut self) {
                let mut mop = CScanOp {
                    pin: self.0,
                    ..Default::default()
                };
                unsafe { sift_scan_pg_misc_cb(1, &mut mop) };
            }
        }
        let _pg = PinGuard(pop.pin);
        let info = CScanPgInfo::load(s);
        let use_part_cx = !info.flag(FLG_HAS_PINWIN);
        let (_reset_guard, part_cx) = ensure_part_cx_guard(s, &info)?;
        let _mcxt_guard = if use_part_cx {
            pg_mcxt_reset(part_cx.cast());
            Some(McxtRestoreGuard::switch_to(part_cx.cast()))
        } else {
            None
        };
        let mut zop = CScanOp {
            rel,
            s,
            pin: pop.pin,
            e,
            desc: d,
            px,
            b1: has_cd,
            b2: false,
            ..Default::default()
        };
        pg_op(24, &mut zop)?;
        if !zop.b0 {
            scan_pinned(ScanPinnedArgs {
                rel,
                s,
                f,
                schema,
                e,
                tv,
                ver,
                pin: pop.pin,
                px,
                snap,
            })?;
        }
        Ok(())
    }
}
pub(crate) struct ScanSlabImplArgs {
    pub(crate) rel: *mut HostRel,
    pub(crate) s: *mut HostF2Scan,
    pub(crate) f: *const CSiftF2Rel,
    pub(crate) schema: *const CSiftColSchema,
    pub(crate) e: *const CSiftPartitionEntry,
    pub(crate) l0_head: u32,
    pub(crate) px: *const HostPendingIndex,
    pub(crate) snap: *mut HostSnap,
}
pub(crate) unsafe fn scan_slab_impl(
    ScanSlabImplArgs {
        rel,
        s,
        f,
        schema,
        e,
        l0_head,
        px,
        snap,
    }: ScanSlabImplArgs,
) -> Result<(), SiftError> {
    let cur = cur_mcxt();
    let mut slab_cx = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        sift_r3_host_alloc_exact_cx(cur, c"sift f2 scan slab".as_ptr(), &mut slab_cx, &mut eb)
    };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    struct SlabCxGuard(*mut c_void);
    impl Drop for SlabCxGuard {
        fn drop(&mut self) {
            unsafe { pg_mcxt_delete(self.0.cast()) };
        }
    }
    let _sg = SlabCxGuard(slab_cx.cast());
    let nc = unsafe { (*schema).ncols }.max(0) as usize;
    let views = pg_alloc_in(slab_cx, nc.max(1) * size_of::<CColView>(), true)?.cast::<CColView>();
    let used = pg_alloc_in(slab_cx, nc.max(1), true)?.cast::<bool>();
    let mut all_used = false;
    unsafe { sift_f2_scan_used_cols(s, schema.cast(), used, &mut all_used) };
    let rb = {
        let _mg = unsafe { McxtRestoreGuard::switch_to(slab_cx) };
        let mut rop = CScanOp {
            rel,
            f: f.cast(),
            e,
            g: l0_head,
            snap,
            b0: all_used,
            p0: used.cast(),
            ..Default::default()
        };
        pg_op(28, &mut rop)?;
        rop.p1.cast::<CSiftRowBuf>()
    };
    let mut vop = CScanOp {
        s,
        f: f.cast(),
        b0: all_used,
        p0: rb.cast(),
        p1: views.cast(),
        p2: used.cast(),
        ..Default::default()
    };
    pg_op(29, &mut vop)?;
    let info = unsafe { CScanPgInfo::load(s) };
    let decided = pg_alloc_in(slab_cx, info.npreds.max(1) as usize, true)?.cast::<bool>();
    let bmask = vop.p3.cast::<u64>();
    let rbn = unsafe { (*rb).n }.max(0) as usize;
    for p in unsafe { sift_pg_base::guard::opt_slice(info.preds, info.npreds.max(0) as usize) } {
        if p.op == COL_CMP_KEY_EXISTS {
            let cv = unsafe { &mut *views.add(p.col as usize) };
            if cv.keyp.is_null() {
                let kp = pg_alloc_in(slab_cx, rbn.max(1), false)?;
                let isnull = unsafe { crate::guard::opt_slice(cv.isnull, rbn) };
                let tags = if cv.tag.is_null() {
                    None
                } else {
                    Some(unsafe { crate::guard::opt_slice(cv.tag, rbn) })
                };
                let dst = unsafe { crate::guard::opt_slice_mut(kp.cast::<bool>(), rbn) };
                build_keyp_from_rowbuf(isnull, tags, dst);
                cv.keyp = kp.cast();
            }
        }
    }
    let has_sink = info.flag(FLG_HAS_SINK);
    let nwords = rbn.div_ceil(64);
    let (live, maybe) = if has_sink {
        let l = pg_alloc_in(slab_cx, 2 * (nwords + 1) * size_of::<u64>(), true)?.cast::<u64>();
        (l, unsafe { l.add(nwords + 1) })
    } else {
        (ptr::null_mut(), ptr::null_mut())
    };
    let tids = unsafe { crate::guard::opt_slice((*rb).tid, rbn) };
    let bm_opt = if bmask.is_null() {
        None
    } else {
        Some(unsafe { crate::guard::opt_slice(bmask, nwords) })
    };
    let mut live_rows = vec![0i32; rbn];
    let nlive = filter_slab_live_rows(
        tids,
        bm_opt,
        |tid| !px.is_null() && unsafe { sift_scan_pg_pdel_has(px, tid) },
        &mut live_rows,
    );
    for &r in &live_rows[..nlive] {
        let verdict = unsafe { sift_f2_row_verdict(schema.cast(), s, views, decided, r) } as i32;
        if has_sink {
            let mut sop = CScanOp {
                s,
                k: verdict,
                p0: live.cast(),
                p1: maybe.cast(),
                n: r,
                ..Default::default()
            };
            pg_op(46, &mut sop)?;
        } else if verdict != V_NO as i32 {
            unsafe { scan_emit_impl(s, schema, tids[r as usize], verdict, views, r)? };
        }
    }
    if has_sink && rbn > 0 {
        unsafe { sift_scan_pg_gran_stat(s, GSTAT_L0_SLABS, 1) };
        let mut batch = CScanBatchView {
            views,
            tid: unsafe { (*rb).tid },
            live,
            scores: info.bscores,
            maybe,
            part: ptr::null(),
            n: rbn as i32,
            _pad0: 0,
            _tail: [0; 4],
        };
        let mut bop = CScanOp {
            s,
            p0: (&raw mut batch).cast(),
            ..Default::default()
        };
        pg_op(18, &mut bop)?;
    }
    Ok(())
}
pub unsafe extern "C" fn scan_slab(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    f: *const CSiftF2Rel,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    px: *const HostPendingIndex,
    snap: *mut HostSnap,
) {
    run_pg(rel, || unsafe {
        scan_slab_impl(ScanSlabImplArgs {
            rel,
            s,
            f,
            schema,
            e,
            l0_head,
            px,
            snap,
        })
    });
}
pub(crate) struct WalkUnitsImplArgs {
    pub(crate) rel: *mut HostRel,
    pub(crate) s: *mut HostF2Scan,
    pub(crate) plan: *const CPlanSnapshotPrefix,
    pub(crate) snap: *mut HostSnap,
    pub(crate) staged: *const u64,
    pub(crate) nstaged: c_int,
    pub(crate) want_px: bool,
    pub(crate) fn_cb: *const c_void,
    pub(crate) arg: *mut c_void,
}
pub(crate) unsafe fn walk_units_impl(
    WalkUnitsImplArgs {
        rel,
        s,
        mut plan,
        snap,
        staged,
        nstaged,
        want_px,
        fn_cb,
        arg,
    }: WalkUnitsImplArgs,
) -> Result<(), SiftError> {
    unsafe {
        let info = CScanPgInfo::load(s);
        if want_px && info.flag(FLG_FRONTIER_READY) {
            let mut fop = CScanOp {
                rel,
                s,
                p0: plan.cast_mut().cast(),
                snap,
                p1: staged.cast_mut().cast(),
                n: nstaged,
                p2: fn_cb.cast_mut(),
                p3: arg,
                ..Default::default()
            };
            return pg_op(30, &mut fop);
        }
        let staged_px = if want_px {
            sift_f2_staged_index(staged, nstaged)
        } else {
            ptr::null_mut()
        };
        let tails_field = {
            *plan
                .byte_add(size_of::<CPlanSnapshotPrefix>())
                .cast::<*const CSiftPartTailView>()
        };
        let tails = if !tails_field.is_null() {
            tails_field
        } else {
            let mut hop = CScanOp {
                rel,
                s,
                p0: (&raw mut plan).cast(),
                ..Default::default()
            };
            pg_op(31, &mut hop)?;
            hop.p1.cast::<CSiftPartTailView>()
        };
        let key_sig = rel_key_sig(rel);
        let first = sift_f2_first_reaching(plan, info.keys_lo);
        let nparts_total = (*plan).npartitions;
        for i in first..nparts_total {
            check_interrupts()?;
            let e = (*plan).partitions.add(i as usize);
            let list = &*(*plan).partlists.add(i as usize);
            let tv = tails.add(i as usize);
            if !sift_manifest_overlaps(
                (*e).key_lo.as_ptr(),
                (*e).key_hi.as_ptr(),
                ptr::null(),
                info.keys_hi,
            ) {
                break;
            }
            let mut win = CF2TimeWin::default();
            if !sift_f2_select_entry(e, tv, info.keys_ptr, info.time_ptr.cast(), &mut win) {
                continue;
            }
            let in_window = sift_f2_entry_meets_time(e.cast(), &win as *const CF2TimeWin);
            let mut mop = CScanOp {
                rel,
                e,
                ..Default::default()
            };
            pg_op(32, &mut mop)?;
            let slab_ok = !info.flag(FLG_SURVEY)
                && sift_f2_l0_bounds_wanted(
                    tv.cast(),
                    info.keys_ptr.cast(),
                    info.time_ptr.cast(),
                    key_sig,
                );
            if !in_window && !slab_ok {
                sift_scan_pg_stat(STAT_PARTITIONS_TIME_SKIPPED, 1);
                sift_scan_pg_stat(STAT_PARTS_TIME_SKIPPED, list.nparts.max(0) as u64);
                continue;
            }
            let mut px: *mut HostPendingIndex = ptr::null_mut();
            let mut loaded = false;
            struct PxGuard(*mut HostPendingIndex, *const HostPendingIndex);
            impl Drop for PxGuard {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe { sift_pdel_idx_release(self.0.cast(), self.1.cast()) };
                    }
                }
            }
            let mut pxg = PxGuard(ptr::null_mut(), staged_px);
            for p in 0..=list.nparts {
                let d = if p < list.nparts {
                    list.parts.add(p as usize)
                } else {
                    ptr::null()
                };
                if d.is_null() {
                    if !slab_ok || !slab_wanted_impl(rel, s, e, tv)? {
                        continue;
                    }
                } else if !sift_f2_part_wanted(s, tv, d) {
                    continue;
                } else if !in_window
                    || !sift_f2_part_meets_time(d.cast(), &win as *const CF2TimeWin)
                {
                    sift_scan_pg_stat(STAT_PARTS_TIME_SKIPPED, 1);
                    continue;
                }
                if want_px && !loaded {
                    let mut pop = CScanOp {
                        rel,
                        e,
                        g: (*tv).pd_head,
                        snap,
                        px: staged_px,
                        ..Default::default()
                    };
                    pg_op(33, &mut pop)?;
                    px = pop.p0.cast();
                    pxg.0 = px;
                    loaded = true;
                }
                let mut unit = CF2Unit {
                    e,
                    d,
                    px,
                    tv,
                    manifest_ver: (*plan).manifest_version,
                };
                let mut uop = CScanOp {
                    rel,
                    s,
                    p0: fn_cb.cast_mut(),
                    p1: (&raw mut unit).cast(),
                    p2: arg,
                    ..Default::default()
                };
                pg_op(34, &mut uop)?;
            }
            drop(pxg);
        }
        Ok(())
    }
}
pub unsafe extern "C" fn walk_units(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    plan: *const CPlanSnapshotPrefix,
    snap: *mut HostSnap,
    staged: *const u64,
    nstaged: c_int,
    want_px: bool,
    fn_cb: *const c_void,
    arg: *mut c_void,
) {
    run_pg(rel, || unsafe {
        walk_units_impl(WalkUnitsImplArgs {
            rel,
            s,
            plan,
            snap,
            staged,
            nstaged,
            want_px,
            fn_cb,
            arg,
        })
    });
}
#[repr(C)]
struct CollectCtx {
    f: *const CSiftF2Rel,
    schema: *const CSiftColSchema,
    snap: *mut HostSnap,
}
unsafe extern "C" fn collect_unit_cb(
    s: *mut HostF2Scan,
    rel: *mut HostRel,
    u: *const CF2Unit,
    arg: *mut c_void,
) {
    run_pg(rel, || unsafe {
        let c = &*arg.cast::<CollectCtx>();
        let ur = &*u;
        if ur.d.is_null() {
            let l0_head = if ur.tv.is_null() {
                INVALID_BLK
            } else {
                (*ur.tv).l0_head
            };
            return scan_slab_impl(ScanSlabImplArgs {
                rel,
                s,
                f: c.f,
                schema: c.schema,
                e: ur.e,
                l0_head,
                px: ur.px,
                snap: c.snap,
            });
        }
        let patched = !ur.tv.is_null() && (*ur.tv).has_col_delta;
        sift_scan_pg_set(s, 2, ur.d as usize);
        sift_scan_pg_set(s, 1, 0);
        let info = CScanPgInfo::load(s);
        let mut answered = false;
        if info.flag(FLG_HAS_PART_SINK) && info.npreds == 0 {
            let clean = info.flag(FLG_WHOLE_PARTS)
                && ur.px.is_null()
                && (*ur.d).dv_blk == INVALID_BLK
                && !patched;
            let mut psop = CScanOp {
                s,
                desc: ur.d,
                b1: clean,
                ..Default::default()
            };
            pg_op(22, &mut psop)?;
            answered = psop.b0;
        }
        let info2 = CScanPgInfo::load(s);
        sift_scan_pg_set(s, 1, usize::from(info2.flag(FLG_TIDS_UNNEEDED) && !patched));
        if !answered {
            scan_part(ScanPartArgs {
                rel,
                s,
                f: c.f,
                schema: c.schema,
                e: ur.e,
                tv: ur.tv,
                ver: ur.manifest_ver,
                d: ur.d,
                px: ur.px,
                snap: c.snap,
            })?;
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_f2_scan_collect(scan: *mut c_void, s: *mut HostF2Scan) {
    unsafe {
        let mut meta = CScanOp {
            s,
            p0: scan,
            ..Default::default()
        };
        sift_scan_pg_misc_cb(4, &mut meta);
        let rel = meta.rel;
        run_pg(rel, || {
            sift_scan_pg_set(s, 0, 1);
            let info = CScanPgInfo::load(s);
            if !info.flag(FLG_POSSIBLE) {
                return Ok(());
            }
            let old_cx = cur_mcxt();
            sift_scan_pg_set(s, 4, old_cx as usize);
            let mut push_op = CScanOp {
                s,
                ..Default::default()
            };
            sift_scan_pg_misc_cb(2, &mut push_op);
            struct CollectGuard {
                s: *mut HostF2Scan,
                has_grans: bool,
                prev_cache: *mut c_void,
            }
            impl Drop for CollectGuard {
                fn drop(&mut self) {
                    unsafe {
                        if self.has_grans {
                            let mut pop = CScanOp {
                                p0: self.prev_cache,
                                ..Default::default()
                            };
                            sift_scan_pg_misc_cb(0, &mut pop);
                        }
                        sift_scan_pg_set(self.s, 4, 0);
                    }
                }
            }
            let _cg = CollectGuard {
                s,
                has_grans: !info.grans.is_null(),
                prev_cache: push_op.p0,
            };
            let _mg = McxtRestoreGuard::switch_to(info.cx);
            if info.pinned_plan.is_null() && !meta.b0 {
                let mut lu: CSiftUniqLookup = FromZeros::new_zeroed();
                let mut sop = CScanOp {
                    s,
                    p0: scan,
                    p1: (&raw mut lu).cast(),
                    ..Default::default()
                };
                pg_op(35, &mut sop)?;
                if sop.b0 {
                    sift_scan_pg_set(s, 5, lu.plan as usize);
                    for i in 0..lu.hits.n.max(0) as usize {
                        let mut top = CScanOp {
                            p0: (&(*lu.hits.hit.add(i)).tid as *const [u8; 6])
                                .cast_mut()
                                .cast(),
                            ..Default::default()
                        };
                        sift_scan_pg_misc_cb(12, &mut top);
                        scan_emit_impl(s, meta.schema, top.u0, V_MAYBE as i32, ptr::null(), 0)?;
                    }
                }
            }
            let (mut nstaged, mut staged) = (0i32, ptr::null_mut());
            sift_r3_stage_dead(rel, meta.snap, &mut nstaged, &mut staged)?;
            if !info.flag(FLG_COMPILED) {
                let mut cop = CScanOp {
                    s,
                    schema: meta.schema,
                    ..Default::default()
                };
                pg_op(3, &mut cop)?;
            }
            let info2 = CScanPgInfo::load(s);
            let plan = if !info2.pinned_plan.is_null() {
                info2.pinned_plan
            } else {
                let mut pop = CScanOp {
                    rel,
                    s,
                    ..Default::default()
                };
                pg_op(37, &mut pop)?;
                pop.p0.cast::<CPlanSnapshotPrefix>()
            };
            if info2.pinned_plan.is_null() {
                sift_scan_pg_set(s, 9, (*plan).manifest_version as usize);
            }
            let mut ctx = CollectCtx {
                f: meta.f.cast(),
                schema: meta.schema,
                snap: meta.snap,
            };
            walk_units_impl(WalkUnitsImplArgs {
                rel,
                s,
                plan,
                snap: meta.snap,
                staged,
                nstaged,
                want_px: true,
                fn_cb: collect_unit_cb as *const c_void,
                arg: (&raw mut ctx).cast(),
            })?;
            let mut fin_op = CScanOp {
                s,
                ..Default::default()
            };
            pg_op(38, &mut fin_op)
        });
    }
}
