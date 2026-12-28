use crate::c::{sift_host_free, sift_host_limit_get};
use crate::f2::consts::{SIFT_CLNG_DELTA_FOLDED, SIFT_CLNG_WHOLE_PARTS};
use crate::f2::storage::abi::consts::{
    SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_RETAINED, SIFT_DERIVED_UNSETTLED_DV,
    SIFT_PROJ_MAX_COLS,
};
use crate::f2::storage::build::du::res_to_status;
use crate::f2::storage::build::proj::am::{
    SiftRsProjMergeLineageOkArgs, SiftRsProjWritePartArgs, sift_rs_proj_merge_lineage_ok,
    sift_rs_proj_merge_part, sift_rs_proj_part_reusable, sift_rs_proj_write_part,
};
use crate::f2::storage::build::proj_scan::{
    sift_rs_proj_leaves_unique, sift_rs_proj_oid_orderable,
};
use crate::f2::storage::common::{pg_rs_call_out, scope_alloc};
use crate::f2::storage::compact::lineage::CSiftCompactLineageView;
use crate::f2::storage::compact::runner::xform_lineage_api::sift_compact_lineage_read_for_ledger;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::root::stor::proj_scan::{FIRST_LOW_INVALID_HEAP_ATT, SIFT_PROJ_LAYOUT_MAX};
use crate::f2::storage::root::stor::{
    SiftF2StorReq, sql_err, st_fast, st_op, st_op_res, stor_rel_att, stor_rel_info, stor_store_info,
};
use crate::host::{CDerivedBase, sift_derived_progress_carried};
use crate::host::{CSiftProjColumns, CSiftProjKey, CSiftProjPartSpec, CSiftProjSpec};
use crate::host::{SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use crate::host::{
    SiftProjColumnC, sift_proj_columns_of_store, sift_proj_layout_width, sift_proj_part_spec,
};
use crate::host::{sift_derived_append_carried, sift_derived_lower, sift_derived_next_record};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::format::{SIFT_KEY_ORDER_MAX, SIFT_PART_FLAG_DV_SETTLED};
use sift_abi::pg::{BOOLOID, INVALID_BLOCK_NUMBER, JSONBOID, NUMERICOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_derived::{SIFT_PROJ_OVERLAY_DEAD_DENOM, SIFT_PROJ_SORT_DV_OVERLAY_MAX};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::zero::FromZeros;
const INDOPTION_DESC: u16 = 0x0001;
const INDOPTION_NULLS_FIRST: u16 = 0x0002;
#[repr(C)]
pub(super) struct ProjBuildSpec {
    pub(super) spec: CSiftProjSpec,
    pub(super) layout: CSiftProjPartSpec,
    pub(super) att_bloom: u64,
}
/* ---- Direct C-ABI exports for `sift_proj` AM & `f2_storage_leaf_pg.c` ---- */
pub unsafe fn sift_derived_proj_orderable(typid: u32, collid: u32) -> bool {
    unsafe {
        let mut res: c_int = 0;
        let _ = crate::guard::run_ffi(ptr::null_mut(), || {
            sift_rs_proj_oid_orderable(typid, &mut res)
        });
        if res < 0 {
            let mut r = SiftF2StorReq::default()
                .with_i32s([6, 0])
                .with_u32s([typid, collid]);
            let mut eb = SiftErrBuf::default();
            return st_op(7, &mut r, &mut eb) == SiftStatus::Ok && r.i32s[2] != 0;
        }
        res != 0
    }
}
unsafe fn derived_proj_spec_inner(
    index: *mut HostRel,
    base_ptr: *const CDerivedBase,
    cols_ptr: *const CSiftProjColumns,
    spec_ptr: *mut CSiftProjSpec,
    creating: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let ri = stor_rel_info(index, ptr::null_mut());
        let nkeys = ri.i32s[4];
        let td_natts = stor_rel_att(index, -1).i32s[1];
        let (base, cols, spec) = (&*base_ptr, &*cols_ptr, &mut *spec_ptr);
        ptr::write_bytes(spec, 0, 1);
        spec.nkeys = nkeys;
        spec.all_columns = ri.i32s[7] != 0;
        let mut expr_r = SiftF2StorReq::default().with_i32s([6, 1]).p(0, index);
        st_op_res(7, &mut expr_r)?;
        let has_exprs = expr_r.i32s[2] != 0;
        let mut pred_r = SiftF2StorReq::default().with_i32s([6, 2]).p(0, index);
        st_op_res(7, &mut pred_r)?;
        let pred_ok = pred_r.i32s[2] != 0;
        let max_order = sift_host_limit_get(c"key_order_cols".as_ptr(), SIFT_KEY_ORDER_MAX as i64);
        let max_cols = sift_host_limit_get(c"proj_cols".as_ptr(), SIFT_PROJ_MAX_COLS as i64);
        let mut reason: Option<String> = if has_exprs {
            Some("Sort keys must be columns.".to_owned())
        } else if i64::from(nkeys) > max_order {
            Some(format!(
                "A projection can sort by at most {max_order} columns."
            ))
        } else if i64::from(td_natts) > max_cols {
            Some("The index has too many key and included columns.".to_owned())
        } else if !pred_ok {
            Some(
                "A projection predicate must use immutable, leakproof built-in functions."
                    .to_owned(),
            )
        } else {
            None
        };
        let indkey = ri.p[2].cast::<i16>();
        let indcoll = ri.p[3].cast::<u32>();
        let indopt = ri.p[4].cast::<u16>();
        for i in 0..td_natts as usize {
            if reason.is_some() {
                break;
            }
            let att = *indkey.add(i);
            let leaf = if att > 0 {
                *base.leaf.add(att as usize)
            } else {
                -1
            };
            if leaf < 0 || !((*cols.col.add(leaf as usize)).usable) {
                reason =
                    Some("Key and included columns must have scalar columnar values.".to_owned());
            } else if (i as i32) >= nkeys {
                spec.include[spec.ninclude as usize] = leaf;
                spec.ninclude += 1;
            } else {
                let typid = stor_rel_att(index, i as i32).u32s[0];
                let (coll, col_kind) = (*indcoll.add(i), (*cols.col.add(leaf as usize)).kind);
                if !sift_derived_proj_orderable(typid, coll)
                    || (typid == NUMERICOID && col_kind != SIFT_CELL_INT)
                {
                    reason = Some(
                        "A sort key needs a supported type and bytewise collation.".to_owned(),
                    );
                } else {
                    let opt = *indopt.add(i);
                    spec.key[i] = CSiftProjKey {
                        leaf,
                        desc: (opt & INDOPTION_DESC) != 0,
                        nulls_first: (opt & INDOPTION_NULLS_FIRST) != 0,
                        notnull: false,
                    };
                }
            }
        }
        if reason.is_none() {
            let mut kl = [0i16; SIFT_PROJ_MAX_COLS];
            for i in 0..spec.nkeys as usize {
                kl[i] = spec.key[i].leaf;
            }
            let mut uniq = true;
            let _ = crate::guard::run_ffi(ptr::null_mut(), || {
                sift_rs_proj_leaves_unique(
                    kl.as_ptr(),
                    spec.nkeys,
                    spec.include.as_ptr(),
                    spec.ninclude,
                    &mut uniq,
                )
            });
            if !uniq {
                reason = Some("A projection cannot name a column more than once.".to_owned());
            }
        }
        if reason.is_none() && !base.required.is_null() {
            let mut bit = -1i32;
            loop {
                let mut br = SiftF2StorReq::default()
                    .with_i32s([5, 6, bit])
                    .p(0, base.required);
                st_fast(1, &mut br);
                bit = br.i32s[1];
                if bit < 0 {
                    break;
                }
                let leaf = *base.leaf.add((bit + FIRST_LOW_INVALID_HEAP_ATT) as usize);
                if leaf < 0 || !((*cols.col.add(leaf as usize)).usable) {
                    reason =
                        Some("A projection predicate must use scalar columnar values.".to_owned());
                    break;
                }
            }
        }
        if reason.is_none()
            && sift_proj_layout_width(spec_ptr.cast(), cols_ptr.cast())
                > SIFT_PROJ_LAYOUT_MAX as i32
        {
            reason = Some(
            "The projection is too wide. Use INCLUDE or WITH (include = 'explicit') to select columns."
                .to_owned(),
        );
        }
        if creating && let Some(detail) = reason {
            return Err(sql_err(
                b"0A000",
                "unsupported sift_proj index definition",
                detail,
                "",
            ));
        }
        Ok(reason.is_none())
    }
}
pub unsafe extern "C" fn sift_derived_proj_spec(
    index: *mut HostRel,
    base: *const c_void,
    cols: *const c_void,
    spec: *mut c_void,
    creating: bool,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            let (v, st) = res_to_status(
                derived_proj_spec_inner(index, base.cast(), cols.cast(), spec.cast(), creating),
                eb,
            );
            if let Some(ok) = v {
                *out = ok;
            }
            st
        })
    }
}
pub unsafe extern "C" fn sift_rs_proj_validate(
    index: *mut HostRel,
    base_ptr: *const CDerivedBase,
    creating: bool,
) -> bool {
    unsafe {
        let base = &*base_ptr;
        let cols = sift_proj_columns_of_store(base.rel, base.store.cast());
        let mut spec = <CSiftProjSpec as FromZeros>::new_zeroed();
        sift_derived_proj_spec(
            index,
            base_ptr.cast(),
            (&raw const cols).cast(),
            (&raw mut spec).cast(),
            creating,
        )
    }
}
pub unsafe extern "C" fn sift_rs_proj_prepare(
    heap: *mut HostRel,
    index: *mut HostRel,
    base_ptr: *const CDerivedBase,
    creating: bool,
) -> *mut c_void {
    let base = unsafe { &*base_ptr };
    let cols = unsafe { sift_proj_columns_of_store(base.rel, base.store.cast()) };
    let Ok(p_raw) = scope_alloc(size_of::<ProjBuildSpec>(), true) else {
        return ptr::null_mut();
    };
    let p = p_raw.cast::<ProjBuildSpec>();
    if !unsafe {
        sift_derived_proj_spec(
            index,
            base_ptr.cast(),
            (&raw const cols).cast(),
            ptr::addr_of_mut!((*p).spec).cast(),
            creating,
        )
    } {
        return ptr::null_mut();
    }
    unsafe {
        sift_proj_part_spec(
            base.store.cast(),
            ptr::addr_of!((*p).spec).cast(),
            (&raw const cols).cast(),
            ptr::addr_of_mut!((*p).layout).cast(),
        );
    }
    let s0 = unsafe { stor_store_info(base.store.cast(), 0) };
    let leaf_attno = s0.p[6].cast::<i16>();
    let indkey = if base.rel == heap {
        ptr::null()
    } else {
        unsafe { stor_rel_info(base.rel, ptr::null_mut()).p[2].cast::<i16>() }
    };
    let mut bloom: u64 = 0;
    for i in 0..unsafe { (*p).layout.nlay } as usize {
        let mut att = i32::from(unsafe { *leaf_attno.add((*p).layout.lay[i].leaf as usize) });
        if !indkey.is_null() && att > 0 {
            att = i32::from(unsafe { *indkey.add((att - 1) as usize) });
        }
        if att > 0 {
            let mut br =
                crate::f2::storage::root::stor::st_req(8, 10, ptr::null_mut(), ptr::null_mut());
            br.i32s[2] = att;
            st_fast(2, &mut br);
            bloom |= br.u64s[0];
        }
    }
    unsafe { (*p).att_bloom = bloom };
    p.cast()
}
pub unsafe extern "C" fn sift_rs_proj_col_delta_bloom_cb(spec: *const c_void) -> u64 {
    unsafe { (*spec.cast::<ProjBuildSpec>()).att_bloom }
}
pub unsafe extern "C" fn sift_rs_proj_build_part_cb(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *const c_void,
    spec: *const c_void,
    source: *const SiftDerivedSourcePart,
    build: *mut c_void,
) {
    unsafe {
        let (p, s) = (&*spec.cast::<ProjBuildSpec>(), &*source);
        pg_result(index, || {
            sift_rs_proj_write_part(SiftRsProjWritePartArgs {
                heap,
                index,
                base,
                spec: (&raw const p.spec).cast(),
                layout: (&raw const p.layout).cast(),
                part: (&raw const s.part).cast(),
                part_id: s.part_id,
                build,
            })
        });
    }
}
pub unsafe extern "C" fn sift_rs_proj_merge_part_cb(
    _heap: *mut HostRel,
    index: *mut HostRel,
    base: *const c_void,
    opaque: *const c_void,
    src: *const c_void,
    previous: *const c_void,
    build: *mut c_void,
) -> bool {
    unsafe {
        pg_result_out(index, false, |merged| {
            sift_rs_proj_merge_part(base, opaque, src, previous, build, merged)
        })
    }
}
pub unsafe extern "C" fn sift_rs_proj_reuse_part_cb(
    _index: *mut c_void,
    source_ptr: *const SiftDerivedSourcePart,
    old_ptr: *const SiftDerivedRecord,
) -> bool {
    unsafe {
        let source = &*source_ptr;
        let part = &source.part;
        let settled = (u32::from(part.flags) & SIFT_PART_FLAG_DV_SETTLED) != 0;
        let sparse = if !old_ptr.is_null() && settled {
            let base = u64::from((*old_ptr).link.src_ndead);
            part.ndead >= base && {
                let added = part.ndead - base;
                added <= SIFT_PROJ_SORT_DV_OVERLAY_MAX
                    && added * SIFT_PROJ_OVERLAY_DEAD_DENOM <= part.nrows
            }
        } else {
            false
        };
        let mut ok = false;
        let _ = crate::guard::run_ffi(ptr::null_mut(), || {
            sift_rs_proj_part_reusable(!old_ptr.is_null(), source.patched, settled, sparse, &mut ok)
        });
        ok
    }
}
pub unsafe extern "C" fn sift_rs_proj_hash_options_cb(index: *mut HostRel, spec_si: *mut c_void) {
    let inc = unsafe { stor_rel_info(index, ptr::null_mut()).i32s[7] };
    let s = format!(" {inc}");
    let mut r = SiftF2StorReq::default()
        .with_i32s([8, s.len() as i32, 1])
        .ptrs((s.as_ptr().cast_mut(), spec_si));
    let _ = st_op_res(2, &mut r);
}
pub unsafe fn sift_proj_host_store_ncols(
    store: *const sift_pg_table::types::CSiftF2Store,
) -> c_int {
    unsafe { stor_store_info(store, 0).i32s[1] }
}
pub unsafe fn sift_proj_host_fill_col(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    l: c_int,
    out: *mut SiftProjColumnC,
) {
    unsafe {
        let s0 = stor_store_info(store, 0);
        let s1 = stor_store_info(store, 1);
        let td_natts = stor_rel_att(rel, -1).i32s[1];
        let lu = l as usize;
        let attno = i32::from(*s0.p[6].cast::<i16>().add(lu));
        let own = attno >= 1 && attno <= td_natts;
        let ai = stor_rel_att(rel, if own { attno - 1 } else { 0 });
        let key_leaf = s1.p[1].cast::<bool>();
        let parent = s1.p[2].cast::<i16>();
        let keyed = !key_leaf.is_null() && *key_leaf.add(lu);
        let grouped = !parent.is_null() && *parent.add(lu) >= 0;
        let typid = ai.u32s[0];
        let plain = own && !keyed && !grouped && typid != JSONBOID && ai.i32s[5] == 0;
        let name_bytes = if plain {
            let mut v = CStr::from_ptr(ai.p[1].cast()).to_bytes().to_vec();
            v.push(0);
            v
        } else {
            let mut v = format!("#{l}").into_bytes();
            v.push(0);
            v
        };
        let name_ptr = match scope_alloc(name_bytes.len(), false) {
            Ok(p) => {
                sift_pg_base::guard::write_slice(p.cast::<u8>(), name_bytes.as_ref());
                p.cast::<c_char>()
            }
            Err(_) => ptr::null(),
        };
        let o = &mut *out;
        o.name = name_ptr;
        o.kind = *s0.p[3].cast::<i32>().add(lu);
        o.usable = plain;
        o.numeric = plain && typid == NUMERICOID;
        o.scale = if o.numeric {
            *s0.p[5].cast::<u8>().add(lu)
        } else {
            0
        };
        o.boolean = plain && typid == BOOLOID;
    }
}
/* ---- `proj_ffi/am.rs` hooks ---- */
pub fn sift_r3_pa_spool_new_try(budget: u64, out: &mut *mut c_void) -> Result<(), SiftError> {
    let mut r = SiftF2StorReq::default()
        .with_i32s([14, 0])
        .with_u64s([budget]);
    crate::storage::root::stor::st_op_res(4, &mut r)?;
    *out = r.p[0];
    Ok(())
}
pub unsafe fn sift_r3_pa_spool_write_try(
    sp: *mut c_void,
    data: *const c_void,
    len: usize,
) -> Result<(), SiftError> {
    let mut r = SiftF2StorReq::default()
        .with_i32s([14, 1])
        .ptrs((sp, data.cast_mut()))
        .with_u64s([len as u64]);
    crate::storage::root::stor::st_op_res(4, &mut r)
}
pub unsafe fn sift_r3_pa_spool_read_try(
    sp: *mut c_void,
    dst: *mut c_void,
    len: usize,
) -> Result<(), SiftError> {
    let mut r = SiftF2StorReq::default()
        .with_i32s([14, 2])
        .ptrs((sp, dst))
        .with_u64s([len as u64]);
    crate::storage::root::stor::st_op_res(4, &mut r)
}
pub fn sift_r3_pa_spool_rewind_try(sp: *mut c_void) -> Result<(), SiftError> {
    let mut r = SiftF2StorReq::default().with_i32s([14, 3]).p(0, sp);
    crate::storage::root::stor::st_op_res(4, &mut r)
}
pub fn sift_r3_pa_spool_close(sp: *mut c_void) {
    let mut r = SiftF2StorReq::default().with_i32s([8, 7]).p(0, sp);
    st_fast(2, &mut r);
}
#[derive(Debug)]
pub struct SiftR3PaMergeSetupTryArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub base_ptr: *const c_void,
    pub opaque: *const c_void,
    pub src_ptr: *const c_void,
    pub prev_ptr: *const c_void,
    pub ok_out: &'a0 mut bool,
    pub gens_out: &'a1 mut *mut u64,
    pub recs_out: &'a2 mut *mut c_void,
    pub ncarried_out: &'a3 mut c_int,
    pub nrows_out: &'a4 mut u64,
}
pub unsafe fn sift_r3_pa_merge_setup_try(
    SiftR3PaMergeSetupTryArgs {
        base_ptr,
        opaque,
        src_ptr,
        prev_ptr,
        ok_out,
        gens_out,
        recs_out,
        ncarried_out,
        nrows_out,
    }: SiftR3PaMergeSetupTryArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let src = &*src_ptr.cast::<SiftDerivedSourcePart>();
        *ok_out = false;
        *gens_out = ptr::null_mut();
        *recs_out = ptr::null_mut();
        *ncarried_out = 0;
        *nrows_out = src.part.nrows;
        if prev_ptr.is_null() {
            return Ok(());
        }
        let prev = &*prev_ptr.cast::<SiftDerivedLedger>();
        if prev.n == 0
            || src.patched
            || src.part.dv_blk != INVALID_BLOCK_NUMBER
            || src.part.ndead != 0
            || src.part.col_delta_nblocks != 0
        {
            return Ok(());
        }
        (|| -> Result<(), SiftError> {
            let base = &*base_ptr.cast::<CDerivedBase>();
            let mut part = ptr::null_mut();
            (host_result!(sift_r3_part_open_desc(
                base.rel,
                (&raw const src.part).cast(),
                src.part_id,
                &mut part
            )))?;
            let mut lin = <CSiftCompactLineageView as FromZeros>::new_zeroed();
            let mut lin_ok = false;
            if sift_compact_lineage_read_for_ledger(base.rel, part, prev_ptr, (&raw mut lin)) {
                let pbs = &*opaque.cast::<ProjBuildSpec>();
                let _ = crate::guard::run_ffi(ptr::null_mut(), || {
                    sift_rs_proj_merge_lineage_ok(SiftRsProjMergeLineageOkArgs {
                        has_prev: true,
                        prev_n: prev.n,
                        patched: src.patched,
                        has_dv: false,
                        ndead: src.part.ndead,
                        cd_nblocks: src.part.col_delta_nblocks,
                        whole_parts: (lin.hdr.flags & SIFT_CLNG_WHOLE_PARTS) != 0,
                        nsources: lin.hdr.nsources,
                        out_nrows: lin.hdr.out_nrows,
                        desc_nrows: src.part.nrows,
                        delta_folded: (lin.hdr.flags & SIFT_CLNG_DELTA_FOLDED) != 0,
                        proj_bloom: pbs.att_bloom,
                        folded_att_bloom: lin.hdr.folded_att_bloom,
                        out: &mut lin_ok,
                    })
                });
            }
            if !lin_ok {
                return Ok(());
            }
            let mut recs: *mut SiftDerivedRecord = ptr::null_mut();
            let mut gens: *mut u64 = ptr::null_mut();
            let mut ncarried: c_int = 0;
            let mut valid = true;
            for i in 0..lin.hdr.nsources as usize {
                if !valid {
                    break;
                }
                let s = &*lin.sources.add(i);
                let mut pos = sift_derived_lower(prev_ptr.cast(), s.src_gen);
                let mut r = <SiftDerivedRecord as FromZeros>::new_zeroed();
                let mut found = 0;
                while valid
                    && sift_derived_next_record(prev_ptr.cast(), s.src_gen, &mut pos, &mut r)
                {
                    if (r.link.flags & (SIFT_DERIVED_UNSETTLED_DV | SIFT_DERIVED_HAS_WHERE_EXC))
                        != 0
                        || r.link.src_dv_gen != s.dv_gen
                        || u64::from(r.link.src_ndead) != u64::from(s.ndead)
                    {
                        valid = false;
                        break;
                    }
                    found += 1;
                    if r.link.derived_gen == 0 {
                        continue;
                    }
                    if recs.is_null() {
                        recs =
                            scope_alloc((prev.n as usize) * size_of::<SiftDerivedRecord>(), false)?
                                .cast();
                        gens = scope_alloc((prev.n as usize) * size_of::<u64>(), false)?.cast();
                    }
                    r.link.src_gen = src.part.part_gen;
                    r.link.src_dv_gen = 0;
                    r.link.src_ndead = 0;
                    r.link.flags &= !SIFT_DERIVED_RETAINED;
                    *gens.add(ncarried as usize) = r.link.derived_gen;
                    *recs.add(ncarried as usize) = r;
                    ncarried += 1;
                }
                if found == 0 {
                    valid = false;
                }
            }
            if valid {
                *recs_out = recs.cast();
                *gens_out = gens;
                *ncarried_out = ncarried;
                *ok_out = true;
            } else {
                if !recs.is_null() {
                    sift_host_free(recs);
                }
                if !gens.is_null() {
                    sift_host_free(gens);
                }
            }
            Ok(())
        })()
    }
}
pub unsafe fn sift_r3_pa_merge_emit_try(
    build: *mut c_void,
    src_ptr: *const c_void,
    recs_ptr: *const c_void,
    order: *const c_int,
    ncarried: c_int,
    nrows: u64,
) -> Result<(), SiftError> {
    unsafe {
        if ncarried == 0 {
            let mut rec = <SiftDerivedRecord as FromZeros>::new_zeroed();
            rec.link.src_gen = (*src_ptr.cast::<SiftDerivedSourcePart>()).part.part_gen;
            sift_derived_append_carried(build, &rec);
        } else {
            let recs = recs_ptr.cast::<SiftDerivedRecord>();
            for i in 0..ncarried as usize {
                let idx = (*order.add(i)) as usize;
                sift_derived_append_carried(build, recs.add(idx));
            }
        }
        sift_derived_progress_carried(build.cast(), nrows);
        Ok(())
    }
}
