//! `sift.col_clustering` for Format 2 (replaces `src/host_pg/f2_root_pg_cluster.c`).

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::format::SIFT_ZONE_NONE;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{CGranuleDesc, CVariantExcSummary};
use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftPart, CSiftPartDesc};
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::SIFT_PART_EXT_REMOTE;
use crate::f2d_storage_ffi::hybrid_ops_ffi::CSiftZone;
use crate::guard::{opt_slice, run_ffi};
use crate::r3_f2_pc_ffi::pg_rs_call;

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

use super::prims::{
    sift_f2s3_cluster_col_scored, sift_f2s3_cluster_collect_try, sift_f2s3_cluster_emit_row_try,
    sift_f2s3_cluster_pin_unhold, sift_f2s3_cluster_pin_zones_try,
};
use crate::f2d_storage_ffi::f2_check_ffi::prims::sift_f2s3_chk_part_open_try;

struct CollectState {
    items: Vec<ClustPart>,
    units: i64,
    err: Option<sift_host::SiftError>,
}

unsafe extern "C" fn collect_part_cb(
    rel: *mut c_void,
    part_id: u64,
    pd: *const CSiftPartDesc,
    np: c_int,
    arg: *mut c_void,
) -> bool {
    // SAFETY: `arg` points to `CollectState` alive on stack.
    let st = unsafe { &mut *arg.cast::<CollectState>() };
    let n = usize::try_from(np).unwrap_or(0);
    // SAFETY: `pd` holds `n` descriptors.
    let descs = unsafe { opt_slice(pd, n) };
    for d in descs {
        if (d.ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
            continue;
        }
        let mut part_ptr = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_f2s3_chk_part_open_try` uses `SIFT_HOST_TRY`.
        let rc =
            unsafe { sift_f2s3_chk_part_open_try(rel, d, part_id as u32, &mut part_ptr, &mut eb) };
        if rc != SiftStatus::Ok {
            st.err = Some(err_from_buf(rc, &eb));
            return false;
        }
        // SAFETY: `part_ptr` is newly opened.
        let ng = unsafe { (*part_ptr).hdr.ngranules };
        st.items.push(ClustPart {
            desc: *d,
            part_id: part_id as u32,
            ngranules: ng,
        });
        st.units += i64::from(ng);
    }
    true
}

#[inline]
fn exc_has(exc: &[CVariantExcSummary], g: u32, col: i32) -> bool {
    let key = (g, col as u16);
    exc.binary_search_by_key(&key, |e| (e.granule, e.col))
        .is_ok()
}

/// Core implementation of `sift_f2_col_clustering`.
///
unsafe fn col_clustering_inner(
    index: *mut c_void,
    rsi: *mut c_void,
    width: f64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut ceb = SiftErrBuf::zeroed();
        let mut state = CollectState {
            items: Vec::new(),
            units: 0,
            err: None,
        };
        let mut ncols: c_int = 0;
        let st = sift_f2s3_cluster_collect_try(
            index,
            collect_part_cb,
            (&raw mut state).cast(),
            &mut ncols,
            &mut ceb,
        );
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &ceb));
        }
        if let Some(e) = state.err.take() {
            return Err(e);
        }
        let mut za: Vec<CClusterZone> = Vec::with_capacity(state.units.max(0) as usize);
        for c in 0..ncols {
            let scored = state.units > 0 && sift_f2s3_cluster_col_scored(index, c);
            za.clear();
            let mut nbad = 0i64;
            if scored {
                for item in &state.items {
                    let mut pin = ptr::null_mut();
                    let mut zones_ptr = ptr::null();
                    let mut exc_ptr = ptr::null();
                    let mut nexc: c_int = 0;
                    let mut gdir_ptr = ptr::null();
                    let st = sift_f2s3_cluster_pin_zones_try(
                        index,
                        &item.desc,
                        item.part_id,
                        c,
                        &mut pin,
                        &mut zones_ptr,
                        &mut exc_ptr,
                        &mut nexc,
                        &mut gdir_ptr,
                        &mut ceb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    if zones_ptr.is_null() {
                        nbad += i64::from(item.ngranules);
                    } else {
                        let ng = item.ngranules as usize;
                        let zones = opt_slice(zones_ptr, ng);
                        let exc = opt_slice(exc_ptr, usize::try_from(nexc).unwrap_or(0));
                        let gdir = opt_slice(gdir_ptr, ng);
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
                    sift_f2s3_cluster_pin_unhold(pin);
                }
            }
            let za_ptr = if za.is_empty() {
                ptr::null_mut()
            } else {
                za.as_mut_ptr()
            };
            let st = sift_f2s3_cluster_emit_row_try(
                rsi,
                index,
                c,
                state.units,
                za_ptr,
                za.len() as i64,
                nbad,
                width,
                scored,
                &mut ceb,
            );
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &ceb));
            }
        }
        let _ = zeroed::<CClusterZone>;
        Ok(())
    }
}

/// Core implementation of `sift_f2_col_clustering`.
///
/// # Safety
/// `fcinfo` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_col_clustering_sql_rs(
    fcinfo: *mut c_void,
    relid: u32,
    width: f64,
) -> usize {
    use crate::f2d_storage_ffi::f2_root_host::F2rCall;
    use crate::guard::host_try;
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(ptr::null_mut(), 0, |out, eb| {
            run_ffi(eb, || {
                if !(0.0..=1.0).contains(&width) {
                    return Err(sift_host::SiftError::InvalidParam {
                        msg: "width_pct must be between 0 and 100".to_owned(),
                    });
                }
                let mut oc = F2rCall::new();
                oc.i[0] = 4;
                oc.u[0] = u64::from(relid);
                host_try(|e| oc.r(19, e))?;
                let idx = oc.p[0];
                struct CloseIdx(*mut c_void);
                impl Drop for CloseIdx {
                    fn drop(&mut self) {
                        let mut cc = F2rCall::new();
                        cc.i[0] = 3;
                        cc.p[0] = self.0;
                        unsafe { cc.r_void(19) };
                    }
                }
                let _cg = CloseIdx(idx);
                let mut sc = F2rCall::new();
                sc.i[0] = 2;
                sc.p[0] = fcinfo;
                host_try(|e| sc.e(49, e))?;
                col_clustering_inner(idx, sc.p[1], width)?;
                *out = 0;
                Ok(())
            })
        })
    }
}
