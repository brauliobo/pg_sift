use crate::scope::store::abi::CScopeDimPlan;
pub mod derived;
pub mod remap;
use crate::c::sift_host_free;
use crate::cube::abi::{record_bytes, record_bytes_mut};
use crate::f2::scope::store::common;
use crate::host::p_list_free;
use crate::scope::store::dims::p1::unpack_plan;
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::phase_stats::sift_pg_rel_is_index;
use crate::scope::store::pg::storage;
use crate::scope::store::prebuilt_lineage::{CSiftLineageFoldBuf, CSiftLineageLog};
use crate::shared;
use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::{CSiftExtent, CSiftManifestScopeRef};
use sift_abi::{HostRel, SiftStatus};
use sift_pg_base::guard;
use sift_pg_base::pg::{FileSetRef, SharedSpill, SpillFile};
use sift_pg_col::host::types;
#[repr(C)]
pub(crate) struct ScopeLineagePrepared {
    pub(crate) active: bool,
    pub(crate) _pad: [u8; 7],
    pub(crate) xform: shared::CSiftTransformPrepared,
}
#[repr(C)]
pub(crate) struct LinVisitCtx<'a> {
    pub(crate) base: *mut c_void,
    pub(crate) oid: u32,
    pub(crate) visit: &'a mut dyn FnMut(&crate::cube::abi::SiftScopeMetaC),
    pub(crate) ok: bool,
}
#[repr(C)]
pub(crate) struct PreaggFloorCtx {
    pub(crate) oid: u32,
    pub(crate) sv: u64,
    pub(crate) ack: u64,
    pub(crate) hl: bool,
    pub(crate) q: bool,
    pub(crate) ok: bool,
}
#[repr(C)]
pub(crate) struct TransformEventHdr {
    pub(crate) magic: u32,
    pub(crate) version: u16,
    pub(crate) flags: u16,
    pub(crate) bytes: u32,
    pub(crate) crc32c: u32,
    pub(crate) seq: u64,
    pub(crate) manifest_before: u64,
    pub(crate) manifest_after: u64,
    pub(crate) part_id: u64,
    pub(crate) nsrc: u32,
    pub(crate) nout: u32,
    pub(crate) nruns: u32,
    pub(crate) nstates: u32,
    pub(crate) ndicts: u32,
    pub(crate) ncodes: u32,
    pub(crate) ncorrections: u32,
    pub(crate) ncol_digests: u32,
}
#[repr(C)]
pub(crate) struct TransformPart {
    pub(crate) gen_val: u64,
    pub(crate) rows: u64,
    pub(crate) ndead: u64,
    pub(crate) dv_gen: u64,
    pub(crate) delta_digest: u64,
    pub(crate) ngranules: u32,
    pub(crate) flags: u32,
}
#[repr(C)]
pub(crate) struct TransformEventView {
    pub(crate) hdr: TransformEventHdr,
    pub(crate) srcs: *const TransformPart,
    pub(crate) _rest: [u64; 16],
}
/* ---- Dim Plan FileSet I/O ---- */
/// # Safety
/// The values of `plan` have its lengths.
pub(crate) unsafe fn sift_pg_dim_plan_write_fs(
    files: FileSetRef<'_>,
    name: &CStr,
    plan: &CScopeDimPlan,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: the caller answers for the arguments.
    unsafe {
        let file = SharedSpill::create_in(files, name)?;
        let lens = guard::opt_slice(plan.dict_len, plan.ndict as usize);
        file.write(record_bytes(lens))?;
        for (k, &len) in lens.iter().enumerate().filter(|(_, len)| **len > 0) {
            file.write(guard::opt_slice((*plan.dict_str.add(k)).cast(), len as usize))?;
        }
        file.finish()
    }
}
/// # Safety
/// `plan` can be written.
pub(crate) unsafe fn sift_pg_dim_plan_read_fs(
    files: FileSetRef<'_>,
    name: &CStr,
    n: u32,
    dbytes: usize,
    plan: *mut CScopeDimPlan,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: the caller answers for the arguments.
    unsafe {
        let file = SpillFile::open_in(files, name)?;
        let lens = crate::scope::store::pg::pg_alloc_raw::<u32>(n as usize, true)?;
        let data = crate::scope::store::pg::pg_alloc_raw::<c_char>(dbytes, true)?;
        file.read(record_bytes_mut(guard::opt_slice_mut(lens, n as usize)))?;
        file.read(guard::opt_slice_mut(data.cast(), dbytes))?;
        drop(file);
        let result = unpack_plan(guard::opt_slice(lens, n as usize), data, &mut *plan);
        sift_host_free(lens);
        result
    }
}
/* ---- Transform Log / Derived Dependents / Subxact ---- */
#[inline]
pub(crate) unsafe fn sift_pg_transform_part_blocks(
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    keep: Option<&sift_pg_col::host::types::CSiftPart>,
) -> Result<Option<Vec<CSiftExtent>>, sift_host::SiftError> {
    unsafe {
        let mut ext = ptr::null_mut();
        let mut n = 0;
        let handled = crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_transform_part_blocks(
                rel,
                part,
                keep.map_or(ptr::null(), ptr::from_ref),
                &mut ext,
                &mut n,
            )
        })?;
        if !handled {
            return Ok(None);
        }
        let blocks = sift_pg_base::guard::opt_slice(ext, n as usize).to_vec();
        sift_pg_base::guard::free_opt(ext);
        Ok(Some(blocks))
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_transform_to_scope_log(
    rel: &HostRel,
    log: *mut CSiftLineageLog<'_>,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        crate::scope::store::pg::pg_try_copy(|| *ok_out = crate::host::sift_transform_to_scope_log(&*rel.as_ptr(), log))
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_transform_find_lineage_ref(
    rel: &HostRel,
    sref: *mut CSiftManifestScopeRef,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    {
        sift_pg_base::guard::call_host(|err| {
            let mut a_u1: u64 = 0;
            unsafe {
                let st = storage::sift_f2s_pg_col_meta_read_transform_find_lineage_ref(
                    rel.as_ptr().cast(),
                    sref.cast(),
                    &raw mut a_u1,
                    err,
                );
                *found_out = a_u1 != 0;
                st
            }
        })
    }
}
pub(crate) unsafe fn sift_pg_transform_prepare_generic(
    rel: &HostRel,
    pid: u64,
    in_p: *const u8,
    st_sz: usize,
    no: i32,
    o: *const u8,
    nn: i32,
    pgo: bool,
    dd: u64,
    ad: u64,
    fd: bool,
    fb: *const CSiftLineageFoldBuf,
    pr: *mut ScopeLineagePrepared,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let mut d: shared::CSiftTransformDraft = sift_pg_base::zero::FromZeros::new_zeroed();
            crate::host::sift_transform_draft_capture_generic(crate::host::SiftTransformDraftCaptureGenericArgs {
                d: &mut d,
                rel: rel.as_ptr(),
                part_id: pid,
                inputs: in_p.cast(),
                stride: st_sz,
                nold: no,
                outputs: o.cast(),
                nnew: nn,
                pure_granule_order: pgo,
                dead_dropped: dd,
                aborted_dropped: ad,
                folded_deltas: fd,
                fold_buf: fb,
            });
            if d.populated {
                let prep = &mut *pr;
                prep.xform = crate::host::sift_transform_prepare_batch(&*rel.as_ptr(), &d, 1);
                prep.active = prep.xform.active;
                crate::host::sift_transform_draft_free(&mut d);
            }
        })
    }
}
pub(crate) unsafe fn sift_pg_transform_attach_draft(
    rel: &HostRel,
    pid: u64,
    dr_raw: *mut u8,
    in_p: *const u8,
    st_sz: usize,
    no: i32,
    fb: *const CSiftLineageFoldBuf,
    pr: *mut ScopeLineagePrepared,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let dr = dr_raw.cast::<shared::CSiftTransformDraft>();
        let (mut prom, mut np) = (ptr::null_mut(), 0i32);
        crate::scope::store::pg::pg_try_copy(|| {
            (*dr).part_id = pid;
            crate::host::sift_transform_draft_add_folds(dr, fb);
            np = crate::host::sift_transform_collect_inline_inputs(&*rel.as_ptr(), in_p.cast(), st_sz, no, &mut prom);
        })?;
        let prep = &mut *pr;
        if np > 0 {
            let np_u = np as usize;
            let b_sz = (np_u + 1) * size_of::<shared::CSiftTransformDraft>();
            let b = common::host_palloc(b_sz, true)?.cast::<shared::CSiftTransformDraft>();
            sift_pg_base::guard::copy_opt(prom, b, np_u);
            sift_pg_base::guard::copy_opt(dr, b.add(np_u), 1);
            let res = crate::scope::store::pg::pg_try_copy(|| {
                prep.xform = crate::host::sift_transform_prepare_batch(&*rel.as_ptr(), b, np + 1);
                for i in 0..np_u {
                    crate::host::sift_transform_draft_free(prom.add(i));
                }
                prep.active = prep.xform.active;
            });
            sift_host_free(prom);
            sift_host_free(b);
            return res;
        }
        crate::scope::store::pg::pg_try_copy(|| {
            prep.xform = crate::host::sift_transform_prepare_batch(&*rel.as_ptr(), dr, 1);
            prep.active = prep.xform.active;
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_transform_abort(
    rel: &HostRel,
    pr: *mut ScopeLineagePrepared,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let prep = &mut *pr;
            crate::host::sift_transform_abort(&*rel.as_ptr(), &mut prep.xform);
            prep.active = false;
        })
    }
}
#[inline]
unsafe fn transform_root_present(rel: Option<&HostRel>) -> bool {
    unsafe {
        let mut rv: shared::CSiftTransformRootView = sift_pg_base::zero::FromZeros::new_zeroed();
        if crate::host::sift_transform_read_root(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), &mut rv) {
            crate::host::sift_transform_root_free(&mut rv);
            true
        } else {
            false
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_transform_has_folded_check(
    rel: *mut HostRel,
    retired: &[u64],
    deltas_only: bool,
    rows: Option<&mut u64>,
) -> Result<Option<bool>, sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            transform_root_present(rel.cast::<sift_abi::HostRel>().as_ref()).then(|| {
                crate::host::sift_transform_has_folded(
                    &*rel,
                    retired.as_ptr(),
                    retired.len() as u32,
                    deltas_only,
                    rows.map_or(ptr::null_mut(), core::ptr::from_mut),
                )
            })
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_transform_root_exists(rel: &HostRel) -> Result<bool, sift_host::SiftError> {
    let mut exists = false;
    (unsafe { crate::scope::store::pg::pg_try_copy(|| exists = transform_root_present(Some(rel))) })?;
    Ok(exists)
}
pub(crate) unsafe fn sift_pg_transform_read_part_ev(
    rel: &HostRel,
    pt: *mut types::CSiftPart,
    flags_out: &mut u32,
    srcs_out: &mut *mut u64,
    nsrc_out: &mut u32,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (mut found, mut ev) = (false, <TransformEventView as sift_pg_base::zero::FromZeros>::new_zeroed());
        (*found_out, *srcs_out, *nsrc_out) = (false, ptr::null_mut(), 0);
        let st = host_try_copy(err, || {
            found = crate::host::sift_transform_read_part_event(&*rel.as_ptr(), pt, (&raw mut ev).cast());
        });
        if st != SiftStatus::Ok || !found {
            return st;
        }
        *found_out = true;
        *flags_out = u32::from(ev.hdr.flags);
        *nsrc_out = ev.hdr.nsrc;
        if ev.hdr.nsrc > 0 {
            let n = ev.hdr.nsrc as usize;
            let arr = common::host_alloc_cur(n * size_of::<u64>(), false, err).cast::<u64>();
            if arr.is_null() {
                let _ = host_try_copy(err, || {
                    crate::host::sift_transform_event_free((&raw mut ev).cast());
                });
                return SiftStatus::ErrOom;
            }
            let arr_s = sift_pg_base::guard::opt_slice_mut(arr, n);
            let srcs_s = sift_pg_base::guard::opt_slice(ev.srcs, n);
            for j in 0..n {
                arr_s[j] = srcs_s[j].gen_val;
            }
            *srcs_out = arr;
        }
        host_try_copy(err, || {
            crate::host::sift_transform_event_free((&raw mut ev).cast());
        })
    })
}
#[inline]
pub(crate) unsafe fn sift_pg_w6b_transform_repoint(
    rel: &HostRel,
    cur: &CSiftManifestScopeRef,
    upd: &CSiftManifestScopeRef,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_transform_root_cache_repoint(&*rel.as_ptr(), cur, upd);
        })
    }
}
pub(crate) unsafe fn collect_derived_vec(rel: &HostRel, preagg: bool) -> Result<Vec<u32>, sift_host::SiftError> {
    unsafe {
        let (scope_am, preagg_am) = crate::scope::store::pg::pg_catalog_ams()?;
        let am = if preagg { preagg_am } else { scope_am };
        let base = crate::scope::store::pg::phase_stats::sift_pg_rel_oid(rel.as_ptr());
        let is_ix = sift_pg_rel_is_index(rel.as_ptr());
        let h = if is_ix {
            let indrelid = {
                let idx = sift_pg_sys::pg_relation_index(rel.as_ptr().cast());
                if idx.is_null() { 0 } else { sift_pg_sys::pg_pg_index_indrelid(idx) }
            };
            let mut oa_p0 = ptr::null_mut();
            sift_pg_base::guard::call_host(|err| {
                storage::sift_f2s_pg_table_open_collect_derived_vec(u64::from(indrelid), &raw mut oa_p0, err)
            })?;
            oa_p0
        } else {
            rel.as_ptr().cast()
        };
        let mut oids = ptr::null_mut();
        if let Err(e) =
            sift_pg_base::guard::call_host(|err| storage::sift_f2s_pg_relation_get_index_list(h, &raw mut oids, err))
        {
            if h != rel.as_ptr().cast() {
                sift_pg_base::pg::externs::table_close(h, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK);
            }
            return Err(e);
        }
        let mut out = Vec::new();
        let res: Result<(), sift_host::SiftError> = (|| {
            for o in sift_pg_base::pg::ast::list_iter_oid(oids.cast()) {
                let (mut relam, mut base_oid) = (0, 0);
                sift_pg_base::guard::call_host(|err| storage::sift_f2s_pg_relid_relam(u64::from(o), &mut relam, err))?;
                if relam as u32 == am {
                    sift_pg_base::guard::call_host(|err| {
                        storage::sift_f2s_pg_derived_base_oid(h, u64::from(o), &mut base_oid, err)
                    })?;
                    if base_oid as u32 == base {
                        out.push(o);
                    }
                }
            }
            Ok(())
        })();
        p_list_free(oids.cast());
        if h != rel.as_ptr().cast() {
            sift_pg_base::pg::externs::table_close(h, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK);
        }
        res?;
        Ok(out)
    }
}
pub(crate) use crate::scope::store::pg::lin::derived::*;
pub(crate) use crate::scope::store::pg::lin::remap::*;

sift_pg_base::from_zeros!(TransformEventView);
