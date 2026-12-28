use super::lookup_dist::CountDistinctArgs;
use crate::f2::scope::common::{
    Datum, ScopeAggAccC, ScopeAggDesc, ScopeSpecInfo, check_interrupts, read_agg_desc,
    read_spec_info, scope_rec_size, scope_rec_view,
};
use crate::f2::scope::exec::dimension_filter::{
    SiftRsScopeResolveDimOutArgs, sift_f2_scope_ext_cell_matches, sift_rs_scope_resolve_dim_out,
};
use crate::f2::scope::exec::lookup_dist::{
    AccumulateDimMemberDistArgs, FindOrAddBucketArgs, ResolveAllLookupsArgs, accumulate_cube_slot,
    accumulate_dim_member_dist, find_or_add_bucket, lookup_dim_slots_ok, resolve_all_lookups,
};
use crate::f2::scope::exec::lookup_prep::{
    LookupAccum, LookupBucket, LookupJoinSpec, LookupState, PgLookupEmitBucketArgs,
    PgScopeReadMemberCbArgs, SIFT_SCOPE_LAYOUT_MEAS, pg_lookup_emit_bucket, pg_lookup_emit_zero,
    pg_scope_bucket_ok, pg_scope_ext_lookup_ptr, pg_scope_read_member_cb, pg_scope_set_fallback,
    pg_scope_work_mem_half,
};
use crate::f2::scope::exec::map_each::{
    SiftF2ScopeMapDimAccArgs, sift_f2_scope_build_slot_groups, sift_f2_scope_map_dim_acc,
};
use crate::shared::{SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeShapeC};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
#[inline]
fn slice_opt_ptr<T>(s: &[T]) -> *const T {
    if s.is_empty() {
        ptr::null()
    } else {
        s.as_ptr()
    }
}
use sift_abi::{HostScope, PgCustomScanState, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::merge_lookup::SAGG_COUNT_DISTINCT;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_SKIP};
struct ResolveAndFindBucketArgs<'a0, 'a1, 'a2> {
    info: &'a0 ScopeSpecInfo,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    ls: &'a1 LookupState,
    sc: *mut HostScope,
    keys: *const i64,
    dim_slot: *const i32,
    member_id: i64,
    map_slot: i32,
    mgrp: i32,
    bucket: i32,
    inexact: &'a2 mut bool,
    err: *mut SiftErrBuf,
}
struct AccumDimSlotArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    sp: *const c_void,
    info: &'a0 ScopeSpecInfo,
    sc: *mut HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    ls: &'a1 LookupState,
    shape: SiftScopeShapeC,
    rv: &'a2 crate::f2::scope::common::ScopeRecView,
    dim_slot: &'a3 [i32; SIFT_SCOPE_DIMS_CAP],
    member_id: i64,
    bucket: i32,
    member_seq: i32,
    map_slot: i32,
    attno: i32,
    map_gen: u32,
    inexact: &'a4 mut bool,
    err: *mut SiftErrBuf,
}
struct AddCubeArgs<'a0, 'a1> {
    sp: *const c_void,
    info: &'a0 ScopeSpecInfo,
    sc: *mut HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    cube: *const SiftScopeCubeAccC,
    member_id: i64,
    bucket: i32,
    is_member: bool,
    inexact: &'a1 mut bool,
    err: *mut SiftErrBuf,
}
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
            let mut aggs_desc = Vec::with_capacity(naggs);
            let mut has_dist = false;
            for j in 0..naggs {
                let mut ad = ScopeAggDesc::default();
                read_agg_desc(sp.cast(), j as i32, &mut ad);
                has_dist |= ad.kind == SAGG_COUNT_DISTINCT;
                aggs_desc.push(ad);
            }
            let nlookups = info.nlookups.max(0) as usize;
            let mut lookup_specs = Vec::with_capacity(nlookups);
            for k in 0..nlookups {
                let mut lk = LookupJoinSpec::default();
                super::run::abi::read_lookup_join_spec(sp.cast(), k as i32, &mut lk);
                lookup_specs.push(lk);
            }
            let mut slot_grp = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
            let mut grp_rep = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
            if info.map_each {
                sift_f2_scope_build_slot_groups(sp, slot_grp.as_mut_ptr(), grp_rep.as_mut_ptr());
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
        ResolveAndFindBucketArgs {
            info,
            ext,
            ls,
            sc,
            keys,
            dim_slot,
            member_id,
            map_slot,
            mgrp,
            bucket,
            inexact,
            err,
        }: ResolveAndFindBucketArgs<'_, '_, '_>,
    ) -> Result<Option<usize>, SiftStatus> {
        let mut lvals = core::mem::take(&mut self.lvals);
        let mut lnulls = core::mem::take(&mut self.lnulls);
        let ok = resolve_all_lookups(ResolveAllLookupsArgs {
            ls,
            lookup_specs: &self.lookup_specs,
            sc,
            dim_keys: keys,
            dim_slot,
            member_id,
            map_slot,
            lvals: &mut lvals,
            lnulls: &mut lnulls,
            inexact,
            err,
        });
        self.lvals = lvals;
        self.lnulls = lnulls;
        if !ok? {
            return Ok(None);
        }
        let dvals = core::mem::take(&mut self.dvals);
        let dnulls = core::mem::take(&mut self.dnulls);
        let lvals = core::mem::take(&mut self.lvals);
        let lnulls = core::mem::take(&mut self.lnulls);
        let b_res = find_or_add_bucket(FindOrAddBucketArgs {
            info,
            ext,
            ls,
            acc: self,
            map_grp: mgrp,
            bucket,
            member_id,
            dvals: &dvals,
            dnulls: &dnulls,
            lvals: &lvals,
            lnulls: &lnulls,
            create: true,
            inexact,
            err,
        });
        self.dvals = dvals;
        self.dnulls = dnulls;
        self.lvals = lvals;
        self.lnulls = lnulls;
        b_res
    }
    fn accum_dim_slot(
        &mut self,
        AccumDimSlotArgs {
            sp,
            info,
            sc,
            dx,
            ext,
            ls,
            shape,
            rv,
            dim_slot,
            member_id,
            bucket,
            member_seq,
            map_slot,
            attno,
            map_gen,
            inexact,
            err,
        }: AccumDimSlotArgs<'_, '_, '_, '_, '_>,
    ) -> Result<(), SiftStatus> {
        let mgrp = if map_slot >= 0 {
            self.slot_grp[map_slot as usize]
        } else {
            0
        };
        let Some(b_idx) = self.resolve_and_find_bucket(ResolveAndFindBucketArgs {
            info,
            ext,
            ls,
            sc,
            keys: rv.keys,
            dim_slot: dim_slot.as_ptr(),
            member_id,
            map_slot,
            mgrp,
            bucket,
            inexact,
            err,
        })?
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
            sift_f2_scope_map_dim_acc(SiftF2ScopeMapDimAccArgs {
                sp,
                sc,
                dx,
                ext,
                shape,
                keys: rv.keys,
                dim_slot: dim_slot.as_ptr(),
                cnt: rv.cnt,
                gm: rv.gm,
                ge: rv.ge,
                gb: rv.gb,
                attno,
                aggs: b.aggs.as_mut_ptr(),
                has_rows: &mut b.has_rows,
                inexact,
            });
        }
        if !*inexact && member_seq > 0 && self.has_dist {
            accumulate_dim_member_dist(AccumulateDimMemberDistArgs {
                sp,
                aggs_desc: &self.aggs_desc,
                sc,
                dx,
                ext,
                keys: rv.keys,
                dim_slot: dim_slot.as_ptr(),
                gm: rv.gm,
                attno,
                member_seq,
                b,
                inexact,
            });
        }
        Ok(())
    }
    fn add_cube(
        &mut self,
        AddCubeArgs {
            sp,
            info,
            sc,
            dx,
            ext,
            cube,
            member_id,
            bucket,
            is_member,
            inexact,
            err,
        }: AddCubeArgs<'_, '_>,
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
                        crate::check_status(sift_rs_scope_resolve_dim_out(
                            SiftRsScopeResolveDimOutArgs {
                                sp,
                                sc,
                                ext,
                                keys: rv.keys,
                                dim_slot: dim_slot.as_ptr(),
                                rvals: self.dvals.as_mut_ptr(),
                                rnulls: self.dnulls.as_mut_ptr(),
                                inexact,
                                ok_out: &mut ok_dim,
                                err,
                            },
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
                                self.accum_dim_slot(AccumDimSlotArgs {
                                    sp,
                                    info,
                                    sc,
                                    dx,
                                    ext,
                                    ls,
                                    shape: c.shape,
                                    rv: &rv,
                                    dim_slot: &dim_slot,
                                    member_id,
                                    bucket,
                                    member_seq,
                                    map_slot: s as i32,
                                    attno: att,
                                    map_gen: mgen,
                                    inexact,
                                    err,
                                })?;
                            }
                        }
                    } else {
                        self.accum_dim_slot(AccumDimSlotArgs {
                            sp,
                            info,
                            sc,
                            dx,
                            ext,
                            ls,
                            shape: c.shape,
                            rv: &rv,
                            dim_slot: &dim_slot,
                            member_id,
                            bucket,
                            member_seq,
                            map_slot: -1,
                            attno: 0,
                            map_gen: 0,
                            inexact,
                            err,
                        })?;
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
                    let Some(b_idx) = self.resolve_and_find_bucket(ResolveAndFindBucketArgs {
                        info,
                        ext,
                        ls,
                        sc,
                        keys: ptr::null(),
                        dim_slot: ptr::null(),
                        member_id,
                        map_slot: s as i32,
                        mgrp: self.slot_grp[s],
                        bucket,
                        inexact,
                        err,
                    })?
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
                let Some(b_idx) = self.resolve_and_find_bucket(ResolveAndFindBucketArgs {
                    info,
                    ext,
                    ls,
                    sc,
                    keys: ptr::null(),
                    dim_slot: ptr::null(),
                    member_id,
                    map_slot: -1,
                    mgrp: 0,
                    bucket,
                    inexact,
                    err,
                })?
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
        sp: *const c_void,
        ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
        emit_fn: *const c_void,
        arg: *mut PgCustomScanState,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        unsafe {
            if self.buckets.is_empty() {
                if crate::f2::scope::exec::run::abi::spec_is_scalar(sp.cast()) {
                    return pg_lookup_emit_zero(sp.cast(), self.key, emit_fn, arg, err);
                }
                return SiftStatus::Ok;
            }
            for b in &self.buckets {
                if !b.has_rows {
                    continue;
                }
                crate::try_status!(pg_lookup_emit_bucket(
                    sp.cast(),
                    ext,
                    self.key,
                    self.grain,
                    self.float_meas,
                    self.grp_rep[b.map_grp as usize],
                    PgLookupEmitBucketArgs {
                        bucket: b.bucket,
                        member_id: b.member_id,
                        dv: slice_opt_ptr(&b.dvals),
                        dn: slice_opt_ptr(&b.dnulls),
                        lv: slice_opt_ptr(&b.lvals),
                        ln: slice_opt_ptr(&b.lnulls),
                        aggs: b.aggs.as_ptr(),
                        _emit_fn: emit_fn,
                        arg,
                        err
                    }
                ));
            }
            SiftStatus::Ok
        }
    }
}
#[derive(Debug)]
pub struct SiftRsScopeLookupEmitArgs<'a0, 'a1> {
    pub sp: *const c_void,
    pub sc: *mut HostScope,
    pub dx: *const c_void,
    pub ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    pub cube: *const SiftScopeCubeAccC,
    pub key: Datum,
    pub bucket: i32,
    pub grain: u32,
    pub emit_fn: *const c_void,
    pub arg: *mut PgCustomScanState,
    pub inexact: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_scope_lookup_emit(
    SiftRsScopeLookupEmitArgs {
        sp,
        sc,
        dx,
        ext,
        cube,
        key,
        bucket,
        grain,
        emit_fn,
        arg,
        inexact,
        err,
    }: SiftRsScopeLookupEmitArgs<'_, '_>,
) -> SiftStatus {
    let mut info = ScopeSpecInfo::default();
    unsafe { read_spec_info(sp, sc, &mut info) };
    let mut inex = false;
    let Some(mut acc) = LookupAccum::new(sp, &info, ext, key, grain, &mut inex) else {
        *inexact = inex;
        return SiftStatus::Ok;
    };
    if let Err(st) = acc.add_cube(AddCubeArgs {
        sp,
        info: &info,
        sc,
        dx,
        ext,
        cube,
        member_id: 0,
        bucket,
        is_member: false,
        inexact: &mut inex,
        err,
    }) {
        return st;
    }
    if inex {
        *inexact = true;
        return SiftStatus::Ok;
    }
    if acc.has_dist && !acc.buckets.is_empty() {
        match acc.count_distinct(CountDistinctArgs {
            sp,
            info: &info,
            sc,
            dx,
            ext,
            cube,
            bucket,
            grain,
            inexact: &mut inex,
            err,
        }) {
            Ok(true) => {}
            Ok(false) => {
                *inexact = inex;
                return SiftStatus::Ok;
            }
            Err(st) => return st,
        }
    }
    acc.emit_all(sp, ext, emit_fn, arg, err)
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
        if let Err(st) = acc.add_cube(AddCubeArgs {
            sp: ctx.sp,
            info: &ctx.info,
            sc: ctx.sc,
            dx: ctx.dx,
            ext: ctx.ext,
            cube,
            member_id: eid,
            bucket,
            is_member: true,
            inexact: &mut inex,
            err: ctx.err,
        }) {
            ctx.cb_status = st;
        }
        *ctx.inexact = inex;
    }
}
#[derive(Debug)]
pub struct SiftRsScopeLookupReadMemberArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub sc: *mut HostScope,
    pub sp: *const c_void,
    pub dx: *const c_void,
    pub ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    pub grain: u32,
    pub w: &'a0 ScopeMonthWindowC,
    pub key: i64,
    pub kdatum: Datum,
    pub nkeys: u32,
    pub emit_fn: *const c_void,
    pub emit_arg: *mut PgCustomScanState,
    pub keys_read: &'a1 mut u64,
    pub inexact: &'a2 mut bool,
    pub fallback: &'a3 mut *const core::ffi::c_char,
    pub ok_out: &'a4 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_scope_lookup_read_member(
    SiftRsScopeLookupReadMemberArgs {
        sc,
        sp,
        dx,
        ext,
        grain,
        w,
        key,
        kdatum,
        nkeys,
        emit_fn,
        emit_arg,
        keys_read,
        inexact,
        fallback,
        ok_out,
        err,
    }: SiftRsScopeLookupReadMemberArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp, sc, &mut info);
        let mut inex = false;
        let Some(mut acc) = LookupAccum::new(sp, &info, ext, kdatum, grain, &mut inex) else {
            *inexact = inex;
            *ok_out = false;
            return SiftStatus::Ok;
        };
        if nkeys > 0 {
            let mut ctx = MemberLookupCbCtx {
                sp,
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
            crate::try_status!(pg_scope_read_member_cb(PgScopeReadMemberCbArgs {
                sc,
                sp: sp.cast(),
                grain,
                w,
                key,
                cb_fn: member_lookup_trampoline,
                cb_arg: (&raw mut ctx).cast::<c_void>(),
                keys_read,
                inexact,
                fallback,
                ok_out: &mut read_ok,
                err
            }));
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
    }
}
