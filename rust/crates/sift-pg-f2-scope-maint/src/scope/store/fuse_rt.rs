use super::absorb_rt::sift_pg_f2_store_open;
use super::pairs_probe::{CSiftScopePartMapEntry, FuseParts};
use super::pg_leaf::{debug1_str, enter_temp_mcxt, sift_pg_invariant_fail};
use crate::abi::consts::INVALID_DSA_POINTER;
use crate::c::sift_host_free;
use crate::cube::abi::Section;
use crate::cube::abi::{SiftScopeMergeJobC, SiftScopeMergeSrcC};
use crate::f2::consts::SIFT_SCOPE_PAR_MERGE_MAX_SRC;
use crate::f2::cube::abi::SiftScopePoolBudgetC;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};
use crate::f2::cube::build_run::sift_rs_f2a_scope_inline_pool_cap;
use crate::f2::cube::object::{sift_rs_f2a_scope_meta_close, sift_rs_f2a_scope_meta_open_range};
use crate::f2::cube::spill::Spill;
use crate::f2::scope::store::abi::{CF2ScopeFuse, CFuseHdr, CFuseParSrcs};
use crate::scope::store::abi::CFuseScope;
use crate::scope::store::common::host_palloc;
use crate::scope::store::pg::{
    sift_pg_dsa_alloc_copy, sift_pg_dsa_free_ptr, sift_pg_dsa_get_addr, sift_pg_fuse_par_merge_plan,
    sift_pg_fuse_par_merge_worker, sift_pg_fuse_pm_view, sift_pg_fuse_scope_check, sift_pg_mem_delete_release,
    sift_pg_par_barrier_step,
};
use crate::scope::store::types::{gate_scope, sift_pg_mcxt_create_exact};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, PgSharedFileSet};
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::{FileSetRef, SpillFile};
const _: () = assert!(size_of::<SiftScopeMergeJobC>() == 88);
const _: () = {
    assert!(size_of::<CFuseScope>() == 35176);
    assert!(offset_of!(CFuseScope, maps) == 64);
    assert!(offset_of!(CFuseScope, spec) == 16784);
    assert!(offset_of!(CFuseScope, merge_active) == 19592);
    assert!(offset_of!(CFuseScope, merge_plan) == 19608);
    assert!(size_of::<CFuseHdr>() == 104);
    assert!(offset_of!(CFuseHdr, phase3) == 32);
    assert!(offset_of!(CFuseHdr, phase3_ready) == 88);
    assert!(offset_of!(CFuseHdr, merge_parts_dp) == 96);
    assert!(size_of::<CF2ScopeFuse>() == 280);
    assert!(offset_of!(CF2ScopeFuse, sfs) == 56);
    assert!(offset_of!(CF2ScopeFuse, phase3) == 248);
};
#[inline]
fn sift_pg_mem_pool_cap_div(budget: u64, div: i32) -> u64 {
    let share = budget / (div.max(1) as u64);
    share.min(((super::MAX_ALLOC_SIZE / 2) - 1) as u64).max(sift_abi::pg::BLCKSZ as u64)
}
crate::scope::store::pg::pg_safe_fns! {
    fuse_scopes_ptr(h: &CFuseHdr) -> *mut CFuseScope => { ptr::from_ref(h).add(1).cast::<CFuseScope>().cast_mut() };
    fuse_lens_ptr(h: &CFuseHdr) -> *const u64 => { ptr::from_ref(h).byte_add(h.lens_off).cast::<u64>() };
}
/// The file where participant `who` leaves the summary of scope `ord`.
pub(super) fn scope_file_name(ord: i32, who: i32) -> std::ffi::CString {
    sift_pg_base::cstr::cstring_lossy(format!("fscope.{ord}.{who}"))
}
pub(crate) fn open_sources(
    h: &CFuseHdr,
    s: i32,
    files: Option<FileSetRef<'_>>,
    mut local: Option<&mut [Option<SpillFile>]>,
    parts: &FuseParts<'_>,
    out: &mut CFuseParSrcs,
) -> Result<(), sift_host::SiftError> {
    let np = h.nparticipants.max(0) as usize;
    let st_p = h.max_participants as usize;
    let nscopes = h.nscopes.max(0) as usize;
    *out = sift_pg_base::zero::FromZeros::new_zeroed();
    out.readers = host_palloc(np * size_of::<Spill>(), true)?.cast();
    out.metas = host_palloc(np * size_of::<SiftScopeMetaC>(), true)?.cast();
    out.src = host_palloc(np * size_of::<SiftScopeMergeSrcC>(), true)?.cast();
    out.meta_open = host_palloc(np, true)?.cast();
    unsafe {
        let scopes = sift_pg_base::guard::opt_slice(fuse_scopes_ptr(h), nscopes);
        let lens = sift_pg_base::guard::opt_slice(fuse_lens_ptr(h), nscopes * st_p);
        let readers = sift_pg_base::guard::opt_slice_mut(out.readers, np);
        let metas = sift_pg_base::guard::opt_slice_mut(out.metas, np);
        let srcs = sift_pg_base::guard::opt_slice_mut(out.src, np);
        let meta_open = sift_pg_base::guard::opt_slice_mut(out.meta_open, np);
        let scope_ord = scopes[s as usize].ord;
        for w in 0..np {
            let slot = (s as usize) * st_p + w;
            let dl = lens[slot];
            if dl == 0 {
                continue;
            }
            let i = out.nsrc as usize;
            let file = match files {
                Some(files) => Some(SpillFile::open_in(files, &scope_file_name(scope_ord, w as i32))?),
                None => local.as_deref_mut().and_then(|l| l[slot].take()),
            };
            let file =
                file.ok_or_else(|| sift_host::SiftError::invariant("scope fused build: a participant without a file"))?;
            ptr::write(
                &mut readers[i],
                Spill::for_file(file, sift_pg_base::pg::context(sift_pg_base::pg::externs::CurrentMemoryContext)),
            );
            out.nsrc = (i + 1) as i32;
            let reader = &mut readers[i];
            reader.open_finished(dl)?;
            let sec = Section::shared(reader, reader.raw_len());
            if !sift_rs_f2a_scope_meta_open_range(&mut metas[i], sec, 0)? {
                return sift_pg_invariant_fail(c"scope fused build: participant object does not open".as_ptr());
            }
            meta_open[i] = true;
            parts.build_source(&metas[i], &mut srcs[i])?;
        }
    }
    Ok(())
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) close_sources(srcs: &mut CFuseParSrcs) -> Result<(), sift_host::SiftError> => { let n = srcs.nsrc.max(0) as usize; let src_s = sift_pg_base::guard::opt_slice_mut(srcs.src, n); let open_s = sift_pg_base::guard::opt_slice_mut(srcs.meta_open, n); let metas_s = sift_pg_base::guard::opt_slice_mut(srcs.metas, n); let readers_s = sift_pg_base::guard::opt_slice_mut(srcs.readers, n); let mut res = Ok(()); for i in 0..n { sift_host_free(core::mem::replace(&mut src_s[i].part_gidx_map, ptr::null()).cast_mut()); if core::mem::take(&mut open_s[i]) { res = res.and(sift_rs_f2a_scope_meta_close(&mut metas_s[i])); } readers_s[i].close(); } srcs.nsrc = 0; res };
    fuse_finish_cx(srcs: &mut CFuseParSrcs, prev: sift_pg_base::pg::PgMcxtGuard, scx: &HostMemCtx, release_os: bool,) -> Result<(), sift_host::SiftError> => { let close_r = close_sources(srcs); drop(prev); let del_r = if release_os { sift_pg_mem_delete_release(scx.as_ptr()) } else { host_mcxt_delete(scx.as_ptr()) }; close_r.and(del_r) };
}
fn fuse_run_scopes(h: &mut CFuseHdr, sfs: &mut PgSharedFileSet, dsa: *mut c_void) -> Result<(), sift_host::SiftError> {
    let h_ptr = ptr::from_mut(h);
    unsafe {
        if !h.phase3_ready || h.merge_nparts == 0 || h.merge_parts_dp == INVALID_DSA_POINTER {
            return Ok(());
        }
        let (pcx, old) = enter_temp_mcxt(c"sift scope fused par run".as_ptr())?;
        let pts = sift_pg_dsa_get_addr(dsa.cast(), h.merge_parts_dp).cast::<CSiftScopePartMapEntry>();
        let parts = FuseParts::new(sift_pg_base::guard::opt_slice(pts.cast(), h.merge_nparts as usize));
        let status = parts.and_then(|parts| {
            let mut status = Ok(());
            let scopes = sift_pg_base::guard::opt_slice_mut(fuse_scopes_ptr(h), h.nscopes.max(0) as usize);
            for (s, fs) in scopes.iter_mut().enumerate() {
                let s = s as i32;
                if status.is_err() {
                    break;
                }
                if !fs.merge_active {
                    continue;
                }
                let mut scx = ptr::null_mut();
                status = sift_pg_mcxt_create_exact(
                    sift_pg_base::pg::context(pcx.cast()),
                    c"sift scope fused par worker".as_ptr(),
                    &mut scx,
                );
                if status.is_err() {
                    break;
                }
                let prev = sift_pg_base::pg::PgMcxtGuard::switch(scx);
                let mut srcs = CFuseParSrcs::default();
                let mut pk = 0u64;
                let mut spec = fs.spec;
                let mut pm = SiftScopePairMapC::default();
                status = sift_pg_fuse_pm_view(h_ptr.cast(), fs).map(|view| pm = view);
                if status.is_ok() {
                    status = open_sources(
                        h,
                        s,
                        Some(FileSetRef::from_raw(ptr::NonNull::from(&mut *sfs).cast())),
                        None,
                        &parts,
                        &mut srcs,
                    );
                }
                if status.is_ok() {
                    let mut pb = SiftScopePoolBudgetC { limit: h.mem_budget, live_cx: scx, ..Default::default() };
                    spec.map_meas = &raw const fs.maps;
                    spec.list_meas = ptr::null();
                    spec.mem_budget = h.mem_budget;
                    spec.pool_limit = sift_rs_f2a_scope_inline_pool_cap(sift_pg_mem_pool_cap_div(h.mem_budget, 8));
                    spec.pool_budget = (&raw mut pb).cast();
                    let job = SiftScopeMergeJobC {
                        spec: (&raw const spec).cast(),
                        pm: &pm,
                        parts: pts.cast(),
                        part_ids: ptr::null(),
                        nparts: h.merge_nparts,
                        pad0: 0,
                        src: srcs.src.cast(),
                        nsrc: srcs.nsrc as u32,
                        pad1: 0,
                        peak_bytes: &mut pk,
                        range_done: ptr::null(),
                        await_ranges: ptr::null(),
                        range_arg: ptr::null_mut(),
                    };
                    let pfx = sift_pg_base::cstr::cstring_lossy(format!("fmshard.{}", fs.ord));
                    status = {
                        sift_pg_fuse_par_merge_worker(
                            &job,
                            (&raw mut fs.merge_plan).cast(),
                            sfs,
                            pfx.as_ptr(),
                            sift_pg_base::pg::context(scx),
                            h.mem_budget,
                            &mut pk,
                        )
                    };
                    crate::scope::store::rt::close_probe(&pm);
                    if status.is_ok() {
                        fs.merge_peak_bytes.fetch_max(pk, core::sync::atomic::Ordering::SeqCst);
                    }
                }
                if status.is_err() {
                    status = status.and(close_sources(&mut srcs));
                    drop(prev);
                    let _ = { sift_pg_mem_delete_release(scx) };
                    break;
                }
                status = fuse_finish_cx(&mut srcs, prev, sift_pg_base::pg::context(scx), true);
            }
            status
        });
        drop(old);
        {
            sift_pg_base::pg::mcxt::pg_mcxt_delete(pcx.cast())
        };
        status
    }
}
pub(crate) unsafe fn sift_f2b_hook_fuse_par_leader_run(
    fz_ptr: *mut CF2ScopeFuse,
    sfs: &mut PgSharedFileSet,
    dsa: *mut c_void,
    ranges: *const c_void,
    rout: *const c_void,
    nranges: i32,
    conc: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let fz = { &mut *fz_ptr };
        let h = { &mut *fz.h };
        fz.sfs = core::ptr::from_mut(sfs).cast();
        fz.dsa = dsa.cast();
        if h.nparticipants < 2 || h.nscopes <= 0 {
            return Ok(());
        }
        let lead = fz.phase3.as_mut_ptr().cast();
        let step_barrier = |phase: i32| sift_pg_par_barrier_step(lead, phase, 0, ptr::null_mut(), ptr::null_mut());
        let mut res = { sift_pg_par_barrier_step(lead, 1, h.nparticipants, ptr::null_mut(), ptr::null_mut()) };
        if res.is_ok() {
            res = step_barrier(2);
        }
        if res.is_ok() {
            res = gate_scope();
        }
        if res.is_ok() {
            let (plcx, old) = match { enter_temp_mcxt(c"sift scope fused par plan".as_ptr()) } {
                Ok(v) => v,
                Err(e) => {
                    let _ = step_barrier(4);
                    return Err(e);
                }
            };
            res = (|| -> Result<(), sift_host::SiftError> {
                let mut store = ptr::null_mut();
                { sift_pg_f2_store_open(fz.index.cast::<sift_abi::HostRel>().as_ref(), &mut store) }?;
                let mut pl = ptr::null_mut();
                let (mut npl, mut held) = (0u32, 0u32);
                for s in 0..h.nscopes {
                    let mut one_held = false;
                    {
                        sift_pg_fuse_scope_check(
                            fz_ptr,
                            store,
                            s,
                            ranges.cast(),
                            rout.cast(),
                            nranges,
                            conc,
                            &mut one_held,
                            &mut pl,
                            &mut npl,
                        )
                    }?;
                    if one_held {
                        held |= 1u32 << s;
                    }
                }
                if npl > 0 {
                    let bytes = (npl as usize) * size_of::<CSiftScopePartMapEntry>();
                    sift_pg_dsa_alloc_copy(
                        dsa.cast(),
                        sift_pg_base::guard::opt_slice(pl.cast(), bytes),
                        &mut h.merge_parts_dp,
                    )?;

                    h.merge_nparts = npl;
                    let parts = { FuseParts::new(sift_pg_base::guard::opt_slice(pl.cast(), npl as usize)) }?;
                    let nscopes = h.nscopes.max(0) as usize;
                    let lens =
                        sift_pg_base::guard::opt_slice(fuse_lens_ptr(h), nscopes * (h.max_participants as usize));
                    let scopes = sift_pg_base::guard::opt_slice_mut(fuse_scopes_ptr(h), nscopes);
                    for (s_idx, fs) in scopes.iter_mut().enumerate() {
                        let s = s_idx as i32;
                        let ne: i32 = (0..h.nparticipants)
                            .filter(|&w| lens[s_idx * (h.max_participants as usize) + (w as usize)] > 0)
                            .count() as i32;
                        fs.merge_active = false;
                        if (held & (1u32 << s)) == 0 || ne == 0 || ne > SIFT_SCOPE_PAR_MERGE_MAX_SRC as i32 {
                            continue;
                        }
                        let (scx, prev) = enter_temp_mcxt(c"sift scope fused par plan one".as_ptr())?;
                        let mut srcs = CFuseParSrcs::default();
                        let mut spec = fs.spec;
                        let mut pm = SiftScopePairMapC::default();
                        let one_res: Result<(), sift_host::SiftError> = (|| {
                            pm = sift_pg_fuse_pm_view(fz.h.cast(), fs)?;
                            pm.from_btree &= !conc;
                            open_sources(
                                h,
                                s,
                                Some(FileSetRef::from_raw(ptr::NonNull::from(&mut *sfs).cast())),
                                None,
                                &parts,
                                &mut srcs,
                            )?;
                            spec.map_meas = &raw const fs.maps;
                            spec.list_meas = ptr::null();
                            let job = SiftScopeMergeJobC {
                                spec: (&raw const spec).cast(),
                                pm: &pm,
                                parts: pl.cast(),
                                part_ids: ptr::null(),
                                nparts: npl,
                                pad0: 0,
                                src: srcs.src.cast(),
                                nsrc: srcs.nsrc as u32,
                                pad1: 0,
                                peak_bytes: ptr::null_mut(),
                                range_done: ptr::null(),
                                await_ranges: ptr::null(),
                                range_arg: ptr::null_mut(),
                            };
                            let plan_res = {
                                sift_pg_fuse_par_merge_plan(
                                    &job,
                                    h.nparticipants,
                                    (&raw mut fs.merge_plan).cast(),
                                    &mut fs.merge_active,
                                )
                            };
                            crate::scope::store::rt::close_probe(&pm);
                            plan_res?;
                            if fs.merge_active {
                                debug1_str(&format!(
                                    "sift scope fused parallel merge: scope {}, participants={}, sources={}, items={}",
                                    fs.ord, h.nparticipants, srcs.nsrc, fs.merge_plan.nitems
                                ));
                            }
                            Ok(())
                        })();
                        if let Err(e) = one_res {
                            let cl = close_sources(&mut srcs);
                            drop(prev);
                            sift_pg_base::pg::mcxt::pg_mcxt_delete(scx.cast());
                            return Err::<(), _>(e).and(cl);
                        }
                        { fuse_finish_cx(&mut srcs, prev, sift_pg_base::pg::context(scx.cast()), false) }?;
                    }
                    h.phase3_ready = true;
                }
                Ok(())
            })();
            drop(old);
            {
                sift_pg_base::pg::mcxt::pg_mcxt_delete(plcx.cast())
            };
        }
        if res.is_ok() {
            res = step_barrier(2);
        }
        if res.is_ok() {
            res = fuse_run_scopes(&mut *fz.h, sfs, dsa);
        }
        if res.is_ok() {
            res = step_barrier(2);
        }
        if res.is_ok() {
            res = step_barrier(3);
        }
        let _ = step_barrier(4);
        res
    }
}
pub(crate) fn sift_f2b_hook_fuse_par_worker_run(
    h: &mut CFuseHdr,
    sfs: &mut PgSharedFileSet,
    dsa: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if h.nparticipants < 2 || h.nscopes <= 0 {
            return Ok(());
        }
        let mut p3 = [0u64; 4];
        let p3_p = p3.as_mut_ptr().cast();
        let mut status = sift_pg_par_barrier_step(p3_p, 5, 0, h.phase3.as_mut_ptr().cast(), ptr::null_mut());
        if status.is_ok() {
            let (mut ok1, mut ok2) = (false, false);
            status = sift_pg_par_barrier_step(p3_p, 6, 0, ptr::null_mut(), &mut ok1);
            if status.is_ok() && ok1 {
                status = sift_pg_par_barrier_step(p3_p, 6, 0, ptr::null_mut(), &mut ok2);
            }
            if status.is_ok() && ok1 && ok2 {
                status = fuse_run_scopes(h, sfs, dsa);
                if status.is_ok() {
                    let mut _ok3 = false;
                    status = sift_pg_par_barrier_step(p3_p, 6, 0, ptr::null_mut(), &mut _ok3);
                }
            }
            if status.is_ok() {
                status = sift_pg_par_barrier_step(p3_p, 3, 0, ptr::null_mut(), ptr::null_mut());
            }
            status = status.and(sift_pg_par_barrier_step(p3_p, 4, 0, ptr::null_mut(), ptr::null_mut()));
        }
        status
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_f2b_hook_fuse_par_cleanup_run(shm: Option<&mut CFuseHdr>, dsa: *mut c_void,) -> Result<(), sift_host::SiftError> => { let Some(shm) = shm else { return Ok(()); }; let h = &mut *shm; if h.merge_parts_dp != INVALID_DSA_POINTER { sift_pg_dsa_free_ptr(dsa.cast(), h.merge_parts_dp)?; h.merge_parts_dp = INVALID_DSA_POINTER; h.merge_nparts = 0; } Ok(()) };
}
