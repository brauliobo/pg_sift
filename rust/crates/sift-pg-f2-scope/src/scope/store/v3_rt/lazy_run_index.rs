use super::super::absorb_rt::sift_pg_manifest_read_parts;
#[cfg(feature = "testing")]
use super::super::pg_leaf::debug1_str;
use super::super::structs::{CScopeParts, CScopeSlot};
use super::*;
use crate::c::sift_host_free;
use crate::f2::cube::abi::{SiftScopePartMapEntryC, sift_f2a_scope_part_at};
use crate::scope::store::Phase;
use crate::scope::store::dims::lin_rt::sift_pg_gen_map_find;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::refresh::rt::sift_f2b_hook_part_shape_run;
use crate::scope::store::types::{
    CGenMap, CManifestRead, SiftPgScanPartsNewArgs, sift_pg_gen_map_init, sift_pg_gen_map_put,
    sift_pg_limit_exceeded_err, sift_pg_meta_map, sift_pg_scan_parts_add, sift_pg_scan_parts_new,
};
use core::ffi::c_void;
use core::{ptr, slice};
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sift_f2b_hook_v3_attach_lazy_run(
    p_ptr: *mut CScopeParts,
    old: *const crate::cube::abi::SiftScopeMetaC,
    mr_ptr: *const CManifestRead,
    md: *mut bool,
    lr: u64,
    scap: i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (p, mr) = (&mut *p_ptr, &*mr_ptr);
        p.lazy_v3 = true;
        p.lazy_old = old;
        p.lazy_extra_rows = lr;
        p.mr_entries = mr.entries.cast();
        p.mr_n = mr.n;
        p.mr_version = mr.version;
        p.lazy_loaded = md;
        let so = (crate::f2::scope::store::common::host_alloc_cur(
            (scap.max(1) as usize) * 4,
            false,
            err,
        ))
        .cast::<i32>();
        if so.is_null() {
            return SiftStatus::ErrOom;
        }
        p.slot_order = so;
        for i in 0..p.n.max(0) {
            *p.slot_order.add(i as usize) = i;
        }
        crate::try_status!(sift_pg_gen_map_init(
            &mut p.part_id_map,
            (mr.n.max(1)) as u32,
            err
        ));
        for k in 0..mr.n.max(0) as usize {
            let pid = (*mr.entries.add(k)).part_id;
            sift_pg_gen_map_put(&mut p.part_id_map, pid + 1, k as u32);
        }
        SiftStatus::Ok
    }
}
pub(crate) struct SiftF2bHookRefreshPartsRunArgs<'a0, 'a1> {
    pub(crate) h: *mut c_void,
    pub(crate) rel: *mut HostRel,
    pub(crate) st: *mut sift_pg_table::types::CSiftF2Store,
    pub(crate) cfg: *const c_void,
    pub(crate) sn: *mut HostSnap,
    pub(crate) pm: *mut c_void,
    pub(crate) mr_ptr: *const c_void,
    pub(crate) old_ptr: *const crate::cube::abi::SiftScopeMetaC,
    pub(crate) diff_ptr: *const CSiftF2PartDiff,
    pub(crate) out_ptr: &'a0 mut *mut crate::scope::store::structs::CScopeParts,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_refresh_parts_run(
    SiftF2bHookRefreshPartsRunArgs {
        h,
        rel,
        st,
        cfg,
        sn,
        pm,
        mr_ptr,
        old_ptr,
        diff_ptr,
        out_ptr,
        err,
    }: SiftF2bHookRefreshPartsRunArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let cx = match crate::f2::scope::store::common::mcxt_create_child(
            c"scope refresh parts",
            false,
            err,
        ) {
            Ok(c) => c,
            Err(st) => return st,
        };
        let _context = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        refresh_parts_in_cx(RefreshPartsInCxArgs {
            h,
            rel,
            st,
            cfg,
            sn,
            pm,
            mr_ptr,
            old_ptr,
            diff_ptr,
            out_ptr,
            err,
        })
    }
}
pub(super) struct RefreshPartsInCxArgs<'a0, 'a1> {
    pub(super) h: *mut c_void,
    pub(super) rel: *mut HostRel,
    pub(super) st: *mut sift_pg_table::types::CSiftF2Store,
    pub(super) cfg: *const c_void,
    pub(super) sn: *mut HostSnap,
    pub(super) pm: *mut c_void,
    pub(super) mr_ptr: *const c_void,
    pub(super) old_ptr: *const crate::cube::abi::SiftScopeMetaC,
    pub(super) diff_ptr: *const CSiftF2PartDiff,
    pub(super) out_ptr: &'a0 mut *mut crate::scope::store::structs::CScopeParts,
    pub(super) err: &'a1 mut SiftErrBuf,
}
pub(super) unsafe fn refresh_parts_in_cx(
    RefreshPartsInCxArgs {
        h,
        rel,
        st,
        cfg,
        sn,
        pm,
        mr_ptr,
        old_ptr,
        diff_ptr,
        out_ptr,
        err,
    }: RefreshPartsInCxArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let mr = &*mr_ptr.cast::<CManifestRead>();
        let old = &*old_ptr;
        let mr_parts: u32 = (0..mr.n.max(0) as usize)
            .map(|k| (*mr.entries.add(k)).nparts)
            .sum();
        let nadded = if diff_ptr.is_null() {
            0
        } else {
            (*diff_ptr).nadded
        };
        let scap = (mr_parts + old.hdr.nparts + nadded) as i32;
        let mut p_ptr = ptr::null_mut();
        crate::try_status!(sift_pg_scan_parts_new(SiftPgScanPartsNewArgs {
            rel,
            store: st,
            heap: h.cast(),
            cfg,
            snap: sn,
            pm,
            cap: scap,
            out: &mut p_ptr,
            err
        }));
        let iv3 = is_native_v3(old);
        let mut named = CGenMap {
            gen_arr: ptr::null_mut(),
            val_arr: ptr::null_mut(),
            mask: 0,
            _pad: 0,
        };
        let mut v3i: CV3RunIndex = FromZeros::new_zeroed();
        let mut md = ptr::null_mut();
        let (mut lr, mut lp, mut zp) = (0u64, mr.n as u32, 0u32);
        if iv3 {
            let mut fp: Vec<u64> = Vec::new();
            if !diff_ptr.is_null() {
                let df = &*diff_ptr;
                for i in 0..(df.nadded as usize) {
                    fp.push((*df.added.cast::<CScopeNewPart>().add(i)).part_id);
                }
                for i in 0..(df.nabsorbing as usize) {
                    fp.push(*df.absorbing.add(i));
                }
                fp.sort_unstable();
                fp.dedup();
            }
            let allow_lazy = diff_ptr.is_null() || !(*diff_ptr).partial && !(*diff_ptr).no_v3_skip;
            crate::try_status!(sift_f2b_hook_v3_runs_build_run(
                SiftF2bHookV3RunsBuildRunArgs {
                    old_ptr,
                    mr_ptr: mr_ptr.cast(),
                    fp: if fp.is_empty() {
                        ptr::null()
                    } else {
                        fp.as_ptr()
                    },
                    nfp: fp.len() as u32,
                    al: allow_lazy,
                    idx_ptr: &raw mut v3i,
                    mdo: &mut md,
                    lro: &mut lr,
                    lpo: &mut lp,
                    zpo: &mut zp,
                    err
                }
            ));
        } else {
            crate::try_status!(sift_pg_meta_map(old_ptr, &mut named, err));
        }
        let has_add = nadded > 0;
        let mut abase: Vec<u64> = Vec::new();
        let mut anext: Vec<u32> = Vec::new();
        let mut ahead = CGenMap {
            gen_arr: ptr::null_mut(),
            val_arr: ptr::null_mut(),
            mask: 0,
            _pad: 0,
        };
        if has_add {
            let (df, mut nxt) = (&*diff_ptr, old.hdr.total_granules);
            abase.resize(nadded as usize, 0);
            anext.resize(nadded as usize, u32::MAX);
            crate::try_status!(sift_pg_gen_map_init(&mut ahead, nadded.max(1), err));
            for i in 0..(nadded as usize) {
                let np = *df.added.cast::<CScopeNewPart>().add(i);
                if nxt > u64::from(u32::MAX) - u64::from(np.ngranules) {
                    return sift_pg_limit_exceeded_err(
                        c"scope summary granule index exceeds limit".as_ptr(),
                        c"Rebuild the scope summary to compact granule indices.".as_ptr(),
                        err,
                    );
                }
                abase[i] = nxt;
                nxt += u64::from(np.ngranules);
            }
            for i in (0..(nadded as usize)).rev() {
                let pg = (*df.added.cast::<CScopeNewPart>().add(i)).part_gen;
                let mut pv = 0u32;
                anext[i] = if sift_pg_gen_map_find((&raw const ahead).cast(), pg, &mut pv) {
                    pv
                } else {
                    u32::MAX
                };
                sift_pg_gen_map_put(&mut ahead, pg, i as u32);
            }
        }
        Phase::RefreshParts.visit();
        #[cfg(feature = "testing")]
        let (mut descriptors, mut visits) = (0, 0);
        let nm_map: *const CGenMap = if iv3 {
            &raw const v3i.head
        } else {
            &raw const named
        };
        for k in 0..mr.n.max(0) as usize {
            if !md.is_null() && !*md.add(k) {
                continue;
            }
            let e = &*mr.entries.add(k);
            let (mut pts, mut np) = (ptr::null_mut(), 0i32);
            crate::try_status!(sift_pg_manifest_read_parts(rel, e, &mut pts, &mut np, err));
            Phase::RefreshManifestPart.visit();
            #[cfg(feature = "testing")]
            {
                descriptors += np;
            }
            for pd in sift_pg_base::guard::opt_slice(pts, np.max(0) as usize) {
                let at_wm = (old.hdr.flags & SIFT_SMETA_L2_ONLY) == 0 || pd.level >= 2;
                if !at_wm {
                    continue;
                }
                let (mut ng, mut nr) = (0u32, 0u64);
                crate::try_status!(sift_f2b_hook_part_shape_run(
                    rel,
                    (pd as *const CSiftPartDesc).cast(),
                    e.part_id as u32,
                    &mut ng,
                    &mut nr,
                    err,
                ));
                if ng == 0 {
                    continue;
                }
                let mut at = 0u32;
                if sift_pg_gen_map_find(nm_map.cast(), pd.part_gen, &mut at) {
                    if iv3 {
                        Phase::AddV3Slots.visit();
                        let mut r = at;
                        while r != u32::MAX {
                            #[cfg(feature = "testing")]
                            {
                                visits += 1;
                            }
                            let rn = *v3i.runs.add(r as usize);
                            let mut sl_ptr = ptr::null_mut();
                            crate::try_status!(sift_pg_scan_parts_add(
                                p_ptr,
                                pd,
                                e.part_id,
                                rn.local_base as u32,
                                rn.granule_count,
                                &mut sl_ptr,
                                err,
                            ));
                            (*sl_ptr.cast::<CScopeSlot>()).phys_first = rn.physical_first;
                            r = *v3i.next.add(r as usize);
                        }
                    } else {
                        let mut pe = SiftScopePartMapEntryC::default();
                        crate::try_status!(sift_f2a_scope_part_at(old_ptr, at, &mut pe, err));
                        let mut sl_ptr = ptr::null_mut();
                        crate::try_status!(sift_pg_scan_parts_add(
                            p_ptr,
                            pd,
                            e.part_id,
                            pe.base_granule_idx,
                            ng,
                            &mut sl_ptr,
                            err,
                        ));
                    }
                }
                if has_add && sift_pg_gen_map_find((&raw const ahead).cast(), pd.part_gen, &mut at)
                {
                    let (df, mut i) = (&*diff_ptr, at);
                    while i != u32::MAX {
                        let ad = *df.added.cast::<CScopeNewPart>().add(i as usize);
                        let mut sl_ptr = ptr::null_mut();
                        crate::try_status!(sift_pg_scan_parts_add(
                            p_ptr,
                            pd,
                            e.part_id,
                            abase[i as usize] as u32,
                            ad.ngranules,
                            &mut sl_ptr,
                            err,
                        ));
                        (*sl_ptr.cast::<CScopeSlot>()).phys_first = ad.phys_first;
                        i = anext[i as usize];
                    }
                }
            }
            sift_pg_base::guard::free_opt(pts);
        }
        let p = &mut *p_ptr;
        if p.n > 1 {
            let sl = slice::from_raw_parts_mut(p.s, p.n as usize);
            sift_host::sort::sort_by_key(&mut sl[..], |s| s.base);
        }
        if zp > 0 {
            let rs =
                sift_f2b_hook_v3_attach_lazy_run(p_ptr, old_ptr, mr_ptr.cast(), md, lr, scap, err);
            sift_pg_base::try_status!(rs);
            md = ptr::null_mut();
        }
        #[cfg(feature = "testing")]
        debug1_str(&format!(
            "scope refresh parts: partitions={} loaded={lp} lazy={zp} descriptors={descriptors} v3_run_visits={visits}",
            mr.n
        ));
        if has_add {
            if !ahead.gen_arr.is_null() {
                sift_host_free(ahead.gen_arr);
            }
            if !ahead.val_arr.is_null() {
                sift_host_free(ahead.val_arr);
            }
        }
        sift_pg_base::guard::free_opt(md);
        if iv3 {
            sift_f2b_hook_v3_runs_free(&raw mut v3i);
        }
        *out_ptr = p_ptr;
        SiftStatus::Ok
    }
}
