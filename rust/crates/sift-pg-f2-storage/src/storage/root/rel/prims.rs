use crate::f2::storage::compact::runner::vac::maint_api::SIFT_MK_TRACK_SEAL;
use crate::f2::storage::compact::runner::vac::req_plan_api::maint_request;
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::rel::meta_ops::meta_edit_inner;
use crate::f2::storage::root::rel::rel::{CColDefInfo, CRelBuildCtx, CSiftCell, CSiftF2Rel};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::HostRel;
use sift_f2_manifest::meta::edit::MetaEdit;
use sift_host::SiftError;
use sift_pg_base::guard::{call_host, host_out};
use sift_pg_base::host_result;

pub(super) fn meta_reg_seal_xact(unreg: bool) {
    unsafe { sift_pg_base::pg::frame::global::call(|eb| leaf::f2r_seal_callback(unreg, eb)) };
}
pub(super) fn meta_run_seal_one(index_oid: u32, witness: u32, reindex: bool) -> Result<(bool, bool), SiftError> {
    unsafe {
        let c = host_out(leaf::RootSealOpen::default(), |output, eb| leaf::f2r_seal_open(index_oid, output, eb))?;
        if !c.has_top_xid || c.heap.is_null() {
            return Ok((c.has_top_xid, c.keep));
        }
        let heap = c.heap;
        let idx = c.idx;
        let res: Result<(), SiftError> = (|| {
            if witness == 0 {
                host_result!(leaf::f2r_seal_snapshot(heap))?;
                struct SnapPopGuard;
                impl Drop for SnapPopGuard {
                    fn drop(&mut self) {
                        unsafe { leaf::f2r_pop_snapshot() };
                    }
                }
                let _sg = SnapPopGuard;
                crate::f2::storage::root::dml::track_prims::trk_install(
                    &*heap,
                    &*idx.cast::<sift_abi::HostRel>(),
                    true,
                )?;
                crate::f2::storage::root::dml::track_prims::journal_if_whole(
                    &*heap,
                    &*idx.cast::<sift_abi::HostRel>(),
                )?;
            }
            let (whole, w) = crate::f2::storage::root::dml::track_prims::trk_trigger_whole(
                &*heap,
                &*idx.cast::<sift_abi::HostRel>(),
                true,
            )?;
            let mut xmin_ok = !reindex || w.xmin == 2;
            if whole && w.id == witness && !xmin_ok {
                xmin_ok = host_out(false, |output, eb| leaf::f2r_seal_visible(heap, w.xmin, output, eb))?;
            }
            if whole && w.id == witness && xmin_ok {
                let witness = w.id;
                let xid = c.top_xid;
                let edit = if !reindex && c.workers_off {
                    MetaEdit::Probed { witness, xid }
                } else {
                    MetaEdit::Heard { witness, xid }
                };
                meta_edit_inner(&*idx.cast::<sift_abi::HostRel>(), edit)?;
            } else {
                maint_request(&*idx.cast(), SIFT_MK_TRACK_SEAL, None)?;
            }
            Ok(())
        })();
        leaf::f2r_seal_close(heap, idx.cast());
        res?;
        Ok((c.has_top_xid, c.keep))
    }
}
pub(crate) use crate::f2::storage::root::rel::meta_ops::meta_upgrade_apply_try as sift_f2s3_meta_upgrade_apply_try;
pub(super) use leaf::f2r_rel_id as sift_f2s3_meta_rel_id;
pub(super) unsafe fn meta_maybe_24_info(rel: &HostRel) -> Result<leaf::RootUpgradeInfo, SiftError> {
    host_out(leaf::RootUpgradeInfo::default(), |out, err| unsafe { leaf::f2r_upgrade_info(rel.as_ptr(), out, err) })
}
pub(super) use leaf::f2r_parse_options as sift_f2s3_relops_init_rel_try;
pub(super) unsafe fn relops_hook(index: &HostRel) -> Result<leaf::RootHookRelops, SiftError> {
    host_out(leaf::RootHookRelops::default(), |out, err| unsafe { leaf::f2r_hook_relops(index.as_ptr(), out, err) })
}
pub(super) fn relops_write_hash(index_oid: u32, hash: u32) -> Result<(), SiftError> {
    unsafe {
        let idx = host_out(core::ptr::null_mut(), |output, eb| leaf::f2r_try_index_open(index_oid, false, output, eb))?;
        if !idx.is_null() {
            let res = crate::f2::storage::root::rel::meta_ops::meta_set_schema_hash_inner(
                &*idx.cast::<sift_abi::HostRel>(),
                hash,
            );
            leaf::f2r_index_close(idx.cast(), false);
            res?;
        }
        Ok(())
    }
}
pub(super) unsafe fn relops_stored_meta(index: &HostRel) -> Result<Option<(u32, u32, u32)>, SiftError> {
    unsafe {
        let c = host_out(leaf::RootPhysicalIndex::default(), |output, eb| {
            leaf::f2r_physical_index(index.as_ptr(), output, eb)
        })?;
        if !c.physical {
            return Ok(None);
        }
        let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(index)?;
        Ok(Some((c.oid, m.schema_hash, m.state_flags)))
    }
}
pub(super) unsafe fn relops_rekey_hash(
    schema: &sift_abi::handles::SiftColSchema,
    attno: c_int,
    from: &core::ffi::CStr,
    to: &core::ffi::CStr,
) -> Result<leaf::RootRenameHash, SiftError> {
    host_out(leaf::RootRenameHash::default(), |out, err| unsafe {
        leaf::f2r_rename_hash(core::ptr::from_ref(schema).cast(), attno as i16, from.as_ptr(), to.as_ptr(), out, err)
    })
}
pub(super) unsafe fn relops_take_leaves(index: &HostRel) -> Result<leaf::RootSchemaHash, SiftError> {
    host_out(leaf::RootSchemaHash::default(), |out, err| unsafe { leaf::f2r_schema_hash(index.as_ptr(), out, err) })
}
pub(super) use leaf::f2r_invalidate as sift_f2s3_relops_inval_try;
pub(super) use leaf::f2r_reconcile as sift_f2s3_relops_alter_check_try;
pub(super) unsafe fn relops_cur_ids(index: &HostRel) -> leaf::RootRelIds {
    let mut c = leaf::RootRelIds::default();
    unsafe { leaf::f2r_rel_ids(index.as_ptr(), &mut c) };
    c
}
pub(super) unsafe fn rel_def_info(d: &sift_abi::ffi::CSiftColDef) -> CColDefInfo {
    let mut out = CColDefInfo::default();
    unsafe { leaf::f2r_def_info(core::ptr::from_ref(d).cast(), (&raw mut out).cast()) };
    out
}
pub(super) unsafe fn rel_schema_col_info(schema: &sift_abi::handles::SiftColSchema, col: c_int) -> CColDefInfo {
    let mut out = CColDefInfo::default();
    unsafe { leaf::f2r_schema_def_info(core::ptr::from_ref(schema).cast(), col, (&raw mut out).cast()) };
    out
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CColValueWire {
    v: u64,
    len: u32,
    _pad0: u32,
    lo: i64,
    isnull: bool,
    overflow: bool,
    _pad1: [u8; 6],
    xp: *const c_char,
    xplen: u32,
    tag: u8,
}
sift_pg_base::from_zeros!(CColValueWire);
pub(super) fn rel_val_info(vr: &CColValueWire, kind: i32) -> CSiftCell {
    use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
    use sift_abi::col::{SIFT_COLTAG_JNULL, SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE};
    let mut cell = CSiftCell {
        isnull: vr.isnull,
        tag: if !vr.isnull {
            vr.tag
        } else if vr.overflow {
            if vr.tag == SIFT_COLTAG_UNKNOWN { SIFT_COLTAG_UNSURE } else { vr.tag }
        } else if vr.tag == SIFT_COLTAG_JNULL {
            SIFT_COLTAG_JNULL
        } else {
            0
        },
        ..Default::default()
    };
    if vr.isnull {
        cell.xp = vr.xp;
        cell.xplen = vr.xplen;
    } else if kind == SIFT_CELL_INT as i32 {
        cell.i = vr.v as i64;
    } else if kind == SIFT_CELL_F8 as i32 {
        cell.f = f64::from_bits(vr.v);
    } else {
        cell.s = core::ptr::with_exposed_provenance(vr.v as usize);
        cell.slen = vr.len;
    }
    cell
}
pub(super) use leaf::f2r_scope_order as sift_f2s3_rel_scope_key_order_try;
pub(super) unsafe fn rel_build_prep(index: &HostRel) -> Result<(CRelBuildCtx, Vec<CColDefInfo>, Vec<bool>), SiftError> {
    let mut ctx = CRelBuildCtx::default();
    let c = host_out(leaf::RootBuildRel::default(), |out, err| unsafe {
        leaf::f2r_build_rel(index.as_ptr(), (&raw mut ctx).cast(), out, err)
    })?;
    let n = usize::try_from(ctx.schema_ncols).unwrap_or(0);
    unsafe {
        let ptr: *const CColDefInfo = c.defs.cast();
        let defs = sift_pg_base::guard::opt_slice(ptr, n).to_vec();
        let is_json = sift_pg_base::guard::opt_slice(c.is_json, n).to_vec();
        sift_pg_base::guard::free_opt(c.defs);
        sift_pg_base::guard::free_opt(c.is_json);
        Ok((ctx, defs, is_json))
    }
}
pub(super) fn rel_spec_sizes() -> leaf::RootRelSizes {
    let mut c = leaf::RootRelSizes::default();
    unsafe { leaf::f2r_rel_sizes(&mut c) };
    c
}

use crate::storage::l0::rowbuf::buf::pack_row_key;
use core::mem::MaybeUninit;
use sift_f2_manifest::bounds::BoundBytes;
use sift_pg_table::types::CL0Bounds;

pub(super) unsafe fn rel_key_of(
    f: &CSiftF2Rel,
    cells: &mut [CSiftCell],
    key: &mut BoundBytes,
    read: impl FnOnce(&mut [CColValueWire; sift_abi::format::SIFT_KEY_ORDER_MAX]) -> Result<u64, SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let mut vals =
            [<CColValueWire as sift_pg_base::zero::FromZeros>::new_zeroed(); sift_abi::format::SIFT_KEY_ORDER_MAX];
        let c = read(&mut vals)?;
        let kinds = sift_pg_base::guard::opt_slice(f.kinds, f.ncols as usize);
        for (&col, value) in f.key_cols[..f.nkey as usize].iter().zip(&vals) {
            let col = col as usize;
            cells[col] = rel_val_info(value, kinds[col]);
        }
        *key = pack_row_key(&*(&raw const f.spec).cast(), cells, Some(c))?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) struct IndexValues<'a> {
    pub values: &'a [MaybeUninit<u64>],
    pub isnull: &'a [bool],
}
pub(super) enum BoundsSource<'a> {
    Index(IndexValues<'a>),
    Heap(&'a HostRel, &'a sift_pg_sys::pg::HeapTupleData),
}
pub(super) unsafe fn rel_make_row(
    index: &HostRel,
    f: &CSiftF2Rel,
    rowcxt: Option<&sift_abi::HostMemCtx>,
    tid: &sift_abi::ffi::CItemPointerData,
    row: IndexValues<'_>,
    cells: &mut [CSiftCell],
    elem: &mut [MaybeUninit<*mut CSiftCell>],
    key: Option<&mut BoundBytes>,
    writing: bool,
) -> Result<(), SiftError> {
    unsafe {
        let c = host_out(leaf::RootMakeRow::default(), |out, err| {
            leaf::f2r_make_row(
                index.as_ptr(),
                crate::host::input_ptr(f),
                rowcxt.map_or(core::ptr::null_mut(), sift_abi::HostMemCtx::as_ptr),
                core::ptr::from_ref(tid).cast(),
                row.values.as_ptr().cast(),
                row.isnull.as_ptr(),
                writing,
                out,
                err,
            )
        })?;
        let row_vals: *const CColValueWire = c.vals.cast();
        let row_elems: *const *const CColValueWire = c.elems.cast();
        let ncols = f.ncols as usize;
        let parents = sift_pg_base::guard::opt_slice(f.parent, ncols);
        let kinds = sift_pg_base::guard::opt_slice(f.kinds, ncols);
        for k in 0..ncols {
            if parents[k] < 0 {
                cells[k] = rel_val_info(&*row_vals.add(k), kinds[k]);
            } else {
                cells[k] = CSiftCell::default();
            }
        }
        if f.has_keys {
            let no_roots = c.no_roots;
            let key_leaf = sift_pg_base::guard::opt_slice(f.key_leaf, ncols);
            let attnos = sift_pg_base::guard::opt_slice(f.key_attno, ncols);
            let keys = sift_pg_base::guard::opt_slice(f.key, ncols);
            let lengths = sift_pg_base::guard::opt_slice(f.key_len, ncols);
            let mut docs: Vec<*mut c_void> = Vec::new();
            for k in 0..ncols {
                if !key_leaf[k] {
                    continue;
                }
                let cell = &mut cells[k];
                let a = (attnos[k] - 1) as usize;
                if !cell.isnull
                    || row.isnull[a]
                    || (cell.tag != sift_abi::col::SIFT_COLTAG_NONE && (!no_roots || cell.tag != 0))
                {
                    continue;
                }
                if docs.len() <= a {
                    docs.resize(a + 1, core::ptr::null_mut());
                }
                let kc = host_out(leaf::RootJsonKey::default(), |out, err| {
                    leaf::f2r_root_key(
                        rowcxt.map_or(core::ptr::null_mut(), sift_abi::HostMemCtx::as_ptr),
                        c.detoasted.cast(),
                        a as i32,
                        docs[a],
                        keys[k],
                        lengths[k] as u32,
                        out,
                        err,
                    )
                })?;
                docs[a] = kc.doc.cast();
                if kc.found {
                    cell.tag = sift_abi::col::SIFT_COLTAG_ROOTKEY;
                }
            }
        }
        if f.has_groups {
            crate::f2::storage::root::rel::rel::sift_f2_overflow_large_groups(
                c.schema.cast(),
                f.ncols,
                cells.as_mut_ptr().cast(),
            );
        }
        for k in 0..ncols {
            let g = parents[k];
            if g >= 0 {
                let gc = &cells[g as usize];
                let n = if gc.isnull { 0i64 } else { gc.i };
                if n > 0 {
                    let p = crate::f2::manifest::common::try_alloc(
                        rowcxt.unwrap_or_else(|| &*sift_pg_base::pg::mcxt_current()),
                        (n as usize) * core::mem::size_of::<CSiftCell>(),
                        false,
                        false,
                    )?
                    .cast::<CSiftCell>();
                    let src = sift_pg_base::guard::opt_slice(row_elems, ncols)[k];
                    let kind = kinds[k];
                    for (j, value) in sift_pg_base::guard::opt_slice(src, n as usize).iter().enumerate() {
                        p.add(j).write(rel_val_info(value, kind));
                    }
                    elem[k].write(p);
                } else {
                    elem[k].write(core::ptr::null_mut());
                }
            }
        }
        #[cfg(feature = "testing")]
        if writing {
            let det = c.det;
            let mut leaves = 0u64;
            let nkey = f.nkey as usize;
            for k in 0..ncols {
                if (0..nkey).any(|j| f.key_cols[j] as usize == k) {
                    continue;
                }
                let g = parents[k];
                leaves += if g < 0 {
                    1u64
                } else {
                    let gc = &cells[g as usize];
                    if gc.isnull { 0 } else { gc.i.max(0) as u64 }
                };
            }
            crate::f2::storage::root::dml::track_host::add_write_cells(det, leaves);
        }
        if let Some(key) = key {
            *key = pack_row_key(&*(&raw const f.spec).cast(), cells, Some(c.tid))?;
        }
        Ok(())
    }
}

pub(super) unsafe fn rel_href_bounds(
    index: &HostRel,
    source: BoundsSource<'_>,
    key: &BoundBytes,
) -> Result<CL0Bounds, SiftError> {
    unsafe {
        let mut rb = CL0Bounds::ZERO;
        let (heap, tup, values, isnull, from_tuple) = match source {
            BoundsSource::Index(row) => {
                (core::ptr::null_mut(), core::ptr::null_mut(), row.values.as_ptr().cast(), row.isnull.as_ptr(), false)
            }
            BoundsSource::Heap(heap, tup) => {
                (heap.as_ptr(), core::ptr::from_ref(tup).cast_mut(), core::ptr::null(), core::ptr::null(), true)
            }
        };
        let c0 = host_out(leaf::RootBoundsSpec::default(), |out, err| leaf::f2r_bounds_spec(index.as_ptr(), out, err))?;
        let f: *const CSiftF2Rel = c0.f.cast();
        let tcols = [c0.first_time, c0.second_time];
        let mut tvals = [<CColValueWire as sift_pg_base::zero::FromZeros>::new_zeroed(); 2];
        let mut tmask = 0u64;
        for s in 0..2usize {
            let k = tcols[s] - 1;
            if k < 0 {
                continue;
            }
            let c1 = host_out(leaf::RootTimeValue::default(), |out, err| {
                leaf::f2r_time_value(
                    index.as_ptr(),
                    heap,
                    tup,
                    values,
                    isnull,
                    (&raw mut tvals[s]).cast(),
                    k,
                    from_tuple,
                    out,
                    err,
                )
            })?;
            if c1.expression {
                return Ok(rb);
            }
            if c1.found {
                tmask |= 1u64 << s;
            }
        }
        rb.flags = 1; // SIFT_L0B_NONEMPTY
        if c0.nsort > 0 {
            crate::f2::storage::l0::ops::slab_flush::sift_l0_bounds_set_keys(
                &mut rb,
                c0.key_sig,
                key.as_ptr(),
                key.as_ptr(),
            );
        }
        for s in 0..2usize {
            if (tmask & (1u64 << s)) != 0 && !tvals[s].overflow {
                let kind = *(*f).kinds.add((tcols[s] - 1) as usize);
                let cell = rel_val_info(&tvals[s], kind);
                rb.flags |= if s == 0 { 1 << 2 } else { 1 << 3 };
                rb.time_min[s] = if cell.isnull { i64::MAX } else { cell.i };
                rb.time_max[s] = if cell.isnull { i64::MIN } else { cell.i };
            }
        }
        Ok(rb)
    }
}

pub(super) unsafe fn rel_stage_prep(
    index: &HostRel,
    f: &CSiftF2Rel,
    tid_in: &sift_abi::ffi::CItemPointerData,
) -> Result<leaf::RootStageRow, SiftError> {
    host_out(leaf::RootStageRow::default(), |out, err| unsafe {
        leaf::f2r_stage_row(index.as_ptr(), crate::host::input_ptr(f), core::ptr::from_ref(tid_in).cast(), out, err)
    })
}

pub(super) unsafe fn rel_stage_add(
    index: &HostRel,
    stage: &leaf::RootStageRow,
    key: Option<&BoundBytes>,
    by: sift_pg_table::types::CStageBy,
    row: Option<(&[CSiftCell], &[*mut CSiftCell])>,
) -> Result<(), SiftError> {
    let (cells, elem) = row.map_or((core::ptr::null(), core::ptr::null()), |(cells, elems)| {
        (cells.as_ptr().cast(), elems.as_ptr().cast())
    });
    call_host(|err| unsafe {
        crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_add(
            crate::f2::storage::l0::ops::stage::stage_exports::SiftR3StageAddArgs {
                rel: index.as_ptr(),
                st: stage.stage.cast(),
                key: key.map_or(core::ptr::null(), |k| k.as_ptr()),
                tid: stage.tid,
                by,
                cells,
                elem,
                err,
            },
        )
    })
}
pub(super) unsafe fn rel_holds_check(
    rel: &HostRel,
    entry: Option<&sift_f2_manifest::wire::SiftPartitionEntry>,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(entry) = entry else {
            let mut holds = false;
            crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_holds_in(
                rel.as_ptr(),
                0,
                u64::MAX,
                &mut holds,
            )?;
            return Ok(holds);
        };
        let mut tv = crate::f2::manifest::common::CSiftPartTailView::none(false);
        crate::f2::manifest::mf::rt_tail::part_tail_read_inner(rel, entry, &mut tv)?;
        Ok(tv.l0_head != sift_abi::pg::INVALID_BLOCK_NUMBER || tv.pd_head != sift_abi::pg::INVALID_BLOCK_NUMBER)
    }
}
