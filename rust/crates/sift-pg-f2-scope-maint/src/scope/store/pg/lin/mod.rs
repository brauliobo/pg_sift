use crate::scope::store::abi::CScopeDimPlan;
pub mod derived;
pub mod remap;
use crate::c::sift_host_free;
use crate::cube::abi::{record_bytes, record_bytes_mut};
use crate::host::p_list_free;
use crate::scope::store::dims::p1::unpack_plan;
use crate::scope::store::pg::phase_stats::sift_pg_rel_is_index;
use crate::scope::store::pg::storage;
use crate::scope::store::prebuilt_lineage::{CSiftLineageFoldBuf, CSiftLineageLog};
use crate::shared;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftManifestScopeRef;
use sift_pg_base::guard;
use sift_pg_base::pg::{FileSetRef, SharedSpill, SpillFile};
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
pub(crate) unsafe fn sift_pg_transform_to_scope_log(
    rel: &HostRel,
    log: *mut CSiftLineageLog<'_>,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        crate::scope::store::pg::pg_try_copy(|| *ok_out = crate::host::sift_transform_to_scope_log(rel, &mut *log))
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
                rel: &*rel,
                part_id: pid,
                inputs: (0..no.max(0) as usize)
                    .map(|i| &*in_p.add(i * st_sz).cast::<sift_pg_base::abi::sift_types::CSiftPartDesc>()),
                outputs: guard::opt_slice(o.cast(), nn.max(0) as usize),
                pure_granule_order: pgo,
                dead_dropped: dd,
                aborted_dropped: ad,
                folded_deltas: fd,
                fold_buf: fb.as_ref(),
            });
            if d.populated {
                let prep = &mut *pr;
                prep.xform = crate::host::sift_transform_prepare_batch(&*rel, core::slice::from_ref(&d));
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
        let mut drafts = crate::scope::store::pg::pg_try_copy(|| {
            (*dr).part_id = pid;
            crate::host::sift_transform_draft_add_folds(&mut *dr, fb.as_ref());
            crate::host::sift_transform_collect_inline_inputs(
                &*rel,
                (0..no.max(0) as usize)
                    .map(|i| &*in_p.add(i * st_sz).cast::<sift_pg_base::abi::sift_types::CSiftPartDesc>()),
            )
        })?;
        let prep = &mut *pr;
        drafts.push(*dr);
        crate::scope::store::pg::pg_try_copy(|| {
            prep.xform = crate::host::sift_transform_prepare_batch(&*rel, &drafts);
            drafts.pop();
            for draft in &mut drafts {
                crate::host::sift_transform_draft_free(draft);
            }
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
unsafe fn transform_root_present(rel: &HostRel) -> bool {
    unsafe {
        let mut rv: shared::CSiftTransformRootView = sift_pg_base::zero::FromZeros::new_zeroed();
        if crate::host::sift_transform_read_root(rel.as_ptr(), &mut rv) {
            crate::host::sift_transform_root_free(&mut rv);
            true
        } else {
            false
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_transform_has_folded_check(
    rel: &HostRel,
    retired: &[u64],
    deltas_only: bool,
    rows: Option<&mut u64>,
) -> Result<Option<bool>, sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            transform_root_present(rel).then(|| crate::host::sift_transform_has_folded(rel, retired, deltas_only, rows))
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_transform_root_exists(rel: &HostRel) -> Result<bool, sift_host::SiftError> {
    let mut exists = false;
    (unsafe { crate::scope::store::pg::pg_try_copy(|| exists = transform_root_present(rel)) })?;
    Ok(exists)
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
        p_list_free(sift_pg_base::pg::borrow::PgRef::from_raw(oids.cast()));
        if h != rel.as_ptr().cast() {
            sift_pg_base::pg::externs::table_close(h, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK);
        }
        res?;
        Ok(out)
    }
}
pub(crate) use crate::scope::store::pg::lin::derived::*;
pub(crate) use crate::scope::store::pg::lin::remap::*;
