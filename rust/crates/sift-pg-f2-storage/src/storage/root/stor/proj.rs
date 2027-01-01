use crate::c::limit_of;
use crate::f2::consts::{SIFT_CLNG_DELTA_FOLDED, SIFT_CLNG_WHOLE_PARTS};
use crate::f2::storage::abi::consts::{
    SIFT_DERIVED_HAS_WHERE_EXC, SIFT_DERIVED_RETAINED, SIFT_DERIVED_UNSETTLED_DV, SIFT_PROJ_MAX_COLS,
};
use crate::f2::storage::build::proj::am::{sift_rs_proj_part_reusable, sift_rs_proj_write_part};
use crate::f2::storage::build::proj_scan::{sift_rs_proj_leaves_unique, sift_rs_proj_oid_orderable};
use crate::f2::storage::common::scope_alloc;
use crate::f2::storage::compact::lineage::CSiftCompactLineageView;
use crate::f2::storage::compact::runner::xform_lineage_api::sift_compact_lineage_read_for_ledger;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::root::stor::proj_scan::{FIRST_LOW_INVALID_HEAP_ATT, SIFT_PROJ_LAYOUT_MAX};
use crate::f2::storage::root::stor::{
    ColumnProjection, PartitionTier, StorageAccess, StorageMetadata, StoreLayout, sql_err, stor_rel_att,
};
use crate::host::{
    CDerivedBase, CSiftProjColumns, CSiftProjKey, CSiftProjPartSpec, CSiftProjSpec, SiftDerivedBuild,
    SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart, SiftProjColumnC,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::format::{SIFT_KEY_ORDER_MAX, SIFT_PART_FLAG_DV_SETTLED};
use sift_abi::pg::{BOOLOID, INVALID_BLOCK_NUMBER, JSONBOID, NUMERICOID};
use sift_f2_derived::{SIFT_PROJ_OVERLAY_DEAD_DENOM, SIFT_PROJ_SORT_DV_OVERLAY_MAX};
use sift_f2_l0::proj_algo::{proj_carried_sort_unique, proj_merge_lineage_ok};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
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
pub fn sift_derived_proj_orderable(typid: u32, collid: u32) -> bool {
    unsafe {
        let mut res: c_int = 0;
        let _ = sift_pg_base::guard::run_ffi(ptr::null_mut(), || sift_rs_proj_oid_orderable(typid, &mut res));
        if res < 0 {
            let mut r = ColumnProjection { kind: 6, oid: typid, block: collid, ..Default::default() };
            return r.project_result().is_ok() && r.result_code != 0;
        }
        res != 0
    }
}
fn proj_stores_all_columns(index: &HostRel) -> bool {
    let mut r = StorageMetadata { kind: 3, mode: 0, relation: index.as_ptr().cast(), ..Default::default() };
    unsafe { r.inspect() };
    r.status != 0
}
unsafe fn derived_proj_spec_inner(
    index: &HostRel,
    base: &CDerivedBase,
    cols: &CSiftProjColumns,
    spec: &mut CSiftProjSpec,
    creating: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let nkeys = index.index().map_or(0, |i| i.keys as i32);
        let td_natts = index.column_count() as i32;
        *spec = sift_pg_base::zero::FromZeros::new_zeroed();
        spec.nkeys = nkeys;
        spec.all_columns = proj_stores_all_columns(index);
        let mut expr_r = ColumnProjection { kind: 6, mode: 1, relation: index.as_ptr().cast(), ..Default::default() };
        expr_r.project_result()?;
        let has_exprs = expr_r.result_code != 0;
        let mut pred_r = ColumnProjection { kind: 6, mode: 2, relation: index.as_ptr().cast(), ..Default::default() };
        pred_r.project_result()?;
        let pred_ok = pred_r.result_code != 0;
        let max_order = limit_of(c"key_order_cols", SIFT_KEY_ORDER_MAX as i64);
        let max_cols = limit_of(c"proj_cols", SIFT_PROJ_MAX_COLS as i64);
        let mut reason: Option<String> = if has_exprs {
            Some("Sort keys must be columns.".to_owned())
        } else if i64::from(nkeys) > max_order {
            Some(format!("A projection can sort by at most {max_order} columns."))
        } else if i64::from(td_natts) > max_cols {
            Some("The index has too many key and included columns.".to_owned())
        } else if !pred_ok {
            Some("A projection predicate must use immutable, leakproof built-in functions.".to_owned())
        } else {
            None
        };
        for i in 0..td_natts as usize {
            if reason.is_some() {
                break;
            }
            let att = index.index_attno(i).unwrap_or(0);
            let leaf = if att > 0 { *base.leaf.add(att as usize) } else { -1 };
            if leaf < 0 || !{ (*cols.col.add(leaf as usize)).usable } {
                reason = Some("Key and included columns must have scalar columnar values.".to_owned());
            } else if (i as i32) >= nkeys {
                spec.include[spec.ninclude as usize] = leaf;
                spec.ninclude += 1;
            } else if let (Some(col), Some(key)) = (index.column(i), index.index_key(i)) {
                let typid = col.type_id;
                let (coll, col_kind) = (key.collation, (*cols.col.add(leaf as usize)).kind);
                if !{ sift_derived_proj_orderable(typid, coll) } || (typid == NUMERICOID && col_kind != SIFT_CELL_INT) {
                    reason = Some("A sort key needs a supported type and bytewise collation.".to_owned());
                } else {
                    let opt = key.options as u16;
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
                    sift_rs_proj_leaves_unique(kl.as_ptr(), spec.nkeys, spec.include.as_ptr(), spec.ninclude, &mut uniq)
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
                    kind: 5,
                    mode: 6,
                    relation: base.required.cast(),
                    ..Default::default()
                };
                br.inspect();
                bit = br.mode;
                if bit < 0 {
                    break;
                }
                let leaf = *base.leaf.add((bit + FIRST_LOW_INVALID_HEAP_ATT) as usize);
                if leaf < 0 || !{ (*cols.col.add(leaf as usize)).usable } {
                    reason = Some("A projection predicate must use scalar columnar values.".to_owned());
                    break;
                }
            }
        }
        if reason.is_none() && {
            (crate::host::bindings().preagg.sift_proj_layout_width)(
                ptr::from_ref(spec).cast(),
                ptr::from_ref(cols).cast(),
            )
        } > SIFT_PROJ_LAYOUT_MAX as c_int
        {
            reason = Some(
                "The projection is too wide. Use INCLUDE or WITH (include = 'explicit') to select columns.".to_owned(),
            );
        }
        if creating && let Some(detail) = reason {
            return Err(sql_err(b"0A000", "unsupported sift_proj index definition", detail, ""));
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
        pg_result_out(index, false, |out| {
            *out = derived_proj_spec_inner(&*index, &*base.cast(), &*cols.cast(), &mut *spec.cast(), creating)?;
            Ok(())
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
        let cols = (crate::host::bindings().preagg.sift_proj_columns_of_store)(base.rel, base.store.cast());
        let mut spec = <CSiftProjSpec as sift_pg_base::zero::FromZeros>::new_zeroed();
        sift_derived_proj_spec(index, base_ptr.cast(), (&raw const cols).cast(), (&raw mut spec).cast(), creating)
    }
}
pub unsafe extern "C" fn sift_rs_proj_prepare(
    _heap: *mut HostRel,
    index: *mut HostRel,
    base_ptr: *const CDerivedBase,
    creating: bool,
) -> *mut c_void {
    unsafe {
        let base = &*base_ptr;
        let cols = (crate::host::bindings().preagg.sift_proj_columns_of_store)(base.rel, base.store.cast());
        let Ok(p_raw) = scope_alloc(size_of::<ProjBuildSpec>(), true)
            .map(|buf| buf.leak().as_mut_ptr().cast::<core::ffi::c_void>())
        else {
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
            (crate::host::bindings().preagg.sift_proj_part_spec)(
                base.store.cast(),
                ptr::addr_of!((*p).spec).cast(),
                (&raw const cols).cast(),
                ptr::addr_of_mut!((*p).layout).cast(),
            );
        }
        let s0 = &*base.store.cast::<sift_pg_table::types::CSiftF2Store>();
        let leaf_attno = s0.leaf_attno;
        let mut bloom: u64 = 0;
        for i in 0..(*p).layout.nlay as usize {
            let mut att = i32::from(*leaf_attno.add((*p).layout.lay[i].leaf as usize));
            if att > 0 {
                att = (*base.rel).index_attno(att as usize - 1).map_or(att, i32::from);
            }
            if att > 0 {
                let mut br = StoreLayout { kind: 8, mode: 10, result_code: att, ..Default::default() };
                br.inspect();
                bloom |= br.value;
            }
        }
        (*p).att_bloom = bloom;
        p.cast()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_proj_col_delta_bloom_cb(spec: *const sift_abi::handles::SiftAggSpec) -> u64 {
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
    unsafe {
        let (p, s) = (&*spec.cast::<ProjBuildSpec>(), &*source);
        pg_result(index, || {
            sift_rs_proj_write_part(
                &*heap,
                &*index,
                base.cast(),
                (&raw const p.spec).cast(),
                (&raw const p.layout).cast(),
                (&raw const s.part).cast(),
                s.part_id,
                build.cast(),
            )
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
            *merged = merge_projection(
                &*base.cast(),
                opaque.cast::<ProjBuildSpec>().as_ref(),
                &*src.cast(),
                previous.cast::<SiftDerivedLedger>().as_ref(),
                &mut *build.cast(),
            )?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_proj_reuse_part_cb(
    _index: *mut sift_abi::HostRel,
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
                added <= SIFT_PROJ_SORT_DV_OVERLAY_MAX && added * SIFT_PROJ_OVERLAY_DEAD_DENOM <= part.nrows
            }
        } else {
            false
        };
        let mut ok = false;
        let _ = {
            sift_pg_base::guard::run_ffi(ptr::null_mut(), || {
                sift_rs_proj_part_reusable(!old_ptr.is_null(), source.patched, settled, sparse, &mut ok)
            })
        };
        ok
    }
}
pub unsafe extern "C" fn sift_rs_proj_hash_options_cb(
    index: *mut HostRel,
    spec_si: *mut sift_pg_sys::pg::StringInfoData,
) {
    unsafe {
        let inc = i32::from(proj_stores_all_columns(&*index));
        let s = format!(" {inc}");
        let mut r = StorageAccess {
            result_code: 1,
            context: spec_si.cast(),
            kind: 8,
            mode: s.len() as i32,
            relation: s.as_ptr().cast_mut().cast(),
            ..Default::default()
        };
        let _ = r.open_result();
    }
}
pub unsafe fn sift_proj_host_fill_col(
    rel: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    l: c_int,
) -> SiftProjColumnC {
    unsafe {
        let s0 = store;
        let td_natts = rel.column_count() as i32;
        let lu = l as usize;
        let attno = i32::from(s0.leaf_attno.add(lu).read_unaligned());
        let own = attno >= 1 && attno <= td_natts;
        let ai = { stor_rel_att(rel, if own { attno - 1 } else { 0 }) };
        let key_leaf = s0.key_leaf;
        let parent = s0.parent;
        let keyed = !key_leaf.is_null() && { *key_leaf.add(lu) };
        let grouped = !parent.is_null() && { *parent.add(lu) } >= 0;
        let typid = ai.oid;
        let plain = own && !keyed && !grouped && typid != JSONBOID && ai.ordinal == 0;
        let name_bytes = if plain {
            let mut v = sift_pg_base::cstr::cstr_bytes(ai.name.cast()).to_vec();
            v.push(0);
            v
        } else {
            let mut v = format!("#{l}").into_bytes();
            v.push(0);
            v
        };
        let name_ptr =
            match scope_alloc(name_bytes.len(), false).map(|buf| buf.leak().as_mut_ptr().cast::<core::ffi::c_void>()) {
                Ok(p) => {
                    sift_pg_base::guard::write_slice(p.cast::<u8>(), name_bytes.as_ref());
                    p.cast::<c_char>()
                }
                Err(_) => ptr::null(),
            };
        let numeric = plain && typid == NUMERICOID;
        SiftProjColumnC {
            name: name_ptr,
            kind: s0.kinds.add(lu).read_unaligned(),
            usable: plain,
            numeric,
            scale: if numeric { *s0.scales.add(lu) } else { 0 },
            boolean: plain && typid == BOOLOID,
        }
    }
}

pub(crate) struct ProjectionSpool {
    file: *mut c_void,
}
impl ProjectionSpool {
    pub(crate) fn open() -> Result<Self, SiftError> {
        let mut r = PartitionTier { kind: 14, ..Default::default() };
        unsafe { r.read_result()? };
        Ok(Self { file: r.relation.cast() })
    }
    pub(crate) fn write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        if data.is_empty() {
            return Ok(());
        }
        let mut r = PartitionTier {
            partition: data.as_ptr().cast_mut().cast(),
            value: data.len() as u64,
            kind: 14,
            mode: 1,
            relation: self.file.cast(),
            ..Default::default()
        };
        unsafe { r.read_result() }
    }
    pub(crate) fn read(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.is_empty() {
            return Ok(());
        }
        let mut r = PartitionTier {
            partition: dst.as_mut_ptr().cast(),
            value: dst.len() as u64,
            kind: 14,
            mode: 2,
            relation: self.file.cast(),
            ..Default::default()
        };
        unsafe { r.read_result() }
    }
    pub(crate) fn rewind(&mut self) -> Result<(), SiftError> {
        unsafe { PartitionTier { kind: 14, mode: 3, relation: self.file.cast(), ..Default::default() }.read_result() }
    }
}
impl Drop for ProjectionSpool {
    fn drop(&mut self) {
        unsafe { StoreLayout { kind: 8, mode: 7, store: self.file.cast(), ..Default::default() }.run_store() };
    }
}

unsafe fn merge_projection(
    base: &CDerivedBase,
    spec: Option<&ProjBuildSpec>,
    src: &SiftDerivedSourcePart,
    previous: Option<&SiftDerivedLedger>,
    build: &mut SiftDerivedBuild<'_>,
) -> Result<bool, SiftError> {
    let Some(prev) = previous else { return Ok(false) };
    if prev.n == 0
        || src.patched
        || src.part.dv_blk != INVALID_BLOCK_NUMBER
        || src.part.ndead != 0
        || src.part.col_delta_nblocks != 0
    {
        return Ok(false);
    }
    let mut lin = <CSiftCompactLineageView as sift_pg_base::zero::FromZeros>::new_zeroed();
    unsafe {
        let part = sift_r3_part_open_desc(&*base.rel, &*(&raw const src.part).cast(), src.part_id)?.into_raw();
        if !sift_compact_lineage_read_for_ledger(
            &*base.rel,
            sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?,
            Some(prev),
            &mut lin,
        ) {
            return Ok(false);
        }
    }
    let spec = spec.ok_or_else(|| SiftError::invariant("projection merge lacks its build specification"))?;
    if !proj_merge_lineage_ok(
        true,
        prev.n,
        src.patched,
        false,
        src.part.ndead,
        src.part.col_delta_nblocks,
        (lin.hdr.flags & SIFT_CLNG_WHOLE_PARTS) != 0,
        lin.hdr.nsources,
        lin.hdr.out_nrows,
        src.part.nrows,
        (lin.hdr.flags & SIFT_CLNG_DELTA_FOLDED) != 0,
        spec.att_bloom,
        lin.hdr.folded_att_bloom,
    ) {
        return Ok(false);
    }
    let mut records = Vec::new();
    let mut order = Vec::new();
    for s in unsafe { sift_pg_base::guard::opt_slice(lin.sources, lin.hdr.nsources as usize) } {
        let mut at = prev.lower(s.src_gen)?;
        let mut found = false;
        while let Some(mut r) = prev.next_of(s.src_gen, &mut at)? {
            if (r.link.flags & (SIFT_DERIVED_UNSETTLED_DV | SIFT_DERIVED_HAS_WHERE_EXC)) != 0
                || r.link.src_dv_gen != s.dv_gen
                || u64::from(r.link.src_ndead) != u64::from(s.ndead)
            {
                return Ok(false);
            }
            found = true;
            if r.link.derived_gen == 0 {
                continue;
            }
            r.link.src_gen = src.part.part_gen;
            r.link.src_dv_gen = 0;
            r.link.src_ndead = 0;
            r.link.flags &= !SIFT_DERIVED_RETAINED;
            order.push((r.link.derived_gen, records.len()));
            records.push(r);
        }
        if !found {
            return Ok(false);
        }
    }
    if !proj_carried_sort_unique(&mut order) {
        return Ok(false);
    }
    if records.is_empty() {
        let mut rec = <SiftDerivedRecord as sift_pg_base::zero::FromZeros>::new_zeroed();
        rec.link.src_gen = src.part.part_gen;
        build.append(&rec, true)?;
    } else {
        for (_, i) in order {
            build.append(&records[i], true)?;
        }
    }
    build.count_carried_rows(src.part.nrows);
    Ok(true)
}
