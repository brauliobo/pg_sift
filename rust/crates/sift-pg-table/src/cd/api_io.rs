use super::io::sift_rs_col_delta_head_mask;
use crate::cd::compact::CSiftColDeltaChain;
use crate::cd::dir_cov_pg::CSiftColDeltaPrune;
use crate::cd::fold::{CSiftColDeltaGc, sift_rs_col_delta_fold_gens, sift_rs_col_delta_gc};
use crate::cd::mapcache_ops::{ColDeltaMapcacheGetReq, sift_rs_col_delta_mapcache_get};
use crate::cd::point::{CSiftColDeltaTarget, sift_rs_col_delta_point};
use crate::leaf::cd_exec::{
    cdi_load_map_pruned_try, cdi_load_pruned_try, cdi_part_att_bloom_try, cdi_read_captured_try,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftColDeltaPartMap, SiftPartTailView, SiftTblVis};
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_core::sys::common::CFullTransactionId;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaDiskReader {
    pub rel: *mut sift_abi::HostRel,
    pub part_id: u32,
    pub snap_manifest_ver: u64,
    pub head_mask: *mut u32,
}

use crate::leaf::cd_fold::cd_phase_visit as sift_pg_cd_phase_visit;
/* =========================================================================
 * 2. Point, Scan, IO, MapCache, Maint direct C-ABI exports
 * ========================================================================= */
pub extern "C" fn sift_col_delta_data_head(d: Option<&CSiftColDeltaDiskReader>, tv: Option<&SiftPartTailView>) -> u32 {
    let (Some(dr), Some(tv)) = (d, tv) else { return 0 };
    unsafe {
        crate::common::tbl_pg_val(dr.rel.as_ref(), || {
            let tail = crate::leaf::cd_exec::cdp_tv_info(&*dr.rel, dr.part_id, &*ptr::from_ref(tv).cast())?;
            crate::leaf::cd_exec::cdp_read_dir_head_try(&*dr.rel, dr.part_id, dr.snap_manifest_ver, &tail)
        })
    }
}
pub unsafe fn sift_col_delta_point(
    r: *mut c_void,
    p: u32,
    tv: *const c_void,
    v: u64,
    t: *mut CSiftColDeltaTarget,
    o: *const c_void,
    c: *mut c_void,
) {
    unsafe {
        sift_pg_cd_phase_visit(1);
        let col = c.cast::<crate::types::CSiftColDeltaCollector>().as_mut();
        crate::common::tbl_pg_void(r.cast::<sift_abi::HostRel>().as_ref(), || {
            sift_rs_col_delta_point(&*r.cast(), p, &*tv.cast(), v, &mut *t, &*o.cast(), col)
        });
    }
}
pub extern "C" fn sift_col_delta_head_mask(
    d: Option<&mut CSiftColDeltaDiskReader>,
    tv: Option<&SiftPartTailView>,
) -> u32 {
    let (Some(d), Some(tv)) = (d, tv) else { return 0 };
    unsafe { crate::common::tbl_pg_val(d.rel.as_ref(), || sift_rs_col_delta_head_mask(d, &*ptr::from_ref(tv).cast())) }
}
pub unsafe extern "C" fn sift_col_delta_read_captured_chain(
    r: *mut sift_abi::HostRel,
    e: *const sift_abi::handles::SiftPartitionEntry,
    tv: *const SiftPartTailView,
    smv: u64,
    p: *const CSiftColDeltaPrune,
    c: *mut CSiftColDeltaChain,
) -> bool {
    unsafe {
        crate::common::tbl_pg_val(r.as_ref(), || {
            cdi_read_captured_try(&*r, &*e.cast(), &*tv.cast(), smv, p.as_ref(), &mut *c)
        })
    }
}
pub unsafe fn sift_col_delta_load_chain(
    r: *mut c_void,
    e: *const c_void,
    smv: u64,
    c: *mut CSiftColDeltaChain,
) -> bool {
    unsafe {
        crate::common::tbl_pg_val(r.cast::<sift_abi::HostRel>().as_ref(), || {
            cdi_load_pruned_try(&*r.cast(), &*e.cast(), smv, None, &mut *c)
        })
    }
}
pub extern "C" fn sift_col_delta_load_map_pruned(
    r: Option<&sift_abi::HostRel>,
    e: Option<&sift_abi::handles::SiftPartitionEntry>,
    tv: Option<&SiftPartTailView>,
    p: Option<&CSiftColDeltaPrune>,
    ng: u32,
    v: Option<sift_pg_base::pg::borrow::PgRef<'_, SiftTblVis>>,
    smv: u64,
    set: Option<&mut bool>,
) -> *mut SiftColDeltaPartMap {
    let (Some(r), Some(e), Some(p), Some(v)) = (r, e, p, v) else { return ptr::null_mut() };
    crate::am::pg_val(Some(r), || unsafe {
        let tv = tv.map(|t| &*ptr::from_ref(t).cast::<crate::types::CSiftPartTailView>());
        let Some(loaded) =
            cdi_load_map_pruned_try(r, &*ptr::from_ref(e).cast(), tv, p, ng, &mut *v.as_ptr().cast(), smv)?
        else {
            return Ok(ptr::null_mut());
        };
        if let Some(set) = set {
            *set = loaded.settled;
        }
        Ok(loaded.map.cast())
    })
}
pub extern "C" fn sift_col_delta_load_part_map_view(
    r: Option<&sift_abi::HostRel>,
    e: Option<&sift_abi::handles::SiftPartitionEntry>,
    tv: Option<&SiftPartTailView>,
    pg: u64,
    ng: u32,
    v: Option<sift_pg_base::pg::borrow::PgRef<'_, SiftTblVis>>,
    smv: u64,
) -> *mut SiftColDeltaPartMap {
    let p = CSiftColDeltaPrune { part_gen: pg, granule_lo: 0, granule_hi: 0, by_granule: false, attnum_bloom: 0 };
    sift_col_delta_load_map_pruned(r, e, tv, Some(&p), ng, v, smv, None)
}
pub unsafe extern "C" fn sift_col_delta_part_att_bloom(
    r: *mut sift_abi::HostRel,
    e: *const sift_abi::handles::SiftPartitionEntry,
    tv: *const SiftPartTailView,
    p: *const sift_pg_base::abi::CSiftPartDesc,
    v: *mut SiftTblVis,
    ver: u64,
    inp: u64,
) -> u64 {
    unsafe {
        crate::common::tbl_pg_val(r.cast::<sift_abi::HostRel>().as_ref(), || {
            cdi_part_att_bloom_try(
                &*r,
                &*e.cast(),
                tv.cast::<crate::types::CSiftPartTailView>().as_ref(),
                &*p.cast(),
                &mut *v.cast(),
                ver,
                inp,
            )
        })
    }
}
#[derive(Debug)]
pub struct MapcacheGetReq<'a0, 'a1> {
    pub r: *mut c_void,
    pub e: *const c_void,
    pub vt: *const c_void,
    pub ver: u64,
    pub pg: u64,
    pub ng: u32,
    pub g: u32,
    pub sc: u32,
    pub v: *mut c_void,
    pub ab: u64,
    pub m: &'a0 mut *mut c_void,
    pub set: &'a1 mut bool,
}
pub fn sift_col_delta_mapcache_get(
    MapcacheGetReq { r, e, vt, ver, pg, ng, g, sc, v, ab, m, set }: MapcacheGetReq<'_, '_>,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(r.cast(), false, |hit| {
            sift_rs_col_delta_mapcache_get(ColDeltaMapcacheGetReq {
                rel: r.cast(),
                entry: e,
                view_tail: vt,
                ver,
                part_gen: pg,
                ngranules: ng,
                granule: g,
                scope: sc,
                vis: v,
                attnum_bloom: ab,
                map_out: m,
                settled_out: set,
                hit_out: hit,
            })
        })
    }
}
pub unsafe extern "C" fn sift_col_delta_stage_event(
    r: *mut sift_abi::HostRel,
    st: *mut crate::types::CTxnStage,
    ev: c_int,
    sub: u32,
    par: u32,
) {
    unsafe {
        crate::common::tbl_pg_void(r.as_ref(), || {
            crate::leaf::cd_maint::cdf_stage_event_try(
                r.as_ref(),
                sift_pg_base::pg::borrow::PgRef::from_raw(st)
                    .ok_or_else(|| sift_host::SiftError::invariant("missing column delta stage"))?,
                ev,
                sub,
                par,
            )
        })
    };
}
pub unsafe fn sift_col_delta_gc(r: *mut c_void, p: u64, k: *const u8, fx: CFullTransactionId) -> CSiftColDeltaGc {
    unsafe {
        crate::common::tbl_pg_val(r.cast::<sift_abi::HostRel>().as_ref(), || {
            sift_rs_col_delta_gc(&*r.cast::<sift_abi::HostRel>(), p, &*k.cast(), fx.value)
        })
    }
}
#[derive(Debug)]
pub struct SiftColDeltaFoldGensArgs {
    pub r: *mut c_void,
    pub e: *const c_void,
    pub p: *const c_void,
    pub np: c_int,
    pub hz: CFullTransactionId,
    pub fs: bool,
    pub g: *mut u64,
    pub ng: c_int,
}
pub fn sift_col_delta_fold_gens(
    SiftColDeltaFoldGensArgs { r, e, p, np, hz, fs, g, ng }: SiftColDeltaFoldGensArgs,
) -> c_int {
    unsafe {
        sift_pg_cd_phase_visit(2);
        pg_result_out(r.cast(), ng, |o| {
            let parts = crate::guard::opt_slice(p.cast(), np.max(0) as usize);
            let mut gens = crate::guard::opt_slice(g, ng.max(0) as usize).to_vec();
            sift_rs_col_delta_fold_gens(
                sift_pg_base::pg::held(r.cast::<sift_abi::HostRel>()),
                &*e.cast(),
                parts,
                hz.value,
                fs,
                &mut gens,
            )?;
            crate::guard::write_slice(g, &gens);
            *o = gens.len() as c_int;
            Ok(())
        })
    }
}
