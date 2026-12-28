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
    ColumnProjection, PartitionTier, StorageAccess, StorageMetadata, StoreLayout, sql_err,
    stor_rel_att, stor_rel_info, stor_store_info,
};
use crate::guard::call_host;
use crate::host::{
    CDerivedBase, CSiftProjColumns, CSiftProjKey, CSiftProjPartSpec, CSiftProjSpec,
    SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart, SiftProjColumnC,
    sift_derived_append_carried, sift_derived_lower, sift_derived_next_record,
    sift_derived_progress_carried, sift_proj_columns_of_store, sift_proj_layout_width,
    sift_proj_part_spec,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::format::{SIFT_KEY_ORDER_MAX, SIFT_PART_FLAG_DV_SETTLED};
use sift_abi::pg::{BOOLOID, INVALID_BLOCK_NUMBER, JSONBOID, NUMERICOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_derived::{SIFT_PROJ_OVERLAY_DEAD_DENOM, SIFT_PROJ_SORT_DV_OVERLAY_MAX};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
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
    let mut res: c_int = 0;
    let _ = unsafe {
        sift_pg_base::guard::run_ffi(ptr::null_mut(), || {
            sift_rs_proj_oid_orderable(typid, &mut res)
        })
    };
    if res < 0 {
        let mut r = sift_pg_base::req!(ColumnProjection; kind: 6, oid: typid, block: collid);
        let mut eb = SiftErrBuf::default();
        return unsafe { r.project(&mut eb) } == SiftStatus::Ok && r.result_code != 0;
    }
    res != 0
}
unsafe fn derived_proj_spec_inner(
    index: *mut HostRel,
    base_ptr: *const CDerivedBase,
    cols_ptr: *const CSiftProjColumns,
    spec_ptr: *mut CSiftProjSpec,
    creating: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let ri = { stor_rel_info(index, ptr::null_mut()) };
        let nkeys = ri.detail;
        let td_natts = { stor_rel_att(index, -1).mode };
        let (base, cols, spec) = { (&*base_ptr, &*cols_ptr, &mut *spec_ptr) };
        {
            ptr::write_bytes(spec, 0, 1)
        };
        spec.nkeys = nkeys;
        spec.all_columns = ri.status != 0;
        let mut expr_r = ColumnProjection::new(6, 1, index.cast());
        {
            expr_r.project_result()?
        };
        let has_exprs = expr_r.result_code != 0;
        let mut pred_r = ColumnProjection::new(6, 2, index.cast());
        {
            pred_r.project_result()?
        };
        let pred_ok = pred_r.result_code != 0;
        let max_order =
            { sift_host_limit_get(c"key_order_cols".as_ptr(), SIFT_KEY_ORDER_MAX as i64) };
        let max_cols = { sift_host_limit_get(c"proj_cols".as_ptr(), SIFT_PROJ_MAX_COLS as i64) };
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
        let indkey = ri.descriptor.cast::<i16>();
        let indcoll = ri.snapshot.cast::<u32>();
        let indopt = ri.owner.cast::<u16>();
        for i in 0..td_natts as usize {
            if reason.is_some() {
                break;
            }
            let att = { *indkey.add(i) };
            let leaf = if att > 0 {
                *base.leaf.add(att as usize)
            } else {
                -1
            };
            if leaf < 0 || !{ (*cols.col.add(leaf as usize)).usable } {
                reason =
                    Some("Key and included columns must have scalar columnar values.".to_owned());
            } else if (i as i32) >= nkeys {
                spec.include[spec.ninclude as usize] = leaf;
                spec.ninclude += 1;
            } else {
                let typid = { stor_rel_att(index, i as i32).oid };
                let (coll, col_kind) = { (*indcoll.add(i), (*cols.col.add(leaf as usize)).kind) };
                if !{ sift_derived_proj_orderable(typid, coll) }
                    || (typid == NUMERICOID && col_kind != SIFT_CELL_INT)
                {
                    reason = Some(
                        "A sort key needs a supported type and bytewise collation.".to_owned(),
                    );
                } else {
                    let opt = { *indopt.add(i) };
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
            let _ = {
                sift_pg_base::guard::run_ffi(ptr::null_mut(), || {
                    sift_rs_proj_leaves_unique(
                        kl.as_ptr(),
                        spec.nkeys,
                        spec.include.as_ptr(),
                        spec.ninclude,
                        &mut uniq,
                    )
                })
            };
            if !uniq {
                reason = Some("A projection cannot name a column more than once.".to_owned());
            }
        }
        if reason.is_none() && !base.required.is_null() {
            let mut bit: i32 = -1;
            loop {
                let mut br = StorageMetadata {
                    result_code: bit,
                    ..StorageMetadata::new(5, 6, base.required.cast())
                };
                {
                    br.inspect()
                };
                bit = br.mode;
                if bit < 0 {
                    break;
                }
                let leaf = { *base.leaf.add((bit + FIRST_LOW_INVALID_HEAP_ATT) as usize) };
                if leaf < 0 || !{ (*cols.col.add(leaf as usize)).usable } {
                    reason =
                        Some("A projection predicate must use scalar columnar values.".to_owned());
                    break;
                }
            }
        }
        if reason.is_none() && { sift_proj_layout_width(spec_ptr.cast(), cols_ptr.cast()) }
            > SIFT_PROJ_LAYOUT_MAX as c_int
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
    base: *const sift_abi::handles::SiftDerivedBase,
    cols: *const sift_abi::handles::SiftProjColumns,
    spec: *mut sift_abi::handles::SiftProjSpec,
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
        let base = { &*base_ptr };
        let cols = { sift_proj_columns_of_store(base.rel, base.store.cast()) };
        let mut spec = { core::mem::zeroed::<CSiftProjSpec>() };
        {
            sift_derived_proj_spec(
                index,
                base_ptr.cast(),
                (&raw const cols).cast(),
                (&raw mut spec).cast(),
                creating,
            )
        }
    }
}
pub unsafe extern "C" fn sift_rs_proj_prepare(
    heap: *mut HostRel,
    index: *mut HostRel,
    base_ptr: *const CDerivedBase,
    creating: bool,
) -> *mut c_void {
    unsafe {
        let base = { &*base_ptr };
        let cols = { sift_proj_columns_of_store(base.rel, base.store.cast()) };
        let Ok(p_raw) = scope_alloc(size_of::<ProjBuildSpec>(), true) else {
            return ptr::null_mut();
        };
        let p = p_raw.cast::<ProjBuildSpec>();
        if !{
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
        {
            sift_proj_part_spec(
                base.store.cast(),
                ptr::addr_of!((*p).spec).cast(),
                (&raw const cols).cast(),
                ptr::addr_of_mut!((*p).layout).cast(),
            );
        }
        let s0 = { stor_store_info(base.store.cast(), 0) };
        let leaf_attno = s0.parent.cast::<i16>();
        let indkey = if base.rel == heap {
            ptr::null()
        } else {
            {
                stor_rel_info(base.rel, ptr::null_mut())
                    .descriptor
                    .cast::<i16>()
            }
        };
        let mut bloom: u64 = 0;
        for i in 0..(*p).layout.nlay as usize {
            let mut att = i32::from({ *leaf_attno.add((*p).layout.lay[i].leaf as usize) });
            if !indkey.is_null() && att > 0 {
                att = i32::from({ *indkey.add((att - 1) as usize) });
            }
            if att > 0 {
                let mut br = sift_pg_base::req!(StoreLayout; kind: 8, mode: 10);
                br.result_code = att;
                {
                    br.inspect()
                };
                bloom |= br.value;
            }
        }
        {
            (*p).att_bloom = bloom
        };
        p.cast()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_proj_col_delta_bloom_cb(
    spec: *const sift_abi::handles::SiftAggSpec,
) -> u64 {
    unsafe { (*spec.cast::<ProjBuildSpec>()).att_bloom }
}
pub unsafe extern "C" fn sift_rs_proj_build_part_cb(
    heap: *mut HostRel,
    index: *mut HostRel,
    base: *const sift_abi::handles::SiftDerivedBase,
    spec: *const sift_abi::handles::SiftAggSpec,
    source: *const SiftDerivedSourcePart,
    build: *mut sift_abi::handles::SiftDerivedBuild,
) {
    let (p, s) = unsafe { (&*spec.cast::<ProjBuildSpec>(), &*source) };
    unsafe {
        pg_result(index, || {
            sift_rs_proj_write_part(SiftRsProjWritePartArgs {
                heap,
                index,
                base: base.cast(),
                spec: (&raw const p.spec).cast(),
                layout: (&raw const p.layout).cast(),
                part: (&raw const s.part).cast(),
                part_id: s.part_id,
                build: build.cast(),
            })
        });
    }
}
pub unsafe extern "C" fn sift_rs_proj_merge_part_cb(
    _heap: *mut HostRel,
    index: *mut HostRel,
    base: *const sift_abi::handles::SiftDerivedBase,
    opaque: *const c_void,
    src: *const u8,
    previous: *const sift_abi::handles::SiftDerivedLedger,
    build: *mut sift_abi::handles::SiftDerivedBuild,
) -> bool {
    unsafe {
        pg_result_out(index, false, |merged| {
            sift_rs_proj_merge_part(
                base.cast(),
                opaque,
                src.cast(),
                previous.cast(),
                build.cast(),
                merged,
            )
        })
    }
}
pub unsafe extern "C" fn sift_rs_proj_reuse_part_cb(
    _index: *mut sift_abi::HostRel,
    source_ptr: *const SiftDerivedSourcePart,
    old_ptr: *const SiftDerivedRecord,
) -> bool {
    unsafe {
        let source = { &*source_ptr };
        let part = &source.part;
        let settled = (u32::from(part.flags) & SIFT_PART_FLAG_DV_SETTLED) != 0;
        let sparse = if !old_ptr.is_null() && settled {
            let base = u64::from({ (*old_ptr).link.src_ndead });
            part.ndead >= base && {
                let added = part.ndead - base;
                added <= SIFT_PROJ_SORT_DV_OVERLAY_MAX
                    && added * SIFT_PROJ_OVERLAY_DEAD_DENOM <= part.nrows
            }
        } else {
            false
        };
        let mut ok = false;
        let _ = {
            sift_pg_base::guard::run_ffi(ptr::null_mut(), || {
                sift_rs_proj_part_reusable(
                    !old_ptr.is_null(),
                    source.patched,
                    settled,
                    sparse,
                    &mut ok,
                )
            })
        };
        ok
    }
}
pub unsafe extern "C" fn sift_rs_proj_hash_options_cb(
    index: *mut HostRel,
    spec_si: *mut sift_abi::handles::StringInfoData,
) {
    let inc = unsafe { stor_rel_info(index, ptr::null_mut()).status };
    let s = format!(" {inc}");
    let mut r = StorageAccess {
        result_code: 1,
        context: spec_si.cast(),
        ..StorageAccess::new(8, s.len() as i32, (s.as_ptr().cast_mut()).cast())
    };
    let _ = unsafe { r.open_result() };
}
pub unsafe fn sift_proj_host_store_ncols(
    store: *const sift_pg_table::types::CSiftF2Store,
) -> c_int {
    unsafe { stor_store_info(store, 0).mode }
}
pub unsafe fn sift_proj_host_fill_col(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    l: c_int,
    out: *mut SiftProjColumnC,
) {
    unsafe {
        let s0 = { stor_store_info(store, 0) };
        let s1 = { stor_store_info(store, 1) };
        let td_natts = { stor_rel_att(rel, -1).mode };
        let lu = l as usize;
        let attno = i32::from({ *s0.parent.cast::<i16>().add(lu) });
        let own = attno >= 1 && attno <= td_natts;
        let ai = { stor_rel_att(rel, if own { attno - 1 } else { 0 }) };
        let key_leaf = s1.host.cast::<bool>();
        let parent = s1.schema.cast::<i16>();
        let keyed = !key_leaf.is_null() && { *key_leaf.add(lu) };
        let grouped = !parent.is_null() && { *parent.add(lu) } >= 0;
        let typid = ai.oid;
        let plain = own && !keyed && !grouped && typid != JSONBOID && ai.ordinal == 0;
        let name_bytes = if plain {
            let mut v = { CStr::from_ptr(ai.name.cast()) }.to_bytes().to_vec();
            v.push(0);
            v
        } else {
            let mut v = format!("#{l}").into_bytes();
            v.push(0);
            v
        };
        let name_ptr = match scope_alloc(name_bytes.len(), false) {
            Ok(p) => {
                {
                    sift_pg_base::guard::write_slice(p.cast::<u8>(), name_bytes.as_ref())
                };
                p.cast::<c_char>()
            }
            Err(_) => ptr::null(),
        };
        let o = { &mut *out };
        o.name = name_ptr;
        o.kind = *s0.kinds.cast::<i32>().add(lu);
        o.usable = plain;
        o.numeric = plain && typid == NUMERICOID;
        o.scale = if o.numeric {
            *s0.keys.cast::<u8>().add(lu)
        } else {
            0
        };
        o.boolean = plain && typid == BOOLOID;
    }
}
/* ---- `proj_ffi/am.rs` hooks ---- */
pub unsafe fn sift_r3_pa_spool_new_try(
    budget: u64,
    out: &mut *mut c_void,
) -> Result<(), SiftError> {
    let mut r = sift_pg_base::req!(PartitionTier; kind: 14, value: budget);
    unsafe { r.read_result() }?;
    *out = r.relation.cast();
    Ok(())
}
pub unsafe fn sift_r3_pa_spool_write_try(
    sp: *mut sift_abi::handles::SiftAggSpec,
    data: *const u8,
    len: usize,
) -> Result<(), SiftError> {
    let mut r = PartitionTier {
        partition: data.cast_mut().cast(),
        value: len as u64,
        ..PartitionTier::new(14, 1, sp.cast())
    };
    unsafe { r.read_result() }
}
pub unsafe fn sift_r3_pa_spool_read_try(
    sp: *mut sift_abi::handles::SiftAggSpec,
    dst: *mut u8,
    len: usize,
) -> Result<(), SiftError> {
    let mut r = PartitionTier {
        partition: dst.cast(),
        value: len as u64,
        ..PartitionTier::new(14, 2, sp.cast())
    };
    unsafe { r.read_result() }
}
pub unsafe fn sift_r3_pa_spool_rewind_try(
    sp: *mut sift_abi::handles::SiftAggSpec,
) -> Result<(), SiftError> {
    let mut r = PartitionTier::new(14, 3, sp.cast());
    unsafe { r.read_result() }
}
pub unsafe fn sift_r3_pa_spool_close(sp: *mut sift_abi::handles::SiftAggSpec) {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 8, mode: 7, store: sp.cast());
    unsafe { r.inspect() };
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
        let src = { &*src_ptr.cast::<SiftDerivedSourcePart>() };
        *ok_out = false;
        *gens_out = ptr::null_mut();
        *recs_out = ptr::null_mut();
        *ncarried_out = 0;
        *nrows_out = src.part.nrows;
        if prev_ptr.is_null() {
            return Ok(());
        }
        let prev = { &*prev_ptr.cast::<SiftDerivedLedger>() };
        if prev.n == 0
            || src.patched
            || src.part.dv_blk != INVALID_BLOCK_NUMBER
            || src.part.ndead != 0
            || src.part.col_delta_nblocks != 0
        {
            return Ok(());
        }
        (|| -> Result<(), SiftError> {
            let base = { &*base_ptr.cast::<CDerivedBase>() };
            let mut part = ptr::null_mut();
            call_host(|eb| {
                sift_r3_part_open_desc(
                    base.rel,
                    (&raw const src.part).cast(),
                    src.part_id,
                    &mut part,
                    eb,
                )
            })?;
            let mut lin = { core::mem::zeroed::<CSiftCompactLineageView>() };
            let mut lin_ok = false;
            if sift_compact_lineage_read_for_ledger(base.rel, part, prev_ptr, (&raw mut lin)) {
                let pbs = { &*opaque.cast::<ProjBuildSpec>() };
                let _ = {
                    sift_pg_base::guard::run_ffi(ptr::null_mut(), || {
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
                    })
                };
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
                let s = { &*lin.sources.add(i) };
                let mut pos = { sift_derived_lower(prev_ptr.cast(), s.src_gen) };
                let mut r = { core::mem::zeroed::<SiftDerivedRecord>() };
                let mut found = 0;
                while valid && {
                    sift_derived_next_record(prev_ptr.cast(), s.src_gen, &mut pos, &mut r)
                } {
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
                    {
                        *gens.add(ncarried as usize) = r.link.derived_gen;
                        *recs.add(ncarried as usize) = r;
                    }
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
                    {
                        sift_host_free(recs)
                    };
                }
                if !gens.is_null() {
                    {
                        sift_host_free(gens)
                    };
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
            let mut rec = { core::mem::zeroed::<SiftDerivedRecord>() };
            rec.link.src_gen = (*src_ptr.cast::<SiftDerivedSourcePart>()).part.part_gen;
            {
                sift_derived_append_carried(build, &rec)
            };
        } else {
            let recs = recs_ptr.cast::<SiftDerivedRecord>();
            for i in 0..ncarried as usize {
                let idx = { *order.add(i) } as usize;
                {
                    sift_derived_append_carried(build, recs.add(idx))
                };
            }
        }
        {
            sift_derived_progress_carried(build.cast(), nrows)
        };
        Ok(())
    }
}
