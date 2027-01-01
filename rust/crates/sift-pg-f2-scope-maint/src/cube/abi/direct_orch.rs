use super::{
    SIFT_MPOST_PART_COARSE, SiftEntityMonthAccC, SiftMpostWriterC, SiftScopeCubeAccC, SiftScopeGranHeadC,
    SiftScopeGranMaskC, SiftScopeMetaC, SiftScopePairMapC, SiftScopePoolC,
};
use crate::cube::abi::Section;
use crate::cube::gran_source::GranuleMove;
use crate::cube::out::OutRef;
use crate::cube::views::PartMap;
use crate::f2::cube::pfree;
use crate::f2::cube::wire::WireCursor;
use core::ffi::CStr;
use core::ptr;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_pg_base::pg::xact;
pub(crate) unsafe fn sift_f2a_rjob_subbuild_spec_init(
    job_v: &mut crate::cube::abi::RustRefreshJob<'_>,
    slice_base: u32,
    out: &mut SiftScopePoolC,
) -> super::SiftScopeBuildSpecC {
    unsafe {
        let j = &*job_v;
        let old = &*j.old;
        let mut bs = *j.spec;
        bs.slice_base = slice_base;
        bs.flags |= old.hdr.flags & super::SIFT_SMETA_L1_MEAS_ONLY;
        bs.l1_full_shape = j.all_hi > j.all_lo
            && (old.hdr.flags & super::SIFT_SMETA_L1_MEAS_ONLY) != 0
            && super::shape_needs_pcontrib(j.spec.shape);
        if j.nretired_gens == 0 && j.all_lo == j.all_hi {
            bs.flags &= !super::SIFT_SMETA_ENTITY_MONTH;
        } else if (old.hdr.flags & super::SIFT_SMETA_ENTITY_MONTH) != 0 {
            bs.flags |= super::SIFT_SMETA_ENTITY_MONTH;
        } else {
            bs.flags &= !super::SIFT_SMETA_ENTITY_MONTH;
        }
        bs.output = OutRef::new(out);
        bs
    }
}
#[cfg(not(feature = "testing"))]
pub(crate) use super::SiftScopeBuildStatsBaseC as BuildStats;
#[cfg(feature = "testing")]
pub(crate) use crate::scope::store::stats_test::CScopeBuildStatsIn as BuildStats;
#[inline]
pub(crate) unsafe fn sift_f2a_compact_check_defer(
    spec_v: &crate::cube::abi::SiftScopeBuildSpecC,
    stats: Option<&mut BuildStats>,
    reason: &'static CStr,
) -> bool {
    unsafe {
        let sp = &*spec_v;
        if sp.defer_rebuild.is_null() {
            return false;
        }
        *sp.defer_rebuild = true;
        if !sp.defer_rebuild_reason.is_null() {
            *sp.defer_rebuild_reason = reason.as_ptr();
        }
        #[cfg(feature = "testing")]
        if let Some(stats) = stats {
            stats.internal_rebuild_reason = reason.as_ptr();
        }
        #[cfg(not(feature = "testing"))]
        let _ = stats;
        true
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_em_close_parts(a: &mut SiftEntityMonthAccC) {
    unsafe {
        let ar = &mut *a;
        if ar.parted {
            ar.parts.iter_mut().for_each(|part| part.f = None);
            ar.parted = false;
        }
        sift_pg_base::guard::opt_slice_mut(ar.pend, ar.npend as usize).iter_mut().for_each(|part| part.f = None);
        ar.npend = 0;
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_prepare_part(
    b: &mut crate::cube::abi::RustScopeBuild,
    caller_cx: &HostMemCtx,
    base_gidx: u32,
) {
    unsafe {
        b.caller = caller_cx.as_ptr();
        b.in_granule = true;
        let cur_pid = if b.has_part_ids {
            if let Some(src) = b.spec.source.as_ref().filter(|s| s.has_owners) {
                src.active_part_id
            } else {
                PartMap::from_raw(b.parts, b.part_ids, b.nparts).part_id(None, base_gidx)
            }
        } else {
            0
        };
        b.cur_part_id = cur_pid;
        crate::f2::cube::ent_month::run_writer::sift_em_set_part(b.em.as_mut(), cur_pid);
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_em_add(
    b: &mut crate::cube::abi::RustScopeBuild,
    member: i64,
    month_id: i32,
    cube: &SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe { crate::f2::cube::ent_month::finish::sift_rs_f2a_em_add_cube(b.em.as_mut(), member, month_id, 0, cube) }
}
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_mpost_note(
    b: &mut crate::cube::abi::RustScopeBuild,
    gidx: u32,
    head: &SiftScopeGranHeadC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mp = &mut b.mpost;
        if !mp.active {
            return Ok(());
        }
        let mask = b.mask;
        if !mask.is_null() && (gidx < (&*mask).all_lo || gidx >= (&*mask).all_hi) {
            return Ok(());
        }
        let (h, pid) = (head, b.cur_part_id);
        if h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max {
            crate::f2::cube::mpost::sift_rs_f2a_mpost_note_granule(
                mp,
                pid,
                gidx,
                head,
                None,
                None,
                sift_pg_base::pg::context(b.caller),
            )
        } else {
            let (lo, hi) = if h.member.has_min_max { (h.member.min, h.member.max) } else { (i64::MIN, i64::MAX) };
            crate::f2::cube::mpost::sift_mpost_note_coarse(mp, pid, lo, hi);
            Ok(())
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2a_sbld_preagg_finish_part(
    b: &mut crate::cube::abi::RustScopeBuild,
    ngranules: u32,
    commit_stats: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if commit_stats {
            b.stats_core[0] += u64::from(ngranules);
            b.stats_core[4] += 1;
            b.run_granules += ngranules;
        }
        b.in_granule = false;
        if commit_stats { crate::f2::cube::evict::unspill::sift_rs_f2a_sbld_enforce_budget(b) } else { Ok(()) }
    }
}
pub(crate) unsafe fn sift_f2a_rjob_subbuild(
    job: &mut crate::cube::abi::RustRefreshJob<'_>,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    mask: &SiftScopeGranMaskC,
    slice_base: u32,
    pool_inline: u64,
    mut stats: Option<&mut BuildStats>,
    scratch_pool: &mut SiftScopePoolC,
    rebuilt_out: &mut Section<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let out = if let Some(scratch) = (*job).spec.scratch.as_mut() {
            scratch
        } else {
            crate::cube::pool::sift_scpool_init(scratch_pool, sift_pg_base::pg::context(ptr::null_mut()), pool_inline)?;
            scratch_pool
        };
        let bs = sift_f2a_rjob_subbuild_spec_init(job, slice_base, out);
        let mut b = ptr::null_mut();
        crate::f2::cube::build::sift_rs_f2a_scope_build_begin(&bs, job.subset()?, &mut b)?;
        crate::f2::cube::build::sift_rs_f2a_scope_build_seed_dict(&mut *b, job.old)?;
        for &idx in &job.base_order {
            let i = idx as usize;
            let pe = sift_pg_base::guard::opt_slice(job.parts, job.nparts as usize)[i];
            let mut pb = 0u32;
            add_part_owned_at(
                &mut *b,
                pe.part_gen,
                pe.ngranules,
                sift_pg_base::guard::opt_slice(job.part_ids, job.nparts as usize),
                i,
                &mut pb,
            )?;
            if pb != pe.base_granule_idx {
                return Err(crate::err_of(SiftStatus::ErrCorruptIndex, "scope refresh: part base granule mismatch"));
            }
            if !job.part_phys_first.is_null() {
                crate::f2::cube::build::sift_rs_f2a_scope_build_set_last_phys_first(
                    &mut *b,
                    sift_pg_base::guard::opt_slice(job.part_phys_first, job.nparts as usize)[i],
                );
            }
        }
        crate::f2::cube::build::sift_rs_f2a_scope_build_set_mask(&mut *b, mask);
        crate::cube::build::pass::build_pass_common(
            &mut *b,
            src,
            Some(sift_pg_base::guard::opt_slice(job.pass, job.npass as usize)),
        )?;
        crate::f2::cube::build_end::emit::exports::sift_rs_f2a_scope_build_end(
            &mut *b,
            stats.as_deref_mut().map_or(ptr::null_mut(), |s| ptr::from_mut(s).cast()),
        )?;
        if let Some(stats) = stats {
            (*ptr::from_mut(stats).cast::<super::SiftScopeBuildStatsBaseC>()).core[0] += job.sub_granules;
        }
        *rebuilt_out = Section::shared(out, (*out).len);
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2a_refresh_compact_rebuild(
    old: &SiftScopeMetaC,
    spec: &crate::cube::abi::SiftScopeBuildSpecC,
    pm: &SiftScopePairMapC,
    map: PartMap<'_>,
    part_phys_first: Option<&[u32]>,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    mut stats: Option<&mut BuildStats>,
    reason: &'static CStr,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if sift_f2a_compact_check_defer(spec, stats.as_deref_mut(), reason) {
            return Ok(());
        }
        let parts = map.entries;
        let mut moves = Vec::with_capacity(parts.len());
        let mut cur = 0u32;
        for &pe in parts {
            if pe.part_gen == 0 {
                continue;
            }
            moves.push(GranuleMove { new_base: cur, old_base: pe.base_granule_idx, ngranules: pe.ngranules });
            cur += pe.ngranules;
        }
        let mut bs = *spec;
        bs.flags |= old.hdr.flags
            & (super::SIFT_SMETA_ENTITY_MONTH | super::SIFT_SMETA_EM_DAY_MASKS | super::SIFT_SMETA_L1_MEAS_ONLY);
        let src = src.renumbered(&moves);
        let probe = super::probe_of(pm);
        let mat = match probe.and_then(|pr| Some((pr.materialize?, pr.arg))) {
            Some((materialize, arg)) => sift_pg_base::pg::pg_try_call(|| materialize(arg))?,
            None => ptr::null_mut(),
        };
        let use_pm = mat.as_ref().unwrap_or(pm);
        let mut b = ptr::null_mut();
        { crate::f2::cube::build::sift_rs_f2a_scope_build_begin(&bs, use_pm, &mut b) }?;
        { crate::f2::cube::build::sift_rs_f2a_scope_build_seed_dict(&mut *b, old) }?;
        for (i, &pe) in { parts }.iter().enumerate() {
            if pe.part_gen == 0 {
                continue;
            }
            let mut pb = 0u32;
            { add_part_owned_at(&mut *b, pe.part_gen, pe.ngranules, map.owners.unwrap_or_default(), i, &mut pb) }?;
            if let Some(first) = part_phys_first {
                {
                    crate::f2::cube::build::sift_rs_f2a_scope_build_set_last_phys_first(&mut *b, first[i]);
                }
            }
        }
        { crate::cube::build::pass::build_pass_common(&mut *b, &src, None) }?;
        let st = crate::f2::cube::build_end::emit::exports::sift_rs_f2a_scope_build_end(
            &mut *b,
            stats.as_deref_mut().map_or(ptr::null_mut(), |s| ptr::from_mut(s).cast()),
        );
        if !mat.is_null() {
            let _ = crate::f2::cube::pairmap::sift_rs_f2a_spm_free(mat);
        }
        if st.is_ok() {
            {
                crate::f2::cube::abi::pg::cube_reads::sift_pg_cube_read_internal_rebuild(
                    stats.map_or(ptr::null_mut(), |s| ptr::from_mut(s).cast()),
                    reason.as_ptr().cast_mut().cast(),
                )
            };
        }
        st
    }
}
struct PostingDependencies<'a>(sift_pg_base::pg::PgBox<'a, crate::shared::SiftRdepBuilder>);
impl Drop for PostingDependencies<'_> {
    fn drop(&mut self) {
        unsafe { crate::host::sift_rdep_builder_free(&mut *self.0) }
    }
}
pub(crate) unsafe fn sift_f2a_mpost_build_rdep<'a>(
    wr: &'a SiftMpostWriterC,
    dsec: Section<'_>,
) -> Result<Option<sift_pg_base::pg::PgSlice<'a, u8>>, sift_host::SiftError> {
    unsafe {
        let dlen = dsec.len();
        let max_bytes =
            (dlen.saturating_mul(4).saturating_add(u64::from(wr.nparts) * 1024)).clamp(256u64 << 10, 32u64 << 20);
        let mut owner = PostingDependencies(
            sift_pg_base::pg::PgBox::from_raw(sift_pg_base::pg::alloc_typed(1, true)?)
                .ok_or_else(|| crate::err_of(SiftStatus::ErrOom, "rdep builder palloc failed"))?,
        );
        let rb = &mut *owner.0;
        *rb = crate::host::sift_rdep_builder_init(xact::current_context().as_ref(), max_bytes);
        let parts_s = sift_pg_base::guard::opt_slice(wr.parts, (wr.nparts) as usize);
        for pi in 0..wr.nparts {
            if rb.overflow {
                break;
            }
            let p = &parts_s[pi as usize];
            if (p.flags & SIFT_MPOST_PART_COARSE) != 0 || p.block_count == 0 {
                continue;
            }
            for b in 0..p.block_count {
                if rb.overflow {
                    break;
                }
                let blk =
                    &sift_pg_base::guard::opt_slice(wr.blocks, (wr.nblocks) as usize)[(p.block_first + b) as usize];
                let raw = dsec.view(blk.data_off, u64::from(blk.data_len))?;
                let mut cur = WireCursor::new(&raw[..blk.data_len as usize]);
                let mut cur_mem = blk.first_member;
                for i in 0..blk.nmembers {
                    if cur.bad || rb.overflow {
                        break;
                    }
                    if i > 0 {
                        cur_mem = (cur_mem as u64).wrapping_add(cur.get_var()) as i64;
                    }
                    crate::host::sift_rdep_add_i64(
                        Some(rb),
                        sift_f2_part::SIFT_RDEP_DOMAIN_SCOPE_MEMBER,
                        0,
                        cur_mem,
                        pi,
                    );
                    if !crate::f2::cube::mpost::serialize::sift_f2a_mpost_skip_gran_list(&mut cur, wr.use_v2) {
                        break;
                    }
                }
            }
        }
        let mut len = 0;
        let data = crate::host::sift_rdep_builder_finish(rb, wr.nparts, &mut len);
        if len > u64::from(u32::MAX) {
            pfree(data);
            return Ok(None);
        }
        Ok(sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(data, len as usize)))
    }
}
unsafe fn add_part_owned_at(
    b: &mut crate::cube::abi::RustScopeBuild,
    part_gen: u64,
    ngranules: u32,
    part_ids: &[u64],
    idx: usize,
    base_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let pid = if part_ids.is_empty() { 0 } else { part_ids[idx] };
    unsafe {
        crate::f2::cube::build::sift_rs_f2a_scope_build_add_part_owned(&mut *b, part_gen, ngranules, pid, base_out)
    }
}
