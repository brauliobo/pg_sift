use crate::cube::gran_source::in_context;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::{
    SIFT_MPOST_BLOCK, SIFT_MPOST_HDR_RDEP, SIFT_MPOST_MAGIC, SIFT_MPOST_PART_BITMAP, SIFT_MPOST_PART_COARSE,
    SIFT_MPOST_V2_MAGIC, SIFT_MPOST_V2_VER, SIFT_MPOST_VER, SiftEntHomeC, SiftHomeSetC, SiftMemberPostBlockC,
    SiftMemberPostHdrC, SiftMemberPostPartC, SiftMpostAccC, SiftMpostCoarseC, SiftMpostLayoutC, SiftMpostRecC,
    SiftMpostSpanC, SiftMpostWriterC, SiftScopeGranHeadC, SiftScopePartMapEntryC, SiftScopePoolBudgetC, SiftScopePoolC,
    SiftScopeSortC, sift_f2a_mpost_build_rdep, sift_f2a_mpost_collect_source_parts, sift_f2a_mpost_write_v2,
    sift_f2a_phase_visit_mpost, sift_f2a_scope_inline_pool_cap,
};
use crate::f2::cube::part_contrib::sift_u64_sort_dedup;
use crate::f2::cube::pool::sort::{
    sift_rs_f2a_scpool_append_section, sift_rs_f2a_scsort_finish, sift_rs_f2a_scsort_put, sift_scpool_close,
    sift_scpool_section, sift_scsort_close, sift_scsort_init,
};
use crate::f2::cube::pool::{sift_scpool_attach_budget, sift_scpool_init};
use crate::f2::cube::wire::{WireCursor, put_var};
use crate::f2::cube::{palloc, pfree};
use crate::host::sift_host_current_mcxt;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftStatus};
pub(crate) mod serialize;
use crate::f2::cube::common::SIFT_SCOPE_POOL_INLINE;
pub(crate) use serialize::{
    sift_rs_f2a_mpost_finish, sift_rs_f2a_mpost_finish_source, sift_rs_f2a_mpost_mw_close,
    sift_rs_f2a_mpost_mw_serialize,
};
#[inline]
const fn mpost_part_budget(ng: u32) -> u64 {
    let raw = (ng as u64) * 512;
    let lo = if raw > 65536 { raw } else { 65536 };
    let cap = 16u64 << 20;
    if lo < cap { lo } else { cap }
}
pub unsafe extern "C" fn sift_f2a_mpost_rec_cmp(a: *const c_void, b: *const c_void) -> i32 {
    let (x, y) = unsafe { (&*a.cast::<SiftMpostRecC>(), &*b.cast::<SiftMpostRecC>()) };
    crate::f2::cube::ord_i32(
        x.part_id.cmp(&y.part_id).then_with(|| x.member.cmp(&y.member)).then_with(|| x.gidx.cmp(&y.gidx)),
    )
}
pub unsafe fn sift_rs_f2a_mpost_init(
    a: *mut SiftMpostAccC,
    mcxt: &HostMemCtx,
    budget: *mut SiftScopePoolBudgetC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let inline_cap = sift_f2a_scope_inline_pool_cap(SIFT_SCOPE_POOL_INLINE);
        let rsz = size_of::<SiftMpostRecC>() as u64;
        let mut lim = 65536u64.min(inline_cap / (2 * rsz));
        let ar = {
            *a = sift_pg_base::zero::FromZeros::new_zeroed();
            &mut *a
        };
        ar.active = true;
        ar.mcxt = mcxt.as_ptr();
        ar.budget = budget;
        if !budget.is_null() {
            let blim = (&*budget).limit;
            if blim > 0 {
                lim = lim.min(blim / (4 * rsz));
            }
        }
        let recs = &mut *ar.recs.as_mut_ptr().cast::<SiftScopeSortC>();
        sift_scsort_init(
            recs,
            mcxt,
            crate::cube::pool::sort::sort_budget(budget.cast())?,
            size_of::<SiftMpostRecC>() as u32,
            Some(crate::f2::cube::mpost::sift_f2a_mpost_rec_cmp),
            true,
        );
        ar.rec_limit = lim.min(u64::from(recs.cap));
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_mpost_close(a: *mut SiftMpostAccC) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ar = &mut *a;
        if !ar.active {
            return Ok(());
        }
        sift_scsort_close(&mut *ar.recs.as_mut_ptr().cast());
        pfree(ar.coarse);
        *a = sift_pg_base::zero::FromZeros::new_zeroed();
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_mpost_note(
    a: &mut SiftMpostAccC,
    part_id: u64,
    member: i64,
    gidx: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ar = &mut *a;
        if !ar.active {
            return Ok(());
        }
        let rec = SiftMpostRecC { part_id, member, gidx, pad: 0 };
        sift_rs_f2a_scsort_put(&mut *ar.recs.as_mut_ptr().cast(), ptr::from_ref(&rec).cast())
    }
}
pub unsafe fn sift_mpost_note_coarse(a: &mut SiftMpostAccC, part_id: u64, lo: i64, hi: i64) {
    unsafe {
        let ar = {
            sift_f2a_phase_visit_mpost(0);
            &mut *a
        };
        if !ar.active {
            return;
        }
        let coarse_s = sift_pg_base::guard::opt_slice_mut(ar.coarse, ar.ncoarse as usize);
        for i in 0..(ar.ncoarse as usize) {
            let ci = &mut coarse_s[i];
            if ci.part_id == part_id {
                ci.member_lo = ci.member_lo.min(lo);
                ci.member_hi = ci.member_hi.max(hi);
                return;
            }
        }
        crate::f2::cube::pg_vec_push_in(
            sift_pg_base::pg::context(ar.mcxt),
            &mut ar.coarse,
            &mut ar.ncoarse,
            &mut ar.ccap,
            16,
            SiftMpostCoarseC { part_id, member_lo: lo, member_hi: hi },
        );
    }
}
fn find_coarse(a: &SiftMpostAccC, part_id: u64) -> Option<SiftMpostCoarseC> {
    sift_f2a_phase_visit_mpost(4);
    for &c in unsafe { sift_pg_base::guard::opt_slice(a.coarse, a.ncoarse as usize) } {
        if c.part_id == part_id {
            return Some(c);
        }
    }
    None
}
fn mpost_can_fit(a: &SiftMpostAccC, extra: u32) -> bool {
    unsafe {
        let rn = u64::from((*(a.recs.as_ptr().cast::<SiftScopeSortC>())).n);
        if rn + u64::from(extra) > a.rec_limit {
            return false;
        }
        if !a.budget.is_null() {
            let b = &*a.budget;
            if b.limit > 0 && b.used + u64::from(extra) * (size_of::<SiftMpostRecC>() as u64) > b.limit / 2 {
                return false;
            }
        }
        true
    }
}
unsafe fn mpost_degrade_granule(a: &mut SiftMpostAccC, part_id: u64, h: &SiftScopeGranHeadC) {
    unsafe {
        if h.member.has_min_max {
            sift_mpost_note_coarse(a, part_id, h.member.min, h.member.max);
        } else {
            sift_mpost_note_coarse(a, part_id, i64::MIN, i64::MAX);
        }
    }
}
unsafe fn mpost_begin_granule(a: &mut SiftMpostAccC, part_id: u64, h: &SiftScopeGranHeadC, has_rows: bool) -> bool {
    unsafe {
        let ar = {
            sift_f2a_phase_visit_mpost(1);
            &*a
        };
        if !ar.active || !has_rows {
            return false;
        }
        if !mpost_can_fit(ar, 1) || find_coarse(ar, part_id).is_some() {
            mpost_degrade_granule(a, part_id, h);
            return false;
        }
        true
    }
}
pub(crate) unsafe fn sift_rs_f2a_mpost_note_granule(
    a: &mut SiftMpostAccC,
    part_id: u64,
    gidx: u32,
    hr: &SiftScopeGranHeadC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    homes: Option<&SiftHomeSetC>,
    caller: &HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !mpost_begin_granule(&mut *a, part_id, hr, hr.nrows > 0 && hr.member.nnull != hr.nrows) {
            return Ok(());
        }
        if hr.member.has_min_max && hr.member.nnull == 0 && hr.member.min == hr.member.max {
            return sift_rs_f2a_mpost_note(a, part_id, hr.member.min, gidx);
        }
        if let Some(homes) = homes {
            let hsr = &*homes;
            if hsr.nruns > 0 {
                if !mpost_can_fit(&*a, hsr.nruns) {
                    mpost_degrade_granule(&mut *a, part_id, hr);
                    return Ok(());
                }
                let runs_s = sift_pg_base::guard::opt_slice(hsr.runs, hsr.nruns as usize);
                for i in 0..(hsr.nruns as usize) {
                    let ent = runs_s[i].entity_id;
                    sift_rs_f2a_mpost_note(a, part_id, ent, gidx)?;
                }
                return Ok(());
            }
        }
        if let Some(src) = src.as_ref().filter(|src| src.has_members()) {
            let mut runs = vec![SiftEntHomeC::default(); hr.nrows as usize];
            let runs = in_context(caller.as_ptr(), || src.runs(gidx, &mut runs))?;
            if !runs.is_empty() && mpost_can_fit(&*a, runs.len() as u32) {
                for r in runs {
                    sift_rs_f2a_mpost_note(a, part_id, r.entity_id, gidx)?;
                }
                return Ok(());
            }
        }
        mpost_degrade_granule(&mut *a, part_id, hr);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_mpost_note_rows(
    a: &mut SiftMpostAccC,
    part_id: u64,
    gidx: u32,
    members: Option<&[i64]>,
    member_null: *const u8,
    n: u32,
    h: &SiftScopeGranHeadC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let hr = &*h;
        if !mpost_begin_granule(&mut *a, part_id, hr, n > 0 && !members.is_none()) {
            return Ok(());
        }
        let mut uniq = Vec::with_capacity(n as usize);
        let members_s = members.unwrap_or_default();
        for i in 0..(n as usize) {
            let is_null = !member_null.is_null() && { sift_pg_base::guard::opt_slice(member_null, n as usize)[i] != 0 };
            if !is_null {
                uniq.push(members_s[i]);
            }
        }
        if uniq.is_empty() {
            return Ok(());
        }
        uniq.sort_unstable();
        uniq.dedup();
        if !mpost_can_fit(&*a, uniq.len() as u32) {
            if hr.member.has_min_max {
                sift_mpost_note_coarse(&mut *a, part_id, hr.member.min, hr.member.max);
            } else {
                sift_mpost_note_coarse(&mut *a, part_id, uniq[0], uniq[uniq.len() - 1]);
            }
            return Ok(());
        }
        for &mem in &uniq {
            sift_rs_f2a_mpost_note(a, part_id, mem, gidx)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_mpost_build_layout(
    part_id: u64,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    pl: *mut SiftMpostLayoutC,
) {
    unsafe {
        let plr = {
            sift_f2a_phase_visit_mpost(2);
            *pl = sift_pg_base::zero::FromZeros::new_zeroed();
            &mut *pl
        };
        plr.part_id = part_id;
        let matches =
            sift_pg_base::guard::opt_slice(parts, nparts as usize).iter().enumerate().filter_map(|(e, pe)| {
                let pid =
                    if part_ids.is_null() { 0 } else { sift_pg_base::guard::opt_slice(part_ids, nparts as usize)[e] };
                (pe.part_gen != 0 && pe.ngranules > 0 && pid == part_id).then_some(pe)
            });
        let cnt = matches.clone().count();
        if cnt == 0 {
            return;
        }
        let spans = (palloc(cnt * size_of::<SiftMpostSpanC>(), false)).cast::<SiftMpostSpanC>();
        plr.spans = spans;
        let mut local = 0u32;
        let mut hash: u64 = 0x9E37_79B9_7F4A_7C15;
        for (ns, pe) in matches.enumerate() {
            spans.add(ns).write(SiftMpostSpanC {
                global_base: pe.base_granule_idx,
                local_base: local,
                ngranules: pe.ngranules,
            });
            local += pe.ngranules;
            hash = hash.wrapping_mul(1_315_423_911) ^ pe.part_gen ^ (u64::from(pe.ngranules) << 32);
        }
        plr.nspans = cnt as u32;
        plr.ngranules = local;
        plr.gen_hash = hash;
    }
}
pub unsafe fn sift_mpost_local_to_global(pl: &SiftMpostLayoutC, lg: u32, global_out: &mut u32) -> bool {
    unsafe {
        let plr = {
            sift_f2a_phase_visit_mpost(3);
            pl
        };
        let spans = sift_pg_base::guard::opt_slice(plr.spans, plr.nspans as usize);
        if let Ok(m) = spans.binary_search_by(|sp| {
            if lg < sp.local_base {
                core::cmp::Ordering::Greater
            } else if lg >= sp.local_base + sp.ngranules {
                core::cmp::Ordering::Less
            } else {
                core::cmp::Ordering::Equal
            }
        }) {
            *global_out = spans[m].global_base + (lg - spans[m].local_base);
            return true;
        }
        false
    }
}
pub unsafe fn sift_rs_f2a_mpost_mw_init(
    w: &mut SiftMpostWriterC,
    mcxt: &HostMemCtx,
    pool_limit: u64,
    budget: *mut SiftScopePoolBudgetC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let wr = {
            *w = sift_pg_base::zero::FromZeros::new_zeroed();
            &mut *w
        };
        wr.use_v2 = sift_f2a_mpost_write_v2();
        let lim = if pool_limit > 0 { pool_limit } else { SIFT_SCOPE_POOL_INLINE };
        let data = &mut *wr.data.as_mut_ptr().cast::<SiftScopePoolC>();
        sift_scpool_init(data, mcxt, lim)?;
        if !budget.is_null() {
            sift_scpool_attach_budget(data, budget.cast());
        }
        Ok(())
    }
}
pub(crate) unsafe fn mw_push_block_inner(
    w: &mut SiftMpostWriterC,
    first_member: i64,
    bytes: &[u8],
    len: u32,
    nmem: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_mpost(7);
        let data_off = (*(w.data.as_ptr()).cast::<crate::cube::abi::SiftScopePoolC>()).len;
        if len > 0 {
            (*w.data.as_mut_ptr().cast::<crate::cube::abi::SiftScopePoolC>())
                .append(sift_pg_base::guard::opt_slice(bytes.as_ptr().cast(), (u64::from(len)) as usize))?;
        }
        crate::f2::cube::pg_vec_push(
            &mut w.blocks,
            &mut w.nblocks,
            &mut w.bcap,
            16,
            SiftMemberPostBlockC { first_member, data_off, data_len: len, nmembers: nmem, flags: 0 },
        );
        Ok(())
    }
}
fn varint_bytes(v: u64) -> u32 {
    if v < (1u64 << 7) {
        1
    } else if v < (1u64 << 14) {
        2
    } else if v < (1u64 << 21) {
        3
    } else if v < (1u64 << 28) {
        4
    } else if v < (1u64 << 35) {
        5
    } else if v < (1u64 << 42) {
        6
    } else if v < (1u64 << 49) {
        7
    } else if v < (1u64 << 56) {
        8
    } else {
        10
    }
}
