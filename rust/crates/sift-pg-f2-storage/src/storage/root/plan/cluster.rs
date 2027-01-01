use crate::f2::storage::abi::base::CVariantExcSummary;
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::tail::prims::SIFT_PART_EXT_REMOTE;
use crate::guard::{opt_slice, run_ffi};
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_ZONE_NONE;
use sift_pg_base::pg::frame::global as pg_global;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CClusterZone {
    pub(super) tid_min: u64,
    pub(super) lo: f64,
    pub(super) hi: f64,
}
struct ClustPart {
    desc: CSiftPartDesc,
    part_id: u32,
    ngranules: u32,
}
use crate::f2::storage::compact::hybrid::ops::CSiftZone;
use crate::f2::storage::part::pin_scan::{sift_rs_f2_pin_exc, sift_rs_f2_pin_zones};
use crate::f2::storage::root::check::prims::sift_f2s3_chk_part_open_try;
#[inline]
fn exc_has(exc: &[CVariantExcSummary], g: u32, col: i32) -> bool {
    let key = (g, col as u16);
    exc.binary_search_by_key(&key, |e| (e.granule, e.col)).is_ok()
}
unsafe fn col_clustering_inner(
    index: &HostRel,
    rsi: &mut sift_pg_sys::pg::ReturnSetInfo,
    width: f64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let size = sift_pg_base::guard::host_out(leaf::RootIndexSize::default(), |output, eb| {
            leaf::f2r_index_size(index.as_ptr(), true, output, eb)
        })?;
        let mut items = Vec::new();
        let mut units = 0i64;
        crate::f2::manifest::rt::inspect::inspect_partitions_with(index, true, |e, _, parts| {
            for part in parts {
                let d = &*ptr::from_ref(part).cast::<CSiftPartDesc>();
                if d.ext_flags & SIFT_PART_EXT_REMOTE != 0 {
                    continue;
                }
                let part_id = e.part_id as u32;
                let part = sift_f2s3_chk_part_open_try(index, d, part_id)?;
                let ngranules = part.hdr().ngranules;
                items.push(ClustPart { desc: *d, part_id, ngranules });
                units += i64::from(ngranules);
            }
            Ok(true)
        })?;
        let mut za: Vec<CClusterZone> = Vec::with_capacity(units.max(0) as usize);
        for c in 0..size.ncols {
            let mut scored = false;
            if units > 0 {
                sift_pg_base::host_result!(leaf::f2r_scalar_int(index.as_ptr(), c, &mut scored))?;
            }
            za.clear();
            let mut nbad = 0i64;
            if scored {
                for item in &items {
                    let pin = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                        leaf::f2r_pin_part(index.as_ptr(), &item.desc, item.part_id, output, eb)
                    })?;
                    let zones = sift_rs_f2_pin_zones(index, &mut *pin, c)?;
                    let exc = sift_rs_f2_pin_exc(index, &mut *pin)?;
                    match zones {
                        None => {
                            nbad += i64::from(item.ngranules);
                        }
                        Some(zones) => {
                            let ng = item.ngranules as usize;
                            let zones = opt_slice(zones.as_ptr().cast::<CSiftZone>(), ng);
                            let gdir = opt_slice((*pin).gdir, ng);
                            for g in 0..ng {
                                if exc_has(exc, g as u32, c) {
                                    nbad += 1;
                                } else if (zones[g].flags & SIFT_ZONE_NONE) == 0
                                    && zones[g].nnull < u32::from(gdir[g].nrows)
                                {
                                    za.push(CClusterZone {
                                        tid_min: gdir[g].tid_min,
                                        lo: (zones[g].lo_bits as i64) as f64,
                                        hi: (zones[g].hi_bits as i64) as f64,
                                    });
                                }
                            }
                        }
                    }
                    leaf::f2r_unhold(pin);
                }
            }
            let za_ptr = if za.is_empty() { ptr::null_mut() } else { za.as_mut_ptr() };
            sift_pg_base::host_result!(crate::f2::storage::root::leaf::f2r_emit_cluster(
                rsi,
                index.as_ptr().cast(),
                c,
                units,
                za_ptr.cast(),
                za.len() as i64,
                nbad,
                width,
                scored
            ))?;
        }
        let _ = core::mem::size_of::<CClusterZone>();
        Ok(())
    }
}
pub unsafe extern "C" fn sift_f2s3_col_clustering_sql_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    width: f64,
) -> usize {
    unsafe {
        pg_global::call_out(0, |out, eb| {
            run_ffi(eb, || {
                if !(0.0..=1.0).contains(&width) {
                    return Err(sift_host::SiftError::new(sift_host::SiftErrorKind::InvalidParam {
                        msg: "width_pct must be between 0 and 100".to_owned(),
                    }));
                }
                let idx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, e| {
                    leaf::f2r_inspect_index(relid, output, e)
                })?;
                struct CloseIdx(*mut c_void);
                impl Drop for CloseIdx {
                    fn drop(&mut self) {
                        unsafe { leaf::f2r_index_close(self.0.cast(), true) };
                    }
                }
                let _cg = CloseIdx(idx.cast());
                let result = sift_pg_base::guard::host_out(ptr::null_mut(), |output, e| {
                    crate::f2::storage::root::maint::sql::f2e_srf(fcinfo, 0, output, e)
                })?;
                col_clustering_inner(&*idx.cast::<sift_abi::HostRel>(), &mut *result.cast(), width)?;
                *out = 0;
                Ok(())
            })
        })
    }
}
