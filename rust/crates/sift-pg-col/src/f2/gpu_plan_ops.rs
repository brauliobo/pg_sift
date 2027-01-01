use crate::f2::gpu_chunk::sift_gpu_chunk_fill;
use crate::host::types::CGranuleView;
use crate::{
    f2::gpu_plan::CSiftGpuDictView, f2::gpu_plan::CSiftGpuPlan, f2::gpu_plan::GpuPlanPriv,
    f2::gpu_plan::pg_hash_combine64, f2::gpu_plan::release_pins, f2::gpu_plan::sift_r3_gpu_load_granule_view,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::{HostMemCtx, HostRel};
use sift_gpu::{SIFT_VK_MAXCOLS, SiftVkKey, SiftVkTabKey, wire_gran_meta};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{global as pg_global, pg_result_out};
use sift_pg_base::pg::{McxtOps, McxtRef};
unsafe fn plan_private(plan: &CSiftGpuPlan) -> &GpuPlanPriv {
    unsafe { &*plan.priv_.cast() }
}
pub unsafe extern "C" fn sift_rs_gpu_f2_drop_priv(priv_ptr: *mut GpuPlanPriv) {
    let Some(mut pv) = (unsafe { sift_pg_base::guard::take_raw_box(priv_ptr) }) else {
        return;
    };
    release_pins(&mut pv);
}
pub unsafe extern "C" fn sift_gpu_f2_tab_key(p: *const CSiftGpuPlan, g0: u32, g1: u32, out: *mut SiftVkTabKey) {
    unsafe {
        let pv = plan_private(&*p);
        let key = SiftVkTabKey {
            spc: pv.loc.spc_oid,
            db: pv.loc.db_oid,
            rel: u64::from(pv.loc.rel_number),
            manifest_gen: pv.manifest,
            col_mask: pv.col_mask,
            granules: pg_hash_combine64(pg_hash_combine64(pv.sig, u64::from(g0)), u64::from(g1)),
            strided: 0,
        };
        *out = key;
    }
}
pub unsafe extern "C" fn sift_gpu_f2_keys(p: *const CSiftGpuPlan, out: *mut SiftVkKey) {
    unsafe {
        let plan = &*p;
        let n = (plan.ngran as usize) * (plan.ncols as usize);
        for (i, chunk) in sift_pg_base::guard::opt_slice(plan.chunk, n).iter().enumerate() {
            out.add(i).write(chunk.key);
        }
    }
}
pub unsafe extern "C" fn sift_gpu_f2_locate(
    p: *const CSiftGpuPlan,
    i: u32,
    part_id: *mut u32,
    part_gen: *mut u64,
    granule: *mut u32,
) {
    unsafe {
        let pv = plan_private(&*p);
        let idx = i as usize;
        let pp = &pv.parts[pv.part_of[idx] as usize];
        *part_id = pp.admitted.part_id;
        *part_gen = pp.admitted.part_gen;
        *granule = pv.local[idx];
    }
}
pub unsafe extern "C" fn sift_gpu_f2_part(p: *const CSiftGpuPlan, i: u32, g0: *mut u32, g1: *mut u32) {
    unsafe {
        let pv = plan_private(&*p);
        let pp = &pv.parts[i as usize];
        *g0 = pp.g0;
        *g1 = pp.g0 + pp.nsel;
    }
}
pub unsafe extern "C" fn sift_gpu_f2_dict(p: *const CSiftGpuPlan, i: u32, slot: c_int) -> CSiftGpuDictView {
    unsafe {
        let pv = plan_private(&*p);
        pv.parts[i as usize].admitted.dict[slot as usize]
    }
}
pub(super) unsafe fn sift_r3_gpu_dv_mask(
    rel: &HostRel,
    pin: &sift_abi::handles::SiftF2PartPin,
    gl: u32,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<Option<[u64; SIFT_DV_MASK_WORDS]>, SiftError> {
    unsafe {
        let mut dg = ptr::null();
        crate::host::f2_part::sift_r3_pin_dv_granule(rel.as_ptr(), pin.as_ptr().cast(), gl, &mut dg)?;
        if dg.is_null() {
            return Ok(None);
        }
        let mut mask = [0; SIFT_DV_MASK_WORDS];
        let mut n = 0u16;
        sift_pg_base::host_result!(crate::host::f2_store::sift_r3_dv_mask64(
            dg,
            snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr),
            mask.as_mut_ptr(),
            &mut n
        ))?;
        Ok(Some(mask))
    }
}
pub unsafe extern "C" fn sift_gpu_f2_plan(q: *const c_void, mcxt: *mut HostMemCtx) -> *mut c_void {
    unsafe {
        let query = &*q.cast::<super::gpu_plan::CSiftGpuQueryFull>();
        pg_result_out(query.rel, ptr::null_mut(), |out| {
            let plan = super::gpu_plan::sift_rs_gpu_f2_plan(query, McxtRef::from_raw(mcxt))?;
            *out = ptr::from_mut(plan).cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_gpu_f2_load(
    p: *mut c_void,
    g0: u32,
    gmax: u32,
    max_bytes: u64,
    resident: *const u8,
    g1: *mut u32,
    why: *mut *const c_char,
) -> bool {
    unsafe {
        pg_global::result_out(false, |ok_out| {
            let plan = &mut *p.cast::<CSiftGpuPlan>();
            let count = plan.ngran as usize * plan.ncols as usize;
            let resident = sift_pg_base::guard::opt_slice(resident, count);
            let (end_g, reason) = load_granules(plan, g0..gmax, max_bytes, resident)?;
            *g1 = end_g;
            *ok_out = reason.is_none();
            if let Some(reason) = reason {
                sift_pg_base::guard::write_opt(why, reason.as_ptr());
            }
            Ok(())
        })
    }
}
unsafe fn load_granules(
    plan: &mut CSiftGpuPlan,
    granules: core::ops::Range<u32>,
    max_bytes: u64,
    resident: &[u8],
) -> Result<(u32, Option<&'static CStr>), SiftError> {
    let g0 = granules.start;
    if granules.end > plan.ngran || plan.ncols as usize > SIFT_VK_MAXCOLS {
        return Err(SiftError::invariant("GPU load exceeds the planned granules or columns"));
    }
    unsafe {
        let pv = &mut *plan.priv_.cast::<GpuPlanPriv>();
        let ncols = plan.ncols as usize;
        let _context = sift_pg_base::pg::PgMcxtGuard::switch(pv.load_cx);
        let descriptors = sift_pg_base::guard::opt_slice(plan.gran, plan.ngran as usize);
        let entries = sift_pg_base::guard::opt_slice_mut(plan.chunk, descriptors.len() * ncols);
        pv.loaded_lo = pv.loaded_lo.min(g0);
        let (mut bytes, mut g, mut reason) = (0u64, g0, None);
        let res = (|| -> Result<(), SiftError> {
            for cur_g in granules {
                g = cur_g;
                let descriptor = &descriptors[g as usize];
                let start = g as usize * ncols;
                let row = &mut entries[start..start + ncols];
                let has_dead = !descriptor.dead.is_null();
                let meta = wire_gran_meta(plan.ncols, has_dead);
                if g > g0 && bytes + meta > max_bytes {
                    break;
                }
                let pp = &pv.parts[pv.part_of[g as usize] as usize];
                let gl = pv.local[g as usize];
                let mut chunks: [c_int; SIFT_VK_MAXCOLS] = [0; SIFT_VK_MAXCOLS];
                let mut col = [0usize; SIFT_VK_MAXCOLS];
                let mut n = 0usize;
                for (c, ch) in row.iter_mut().enumerate() {
                    let key = ch.key;
                    *ch = sift_pg_base::zero::FromZeros::new_zeroed();
                    ch.key = key;
                    let is_res = resident.get(start + c).is_some_and(|&r| r != 0);
                    if !is_res {
                        chunks[n] = (pp.admitted.phys[c] as c_int) + 1;
                        col[n] = c;
                        n += 1;
                    }
                }
                let mut data = 0u64;
                if n > 0 {
                    let expected_nrows = descriptor.nrows;
                    let mut v = <CGranuleView as sift_pg_base::zero::FromZeros>::new_zeroed();
                    let mut nrows_ok = false;
                    sift_r3_gpu_load_granule_view(
                        pv.rel,
                        pp.admitted.part.cast(),
                        gl,
                        expected_nrows,
                        chunks.as_ptr(),
                        n as c_int,
                        pv.load_cx,
                        &mut v,
                        &mut nrows_ok,
                    )?;
                    if !nrows_ok {
                        reason = Some(c"a granule of the part is not the one planned");
                        break;
                    }
                    for &c in col.iter().take(n) {
                        let zone = &*pp.admitted.zone[c].add(gl as usize);
                        let chunk = &mut row[c];
                        if let Err(why) =
                            sift_gpu_chunk_fill(&v, pp.admitted.phys[c] as c_int, pv.kinds[c], zone, chunk)
                        {
                            reason = Some(why);
                            break;
                        }
                        let clen = u64::from(chunk.len);
                        data += (clen + 7) & !7u64;
                    }
                }
                if reason.is_some() {
                    break;
                }
                if g > g0 && bytes + meta + data > max_bytes {
                    for chunk in row {
                        chunk.bytes = ptr::null();
                    }
                    break;
                }
                bytes += meta + data;
                g += 1;
            }
            Ok(())
        })();
        res?;
        pv.loaded_hi = pv.loaded_hi.max(g + u32::from(reason.is_some()));
        Ok((g, reason))
    }
}
pub unsafe extern "C" fn sift_gpu_f2_unload(p: *mut CSiftGpuPlan) {
    unsafe {
        let plan = &mut *p;
        let pv = &mut *plan.priv_.cast::<GpuPlanPriv>();
        let lo = (pv.loaded_lo as usize) * (plan.ncols as usize);
        let hi = (pv.loaded_hi as usize) * (plan.ncols as usize);
        for i in lo..hi {
            (*plan.chunk.add(i)).bytes = ptr::null();
        }
        crate::host::f2_store::pg_mcxt_reset(pv.load_cx);
        pv.loaded_lo = plan.ngran;
        pv.loaded_hi = 0;
    }
}
pub unsafe extern "C" fn sift_gpu_f2_free(p: *mut CSiftGpuPlan) {
    unsafe {
        let plan = &mut *p;
        let pv = &mut *plan.priv_.cast::<GpuPlanPriv>();
        release_pins(pv);
        if !pv.plan_cx.is_null() {
            crate::host::f2_store::pg_mcxt_delete(pv.plan_cx);
            pv.plan_cx = ptr::null_mut();
            pv.load_cx = ptr::null_mut();
        }
        pv.parts.clear();
        pv.part_of.clear();
        pv.local.clear();
        plan.gran = ptr::null_mut();
        plan.chunk = ptr::null_mut();
        plan.est_chunk = ptr::null_mut();
    }
}
