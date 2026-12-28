use crate::f2::gpu_chunk::sift_gpu_chunk_fill;
use crate::host::types::CGranuleView;
use crate::{
    f2::gpu_plan::CSiftGpuDictView, f2::gpu_plan::CSiftGpuPlan, f2::gpu_plan::GpuPlanPriv,
    f2::gpu_plan::pg_hash_combine64, f2::gpu_plan::release_pins,
    f2::gpu_plan::sift_r3_gpu_load_granule_view,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_gpu::{SIFT_VK_MAXCOLS, SiftVkKey, SiftVkTabKey, wire_gran_meta};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::zero::FromZeros;
pub unsafe extern "C" fn sift_rs_gpu_f2_drop_priv(priv_ptr: *mut c_void) {
    if priv_ptr.is_null() {
        return;
    }
    let mut pv = unsafe { Box::from_raw(priv_ptr.cast::<GpuPlanPriv>()) };
    release_pins(&mut pv);
}
pub unsafe extern "C" fn sift_gpu_f2_tab_key(
    p: *const CSiftGpuPlan,
    g0: u32,
    g1: u32,
    out: *mut SiftVkTabKey,
) {
    unsafe {
        let pv = &*(*p).priv_.cast::<GpuPlanPriv>();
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
        for i in 0..n {
            *out.add(i) = (*plan.chunk.add(i)).key;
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
        let pv = &*(*p).priv_.cast::<GpuPlanPriv>();
        let idx = i as usize;
        let pp = &pv.parts[pv.part_of[idx] as usize];
        *part_id = pp.part_id;
        *part_gen = pp.part_gen;
        *granule = pv.local[idx];
    }
}
pub unsafe extern "C" fn sift_gpu_f2_part(
    p: *const CSiftGpuPlan,
    i: u32,
    g0: *mut u32,
    g1: *mut u32,
) {
    unsafe {
        let pv = &*(*p).priv_.cast::<GpuPlanPriv>();
        let pp = &pv.parts[i as usize];
        *g0 = pp.g0;
        *g1 = pp.g0 + pp.nsel;
    }
}
pub unsafe extern "C" fn sift_gpu_f2_dict(
    p: *const CSiftGpuPlan,
    i: u32,
    slot: c_int,
) -> CSiftGpuDictView {
    unsafe {
        let pv = &*(*p).priv_.cast::<GpuPlanPriv>();
        pv.parts[i as usize].dict[slot as usize]
    }
}
pub unsafe extern "C" fn sift_gpu_f2_covers(p: *const CSiftGpuPlan, part_gen: u64) -> bool {
    let pv = unsafe { &*(*p).priv_.cast::<GpuPlanPriv>() };
    pv.gens.binary_search(&part_gen).is_ok()
}
pub unsafe fn sift_r3_gpu_plan_cx_delete(cx: *mut HostMemCtx) {
    unsafe { crate::host::f2_store::pg_mcxt_delete(cx) };
}
pub unsafe fn sift_r3_gpu_load_cx_reset(cx: *mut HostMemCtx) {
    unsafe { crate::host::f2_store::pg_mcxt_reset(cx) };
}
pub use crate::host::f2_store::sift_f2d_mcxt_switch as sift_r3_gpu_switch_cx;
pub unsafe fn sift_r3_gpu_stage_has_pending(rel: *mut HostRel, out: &mut bool) {
    unsafe { *out = crate::host::f2_store::sift_stage_has_pending(rel) };
}
pub unsafe fn sift_r3_gpu_dv_mask(
    rel: *mut HostRel,
    pin: *mut c_void,
    gl: u32,
    snap: *mut sift_abi::HostSnap,
    mask_out: *mut u64,
    has_dg_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut dg = ptr::null();
        crate::try_status!(crate::guard::run_ffi(err, || {
            crate::host::f2_part::sift_r3_pin_dv_granule(rel, pin, gl, &mut dg)
        }));
        if dg.is_null() {
            *has_dg_out = false;
            return SiftStatus::Ok;
        }
        *has_dg_out = true;
        let mut n = 0u16;
        crate::host::f2_store::sift_r3_dv_mask64(dg, snap, mask_out, &mut n, err)
    }
}
pub unsafe fn sift_gpu_f2_plan(q: *const c_void, mcxt: *mut HostMemCtx) -> *mut CSiftGpuPlan {
    unsafe {
        let rel = *q.cast::<*mut c_void>();
        pg_result_out(rel.cast(), ptr::null_mut(), |out| {
            crate::f2::gpu_plan::sift_rs_gpu_f2_plan(q, mcxt, out)
        })
    }
}
pub unsafe fn sift_gpu_f2_load(
    p: *mut CSiftGpuPlan,
    g0: u32,
    gmax: u32,
    max_bytes: u64,
    resident: *const u8,
    g1: *mut u32,
    why: *mut *const c_char,
) -> bool {
    unsafe {
        pg_global::result_out(false, |ok| {
            sift_rs_gpu_f2_load(SiftRsGpuF2LoadArgs {
                p,
                g0,
                gmax,
                max_bytes,
                resident,
                g1,
                why,
                ok_out: ok,
            })
        })
    }
}
#[derive(Debug)]
pub struct SiftRsGpuF2LoadArgs {
    pub p: *mut CSiftGpuPlan,
    pub g0: u32,
    pub gmax: u32,
    pub max_bytes: u64,
    pub resident: *const u8,
    pub g1: *mut u32,
    pub why: *mut *const c_char,
    pub ok_out: *mut bool,
}
pub unsafe fn sift_rs_gpu_f2_load(
    SiftRsGpuF2LoadArgs {
        p,
        g0,
        gmax,
        max_bytes,
        resident,
        g1,
        why,
        ok_out,
    }: SiftRsGpuF2LoadArgs,
) -> Result<(), SiftError> {
    unsafe {
        let plan = &mut *p;
        let pv = &mut *plan.priv_.cast::<GpuPlanPriv>();
        let ncols = plan.ncols as usize;
        let old_cx = sift_r3_gpu_switch_cx(pv.load_cx);
        pv.loaded_lo = pv.loaded_lo.min(g0);
        let (mut bytes, mut g, mut ok) = (0u64, g0, true);
        let res = (|| -> Result<(), SiftError> {
            while g < gmax && ok {
                let has_dead = !(*plan.gran.add(g as usize)).dead.is_null();
                let meta = wire_gran_meta(plan.ncols, has_dead);
                if g > g0 && bytes + meta > max_bytes {
                    break;
                }
                let pp = &pv.parts[pv.part_of[g as usize] as usize];
                let gl = pv.local[g as usize];
                let mut chunks: [c_int; SIFT_VK_MAXCOLS] = [0; SIFT_VK_MAXCOLS];
                let mut col = [0usize; SIFT_VK_MAXCOLS];
                let mut n = 0usize;
                for c in 0..ncols {
                    let idx = (g as usize) * ncols + c;
                    {
                        let ch = &mut *plan.chunk.add(idx);
                        let key = ch.key;
                        ptr::write_bytes(ch, 0, 1);
                        ch.key = key;
                    }
                    let is_res = !resident.is_null() && *resident.add(idx) != 0;
                    if !is_res {
                        chunks[n] = (pp.phys[c] as i32) + 1;
                        col[n] = c;
                        n += 1;
                    }
                }
                let mut data = 0u64;
                if n > 0 {
                    let expected_nrows = (*plan.gran.add(g as usize)).nrows;
                    let mut view: CGranuleView = FromZeros::new_zeroed();
                    let mut nrows_ok = false;
                    sift_r3_gpu_load_granule_view(
                        pv.rel,
                        pp.part.cast(),
                        gl,
                        expected_nrows,
                        chunks.as_ptr(),
                        n as i32,
                        pv.load_cx,
                        &raw mut view,
                        &mut nrows_ok,
                    )?;
                    if !nrows_ok {
                        if !why.is_null() {
                            *why = c"a granule of the part is not the one planned".as_ptr();
                        }
                        ok = false;
                        break;
                    }
                    let v = view;
                    for &c in col.iter().take(n) {
                        let idx = (g as usize) * ncols + c;
                        let filled = {
                            let ch = plan.chunk.add(idx);
                            let z = pp.zone[c].add(gl as usize);
                            sift_gpu_chunk_fill(&v, pp.phys[c] as i32, pv.kinds[c], z, ch, why)
                        };
                        if !filled {
                            ok = false;
                            break;
                        }
                        let clen = u64::from((*plan.chunk.add(idx)).len);
                        data += (clen + 7) & !7u64;
                    }
                }
                if !ok {
                    break;
                }
                if g > g0 && bytes + meta + data > max_bytes {
                    for c in 0..ncols {
                        (*plan.chunk.add((g as usize) * ncols + c)).bytes = ptr::null();
                    }
                    break;
                }
                bytes += meta + data;
                g += 1;
            }
            Ok(())
        })();
        sift_r3_gpu_switch_cx(old_cx);
        res?;
        pv.loaded_hi = pv.loaded_hi.max(if ok { g } else { g + 1 });
        *g1 = g;
        *ok_out = ok;
        Ok(())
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
        sift_r3_gpu_load_cx_reset(pv.load_cx);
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
            sift_r3_gpu_plan_cx_delete(pv.plan_cx);
            pv.plan_cx = ptr::null_mut();
            pv.load_cx = ptr::null_mut();
        }
        pv.parts.clear();
        pv.part_of.clear();
        pv.local.clear();
        pv.gens.clear();
        plan.gran = ptr::null_mut();
        plan.chunk = ptr::null_mut();
        plan.est_chunk = ptr::null_mut();
    }
}
