use crate::f2::scope::common::{Datum, ScopeAggAccC, ScopeSpecInfo, SpecView, check_interrupts_rs, scope_rec_size};
use crate::f2::scope::exec::lookup_dist::{
    accumulate_cube_slot, accumulate_dim_member_dist, find_or_add_bucket, for_each_lookup_match, lookup_dim_slots_ok,
};
use crate::f2::scope::exec::lookup_prep::{
    LookupAccum, LookupBucket, LookupState, SIFT_SCOPE_LAYOUT_MEAS, pg_lookup_emit_bucket, pg_lookup_emit_zero,
    pg_scope_bucket_ok, pg_scope_ext_lookup_ptr, pg_scope_read_member_cb, pg_scope_work_mem_half,
};
use crate::f2::scope::exec::map_each::{
    DimRecSlices, cube_leaf_at, dim_rec_at, sift_f2_scope_build_slot_groups, sift_f2_scope_map_dim_acc,
};
use crate::scope::store::structs::ScopeHandle;
use crate::shared::CScopeSpec;
use crate::shared::{SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeShapeC};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgCustomScanState;
use sift_f2_agg::scope::merge_lookup::SAGG_COUNT_DISTINCT;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_SKIP};
impl LookupAccum {
    fn new(
        sp: &CScopeSpec,
        info: &ScopeSpecInfo,
        ext: Option<&crate::scope::exec::run::abi::CSiftScopeDimExt>,
        key: Datum,
        grain: u32,
        inexact: &mut bool,
    ) -> Option<Self> {
        if pg_scope_ext_lookup_ptr(ext).is_none() {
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
        let spec_v = SpecView::new(sp);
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
            sift_f2_scope_build_slot_groups(sp, &mut slot_grp, &mut grp_rep);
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
    fn for_each_bucket<F>(
        &mut self,
        info: &ScopeSpecInfo,
        ext: Option<&crate::scope::exec::run::abi::CSiftScopeDimExt>,
        ls: &LookupState,
        sc: &ScopeHandle,
        keys: &[i64],
        dim_slot: &[i32],
        member_id: i64,
        map_slot: i32,
        mgrp: i32,
        bucket: i32,
        inexact: &mut bool,
        mut on_bucket: F,
    ) -> Result<(), sift_host::SiftError>
    where
        F: FnMut(&mut Self, usize, &mut bool) -> Result<(), sift_host::SiftError>,
    {
        let lookup_specs = core::mem::take(&mut self.lookup_specs);
        let dvals = core::mem::take(&mut self.dvals);
        let dnulls = core::mem::take(&mut self.dnulls);
        let mut lvals = core::mem::take(&mut self.lvals);
        let mut lnulls = core::mem::take(&mut self.lnulls);
        let res = for_each_lookup_match(
            ls,
            &lookup_specs,
            sc,
            keys,
            dim_slot,
            member_id,
            map_slot,
            &mut lvals,
            &mut lnulls,
            inexact,
            |lv, ln, inexact| {
                let Some(b_idx) = find_or_add_bucket(
                    info, ext, ls, self, mgrp, bucket, member_id, &dvals, &dnulls, lv, ln, true, inexact,
                )?
                else {
                    return Ok(());
                };
                on_bucket(self, b_idx, inexact)
            },
        );
        self.lookup_specs = lookup_specs;
        self.dvals = dvals;
        self.dnulls = dnulls;
        self.lvals = lvals;
        self.lnulls = lnulls;
        res
    }
    fn accum_dim_slot(
        &mut self,
        sp: &CScopeSpec,
        info: &ScopeSpecInfo,
        sc: &ScopeHandle,
        dx: Option<&u8>,
        ext: Option<&crate::scope::exec::run::abi::CSiftScopeDimExt>,
        ls: &LookupState,
        shape: SiftScopeShapeC,
        rv: &DimRecSlices<'_>,
        dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
        member_id: i64,
        bucket: i32,
        member_seq: i32,
        map_slot: i32,
        attno: i32,
        map_gen: u32,
        inexact: &mut bool,
    ) -> Result<(), sift_host::SiftError> {
        let mgrp = if map_slot >= 0 { self.slot_grp[map_slot as usize] } else { 0 };
        self.for_each_bucket(
            info,
            ext,
            ls,
            sc,
            rv.keys,
            dim_slot,
            member_id,
            map_slot,
            mgrp,
            bucket,
            inexact,
            |acc, b_idx, inexact| {
                let b = &mut acc.buckets[b_idx];
                if info.map_distinct_id && map_slot >= 0 {
                    if b.map_gen == map_gen {
                        *inexact = true;
                        return Ok(());
                    }
                    b.map_gen = map_gen;
                }
                sift_f2_scope_map_dim_acc(
                    sp,
                    sc,
                    dx,
                    ext,
                    shape,
                    rv.keys,
                    dim_slot,
                    rv.cnt,
                    rv.gm,
                    rv.ge,
                    rv.gb,
                    attno,
                    &mut b.aggs,
                    &mut b.has_rows,
                    inexact,
                );
                if !*inexact && member_seq > 0 && acc.has_dist {
                    accumulate_dim_member_dist(
                        sp,
                        &acc.aggs_desc,
                        sc,
                        dx,
                        ext,
                        rv.keys,
                        dim_slot,
                        rv.gm,
                        attno,
                        member_seq,
                        b,
                        inexact,
                    );
                }
                Ok(())
            },
        )
    }
    fn add_cube(
        &mut self,
        sp: &CScopeSpec,
        info: &ScopeSpecInfo,
        sc: &ScopeHandle,
        dx: Option<&u8>,
        ext: Option<&crate::scope::exec::run::abi::CSiftScopeDimExt>,
        c: &SiftScopeCubeAccC,
        member_id: i64,
        bucket: i32,
        is_member: bool,
        inexact: &mut bool,
    ) -> Result<(), sift_host::SiftError> {
        let Some(ls) = pg_scope_ext_lookup_ptr(ext) else {
            *inexact = true;
            return Ok(());
        };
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
            let Some((sd, nk, dim_slot, _hd)) = crate::f2::scope::exec::map_dim::setup_dim_view(sp, ext, c) else {
                *inexact = true;
                return Ok(());
            };
            if !lookup_dim_slots_ok(&self.lookup_specs, &dim_slot) {
                *inexact = true;
                return Ok(());
            }
            let rsz = scope_rec_size(&c.shape, nk);
            for i in 0..sd.ngroups {
                check_interrupts_rs()?;
                let rv = dim_rec_at(sd, &c.shape, nk, rsz, i);
                if rv.cnt == 0 {
                    continue;
                }
                let ok_cell = crate::f2::scope::exec::map_dim::match_and_resolve_dim_cell(
                    sp,
                    sc,
                    dx,
                    ext,
                    rv.keys,
                    &dim_slot,
                    info.ngroup_dims > 0,
                    &mut self.dvals,
                    &mut self.dnulls,
                    inexact,
                )?;
                if *inexact {
                    return Ok(());
                }
                if !ok_cell {
                    continue;
                }
                if info.map_each {
                    let mgen = if info.map_distinct_id { self.next_map_gen() } else { 0 };
                    for s in 0..nmap {
                        if *inexact {
                            break;
                        }
                        let att = i32::from(info.map_slots[s]);
                        if rv.gm[att as usize].nn > 0 {
                            self.accum_dim_slot(
                                sp, info, sc, dx, ext, ls, c.shape, &rv, &dim_slot, member_id, bucket, member_seq,
                                s as i32, att, mgen, inexact,
                            )?;
                        }
                    }
                } else {
                    self.accum_dim_slot(
                        sp, info, sc, dx, ext, ls, c.shape, &rv, &dim_slot, member_id, bucket, member_seq, -1, 0, 0,
                        inexact,
                    )?;
                }
                if *inexact {
                    return Ok(());
                }
            }
        } else if info.map_each {
            let mgen = if info.map_distinct_id { self.next_map_gen() } else { 0 };
            for s in 0..nmap {
                let attno = i32::from(info.map_slots[s]);
                let Some(lf) = cube_leaf_at(c, attno as usize) else {
                    *inexact = true;
                    return Ok(());
                };
                if (lf.zflags & SIFT_SLA_SKIP) != 0 {
                    *inexact = true;
                    return Ok(());
                }
                if c.row_count <= lf.nnull {
                    continue;
                }
                self.for_each_bucket(
                    info,
                    ext,
                    ls,
                    sc,
                    &[],
                    &[],
                    member_id,
                    s as i32,
                    self.slot_grp[s],
                    bucket,
                    inexact,
                    |acc, b_idx, inexact| {
                        let b = &mut acc.buckets[b_idx];
                        if info.map_distinct_id {
                            if b.map_gen == mgen {
                                *inexact = true;
                                return Ok(());
                            }
                            b.map_gen = mgen;
                        }
                        accumulate_cube_slot(info, &acc.aggs_desc, c, attno, member_seq, b, inexact);
                        Ok(())
                    },
                )?;
                if *inexact {
                    return Ok(());
                }
            }
        } else if is_member {
            self.for_each_bucket(
                info,
                ext,
                ls,
                sc,
                &[],
                &[],
                member_id,
                -1,
                0,
                bucket,
                inexact,
                |acc, b_idx, inexact| {
                    accumulate_cube_slot(info, &acc.aggs_desc, c, 0, member_seq, &mut acc.buckets[b_idx], inexact);
                    Ok(())
                },
            )?;
        } else {
            *inexact = true;
        }
        Ok(())
    }
    fn emit_all(
        &self,
        sp: &CScopeSpec,
        ext: Option<&crate::scope::exec::run::abi::CSiftScopeDimExt>,
        arg: &mut PgCustomScanState,
    ) -> Result<(), sift_host::SiftError> {
        if self.buckets.is_empty() {
            if SpecView::new(sp).is_scalar() {
                return unsafe { pg_lookup_emit_zero(sp, self.key, ptr::null(), arg) };
            }
            return Ok(());
        }
        for b in &self.buckets {
            if !b.has_rows {
                continue;
            }
            unsafe {
                pg_lookup_emit_bucket(
                    sp,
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
                    ptr::null(),
                    arg,
                )?;
            }
        }
        Ok(())
    }
}
#[inline]
fn opt_ptr<T>(v: &[T]) -> *const T {
    if v.is_empty() { ptr::null() } else { v.as_ptr() }
}
pub fn sift_rs_scope_lookup_emit(
    sp_ref: &CScopeSpec,
    sc: &ScopeHandle,
    dx_ref: Option<&u8>,
    ext_ref: Option<&crate::scope::exec::run::abi::CSiftScopeDimExt>,
    cube_ref: &SiftScopeCubeAccC,
    key: Datum,
    bucket: i32,
    grain: u32,
    arg_ref: &mut PgCustomScanState,
    inexact: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let info = SpecView::new(sp_ref).spec_info(Some(sc));
    let mut inex = false;
    let Some(mut acc) = LookupAccum::new(sp_ref, &info, ext_ref, key, grain, &mut inex) else {
        *inexact = inex;
        return Ok(());
    };
    acc.add_cube(sp_ref, &info, sc, dx_ref, ext_ref, cube_ref, 0, bucket, false, &mut inex)?;
    if inex {
        *inexact = true;
        return Ok(());
    }
    if acc.has_dist
        && !acc.buckets.is_empty()
        && !acc.count_distinct(sp_ref, &info, sc, dx_ref, ext_ref, cube_ref, bucket, grain, arg_ref, &mut inex)?
    {
        *inexact = inex;
        return Ok(());
    }
    acc.emit_all(sp_ref, ext_ref, arg_ref)
}
fn collect_inner_member_filter(
    specs: &[crate::f2::scope::exec::lookup_prep::LookupJoinSpec],
    ls: &LookupState,
) -> Option<Vec<i64>> {
    use sift_abi::sorted::sort_dedup;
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
        let u = sort_dedup(&mut ids);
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
pub fn sift_rs_scope_lookup_read_member(
    sc: &ScopeHandle,
    sp_ref: &CScopeSpec,
    dx_ref: Option<&u8>,
    ext_ref: Option<&crate::scope::exec::run::abi::CSiftScopeDimExt>,
    grain: u32,
    w: &ScopeMonthWindowC,
    key: i64,
    kdatum: Datum,
    nkeys: u32,
    emit_arg: &mut PgCustomScanState,
    keys_read: &mut u64,
    inexact: &mut bool,
    fallback: &mut Option<&'static core::ffi::CStr>,
) -> Result<bool, sift_host::SiftError> {
    let info = SpecView::new(sp_ref).spec_info(Some(sc));
    let mut inex = false;
    let Some(mut acc) = LookupAccum::new(sp_ref, &info, ext_ref, kdatum, grain, &mut inex) else {
        *inexact = inex;
        return Ok(false);
    };
    let filter_members =
        pg_scope_ext_lookup_ptr(ext_ref).and_then(|ls| collect_inner_member_filter(&acc.lookup_specs, ls));
    if nkeys > 0 {
        let mut cb_inex = *inexact;
        let mut cb_fb: Option<&'static core::ffi::CStr> = *fallback;
        let mut raw_fb = fallback.map_or(ptr::null(), core::ffi::CStr::as_ptr);
        let mut cb = |cube: &SiftScopeCubeAccC, eid: i64, bucket: i32| {
            let bucket_bad = info.by_month && !pg_scope_bucket_ok(sp_ref, grain, bucket);
            if bucket_bad {
                cb_fb = Some(c"a bucket of the dates from 294277-01-01 on, which date_trunc raises on");
                cb_inex = true;
                return Ok(());
            }
            acc.add_cube(sp_ref, &info, sc, dx_ref, ext_ref, cube, eid, bucket, true, &mut cb_inex)
        };
        let read_ok = unsafe {
            pg_scope_read_member_cb(
                sc,
                sp_ref,
                grain,
                w,
                key,
                filter_members.as_deref(),
                keys_read,
                inexact,
                &mut raw_fb,
                &mut cb,
            )?
        };
        *inexact |= cb_inex;
        if let Some(msg) = cb_fb {
            *fallback = Some(msg);
        } else if !raw_fb.is_null() {
            *fallback = Some(unsafe { core::ffi::CStr::from_ptr(raw_fb) });
        }
        if !read_ok {
            return Ok(false);
        }
    }
    if *inexact {
        return Ok(false);
    }
    acc.emit_all(sp_ref, ext_ref, emit_arg)?;
    Ok(!*inexact)
}
