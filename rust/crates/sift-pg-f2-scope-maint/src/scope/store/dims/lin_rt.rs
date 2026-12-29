use crate::c::{sift_host_free, sift_host_realloc};
use crate::f2::consts::{SIFT_LINEAGE_F_FOLDED_DELTA, SIFT_LINEAGE_GMAP_EXCISED};
use crate::f2::cube::abi::{SiftScopeAbsorbedC, SiftScopeMetaC, SiftScopeRollupDefC};
use crate::f2::cube::absorbed::{
    sift_rs_f2a_scope_absorbed_read, sift_scope_absorbed_delta, sift_scope_absorbed_span_rows,
};
use crate::f2::cube::sdict::sift_rs_f2a_scope_dict_get;
use crate::f2::scope::common::SIFT_DIM_RAW_CAP;
use crate::scope::store::Phase;
use crate::scope::store::cfg::rt::{
    sift_f2b_hook_cfg_kept, sift_f2b_hook_cfg_key_order_leaf, sift_f2b_hook_cfg_plain_leaf,
};
use crate::scope::store::cfg::structs::{
    CF2Store, CScopeCfgFull, CScopeDimDesc, sift_pg_def_map_key,
};
use crate::scope::store::dims::p1::{CSiftDimCand, CSiftScopeDimPlan};
use crate::scope::store::dims::slot_ent::DimColMetaFfi;
use crate::scope::store::hooks_exec::sift_rs_f2b_dims_from_p1_select;
use crate::scope::store::lineage::remap::{CScopeGenerationRunV3, CSiftLineageGranMap};
pub(crate) use crate::scope::store::pg::{
    sift_pg_cdict_intern, sift_pg_col_def_is_present, sift_pg_dims_finalize,
    sift_pg_dims_hold_leaf, sift_pg_dims_reset, sift_pg_mpost_build_layout,
};
use crate::scope::store::pg_leaf::{sift_f2b_hook_bytes_read, sift_pg_invariant_fail};
use crate::scope::store::prebuilt_lineage::{CSiftLineageEvent, CSiftLineageLog};
use crate::scope::store::structs::CScopeParts;
use crate::scope::store::syn_rt::CSiftF2ScopeLayout;
use crate::shared::CBuildSharedCodecs;
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use core::{ptr, slice};
use sift_abi::SiftStatus;
use sift_abi::col::SIFT_COLK_SCALAR;
const SIFT_SCOPE_LAYOUT_DIMS: usize = 8;
const SIFT_SCOPE_LAYOUT_ROLLUPS: usize = 4;
const SIFT_SCOPE_LAYOUT_FLAGS: usize = 3;
const SIFT_SCOPE_LAYOUT_FLAG_LEN: usize = 64;
use crate::f2::scope::common::{
    SIFT_SDIM_ARR_FLAGS, SIFT_SDIM_DICT, SIFT_SDIM_INT, SIFT_SDIM_KEY_EXISTS,
};
/// Exact C ABI mirror of `SiftHandoffAffPart` (80 bytes).
#[repr(C)]
pub(crate) struct CHandoffAffPart {
    pub _pad0: [u8; 16],
    pub pdir_pad: [u8; 8],
    pub generation_runs_off: u64,
    pub pdir_tail: [u8; 24],
    pub _pad1: u32,
    pub rcnt: u32,
    pub local_off: u32,
    pub _pad2: [u8; 12],
}
pub(crate) use crate::scope::store::abi::CScopeBuildSpec;
const _: () = {
    assert!(size_of::<CScopeBuildSpec>() == 2688);
    assert!(offset_of!(CScopeBuildSpec, dim_desc) == 2300);
    assert!(size_of::<CHandoffAffPart>() == 80);
    assert!(offset_of!(CHandoffAffPart, generation_runs_off) == 24);
    assert!(offset_of!(CHandoffAffPart, rcnt) == 60);
    assert!(offset_of!(CHandoffAffPart, local_off) == 64);
};
#[inline]
pub(crate) unsafe fn sift_pg_cdict_find(seen: *mut c_void, s: *const c_char, len: u32) -> i64 {
    unsafe { crate::host::sift_cdict_find(seen.cast(), s, len) }
}
#[inline]
pub(crate) unsafe fn sift_pg_gen_map_find(gm: *const c_void, key: u64, val: &mut u32) -> bool {
    unsafe { crate::scope::store::slot_rt::sift_f2s_gen_map_find(gm.cast(), key, val) }
}
#[inline]
pub(crate) unsafe fn sift_pg_spec_shape(
    spec: *mut sift_abi::handles::SiftAggSpec,
    cfg: *const c_void,
) {
    unsafe { crate::scope::store::build_rt::spec_copy_shape(&mut *spec.cast(), &*cfg.cast()) };
}
/* ---- 1. lineage_remap hooks ---- */
pub(crate) unsafe fn sift_f2b_hook_lineage_map_holds(
    ev_ptr: *const CSiftLineageEvent,
    gm_ptr: &CSiftLineageGranMap,
    absorbed_ptr: *const SiftScopeAbsorbedC,
    read_bloom: u64,
) -> bool {
    unsafe {
        let (ev, gm) = (&*ev_ptr, gm_ptr);
        let (ab, old_fold, folded_att_bloom) = (absorbed_ptr, ev.old_fold, ev.folded_att_bloom);
        let has_folded_bloom = ev.has_folded_bloom;
        let di = (ev.hdr.flags & SIFT_LINEAGE_F_FOLDED_DELTA) != 0
            && has_folded_bloom
            && read_bloom != 0
            && (folded_att_bloom & read_bloom) == 0;
        Phase::LineageMapHolds.visit();
        for (j, op) in sift_pg_base::guard::opt_slice(ev.old_parts, usize::from(ev.hdr.nold))
            .iter()
            .enumerate()
        {
            if op.part_gen == gm.old_gen {
                let fd = if di || old_fold.is_null() {
                    0
                } else {
                    *old_fold.add(j)
                };
                let d = sift_scope_absorbed_delta(ab, gm.old_gen);
                let dig = if d.is_null() { 0 } else { (*d).digest };
                if fd != dig {
                    return false;
                }
                return if (gm.flags & SIFT_LINEAGE_GMAP_EXCISED) != 0 {
                    op.ndead == sift_scope_absorbed_span_rows(ab, gm.old_gen, 0, u32::MAX)
                } else {
                    (sift_scope_absorbed_span_rows(ab, gm.old_gen, gm.old_granule, gm.ngranules))
                        == 0
                };
            }
        }
        false
    }
}
pub(crate) unsafe fn sift_f2b_hook_lineage_plan_init(
    old_ptr: *const SiftScopeMetaC,
    log_ptr: *const CSiftLineageLog,
    ab_buf: *mut c_void,
    mg: &mut u64,
    nev: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        const _: () = assert!(size_of::<SiftScopeAbsorbedC>() <= 128);
        let (old, log) = (&*old_ptr, &*log_ptr);
        Phase::LineagePlanRemap.visit();
        sift_rs_f2a_scope_absorbed_read((&raw const old.absorbed), ab_buf.cast())?;
        *mg = old.hdr.max_part_gen;
        *nev = log.nevents;
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_lineage_aff_read_runs(
    old_ptr: *const SiftScopeMetaC,
    aff_ptr: *mut CHandoffAffPart,
    a: u32,
    runs: *mut CScopeGenerationRunV3,
    rcnt: &mut u32,
    loff: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (old, aff) = (&*old_ptr, &*aff_ptr.add(a as usize));
        *rcnt = aff.rcnt;
        *loff = aff.local_off;
        if aff.rcnt > 0 {
            let elem_sz = 24usize;
            return crate::status_of(
                err,
                sift_f2b_hook_bytes_read(
                    (&raw const old.part_dir).cast(),
                    aff.generation_runs_off,
                    u64::from(aff.rcnt) * (elem_sz as u64),
                    runs.byte_add((aff.local_off as usize) * elem_sz).cast(),
                ),
            );
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_lineage_aff_set_off(
    aff: *mut CHandoffAffPart,
    a: u32,
    loff: u32,
) {
    unsafe { (*aff.add(a as usize)).local_off = loff };
}
pub(crate) unsafe fn sift_f2b_hook_lineage_ev_info(
    log_ptr: *const CSiftLineageLog,
    e: u32,
    evp: &mut *const c_void,
    fl: &mut u32,
    pid: &mut u64,
    nm: &mut u32,
    gm: &mut *const CSiftLineageGranMap,
) {
    unsafe {
        let log = &*log_ptr;
        let ev = &*log.events.add(e as usize);
        *evp = core::ptr::from_ref(ev).cast();
        *fl = ev.hdr.flags;
        *pid = ev.hdr.part_id;
        *nm = u32::from(ev.hdr.nmap);
        *gm = ev.gran_map;
    }
}
pub(crate) use self::sift_pg_gen_map_find as sift_f2b_hook_gen_map_find;
pub(crate) use crate::scope::store::pg::sift_pg_u64set_has as sift_f2b_hook_u64set_has;
/* ---- 2. dims_p1 hooks ---- */
pub(crate) use self::sift_pg_cdict_find as sift_f2b_hook_cdict_find;
pub(crate) unsafe fn sift_f2b_hook_cdict_intern(
    seen: *mut c_void,
    s: *const c_char,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_cdict_intern(seen, s, len, ptr::null_mut()) }
}
pub(crate) unsafe fn sift_f2b_hook_dim_repalloc(
    old_ptr: *mut c_void,
    bytes: usize,
    out_ptr: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let p = unsafe { sift_host_realloc(old_ptr.cast(), ptr::null_mut(), bytes.max(1), err) };
        if p.is_null() {
            return SiftStatus::ErrOom;
        }
        *out_ptr = p.cast();
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_dims_cfg_explicit(cfg: *const CScopeCfgFull) -> bool {
    unsafe { (*cfg).explicit_dims }
}
pub(crate) unsafe fn sift_f2b_hook_dims_flag_invariant() -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_invariant_fail(c"scope dims: flag string missing from canonical dict".as_ptr())
    }
}
pub(crate) use crate::scope::store::pg::sift_pg_dim_plan_read_fs as sift_f2b_hook_dim_plan_read_fs;
pub(crate) use crate::scope::store::pg::sift_pg_dim_plan_write_fs as sift_f2b_hook_dim_plan_write_fs;
pub(crate) unsafe fn sift_f2b_hook_dims_finalize_apply(
    cfg_ptr: *mut CScopeCfgFull,
    spec_ptr: *mut CScopeBuildSpec,
    cands: *const CSiftDimCand,
    ncands: u32,
    rollups: *const [u8; 2],
    nrollups: u32,
) {
    let cfg = unsafe { &mut *cfg_ptr.cast::<CScopeCfgFull>() };
    let spec = unsafe { &mut *spec_ptr.cast::<CScopeBuildSpec>() };
    cfg.shape.ndims = ncands as u16;
    for d in 0..(ncands as usize) {
        let cd = unsafe { (*cands.add(d)).desc };
        let dd = CScopeDimDesc {
            leaf: cd.leaf,
            kind: cd.kind,
            nflag_codes: cd.nflag_codes,
            wide_dict: cd.wide_dict,
            flag_codes: cd.flag_codes,
            pad2: cd.pad,
        };
        cfg.dim_leaf[d] = i32::from(dd.leaf);
        cfg.dim_desc[d] = dd;
        spec.dim_desc[d] = dd;
    }
    for (r, &rp) in unsafe { sift_pg_base::guard::opt_slice(rollups, nrollups as usize) }
        .iter()
        .enumerate()
    {
        cfg.shape.rollup[r] = SiftScopeRollupDefC {
            nd: 2,
            dim: [rp[0], rp[1], 0, 0, 0, 0],
        };
    }
    cfg.shape.nrollups = nrollups as u8;
    let any_bin = cfg.shape.bin_meas.to_wire().any();
    cfg.shape.dim_bins = any_bin && (cfg.shape.ndims > 0 || cfg.shape.nrollups > 0);
    unsafe { sift_pg_spec_shape(spec_ptr.cast(), cfg_ptr.cast()) };
}
pub(crate) unsafe fn sift_f2b_hook_dims_from_p1_run(
    st_ptr: *const sift_pg_table::types::CSiftF2Store,
    cd_ptr: *const CBuildSharedCodecs,
    cfg_ptr: *mut CScopeCfgFull,
    excl_leaf: i32,
    spec_ptr: *mut c_void,
    plan: *mut CSiftScopeDimPlan,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_dims_reset(cfg_ptr.cast(), spec_ptr.cast(), plan)?;
        let st = &*st_ptr.cast::<CF2Store>();
        let cfg = &*cfg_ptr.cast::<CScopeCfgFull>();
        if cfg.explicit_dims || cd_ptr.is_null() {
            *ok_out = false;
            return Ok(());
        }
        let cd = &*cd_ptr.cast::<crate::scope::store::cfg::structs::CBuildSharedCodecs>();
        if cd.scope_cols.is_null() || cd.ncols != st.ncols {
            *ok_out = false;
            return Ok(());
        }
        if cd.total_rows == 0 {
            sift_pg_spec_shape(spec_ptr.cast(), cfg_ptr.cast());
            *ok_out = true;
            return Ok(());
        }
        let ncols = st.ncols.max(0) as usize;
        let cols = (*st.schema).cols;
        let mut cm = Vec::with_capacity(ncols.max(1));
        for i in 0..ncols {
            let d = &*cols.add(i);
            let has_path = !d.path.is_null() && *d.path != 0;
            let is_jkey = d.parent < 0
                && d.kind == SIFT_COLK_SCALAR
                && has_path
                && !st.spec.key_leaf.is_null()
                && *st.spec.key_leaf.add(i);
            let parent_kind = if d.parent >= 0 {
                (*cols.add(d.parent as usize)).kind
            } else {
                0
            };
            cm.push(DimColMetaFfi {
                parent: i32::from(d.parent),
                flags: u32::from(d.flags),
                lanes: u16::from(d.lanes),
                lane: u16::from(d.lane),
                parent_kind,
                kind: d.kind,
                store: d.store,
                col_type: d.r#type,
                is_present: sift_pg_col_def_is_present(core::ptr::from_ref(d).cast()),
                is_map_key: sift_pg_def_map_key(d),
                has_path,
                is_jkey,
                is_key_order: sift_f2b_hook_cfg_key_order_leaf(st_ptr.cast(), i as i32),
                kept: sift_f2b_hook_cfg_kept(st_ptr, cfg.spec, i as i32),
                plain_leaf: sift_f2b_hook_cfg_plain_leaf(
                    d as *const crate::scope::store::cfg::structs::CColDef,
                ),
                ..DimColMetaFfi::default()
            });
        }
        let mut raw = [core::mem::zeroed::<CSiftDimCand>(); SIFT_DIM_RAW_CAP];
        let mut nraw = 0u32;
        sift_rs_f2b_dims_from_p1_select(
            cm.as_ptr(),
            cd.scope_cols.cast(),
            cd.non_null,
            ncols as u32,
            cd.total_rows,
            cfg.member_leaf,
            cfg.time_leaf,
            excl_leaf,
            raw.as_mut_ptr(),
            &mut nraw,
        )?;
        sift_pg_dims_finalize(
            raw.as_mut_ptr(),
            nraw,
            cfg_ptr.cast(),
            spec_ptr.cast(),
            plan,
            ok_out,
        )
    }
}
pub(crate) unsafe fn sift_f2b_hook_dims_hold_run(
    p_ptr: *mut CScopeParts,
    cfg_ptr: *const CScopeCfgFull,
    spec_ptr: *const CScopeBuildSpec,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
        let (st, cfg, spec) = unsafe { (&*p.store.cast::<CF2Store>(), &*cfg_ptr, &*spec_ptr) };
        let cols = unsafe { (*st.schema).cols };
        let mut ok = true;
        for d in 0..usize::from(spec.shape.ndims) {
            if !ok {
                break;
            }
            let desc = &spec.dim_desc[d];
            let lf = i32::from(desc.leaf);
            if lf < 0
                || lf >= st.ncols
                || lf == cfg.member_leaf
                || lf == cfg.time_leaf
                || lf == p.excl_leaf
            {
                ok = false;
                break;
            }
            let col = unsafe { &*cols.add(lf as usize) };
            let rs = match desc.kind {
                SIFT_SDIM_INT => unsafe {
                    crate::status_of(err, sift_pg_dims_hold_leaf(p_ptr.cast(), lf, 0, &mut ok))
                },
                SIFT_SDIM_DICT => {
                    let kind = if col.path.is_null() || unsafe { *col.path == 0 } {
                        0
                    } else {
                        1
                    };
                    unsafe {
                        crate::status_of(
                            err,
                            sift_pg_dims_hold_leaf(p_ptr.cast(), lf, kind, &mut ok),
                        )
                    }
                }
                SIFT_SDIM_KEY_EXISTS => unsafe {
                    crate::status_of(err, sift_pg_dims_hold_leaf(p_ptr.cast(), lf, 2, &mut ok))
                },
                SIFT_SDIM_ARR_FLAGS => {
                    if col.parent < 0 {
                        ok = false;
                        SiftStatus::Ok
                    } else {
                        let s1 = unsafe {
                            crate::status_of(
                                err,
                                sift_pg_dims_hold_leaf(
                                    p_ptr.cast(),
                                    i32::from(col.parent),
                                    1,
                                    &mut ok,
                                ),
                            )
                        };
                        if s1 == SiftStatus::Ok && ok {
                            unsafe {
                                crate::status_of(
                                    err,
                                    sift_pg_dims_hold_leaf(p_ptr.cast(), lf, 1, &mut ok),
                                )
                            }
                        } else {
                            s1
                        }
                    }
                }
                _ => SiftStatus::Ok,
            };
            sift_pg_base::try_status!(rs);
        }
        {
            *ok_out = ok
        };
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_dims_layout_run(
    st_ptr: *const CF2Store,
    meta_ptr: *const SiftScopeMetaC,
    out_ptr: *mut CSiftF2ScopeLayout,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let (st, meta, out) =
            unsafe { (&*st_ptr, &*meta_ptr.cast::<SiftScopeMetaC>(), &mut *out_ptr) };
        out.ndims = 0;
        out.nrollups = 0;
        if meta.ndims_meta == 0 {
            return SiftStatus::Ok;
        }
        let cols = unsafe { (*st.schema).cols };
        let n = usize::from(meta.ndims_meta).min(SIFT_SCOPE_LAYOUT_DIMS);
        let mut ok = true;
        for d in 0..n {
            let desc = &meta.dim_desc[d];
            let lf = i32::from(desc.leaf);
            if lf < 0 || lf >= st.ncols {
                ok = false;
                break;
            }
            let col = unsafe { &*cols.add(lf as usize) };
            let ld = &mut out.dims[d];
            ld.col = i32::from(col.attno);
            ld.path = if (!col.path.is_null() && unsafe { *col.path != 0 }) || col.parent >= 0 {
                lf + 1
            } else {
                0
            };
            ld.kind = desc.kind;
            ld.nflags = 0;
            ld.flags = [[0; SIFT_SCOPE_LAYOUT_FLAG_LEN]; SIFT_SCOPE_LAYOUT_FLAGS];
            if desc.kind == SIFT_SDIM_ARR_FLAGS {
                let nf = usize::from(desc.nflag_codes).min(SIFT_SCOPE_LAYOUT_FLAGS);
                for b in 0..nf {
                    let mut owned = ptr::null_mut();
                    let mut len = 0u32;
                    let mut str_p = ptr::null();
                    crate::try_status!(unsafe {
                        crate::status_of(
                            err,
                            sift_rs_f2a_scope_dict_get(
                                meta_ptr.cast(),
                                desc.flag_codes[b],
                                &mut len,
                                &mut owned,
                                &mut str_p,
                            ),
                        )
                    });
                    ld.nflags = (b + 1) as u8;
                    if !str_p.is_null() && (len as usize) < SIFT_SCOPE_LAYOUT_FLAG_LEN {
                        let src =
                            unsafe { slice::from_raw_parts(str_p.cast::<u8>(), len as usize) };
                        ld.flags[b][..len as usize].copy_from_slice(src);
                        ld.flags[b][len as usize] = 0;
                    }
                    if !owned.is_null() {
                        unsafe { sift_host_free(owned) };
                    }
                }
            }
        }
        if ok {
            out.ndims = n as i32;
            let nr = usize::from(meta.nrollups_meta).min(SIFT_SCOPE_LAYOUT_ROLLUPS);
            out.nrollups = nr as i32;
            for r in 0..nr {
                out.rollups[r].nd = meta.rollup_def[r].nd;
                out.rollups[r]
                    .dim
                    .copy_from_slice(&meta.rollup_def[r].dim[..3]);
            }
        }
        SiftStatus::Ok
    })
}
