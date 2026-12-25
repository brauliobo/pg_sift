//! Rust orchestration replacing the loops and multi-step PG sequences from
//! `f2_scope_pg_lin_leaf.c`, `f2_scope_pg_rel.c`, `f2_scope_pg_w4_leaf.c`,
//! and `f2_scope_pg_w6a_leaf.c`.

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::{CSiftExtent, CSiftManifestScopeRef};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_mem_budget_bytes};
use crate::f2a_cube_ffi::abi::{SiftScopeMetaC, SiftScopePairMapC};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::planner_ir_ffi::pl_cte_leaf::{p_list_free, p_list_len, p_list_nth_oid};

use super::super::dims_p1_ffi::CSiftScopeDimPlan;
use super::super::impact_members::{CSiftScopeMembers, sift_rs_f2b_member_finish};
use super::super::lineage_handoff_ffi::CSiftHandoffAffPart;
use super::super::lineage_remap_ffi::{CScopeGenerationRunV3, CSiftHandoffRemap};
use super::super::prebuilt_lineage_ffi::{CSiftLineageFoldBuf, CSiftLineageLog};
use super::super::refresh_budget::CSiftF2PartDiff;
use super::super::store_structs::{CGenMap, CSiftPart};
use super::super::w6_structs::{CDerivedLedger, CExtVec, CScopeHandoffPlan, CScopeStorageFull};
use super::leaves_a::{
    sift_pg_buffile_close, sift_pg_buffile_read_exact, sift_pg_buffile_write,
    sift_pg_mcxt_create_exact, sift_pg_mcxt_switch, sift_pg_rel_is_index, sift_pg_snap_unregister,
    sift_pg_w4_table_close_nolock, sift_pg_w6b_buffile_create_fs, sift_pg_w6b_buffile_open_fs,
};
use super::leaves_b::{sift_pg_f2_store_open, sift_pg_part_blocks, sift_pg_part_open};
use super::{
    F2ScopeArgs, host_try_copy, pg_a, pg_b, pg_err_a, pg_q, pg_q_p, sift_col_meta_read,
    sift_scope_am_pairs,
};

#[repr(C)]
pub(super) struct ScopeLineagePrepared {
    pub(super) active: bool,
    pub(super) _pad: [u8; 7],
    pub(super) xform: crate::f2d_storage_ffi::xform_log_ffi::CSiftTransformPrepared,
}

#[repr(C)]
pub(super) struct ScopeSpecsPrefix {
    pub(super) n: i32,
    pub(super) _pad: i32,
    pub(super) s: [*const super::probe_ops::ScopeSpecFull; 4],
}

#[repr(C)]
pub(super) struct MemberReadFull {
    pub(super) mem: super::super::w6_structs::CMemTracker,
    pub(super) out: *mut CSiftScopeMembers,
    pub(super) keys: *const i64,
    pub(super) nkeys: u32,
    pub(super) _pad0: u32,
    pub(super) rows: *mut c_void,
    pub(super) last: [u64; 2],
    pub(super) total: u32,
    pub(super) limit: u32,
    pub(super) map: *mut c_void,
    pub(super) by_key: bool,
    pub(super) _pad1: [u8; 7],
    pub(super) key: i64,
}
const _: () = assert!(size_of::<MemberReadFull>() == 192);

#[repr(C)]
pub(super) struct HandoffPlanPrefix {
    pub(super) is_v3: bool,
    pub(super) any_remapped: bool,
    pub(super) _pad0: [u8; 2],
    pub(super) new_nparts: u32,
    pub(super) new_total_g: u64,
    pub(super) new_max_gen: u64,
    pub(super) nproduced_added: u32,
    pub(super) nextra_added: u32,
    pub(super) min_extra_added: u32,
    pub(super) _pad1: u32,
    pub(super) extra_added: *mut crate::f2a_cube_ffi::abi::SiftScopeNewPartC,
    pub(super) _rest: [u8; 4520],
}

#[repr(C)]
pub(super) struct LinVisitCtx {
    pub(super) base: *mut c_void,
    pub(super) oid: u32,
    pub(super) func: Option<unsafe extern "C" fn(*const c_void, *mut c_void)>,
    pub(super) arg: *mut c_void,
    pub(super) ok: bool,
}

#[repr(C)]
pub(super) struct PreaggFloorCtx {
    pub(super) oid: u32,
    pub(super) sv: u64,
    pub(super) ack: u64,
    pub(super) hl: bool,
    pub(super) q: bool,
    pub(super) ok: bool,
}

#[repr(C)]
pub(super) struct TransformEventHdr {
    pub(super) magic: u32,
    pub(super) version: u16,
    pub(super) flags: u16,
    pub(super) bytes: u32,
    pub(super) crc32c: u32,
    pub(super) seq: u64,
    pub(super) manifest_before: u64,
    pub(super) manifest_after: u64,
    pub(super) part_id: u64,
    pub(super) nsrc: u32,
    pub(super) nout: u32,
    pub(super) nruns: u32,
    pub(super) nstates: u32,
    pub(super) ndicts: u32,
    pub(super) ncodes: u32,
    pub(super) ncorrections: u32,
    pub(super) ncol_digests: u32,
}

#[repr(C)]
pub(super) struct TransformPart {
    pub(super) gen_val: u64,
    pub(super) rows: u64,
    pub(super) ndead: u64,
    pub(super) dv_gen: u64,
    pub(super) delta_digest: u64,
    pub(super) ngranules: u32,
    pub(super) flags: u32,
}

#[repr(C)]
pub(super) struct TransformEventView {
    pub(super) hdr: TransformEventHdr,
    pub(super) srcs: *const TransformPart,
    pub(super) _rest: [u64; 16],
}

/* ---- Dim Plan FileSet I/O ---- */

pub(crate) unsafe fn sift_pg_dim_plan_write_fs(
    fs: *mut c_void,
    name: *const c_char,
    plan: *const CSiftScopeDimPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut f: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_w6b_buffile_create_fs(fs, name, &mut f, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let pl = unsafe { &*plan };
    let st2 = unsafe {
        sift_pg_buffile_write(
            f,
            pl.dict_len.cast(),
            u64::from(pl.ndict) * (size_of::<u32>() as u64),
            err,
        )
    };
    if st2 != SiftStatus::Ok {
        let _ = unsafe { sift_pg_buffile_close(&mut f, true, err) };
        return st2;
    }
    for k in 0..pl.ndict as usize {
        let len = unsafe { *pl.dict_len.add(k) };
        if len > 0 {
            let st3 = unsafe {
                sift_pg_buffile_write(f, (*pl.dict_str.add(k)).cast(), u64::from(len), err)
            };
            if st3 != SiftStatus::Ok {
                let _ = unsafe { sift_pg_buffile_close(&mut f, true, err) };
                return st3;
            }
        }
    }
    unsafe { sift_pg_buffile_close(&mut f, false, err) }
}

pub(crate) unsafe fn sift_pg_dim_plan_read_fs(
    fs: *mut c_void,
    name: *const c_char,
    n: u32,
    dbytes: usize,
    plan: *mut CSiftScopeDimPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut f: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_w6b_buffile_open_fs(fs, name, &mut f, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let lens_bytes = (n as usize).max(1) * size_of::<u32>();
    let lens =
        unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), lens_bytes, 0, false, err) }
            .cast::<u32>();
    let data = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            dbytes.max(1),
            0,
            false,
            err,
        )
    }
    .cast::<c_char>();
    if lens.is_null() || data.is_null() {
        let _ = unsafe { sift_pg_buffile_close(&mut f, true, err) };
        return SiftStatus::ErrOom;
    }
    let st2 = unsafe {
        sift_pg_buffile_read_exact(
            f,
            lens.cast(),
            u64::from(n) * (size_of::<u32>() as u64),
            err,
        )
    };
    if st2 != SiftStatus::Ok {
        let _ = unsafe { sift_pg_buffile_close(&mut f, true, err) };
        return st2;
    }
    if dbytes > 0 {
        let st3 = unsafe { sift_pg_buffile_read_exact(f, data.cast(), dbytes as u64, err) };
        if st3 != SiftStatus::Ok {
            let _ = unsafe { sift_pg_buffile_close(&mut f, true, err) };
            return st3;
        }
    }
    let st4 = unsafe { sift_pg_buffile_close(&mut f, false, err) };
    if st4 != SiftStatus::Ok {
        return st4;
    }
    let st5 = unsafe {
        host_try_copy(
            || {
                super::super::scope_lineage_api::sift_f2s_dim_plan_unpack(
                    n,
                    lens,
                    data,
                    plan.cast(),
                );
            },
            err,
        )
    };
    unsafe { sift_host_free(lens.cast()) };
    st5
}

/* ---- Transform Log / Derived Dependents / Subxact ---- */

pub(crate) unsafe fn sift_pg_transform_part_blocks(
    rel: *mut c_void,
    part: *const c_void,
    keep: *const c_void,
    ext_out: *mut *mut CSiftExtent,
    n_out: *mut i32,
    handled_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ext_out = ptr::null_mut();
        *n_out = 0;
        *handled_out = false;
        host_try_copy(
            || {
                *handled_out =
                    crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::sift_transform_part_blocks(
                        rel,
                        part.cast(),
                        keep.cast(),
                        ext_out.cast(),
                        n_out,
                    );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_transform_to_scope_log(
    rel: *mut c_void,
    log: *mut CSiftLineageLog,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out = crate::f2d_storage_ffi::xform_resolve_api::sift_transform_to_scope_log(
                    rel,
                    log.cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_transform_find_lineage_ref(
    rel: *mut c_void,
    sref: *mut CSiftManifestScopeRef,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = rel;
    a.p[1] = sref.cast();
    unsafe {
        *found_out = false;
        let st = pg_b(31, &mut a, err);
        *found_out = a.u[1] != 0;
        st
    }
}

pub(crate) unsafe fn sift_pg_transform_prepare_generic(
    rel: *mut c_void,
    pid: u64,
    in_p: *const u8,
    st_sz: usize,
    no: i32,
    o: *const c_void,
    nn: i32,
    pgo: bool,
    dd: u64,
    ad: u64,
    fd: bool,
    fb: *const CSiftLineageFoldBuf,
    pr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let mut d: crate::f2d_storage_ffi::xform_draft_ffi::CSiftTransformDraft =
                    core::mem::zeroed();
                crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::sift_transform_draft_capture_generic(
                    &mut d, rel, pid, in_p.cast(), st_sz, no, o.cast(), nn, pgo, dd, ad, fd, fb.cast(),
                );
                if d.populated {
                    let prep = pr.cast::<ScopeLineagePrepared>();
                    (*prep).xform =
                        crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::sift_transform_prepare_batch(
                            rel, &d, 1,
                        );
                    (*prep).active = (*prep).xform.active;
                    crate::f2d_storage_ffi::xform_batch_ffi::sift_transform_draft_free(&mut d);
                }
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_transform_attach_draft(
    rel: *mut c_void,
    pid: u64,
    dr_raw: *mut c_void,
    in_p: *const u8,
    st_sz: usize,
    no: i32,
    fb: *const CSiftLineageFoldBuf,
    pr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let dr = dr_raw.cast::<crate::f2d_storage_ffi::xform_draft_ffi::CSiftTransformDraft>();
    let mut prom: *mut crate::f2d_storage_ffi::xform_draft_ffi::CSiftTransformDraft =
        ptr::null_mut();
    let mut np = 0i32;
    let st = unsafe {
        host_try_copy(
            || {
                (*dr).part_id = pid;
                crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::sift_transform_draft_add_folds(
                    dr, fb.cast(),
                );
                np = crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::sift_transform_collect_inline_inputs(
                    rel, in_p.cast(), st_sz, no, &mut prom,
                );
            },
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let prep = pr.cast::<ScopeLineagePrepared>();
    if np > 0 {
        let np_u = np as usize;
        let b_sz =
            (np_u + 1) * size_of::<crate::f2d_storage_ffi::xform_draft_ffi::CSiftTransformDraft>();
        let b = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), b_sz, 0, true, err) }
            .cast::<crate::f2d_storage_ffi::xform_draft_ffi::CSiftTransformDraft>();
        if b.is_null() {
            return SiftStatus::ErrOom;
        }
        unsafe {
            ptr::copy_nonoverlapping(prom, b, np_u);
            ptr::copy_nonoverlapping(dr, b.add(np_u), 1);
        }
        let st2 = unsafe {
            host_try_copy(
                || {
                    (*prep).xform =
                        crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::sift_transform_prepare_batch(
                            rel, b, np + 1,
                        );
                    for i in 0..np_u {
                        crate::f2d_storage_ffi::xform_batch_ffi::sift_transform_draft_free(
                            prom.add(i),
                        );
                    }
                    (*prep).active = (*prep).xform.active;
                },
                err,
            )
        };
        unsafe {
            sift_host_free(prom.cast());
            sift_host_free(b.cast());
        }
        return st2;
    }
    unsafe {
        host_try_copy(
            || {
                (*prep).xform =
                    crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::sift_transform_prepare_batch(
                        rel, dr, 1,
                    );
                (*prep).active = (*prep).xform.active;
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_transform_abort(
    rel: *mut c_void,
    pr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let prep = pr.cast::<ScopeLineagePrepared>();
                crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::sift_transform_abort(
                    rel,
                    &mut (*prep).xform,
                );
                (*prep).active = false;
            },
            err,
        )
    }
}

unsafe fn transform_root_present(rel: *mut c_void) -> bool {
    let mut rv: crate::f2d_storage_ffi::xform_root_cache_ffi::CSiftTransformRootView =
        unsafe { core::mem::zeroed() };
    if unsafe {
        crate::f2d_storage_ffi::compact_core_ffi::xform_rcache_api::sift_transform_read_root(
            rel, &mut rv,
        )
    } {
        unsafe {
            crate::f2d_storage_ffi::compact_core_ffi::xform_rcache_api::sift_transform_root_free(
                &mut rv,
            );
        }
        true
    } else {
        false
    }
}

pub(crate) unsafe fn sift_pg_transform_has_folded_check(
    rel: *mut c_void,
    ret: *const u64,
    nret: u32,
    donly: bool,
    rows: *mut u64,
    has_root_out: *mut bool,
    res_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *has_root_out = false;
        *res_out = false;
        host_try_copy(
            || {
                if transform_root_present(rel) {
                    *has_root_out = true;
                    *res_out = crate::f2d_storage_ffi::xform_resolve_api::sift_transform_has_folded(
                        rel, ret, nret, donly, rows,
                    );
                }
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_transform_root_exists(
    rel: *mut c_void,
    exists_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *exists_out = false;
        host_try_copy(
            || {
                *exists_out = transform_root_present(rel);
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_transform_read_part_ev(
    rel: *mut c_void,
    pt: *mut c_void,
    flags_out: *mut u32,
    srcs_out: *mut *mut u64,
    nsrc_out: *mut u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (mut found, mut ev) = (false, unsafe { core::mem::zeroed::<TransformEventView>() });
    unsafe {
        (*found_out, *srcs_out, *nsrc_out) = (false, ptr::null_mut(), 0);
    }
    let st = unsafe {
        host_try_copy(
            || {
                found =
                    crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::sift_transform_read_part_event(
                        rel,
                        pt.cast(),
                        (&raw mut ev).cast(),
                    );
            },
            err,
        )
    };
    if st != SiftStatus::Ok || !found {
        return st;
    }
    unsafe {
        *found_out = true;
        *flags_out = u32::from(ev.hdr.flags);
        *nsrc_out = ev.hdr.nsrc;
    }
    if ev.hdr.nsrc > 0 {
        let n = ev.hdr.nsrc as usize;
        let arr = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                n * size_of::<u64>(),
                0,
                false,
                err,
            )
        }
        .cast::<u64>();
        if arr.is_null() {
            let _ = unsafe {
                host_try_copy(
                    || {
                        crate::f2d_storage_ffi::xform_batch_ffi::sift_transform_event_free(
                            (&raw mut ev).cast(),
                        );
                    },
                    err,
                )
            };
            return SiftStatus::ErrOom;
        }
        for j in 0..n {
            unsafe { *arr.add(j) = (*ev.srcs.add(j)).gen_val };
        }
        unsafe { *srcs_out = arr };
    }
    unsafe {
        host_try_copy(
            || {
                crate::f2d_storage_ffi::xform_batch_ffi::sift_transform_event_free(
                    (&raw mut ev).cast(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_transform_prune_gens(
    rel: *mut c_void,
    gens: *const u64,
    ngens: u32,
    mver: u64,
    mack: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut named = [0u64; 135]; // SiftU64Set (1080 bytes)
    let mut ia = F2ScopeArgs::default();
    ia.u[0] = 4;
    ia.p[0] = named.as_mut_ptr().cast();
    ia.u[1] = u64::from(ngens.max(64));
    let st = unsafe { pg_b(31, &mut ia, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    for i in 0..ngens as usize {
        let mut aa = F2ScopeArgs::default();
        aa.u[0] = 5;
        aa.p[0] = named.as_mut_ptr().cast();
        aa.u[1] = unsafe { *gens.add(i) };
        let st2 = unsafe { pg_b(31, &mut aa, err) };
        if st2 != SiftStatus::Ok {
            let mut fa = F2ScopeArgs::default();
            fa.u[0] = 6;
            fa.p[0] = named.as_mut_ptr().cast();
            let _ = unsafe { pg_b(31, &mut fa, err) };
            return st2;
        }
    }
    let st3 = unsafe {
        host_try_copy(
            || {
                crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::sift_transform_prune(
                    rel,
                    named.as_mut_ptr().cast(),
                    mver,
                    mack,
                );
            },
            err,
        )
    };
    let mut fa = F2ScopeArgs::default();
    fa.u[0] = 6;
    fa.p[0] = named.as_mut_ptr().cast();
    let _ = unsafe { pg_b(31, &mut fa, err) };
    st3
}

pub(crate) unsafe fn sift_pg_w6b_transform_repoint(
    rel: *mut c_void,
    cur: *const CSiftManifestScopeRef,
    upd: *const CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::f2d_storage_ffi::compact_core_ffi::xform_rcache_api::sift_transform_root_cache_repoint(
                    rel,
                    cur.cast(),
                    upd.cast(),
                );
            },
            err,
        )
    }
}

pub(super) unsafe fn collect_derived_vec(
    rel: *mut c_void,
    preagg: bool,
    err: *mut SiftErrBuf,
) -> Result<Vec<u32>, SiftStatus> {
    let mut ca = F2ScopeArgs::default();
    ca.u[0] = 7;
    let st = unsafe { pg_b(1, &mut ca, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let am = if preagg {
        ca.u[2] as u32
    } else {
        ca.u[1] as u32
    };
    let base = unsafe { super::leaves_a::sift_pg_rel_oid(rel) };
    let is_ix = unsafe { sift_pg_rel_is_index(rel) };
    let h = if is_ix {
        let indrelid = unsafe { pg_q_p(20, 17, rel) as u32 };
        let mut oa = F2ScopeArgs::default();
        oa.u[0] = 3;
        oa.u[1] = u64::from(indrelid);
        let st2 = unsafe { pg_b(0, &mut oa, err) };
        if st2 != SiftStatus::Ok {
            return Err(st2);
        }
        oa.p[0]
    } else {
        rel
    };
    let mut la = F2ScopeArgs::default();
    la.u[0] = 6;
    la.p[0] = h;
    let st3 = unsafe { pg_b(1, &mut la, err) };
    if st3 != SiftStatus::Ok {
        if h != rel {
            let mut cl = F2ScopeArgs::default();
            cl.u[1] = 1;
            cl.p[0] = h;
            let _ = unsafe { pg_q(25, &mut cl) };
        }
        return Err(st3);
    }
    let oids = la.p[1];
    let n = p_list_len(oids as usize as u64);
    let mut out = Vec::new();
    let cleanup = |oids: *mut c_void, h: *mut c_void| {
        p_list_free(oids as usize as u64);
        if h != rel {
            unsafe { super::pg_close_share(0, h) };
        }
    };
    for i in 0..n {
        let o = p_list_nth_oid(oids as usize as u64, i);
        let ra = match unsafe { super::pg_b_call(1, 2, &[], &[u64::from(o)], &[], err) } {
            Ok(a) => a,
            Err(st) => {
                cleanup(oids, h);
                return Err(st);
            }
        };
        if ra.u[2] as u32 == am {
            let ba = match unsafe { super::pg_b_call(1, 3, &[h], &[u64::from(o)], &[], err) } {
                Ok(a) => a,
                Err(st) => {
                    cleanup(oids, h);
                    return Err(st);
                }
            };
            if ba.u[2] as u32 == base {
                out.push(o);
            }
        }
    }
    p_list_free(oids as usize as u64);
    if h != rel {
        let mut cl = F2ScopeArgs::default();
        cl.u[1] = 1;
        cl.p[0] = h;
        let _ = unsafe { pg_q(25, &mut cl) };
    }
    Ok(out)
}

#[allow(unused_imports)]
pub(crate) use super::lin_ops_2::*;
#[allow(unused_imports)]
pub(crate) use super::lin_ops_3::*;
