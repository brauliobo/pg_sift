use crate::cube::abi::Section;
use crate::cube::gran_source::in_context;
use crate::f2::cube::abi::{
    SIFT_ENT_ROUTE_EXACT, SIFT_ENT_ROUTE_FENCE, SIFT_ENT_ROUTE_HAS_PARTS, SIFT_ENT_ROUTE_MAGIC, SIFT_ENT_ROUTE_MULT,
    SIFT_ENT_ROUTE_MULTI, SIFT_ENT_ROUTE_PARTS_MAGIC, SIFT_ENT_ROUTE_VER, SIFT_GRANULE_ROW_BITS, SIFT_HOMES_LACK,
    SIFT_HOMES_OTHER, SIFT_SMETA_MULTISET, SiftEntHomeC, SiftEntRouteHeaderC, SiftEntRoutePartRecC,
    SiftEntRoutePartTripleC, SiftEntRoutePartsHdrC, SiftHomeSetC, SiftRouteViewC, SiftScopeGranHeadC,
    SiftScopeMemberSpanC, SiftScopePairMapC, SiftScopeSortC, sift_f2a_route_init_probe,
};
use crate::f2::cube::pairmap::{spm_next_res, spm_owners_res};
use crate::f2::cube::pool::sort::sift_rs_f2a_scsort_put;
use crate::f2::cube::{align8_u64, palloc_in};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_host::SiftError;
pub mod ops;
pub(crate) use ops::*;
pub unsafe extern "C" fn sift_ent_route_part_rec_cmp(a: *const c_void, b: *const c_void) -> i32 {
    let (x, y) = unsafe { (&*(a.cast::<SiftEntRoutePartRecC>()), &*(b.cast::<SiftEntRoutePartRecC>())) };
    crate::f2::cube::ord_i32(
        x.entity_id.cmp(&y.entity_id).then_with(|| x.home.cmp(&y.home)).then_with(|| x.part_gen.cmp(&y.part_gen)),
    )
}
pub unsafe fn sift_rs_f2a_homes_init(
    s: &mut SiftHomeSetC,
    mcxt: &HostMemCtx,
    budget: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let runs = palloc_in(mcxt, size_of::<SiftEntHomeC>() << SIFT_GRANULE_ROW_BITS, false).cast::<SiftEntHomeC>();
        let sr = &mut *s;
        sr.runs = runs;
        crate::f2::cube::pool::sort::sift_scsort_init(
            &mut *sr.parts.as_mut_ptr().cast(),
            mcxt,
            crate::cube::pool::sort::sort_budget(budget.cast())?,
            core::mem::size_of::<SiftEntRoutePartRecC>() as u32,
            Some(crate::f2::cube::route::sift_ent_route_part_rec_cmp),
            false,
        );
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_homes_runs(
    s: &mut SiftHomeSetC,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    h: &SiftScopeGranHeadC,
    caller: &HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (sr, hr) = (s, &*h);
        if hr.member.has_min_max
            && hr.member.nnull == 0
            && hr.member.min == hr.member.max
            && hr.has_key_zone
            && hr.key.nnull == 0
            && hr.key.min == hr.key.max
        {
            *sr.runs = SiftEntHomeC { entity_id: hr.member.min, home: hr.key.min };
            sr.nruns = 1;
            return Ok(());
        }
        let runs = sift_pg_base::guard::opt_slice_mut(sr.runs, 1 << SIFT_GRANULE_ROW_BITS);
        sr.nruns = in_context(caller.as_ptr(), || (*src).runs(gidx, runs))?.len() as u32;
        if sr.nruns > hr.nrows {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope build: entity runs exceed granule row count"));
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_homes_keep_part(s: &mut SiftHomeSetC, part_gen: u64) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sr = {
            crate::f2::cube::abi::sift_f2a_bld_phase_visit(8);
            &mut *s
        };
        for &r in sift_pg_base::guard::opt_slice(sr.runs, sr.nruns.max(0) as usize) {
            let rec = SiftEntRoutePartRecC { entity_id: r.entity_id, home: r.home, part_gen };
            sift_rs_f2a_scsort_put(&mut *sr.parts.as_mut_ptr().cast::<SiftScopeSortC>(), ptr::from_ref(&rec).cast())?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_homes_fit(
    s: &SiftHomeSetC,
    pm: &SiftScopePairMapC,
    ord: u32,
    fit_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (sr, mut fit) = (s, 0u32);
        let runs_s = sift_pg_base::guard::opt_slice(sr.runs, (sr.nruns) as usize);
        for i in 0..sr.nruns {
            let ent = runs_s[i as usize].entity_id;
            let mut it = crate::f2::cube::empty_owners();
            spm_owners_res(pm, ent, &mut it)?;
            let mut has = false;
            loop {
                let (mut key, mut more) = (0u32, false);
                spm_next_res(&mut it, &mut key, &mut more)?;
                if !more {
                    break;
                }
                if key == ord {
                    has = true;
                } else {
                    fit |= SIFT_HOMES_OTHER;
                }
            }
            if !has && ord != u32::MAX {
                fit |= SIFT_HOMES_LACK;
            }
        }
        *fit_out = fit;
        Ok(())
    }
}
pub(crate) fn sift_ent_route_base_len(hr: &SiftEntRouteHeaderC) -> u64 {
    size_of::<SiftEntRouteHeaderC>() as u64
        + 8 * (u64::from(hr.nhome_keys) + u64::from(hr.nfences) + u64::from(hr.nentities))
        + align8_u64(4 * u64::from(hr.nentities))
        + align8_u64(4 * u64::from(hr.noverflow))
}
pub(crate) unsafe fn ent_route_view_open_inner<'a>(
    s: Section<'a>,
    v: &mut SiftRouteViewC<'a>,
) -> Result<bool, sift_host::SiftError> {
    let slen = s.len();
    let hsz = size_of::<SiftEntRouteHeaderC>() as u64;
    if slen < hsz {
        return Ok(false);
    }
    v.h = s.read(0)?;
    let known = SIFT_ENT_ROUTE_HAS_PARTS | SIFT_ENT_ROUTE_MULT | SIFT_ENT_ROUTE_EXACT;
    let expect_fences = u64::from(v.h.nentities).div_ceil(u64::from(SIFT_ENT_ROUTE_FENCE));
    if v.h.magic != SIFT_ENT_ROUTE_MAGIC
        || v.h.version != SIFT_ENT_ROUTE_VER
        || (v.h.flags & !known) != 0
        || u64::from(v.h.nfences) != expect_fences
    {
        return Ok(false);
    }
    let len = sift_ent_route_base_len(&v.h);
    if (v.h.flags & SIFT_ENT_ROUTE_HAS_PARTS) != 0 {
        let ph_sz = size_of::<SiftEntRoutePartsHdrC>() as u64;
        if len + ph_sz > slen {
            return Ok(false);
        }
        let ph: SiftEntRoutePartsHdrC = s.read(len)?;
        let tail =
            ph_sz + u64::from(ph.nparts) * 8 + u64::from(ph.nentries) * (size_of::<SiftEntRoutePartTripleC>() as u64);
        if ph.magic != SIFT_ENT_ROUTE_PARTS_MAGIC || len + align8_u64(tail) != slen {
            return Ok(false);
        }
    } else if len != slen {
        return Ok(false);
    }
    v.s = s;
    v.keys = hsz;
    v.fences = v.keys + 8 * u64::from(v.h.nhome_keys);
    v.ids = v.fences + 8 * u64::from(v.h.nfences);
    v.refs = v.ids + 8 * u64::from(v.h.nentities);
    v.over = v.refs + align8_u64(4 * u64::from(v.h.nentities));
    Ok(true)
}
pub unsafe fn sift_rs_f2a_ent_route_check(s: Section<'_>) -> Result<bool, SiftError> {
    unsafe { ent_route_view_open_inner(s, &mut SiftRouteViewC::default()) }
}
#[inline]
unsafe fn get_i64(s: Section<'_>, base: u64, i: u32) -> Result<i64, sift_host::SiftError> {
    s.read(base + u64::from(i) * 8)
}
#[inline]
unsafe fn get_u32(s: Section<'_>, base: u64, i: u32) -> Result<u32, sift_host::SiftError> {
    s.read(base + u64::from(i) * 4)
}
pub(crate) unsafe fn route_member_inner(
    v: &SiftRouteViewC<'_>,
    at: u32,
    out: &mut SiftScopeMemberSpanC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ref_w = get_u32(v.s, v.refs, at)?;
        let (mut first, mut count) = (v.refs / 4 + u64::from(at), 1u32);
        if (ref_w & SIFT_ENT_ROUTE_MULTI) != 0 {
            let mut off = ref_w & !SIFT_ENT_ROUTE_MULTI;
            if off >= v.h.noverflow {
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope route: a reference outside the overflow pool",
                ));
            }
            count = get_u32(v.s, v.over, off)?;
            off += 1;
            if count <= 1 || u64::from(off) + u64::from(count) > u64::from(v.h.noverflow) {
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope route: an overflow record that does not fit the pool",
                ));
            }
            first = v.over / 4 + u64::from(off);
        }
        let id = get_i64(v.s, v.ids, at)?;
        *out = SiftScopeMemberSpanC { id, first, end: first + u64::from(count) };
        Ok(())
    }
}
