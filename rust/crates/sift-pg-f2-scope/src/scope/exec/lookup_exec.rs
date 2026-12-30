use crate::f2::scope::common::{
    Datum, ScopeAggAccC, ScopeSpecInfo, SpecView, check_interrupts, read_spec_info, scope_rec_size,
    scope_rec_view,
};
use crate::f2::scope::exec::dimension_filter::{
    sift_f2_scope_ext_cell_matches, sift_rs_scope_resolve_dim_out,
};
use crate::f2::scope::exec::lookup_dist::{
    accumulate_cube_slot, accumulate_dim_member_dist, find_or_add_bucket, lookup_dim_slots_ok,
    resolve_all_lookups,
};
use crate::f2::scope::exec::lookup_prep::{
    LookupAccum, LookupBucket, LookupState, SIFT_SCOPE_LAYOUT_MEAS, pg_lookup_emit_bucket,
    pg_lookup_emit_zero, pg_scope_bucket_ok, pg_scope_ext_lookup_ptr, pg_scope_read_member_cb,
    pg_scope_set_fallback, pg_scope_work_mem_half,
};
use crate::f2::scope::exec::map_each::{
    sift_f2_scope_build_slot_groups, sift_f2_scope_map_dim_acc,
};
use crate::shared::{SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeShapeC};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostScope, PgCustomScanState, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::merge_lookup::SAGG_COUNT_DISTINCT;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_SKIP};
impl LookupAccum {
    fn new(
        sp: *const c_void,
        info: &ScopeSpecInfo,
        ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
        key: Datum,
        grain: u32,
        inexact: &mut bool,
    ) -> Option<Self> {
        unsafe {
            let ls_ptr = if ext.is_null() {
                ptr::null()
            } else {
                pg_scope_ext_lookup_ptr(ext)
            };
            if ls_ptr.is_null() {
                *inexact = true;
                return None;
            }
            let budget = pg_scope_work_mem_half();
            let ngd = info.ngroup_dims.max(0) as usize;
            let nlg = info.nlookup_groups.max(0) as usize;
            let naggs = info.naggs.max(0) as usize;
            let ht_cap = 16usize;
            let entry_sz = size_of::<LookupBucket>()
                + (ngd + nlg) * (size_of::<Datum>() + size_of::<bool>())
                + naggs.max(1) * size_of::<ScopeAggAccC>()
                + 32;
            if (ht_cap / 2) * (entry_sz + 2 * size_of::<u32>()) > budget {
                *inexact = true;
                return None;
            }
            let spec_v = SpecView::from_ptr(sp.cast())?;
            let aggs_desc = spec_v.agg_descs();
            let has_dist = aggs_desc.iter().any(|ad| ad.kind == SAGG_COUNT_DISTINCT);
            let nlookups = info.nlookups.max(0) as usize;
            let mut lookup_specs = Vec::with_capacity(nlookups);
            for k in 0..nlookups {
                lookup_specs.push(spec_v.lookup_join_spec(k).unwrap_or_default());
            }
            let mut slot_grp = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
            let mut grp_rep = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
            if info.map_each {
                sift_f2_scope_build_slot_groups(
                    sp.cast(),
                    slot_grp.as_mut_ptr(),
                    grp_rep.as_mut_ptr(),
                );
            }
            Some(Self {
                key,
                grain,
                slot_grp,
                grp_rep,
                ht_cap,
                ht: vec![0u32; ht_cap],
                buckets: Vec::with_capacity(ht_cap / 2),
                entry_sz,
                budget,
                dvals: vec![0usize; ngd],
                dnulls: vec![false; ngd],
                lvals: vec![0usize; nlg],
                lnulls: vec![false; nlg],
                float_meas: SiftMeasMaskC::default(),
                has_float_meas: false,
                has_dist,
                member_seq: 0,
                map_gen: 0,
                aggs_desc,
                lookup_specs,
            })
        }
    }
    fn next_map_gen(&mut self) -> u32 {
        self.map_gen = self.map_gen.wrapping_add(1);
        if self.map_gen == 0 {
            for b in &mut self.buckets {
                b.map_gen = 0;
            }
            self.map_gen = 1;
        }
        self.map_gen
    }
    fn resolve_and_find_bucket(
        &mut self,
        info: &ScopeSpecInfo,
        ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
        ls: &LookupState,
        sc: *mut HostScope,
        keys: *const i64,
        dim_slot: *const i32,
        member_id: i64,
        map_slot: i32,
        mgrp: i32,
        bucket: i32,
        inexact: &mut bool,
        err: *mut SiftErrBuf,
    ) -> Result<Option<usize>, SiftStatus> {
        let mut lvals = core::mem::take(&mut self.lvals);
        let mut lnulls = core::mem::take(&mut self.lnulls);
        let ok = resolve_all_lookups(
            ls,
            &self.lookup_specs,
            sc,
            keys,
            dim_slot,
            member_id,
            map_slot,
            &mut lvals,
            &mut lnulls,
            inexact,
            err,
        );
        self.lvals = lvals;
        self.lnulls = lnulls;
        if !ok? {
            return Ok(None);
        }
        let dvals = core::mem::take(&mut self.dvals);
        let dnulls = core::mem::take(&mut self.dnulls);
        let lvals = core::mem::take(&mut self.lvals);
        let lnulls = core::mem::take(&mut self.lnulls);
        let b_res = find_or_add_bucket(
            info, ext, ls, self, mgrp, bucket, member_id, &dvals, &dnulls, &lvals, &lnulls, true,
            inexact, err,
        );
        self.dvals = dvals;
        self.dnulls = dnulls;
        self.lvals = lvals;
        self.lnulls = lnulls;
        b_res
    }
    fn accum_dim_slot(
        &mut self,
        sp: *const sift_abi::handles::SiftAggSpec,
        info: &ScopeSpecInfo,
        sc: *mut HostScope,
        dx: *const c_void,
        ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
        ls: &LookupState,
        shape: SiftScopeShapeC,
        rv: &crate::f2::scope::common::ScopeRecView,
        dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
        member_id: i64,
        bucket: i32,
        member_seq: i32,
        map_slot: i32,
        attno: i32,
        map_gen: u32,
        inexact: &mut bool,
        err: *mut SiftErrBuf,
    ) -> Result<(), SiftStatus> {
        let mgrp = if map_slot >= 0 {
            self.slot_grp[map_slot as usize]
        } else {
            0
        };
        let Some(b_idx) = self.resolve_and_find_bucket(
            info,
            ext,
            ls,
            sc,
            rv.keys,
            dim_slot.as_ptr(),
            member_id,
            map_slot,
            mgrp,
            bucket,
            inexact,
            err,
        )?
        else {
            return Ok(());
        };
        let b = &mut self.buckets[b_idx];
        if info.map_distinct_id && map_slot >= 0 {
            if b.map_gen == map_gen {
                *inexact = true;
                return Ok(());
            }
            b.map_gen = map_gen;
        }
        unsafe {
            sift_f2_scope_map_dim_acc(
                sp,
                sc,
                dx,
                ext,
                shape,
                rv.keys,
                dim_slot.as_ptr(),
                rv.cnt,
                rv.gm,
                rv.ge,
                rv.gb,
                attno,
                b.aggs.as_mut_ptr(),
                &mut b.has_rows,
                inexact,
            );
        }
        if !*inexact && member_seq > 0 && self.has_dist {
            accumulate_dim_member_dist(
                sp,
                &self.aggs_desc,
                sc,
                dx,
                ext,
                rv.keys,
                dim_slot.as_ptr(),
                rv.gm,
                attno,
                member_seq,
                b,
                inexact,
            );
        }
        Ok(())
    }
    fn add_cube(
        &mut self,
        sp: *const sift_abi::handles::SiftAggSpec,
        info: &ScopeSpecInfo,
        sc: *mut HostScope,
        dx: *const c_void,
        ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
        cube: *const SiftScopeCubeAccC,
        member_id: i64,
        bucket: i32,
        is_member: bool,
        inexact: &mut bool,
        err: *mut SiftErrBuf,
    ) -> Result<(), SiftStatus> {
        unsafe {
            let ls_ptr = pg_scope_ext_lookup_ptr(ext);
            if ls_ptr.is_null() {
                *inexact = true;
                return Ok(());
            }
            let (ls, c) = (&*ls_ptr.cast::<LookupState>(), &*cube);
            let member_seq = if is_member {
                self.member_seq += 1;
                self.member_seq
            } else {
                0
            };
            if (info.map_each && info.nmap_active == 0) || c.row_count == 0 {
                return Ok(());
            }
            if !self.has_float_meas {
                self.float_meas = c.shape.float_meas;
                self.has_float_meas = true;
            }
            let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
            if info.has_dim_usage {
                let Some((sd_ptr, nk, dim_slot, _hd)) =
                    crate::f2::scope::exec::map_dim::setup_dim_view(sp, ext, cube)
                else {
                    *inexact = true;
                    return Ok(());
                };
                if !lookup_dim_slots_ok(&self.lookup_specs, &dim_slot) {
                    *inexact = true;
                    return Ok(());
                }
                let sd = &*sd_ptr;
                let rsz = scope_rec_size(&c.shape, nk);
                for i in 0..sd.ngroups {
                    check_interrupts(err)?;
                    let rv =
                        scope_rec_view(&c.shape, sd.groups.cast::<u8>().add(i as usize * rsz), nk);
                    if rv.cnt == 0 {
                        continue;
                    }
                    let matched = sift_f2_scope_ext_cell_matches(
                        sp,
                        sc,
                        dx,
                        rv.keys,
                        dim_slot.as_ptr(),
                        inexact,
                    );
                    if *inexact {
                        return Ok(());
                    }
                    if !matched {
                        continue;
                    }
                    if info.ngroup_dims > 0 {
                        let mut ok_dim = false;
                        crate::check_status(crate::status_of(
                            err,
                            sift_rs_scope_resolve_dim_out(
                                sp,
                                sc,
                                ext,
                                rv.keys,
                                dim_slot.as_ptr(),
                                self.dvals.as_mut_ptr(),
                                self.dnulls.as_mut_ptr(),
                                inexact,
                                &mut ok_dim,
                            ),
                        ))?;
                        if *inexact {
                            return Ok(());
                        }
                        if !ok_dim {
                            continue;
                        }
                    }
                    if info.map_each {
                        let mgen = if info.map_distinct_id {
                            self.next_map_gen()
                        } else {
                            0
                        };
                        for s in 0..nmap {
                            if *inexact {
                                break;
                            }
                            let att = i32::from(info.map_slots[s]);
                            if (*rv.gm.add(att as usize)).nn > 0 {
                                self.accum_dim_slot(
                                    sp, info, sc, dx, ext, ls, c.shape, &rv, &dim_slot, member_id,
                                    bucket, member_seq, s as i32, att, mgen, inexact, err,
                                )?;
                            }
                        }
                    } else {
                        self.accum_dim_slot(
                            sp, info, sc, dx, ext, ls, c.shape, &rv, &dim_slot, member_id, bucket,
                            member_seq, -1, 0, 0, inexact, err,
                        )?;
                    }
                    if *inexact {
                        return Ok(());
                    }
                }
            } else if info.map_each {
                let mgen = if info.map_distinct_id {
                    self.next_map_gen()
                } else {
                    0
                };
                for s in 0..nmap {
                    let attno = i32::from(info.map_slots[s]);
                    if (attno as u16) >= c.shape.nmeas || c.leaf.is_null() {
                        *inexact = true;
                        return Ok(());
                    }
                    let lf = &*c.leaf.add(attno as usize);
                    if (lf.zflags & SIFT_SLA_SKIP) != 0 {
                        *inexact = true;
                        return Ok(());
                    }
                    if c.row_count <= lf.nnull {
                        continue;
                    }
                    let Some(b_idx) = self.resolve_and_find_bucket(
                        info,
                        ext,
                        ls,
                        sc,
                        ptr::null(),
                        ptr::null(),
                        member_id,
                        s as i32,
                        self.slot_grp[s],
                        bucket,
                        inexact,
                        err,
                    )?
                    else {
                        if *inexact {
                            return Ok(());
                        }
                        continue;
                    };
                    let b = &mut self.buckets[b_idx];
                    if info.map_distinct_id {
                        if b.map_gen == mgen {
                            *inexact = true;
                            return Ok(());
                        }
                        b.map_gen = mgen;
                    }
                    accumulate_cube_slot(info, &self.aggs_desc, c, attno, member_seq, b, inexact);
                    if *inexact {
                        return Ok(());
                    }
                }
            } else if is_member {
                let Some(b_idx) = self.resolve_and_find_bucket(
                    info,
                    ext,
                    ls,
                    sc,
                    ptr::null(),
                    ptr::null(),
                    member_id,
                    -1,
                    0,
                    bucket,
                    inexact,
                    err,
                )?
                else {
                    return Ok(());
                };
                accumulate_cube_slot(
                    info,
                    &self.aggs_desc,
                    c,
                    0,
                    member_seq,
                    &mut self.buckets[b_idx],
                    inexact,
                );
            } else {
                *inexact = true;
            }
            Ok(())
        }
    }
    fn emit_all(
        &self,
        sp: *const sift_abi::handles::SiftAggSpec,
        ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
        emit_fn: *const c_void,
        arg: *mut PgCustomScanState,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        unsafe {
            if self.buckets.is_empty() {
                if SpecView::from_opaque(sp).is_some_and(|v| v.is_scalar()) {
                    return crate::status_of(
                        err,
                        pg_lookup_emit_zero(sp.cast(), self.key, emit_fn, arg),
                    );
                }
                return SiftStatus::Ok;
            }
            for b in &self.buckets {
                if !b.has_rows {
                    continue;
                }
                crate::try_status!(crate::status_of(
                    err,
                    pg_lookup_emit_bucket(
                        sp.cast(),
                        ext,
                        self.key,
                        self.grain,
                        self.float_meas,
                        self.grp_rep[b.map_grp as usize],
                        b.bucket,
                        b.member_id,
                        opt_ptr(&b.dvals),
                        opt_ptr(&b.dnulls),
                        opt_ptr(&b.lvals),
                        opt_ptr(&b.lnulls),
                        b.aggs.as_ptr(),
                        emit_fn,
                        arg
                    )
                ));
            }
            SiftStatus::Ok
        }
    }
}
#[inline]
fn opt_ptr<T>(v: &[T]) -> *const T {
    if v.is_empty() {
        ptr::null()
    } else {
        v.as_ptr()
    }
}
pub unsafe fn sift_rs_scope_lookup_emit(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *mut HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    cube: *const SiftScopeCubeAccC,
    key: Datum,
    bucket: i32,
    grain: u32,
    emit_fn: *const c_void,
    arg: *mut PgCustomScanState,
    inexact: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut info = ScopeSpecInfo::default();
        unsafe { read_spec_info(sp.cast(), sc, &mut info) };
        let mut inex = false;
        let Some(mut acc) = LookupAccum::new(sp.cast(), &info, ext, key, grain, &mut inex) else {
            *inexact = inex;
            return SiftStatus::Ok;
        };
        if let Err(st) = acc.add_cube(
            sp, &info, sc, dx, ext, cube, 0, bucket, false, &mut inex, err,
        ) {
            return st;
        }
        if inex {
            *inexact = true;
            return SiftStatus::Ok;
        }
        if acc.has_dist && !acc.buckets.is_empty() {
            match acc.count_distinct(sp, &info, sc, dx, ext, cube, bucket, grain, &mut inex, err) {
                Ok(true) => {}
                Ok(false) => {
                    *inexact = inex;
                    return SiftStatus::Ok;
                }
                Err(st) => return st,
            }
        }
        acc.emit_all(sp, ext, emit_fn, arg, err)
    })
}
struct MemberLookupCbCtx {
    sp: *const c_void,
    info: ScopeSpecInfo,
    sc: *mut HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    grain: u32,
    acc: *mut LookupAccum,
    inexact: *mut bool,
    fallback: *mut *const core::ffi::c_char,
    err: *mut SiftErrBuf,
    cb_status: SiftStatus,
}
unsafe extern "C" fn member_lookup_trampoline(
    arg: *mut c_void,
    cube: *const SiftScopeCubeAccC,
    eid: i64,
    bucket: i32,
) {
    unsafe {
        let ctx = &mut *arg.cast::<MemberLookupCbCtx>();
        if ctx.cb_status != SiftStatus::Ok {
            return;
        }
        let bucket_bad = ctx.info.by_month && !pg_scope_bucket_ok(ctx.sp.cast(), ctx.grain, bucket);
        if bucket_bad {
            pg_scope_set_fallback(
                ctx.fallback,
                c"a bucket of the dates from 294277-01-01 on, which date_trunc raises on".as_ptr(),
            );
            *ctx.inexact = true;
            return;
        }
        let acc = &mut *ctx.acc;
        let mut inex = *ctx.inexact;
        if let Err(st) = acc.add_cube(
            ctx.sp.cast(),
            &ctx.info,
            ctx.sc,
            ctx.dx,
            ctx.ext,
            cube,
            eid,
            bucket,
            true,
            &mut inex,
            ctx.err,
        ) {
            ctx.cb_status = st;
        }
        *ctx.inexact = inex;
    }
}
fn collect_inner_member_filter(
    specs: &[crate::f2::scope::exec::lookup_prep::LookupJoinSpec],
    ls: &LookupState,
) -> Option<Vec<i64>> {
    use sift_f2_agg::scope::exec::sort_dedup_i64;
    use sift_f2_agg::scope::merge_lookup::SCOPE_LKEY_MEMBER;
    let mut filter: Option<Vec<i64>> = None;
    for (k, spec) in specs.iter().enumerate() {
        if spec.left || spec.nkeys != 1 || spec.key_kind[0] != SCOPE_LKEY_MEMBER {
            continue;
        }
        let Some(tbl) = ls.tables.get(k) else {
            continue;
        };
        let mut ids = Vec::with_capacity(tbl.nrows);
        for i in 0..tbl.cap {
            if tbl.used[i] != 0 {
                ids.push(tbl.ikeys[i]);
            }
        }
        let u = sort_dedup_i64(&mut ids);
        ids.truncate(u);
        filter = Some(match filter {
            None => ids,
            Some(mut prev) => {
                prev.retain(|x| ids.binary_search(x).is_ok());
                prev
            }
        });
    }
    filter
}
pub unsafe fn sift_rs_scope_lookup_read_member(
    sc: *mut HostScope,
    sp: *const sift_abi::handles::SiftAggSpec,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    grain: u32,
    w: &ScopeMonthWindowC,
    key: i64,
    kdatum: Datum,
    nkeys: u32,
    emit_fn: *const c_void,
    emit_arg: *mut PgCustomScanState,
    keys_read: &mut u64,
    inexact: &mut bool,
    fallback: &mut *const core::ffi::c_char,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        let mut inex = false;
        let Some(mut acc) = LookupAccum::new(sp.cast(), &info, ext, kdatum, grain, &mut inex)
        else {
            *inexact = inex;
            *ok_out = false;
            return SiftStatus::Ok;
        };
        let ls_ptr = pg_scope_ext_lookup_ptr(ext);
        let filter_members = if !ls_ptr.is_null() {
            collect_inner_member_filter(&acc.lookup_specs, &*ls_ptr.cast::<LookupState>())
        } else {
            None
        };
        if nkeys > 0 {
            let mut ctx = MemberLookupCbCtx {
                sp: sp.cast(),
                info,
                sc,
                dx,
                ext,
                grain,
                acc: &raw mut acc,
                inexact,
                fallback,
                err,
                cb_status: SiftStatus::Ok,
            };
            let mut read_ok = false;
            crate::try_status!(crate::status_of(
                err,
                pg_scope_read_member_cb(
                    sc,
                    sp.cast(),
                    grain,
                    w,
                    key,
                    filter_members.as_deref(),
                    member_lookup_trampoline,
                    (&raw mut ctx).cast(),
                    keys_read,
                    inexact,
                    fallback,
                    &mut read_ok
                )
            ));
            if ctx.cb_status != SiftStatus::Ok {
                return ctx.cb_status;
            }
            if !read_ok {
                *ok_out = false;
                return SiftStatus::Ok;
            }
        }
        if *inexact {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        crate::try_status!(acc.emit_all(sp, ext, emit_fn, emit_arg, err));
        *ok_out = !*inexact;
        SiftStatus::Ok
    })
}
