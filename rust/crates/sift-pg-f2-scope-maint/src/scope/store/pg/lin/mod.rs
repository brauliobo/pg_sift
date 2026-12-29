pub mod derived;
pub mod remap;
use crate::c::sift_host_free;
use crate::f2::scope::store::common;
use crate::host::{p_list_free, p_list_len, p_list_nth_oid};
use crate::scope::store::dims::p1::CSiftScopeDimPlan;
use crate::scope::store::impact_members::CScopeMemberArrays;
use crate::scope::store::lineage::api;
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::phase_stats::{
    sift_pg_buffile_close, sift_pg_buffile_read_exact, sift_pg_buffile_write, sift_pg_rel_is_index,
    sift_pg_w6b_buffile_create_fs, sift_pg_w6b_buffile_open_fs,
};
use crate::scope::store::pg::storage;
use crate::scope::store::prebuilt_lineage::{CSiftLineageFoldBuf, CSiftLineageLog};
use crate::shared;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::{CSiftExtent, CSiftManifestScopeRef};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::engine;
use sift_pg_base::guard;
use sift_pg_col::host::types;
#[repr(C)]
pub(crate) struct ScopeLineagePrepared {
    pub(crate) active: bool,
    pub(crate) _pad: [u8; 7],
    pub(crate) xform: shared::CSiftTransformPrepared,
}
pub(crate) use crate::f2::scope::store::pg::probe::ScopeSpecsPrefix;
#[repr(C)]
pub(crate) struct MemberReadFull {
    pub(crate) mem: crate::scope::store::abi::CMemTracker,
    pub(crate) out: *mut CScopeMemberArrays,
    pub(crate) keys: *const i64,
    pub(crate) nkeys: u32,
    pub(crate) _pad0: u32,
    pub(crate) rows: *mut c_void,
    pub(crate) last: [u64; 2],
    pub(crate) total: u32,
    pub(crate) limit: u32,
    pub(crate) map: *mut engine::CSiftKeyMap,
    pub(crate) by_key: bool,
    pub(crate) _pad1: [u8; 7],
    pub(crate) key: i64,
}
const _: () = assert!(size_of::<MemberReadFull>() == 192);
#[repr(C)]
pub(crate) struct LinVisitCtx {
    pub(crate) base: *mut c_void,
    pub(crate) oid: u32,
    pub(crate) func:
        Option<unsafe extern "C" fn(*const crate::cube::abi::SiftScopeMetaC, *mut c_void)>,
    pub(crate) arg: *mut c_void,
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
pub(crate) unsafe fn sift_pg_dim_plan_write_fs(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    plan: *const CSiftScopeDimPlan,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut f = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_w6b_buffile_create_fs(fs, name, &mut f)
        ));
        let pl = &*plan;
        let st2 = crate::status_of(
            err,
            sift_pg_buffile_write(
                f,
                pl.dict_len.cast(),
                u64::from(pl.ndict) * (size_of::<u32>() as u64),
            ),
        );
        if st2 != SiftStatus::Ok {
            let _ = crate::status_of(err, sift_pg_buffile_close(&mut f, true));
            return st2;
        }
        for (k, &len) in guard::opt_slice(pl.dict_len, pl.ndict as usize)
            .iter()
            .enumerate()
        {
            if len > 0 {
                let st3 = crate::status_of(
                    err,
                    sift_pg_buffile_write(f, (*pl.dict_str.add(k)).cast(), u64::from(len)),
                );
                if st3 != SiftStatus::Ok {
                    let _ = crate::status_of(err, sift_pg_buffile_close(&mut f, true));
                    return st3;
                }
            }
        }
        crate::status_of(err, sift_pg_buffile_close(&mut f, false))
    })
}
pub(crate) unsafe fn sift_pg_dim_plan_read_fs(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    n: u32,
    dbytes: usize,
    plan: *mut CSiftScopeDimPlan,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut f = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_w6b_buffile_open_fs(fs, name, &mut f)
        ));
        let lens_bytes = (n as usize).max(1) * size_of::<u32>();
        let lens = common::host_alloc_cur(lens_bytes, false, err).cast::<u32>();
        let data = common::host_alloc_cur(dbytes.max(1), false, err).cast::<c_char>();
        if lens.is_null() || data.is_null() {
            let _ = crate::status_of(err, sift_pg_buffile_close(&mut f, true));
            return SiftStatus::ErrOom;
        }
        let st2 = crate::status_of(
            err,
            sift_pg_buffile_read_exact(f, lens.cast(), u64::from(n) * (size_of::<u32>() as u64)),
        );
        if st2 != SiftStatus::Ok {
            let _ = crate::status_of(err, sift_pg_buffile_close(&mut f, true));
            return st2;
        }
        if dbytes > 0 {
            let st3 = crate::status_of(
                err,
                sift_pg_buffile_read_exact(f, data.cast(), dbytes as u64),
            );
            if st3 != SiftStatus::Ok {
                let _ = crate::status_of(err, sift_pg_buffile_close(&mut f, true));
                return st3;
            }
        }
        crate::try_status!(crate::status_of(err, sift_pg_buffile_close(&mut f, false)));
        let st5 = host_try_copy(err, || {
            api::sift_f2s_dim_plan_unpack(n, lens, data, plan);
        });
        sift_host_free(lens);
        st5
    })
}
/* ---- Transform Log / Derived Dependents / Subxact ---- */
pub(crate) unsafe fn sift_pg_transform_part_blocks(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    keep: *const sift_pg_col::host::types::CSiftPart,
    ext_out: &mut *mut CSiftExtent,
    n_out: &mut i32,
    handled_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *ext_out = ptr::null_mut();
        *n_out = 0;
        *handled_out = false;
        host_try_copy(err, || {
            *handled_out = crate::host::sift_transform_part_blocks(rel, part, keep, ext_out, n_out)
        })
    })
}
pub(crate) unsafe fn sift_pg_transform_to_scope_log(
    rel: *mut HostRel,
    log: *mut CSiftLineageLog,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            *ok_out = crate::host::sift_transform_to_scope_log(rel, log)
        })
    })
}
pub(crate) unsafe fn sift_pg_transform_find_lineage_ref(
    rel: *mut HostRel,
    sref: *mut CSiftManifestScopeRef,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u1: u64 = 0;
        unsafe {
            let st = storage::sift_f2s_pg_col_meta_read_transform_find_lineage_ref(
                rel.cast(),
                sref.cast(),
                &raw mut a_u1,
                err,
            );
            *found_out = a_u1 != 0;
            st
        }
    })
}
pub(crate) unsafe fn sift_pg_transform_prepare_generic(
    rel: *mut HostRel,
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
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let mut d: shared::CSiftTransformDraft = core::mem::zeroed();
            crate::host::sift_transform_draft_capture_generic(
                crate::host::SiftTransformDraftCaptureGenericArgs {
                    d: &mut d,
                    rel,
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
                },
            );
            if d.populated {
                let prep = pr;
                (*prep).xform = crate::host::sift_transform_prepare_batch(rel, &d, 1);
                (*prep).active = (*prep).xform.active;
                crate::host::sift_transform_draft_free(&mut d);
            }
        })
    })
}
pub(crate) unsafe fn sift_pg_transform_attach_draft(
    rel: *mut HostRel,
    pid: u64,
    dr_raw: *mut u8,
    in_p: *const u8,
    st_sz: usize,
    no: i32,
    fb: *const CSiftLineageFoldBuf,
    pr: *mut ScopeLineagePrepared,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let dr = dr_raw.cast::<shared::CSiftTransformDraft>();
        let (mut prom, mut np) = (ptr::null_mut(), 0i32);
        crate::try_status!(host_try_copy(err, || {
            (*dr).part_id = pid;
            crate::host::sift_transform_draft_add_folds(dr, fb);
            np = crate::host::sift_transform_collect_inline_inputs(
                rel,
                in_p.cast(),
                st_sz,
                no,
                &mut prom,
            );
        }));
        let prep = pr;
        if np > 0 {
            let np_u = np as usize;
            let b_sz = (np_u + 1) * size_of::<shared::CSiftTransformDraft>();
            let b = common::host_alloc_cur(b_sz, true, err).cast::<shared::CSiftTransformDraft>();
            if b.is_null() {
                return SiftStatus::ErrOom;
            }
            ptr::copy_nonoverlapping(prom, b, np_u);
            ptr::copy_nonoverlapping(dr, b.add(np_u), 1);
            let st2 = host_try_copy(err, || {
                (*prep).xform = crate::host::sift_transform_prepare_batch(rel, b, np + 1);
                for i in 0..np_u {
                    crate::host::sift_transform_draft_free(prom.add(i));
                }
                (*prep).active = (*prep).xform.active;
            });
            sift_host_free(prom);
            sift_host_free(b);
            return st2;
        }
        host_try_copy(err, || {
            (*prep).xform = crate::host::sift_transform_prepare_batch(rel, dr, 1);
            (*prep).active = (*prep).xform.active;
        })
    })
}
pub(crate) unsafe fn sift_pg_transform_abort(
    rel: *mut HostRel,
    pr: *mut ScopeLineagePrepared,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let prep = pr;
            crate::host::sift_transform_abort(rel, &mut (*prep).xform);
            (*prep).active = false;
        })
    })
}
unsafe fn transform_root_present(rel: *mut HostRel) -> bool {
    unsafe {
        let mut rv: shared::CSiftTransformRootView = core::mem::zeroed();
        if crate::host::sift_transform_read_root(rel, &mut rv) {
            crate::host::sift_transform_root_free(&mut rv);
            true
        } else {
            false
        }
    }
}
pub(crate) unsafe fn sift_pg_transform_has_folded_check(
    rel: *mut HostRel,
    ret: *const u64,
    nret: u32,
    donly: bool,
    rows: *mut u64,
    has_root_out: &mut bool,
    res_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *has_root_out = false;
        *res_out = false;
        host_try_copy(err, || {
            if transform_root_present(rel) {
                *has_root_out = true;
                *res_out = crate::host::sift_transform_has_folded(rel, ret, nret, donly, rows);
            }
        })
    })
}
pub(crate) unsafe fn sift_pg_transform_root_exists(
    rel: *mut HostRel,
    exists_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *exists_out = false;
        host_try_copy(err, || *exists_out = transform_root_present(rel))
    })
}
pub(crate) unsafe fn sift_pg_transform_read_part_ev(
    rel: *mut HostRel,
    pt: *mut types::CSiftPart,
    flags_out: &mut u32,
    srcs_out: &mut *mut u64,
    nsrc_out: &mut u32,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (mut found, mut ev) = (false, core::mem::zeroed::<TransformEventView>());
        (*found_out, *srcs_out, *nsrc_out) = (false, ptr::null_mut(), 0);
        let st = host_try_copy(err, || {
            found = crate::host::sift_transform_read_part_event(rel, pt, (&raw mut ev).cast());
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
            for j in 0..n {
                *arr.add(j) = (*ev.srcs.add(j)).gen_val;
            }
            *srcs_out = arr;
        }
        host_try_copy(err, || {
            crate::host::sift_transform_event_free((&raw mut ev).cast());
        })
    })
}
pub(crate) unsafe fn sift_pg_transform_prune_gens(
    rel: *mut HostRel,
    gens: *const u64,
    ngens: u32,
    mver: u64,
    mack: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        unsafe {
            let mut named = [0u64; 135]; // SiftU64Set (1080 bytes)
            crate::try_status!(storage::sift_f2s_pg_u64set_init(
                named.as_mut_ptr().cast(),
                u64::from(ngens.max(64)),
                err,
            ));
            for i in 0..ngens as usize {
                let st2 =
                    storage::sift_f2s_pg_u64set_add(named.as_mut_ptr().cast(), *gens.add(i), err);
                if st2 != SiftStatus::Ok {
                    let _ = storage::sift_f2s_pg_u64set_free(named.as_mut_ptr().cast(), err);
                    return st2;
                }
            }
            let st3 = host_try_copy(err, || {
                crate::host::sift_transform_prune(rel, named.as_mut_ptr().cast(), mver, mack);
            });
            let _ = storage::sift_f2s_pg_u64set_free(named.as_mut_ptr().cast(), err);
            st3
        }
    })
}
pub(crate) unsafe fn sift_pg_w6b_transform_repoint(
    rel: *mut HostRel,
    cur: &CSiftManifestScopeRef,
    upd: &CSiftManifestScopeRef,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::host::sift_transform_root_cache_repoint(rel, cur, upd);
        })
    })
}
pub(crate) unsafe fn collect_derived_vec(
    rel: *mut HostRel,
    preagg: bool,
    err: &mut SiftErrBuf,
) -> Result<Vec<u32>, SiftStatus> {
    let mut ca_u1: u64 = 0;
    let mut ca_u2: u64 = 0;
    let mut ca_u3: u64 = 0;
    let mut ca_u4: u64 = 0;
    let st = unsafe {
        storage::sift_f2s_pg_catalog_ams(
            &raw mut ca_u1,
            &raw mut ca_u2,
            &raw mut ca_u3,
            &raw mut ca_u4,
            err,
        )
    };
    st.into_result()?;
    let am = if preagg { ca_u2 as u32 } else { ca_u1 as u32 };
    let base = unsafe { crate::scope::store::pg::phase_stats::sift_pg_rel_oid(rel) };
    let is_ix = unsafe { sift_pg_rel_is_index(rel) };
    let h = if is_ix {
        let indrelid = unsafe {
            let idx = sift_pg_sys::pg_relation_index(rel.cast());
            if idx.is_null() {
                0
            } else {
                sift_pg_sys::pg_pg_index_indrelid(idx)
            }
        };
        let mut oa_p0 = ptr::null_mut();
        crate::check_status(unsafe {
            storage::sift_f2s_pg_table_open_collect_derived_vec(
                u64::from(indrelid),
                &raw mut oa_p0,
                err,
            )
        })?;
        oa_p0
    } else {
        rel.cast()
    };
    let mut la_p1 = ptr::null_mut();
    let st3 = unsafe { storage::sift_f2s_pg_relation_get_index_list(h, &raw mut la_p1, err) };
    if st3 != SiftStatus::Ok {
        if h != rel.cast() {
            unsafe {
                sift_pg_base::pg::externs::table_close(
                    h,
                    sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
                )
            };
        }
        return Err(st3);
    }
    let oids = la_p1;
    let n = p_list_len(oids.cast());
    let mut out = Vec::new();
    let cleanup = |oids: *mut u8, h: *mut u8| {
        p_list_free(oids.cast());
        if h != rel.cast() {
            unsafe { crate::scope::store::pg::pg_close_share(h.cast()) };
        }
    };
    for i in 0..n {
        let o = p_list_nth_oid(oids.cast(), i);
        let (mut relam, mut base_oid) = (0, 0);
        let status = unsafe { storage::sift_f2s_pg_relid_relam(u64::from(o), &mut relam, err) };
        if status != SiftStatus::Ok {
            cleanup(oids.cast(), h.cast());
            return Err(status);
        }
        if relam as u32 == am {
            let status = unsafe {
                storage::sift_f2s_pg_derived_base_oid(h, u64::from(o), &mut base_oid, err)
            };
            if status != SiftStatus::Ok {
                cleanup(oids.cast(), h.cast());
                return Err(status);
            }
            if base_oid as u32 == base {
                out.push(o);
            }
        }
    }
    p_list_free(oids.cast());
    if h != rel.cast() {
        unsafe {
            sift_pg_base::pg::externs::table_close(h, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK)
        };
    }
    Ok(out)
}
pub(crate) use crate::scope::store::pg::lin::derived::*;
pub(crate) use crate::scope::store::pg::lin::remap::*;
