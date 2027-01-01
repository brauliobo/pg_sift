use crate::abi::F1SchemaView;
use crate::abi::bm::{SIFT_COL_CUT_MAX, SIFT_COL_MAX_COLS, SIFT_SEG_IMMUTABLE, SIFT_SUPER_MIN_FAN};
use crate::abi::pg_req::{RootColumn, RootDescriptor, RootFormat, RootStats};
use crate::consts::SIFT_COL_META_FLAG;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::pg_callbacks::{
    ERRCODE_FEATURE_NOT_SUPPORTED, cstr_of, cur_mcxt, dir_read_snap, opt_cstr, pg_error, pg_notice, pg_option_err,
    rel_meta_info,
};
use crate::root::relation_access::{
    relops_alter_check_rs, relops_check_build_features_rs, relops_init_prepare_rs, relops_init_specs_part2_rs,
    relops_parse_key_cut_rs,
};
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::table::col::api::{SIFT_COLS_STR, SIFT_COLT_TEXT, SiftColDef, SiftColSchema};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::backend_cell::PgBackendRaw;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
const SIFT_COL_DICT_AUTO: c_int = 0;
const SIFT_COL_DICT_ON: c_int = 1;
const SIFT_COL_DICT_OFF: c_int = 2;
use crate::table::col::gorder::meta::{SIFT_CGORD_OL_AUTO, SIFT_CGORD_OL_WHOLE};
#[derive(Copy, Clone, Debug, Default)]
pub struct F1RelOptViewC {
    pub ncols: c_int,
    pub natts: c_int,
    pub nscope: c_int,
    pub dict_lookup: c_int,
    pub cube_minmax: bool,
    pub key_table: bool,
    pub superunit: u16,
    pub ko_n: c_int,
    pub ko_flags: [u8; 4],
    pub ko_lead_str: *const c_char,
    pub ko_last_str: *const c_char,
    pub count_cols_off: bool,
    pub _pad: [u8; 7],
    pub first: *const c_int,
    pub ret: *const bool,
    pub schema: *const SiftColSchema,
    pub pagg: *mut SiftCPaggSpecC,
    pub cut: *mut c_int,
    pub ncut: *mut c_int,
}
struct RollupSkipSaid {
    relid: u32,
    xid: u32,
}
static ROLLUP_SAID: PgBackendRaw<RollupSkipSaid> = PgBackendRaw::new(RollupSkipSaid { relid: 0, xid: 0 });
pub unsafe extern "C" fn sift_f1_max_leaves() -> c_int {
    unsafe { crate::c::sift_host_limit_get(c"col_leaves".as_ptr(), 128) as i32 }
}
pub unsafe extern "C" fn sift_f1_derived_leaves(
    index: *mut HostRel,
    r: *mut sift_abi::handles::SiftColRel,
    defs: *mut SiftColDef,
    n: c_int,
    max: c_int,
) -> c_int {
    let mut out = 0;
    unsafe {
        pg_global::result(|| {
            let req = pg_leaf!(RootColumn; i32s_0: 0, p0: index, p1: r, p2: defs, i32s_3: n, i32s_4: max).try_run()?;
            out = req.i32s_2;
            Ok(())
        });
    }
    out
}
unsafe fn f1_init_rel_impl(
    index: &HostRel,
    r: &sift_abi::handles::SiftColRel,
    defs: PgRef<'_, SiftColDef>,
    names: PgRef<'_, Option<PgRef<'_, c_char>>>,
) -> Result<(), SiftError> {
    unsafe {
        let (view, building, relid, top_xid) = relops_init_prepare_rs(index, r, names)?;
        let pagg = &mut *view.pagg;
        if let Some(skipped) = pagg.skipped()
            && relid == building
        {
            let said = &mut *ROLLUP_SAID.as_ptr();
            if !(said.relid == building && said.xid == top_xid) {
                said.relid = building;
                said.xid = top_xid;
                let meta = rel_meta_info(index)?;
                let nm = sift_pg_base::guard::cstr_or_empty(meta.name);
                let sk = sift_pg_base::guard::cstr_or_empty(skipped.as_ptr());
                pg_notice(&format!("sift_col index \"{nm}\": left out of the rollups: {sk}"), None, None)?;
            }
        }
        pagg.minmax = view.cube_minmax;
        pagg.key_table = view.key_table;
        pagg.super_fan = view.superunit;
        if view.nscope > 0 && u32::from(pagg.super_fan) >= SIFT_SUPER_MIN_FAN {
            let schema = view.schema.as_ref().map(F1SchemaView::from_ref);
            for d in 0..(pagg.ndims.max(0) as usize) {
                let leaf = pagg.dim[d].leaf;
                let ok = !pagg.dim[d].cal && crate::pagg::types::sift_cdsets_leaf_ok(schema, i32::from(leaf));
                if (leaf as usize) < SIFT_COL_MAX_COLS {
                    pagg.dsets[leaf as usize] = ok;
                }
            }
        }
        if view.ko_n > 2 {
            return pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!("key_order lists {} columns, an index of format major 1 takes at most two", view.ko_n),
                None,
                Some("List 'group, key'."),
            );
        }
        for i in 0..(view.ko_n.max(0) as usize).min(4) {
            if view.ko_flags[i] != 0 {
                return pg_error(
                    ERRCODE_FEATURE_NOT_SUPPORTED,
                    "key_order orders a column descending or with its NULLs first, which an index of format major 1 cannot",
                    None,
                    Some("Take DESC and NULLS FIRST out of key_order."),
                );
            }
        }
        let n = view.ncols as usize;
        if !view.ko_lead_str.is_null() {
            for k in 0..2 {
                let cptr = if k == 0 { view.ko_lead_str } else { view.ko_last_str };
                if cptr.is_null() {
                    continue;
                }
                let target = CStr::from_ptr(cptr).to_bytes();
                let mut found = false;
                for i in 0..n {
                    if sift_pg_base::cstr::cstr_bytes(
                        (*names.as_ptr().add(i)).map_or(ptr::null(), |n| n.as_ptr().cast_const()),
                    ) == target
                    {
                        found = true;
                        break;
                    }
                }
                if !found {
                    let ts = core::str::from_utf8(target).unwrap_or("");
                    let msg = cstr_of(&format!("column \"{ts}\" is not a column of the index"));
                    return pg_option_err(c"key_order", opt_cstr(index, 2), &msg);
                }
            }
        }
        let names_sl = opt_slice(names.as_ptr(), n);
        let col_names =
            crate::pagg::opt_parse::ColNames::new(view.schema.as_ref().map(F1SchemaView::from_ref), names_sl);
        relops_init_specs_part2_rs(index, opt_slice(defs.as_ptr(), n), col_names, &*view.schema, &mut *view.pagg)?;
        if pagg.gorder_group > 0 {
            let gidx = (pagg.gorder_group - 1) as usize;
            if (*defs.as_ptr().add(gidx)).attno == 1 {
                for i in 0..n {
                    if (*defs.as_ptr().add(i)).attno == 2 && pagg.glayout[i] == SIFT_CGORD_OL_AUTO {
                        pagg.glayout[i] = SIFT_CGORD_OL_WHOLE;
                    }
                }
            }
        }
        for i in 0..n {
            if !pagg.hll[i] {
                continue;
            }
            let attno = (*defs.as_ptr().add(i)).attno;
            let col_name = sift_pg_base::guard::cstr_or_empty(
                (*names.as_ptr().add(i)).map_or(ptr::null(), |n| n.as_ptr().cast_const()),
            );
            let r_at = pg_leaf!(RootDescriptor; i32s_0: i32::from(attno), p0: index.as_ptr()).try_run()?;
            let (typid, det_coll) = (r_at.u32s_0, r_at.b1);
            let ok_type = matches!(
                typid,
                INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | TEXTOID | VARCHAROID | UUIDOID
            );
            if !ok_type {
                let r_tp = pg_leaf!(RootFormat; i32s_0: 0, u32s_0: typid).try_run()?;
                let tname = sift_pg_base::guard::cstr_or_empty(r_tp.p1.cast());
                let msg = cstr_of(&format!(
                    "\"{col_name}\" is a {tname} column, whose hash a unit cannot compute (char(n) and name hash differently from text)"
                ));
                return pg_option_err(c"hll_columns", opt_cstr(index, 3), &msg);
            }
            if (typid == TEXTOID || typid == VARCHAROID) && !det_coll {
                let msg = cstr_of(&format!(
                    "\"{col_name}\" has a nondeterministic collation, whose hash is not that of its bytes"
                ));
                return pg_option_err(c"hll_columns", opt_cstr(index, 3), &msg);
            }
            if pagg.set[i] && pagg.keyauto {
                pagg.set[i] = false;
                pagg.pres[i] = false;
            } else if pagg.set[i] {
                let msg = cstr_of(&format!("\"{col_name}\" is in key_columns, which keeps its distinct keys exactly"));
                return pg_option_err(c"hll_columns", opt_cstr(index, 3), &msg);
            }
        }
        let sc = &*view.schema;
        for (i, col) in sift_pg_base::guard::opt_slice(sc.cols_ptr(), n).iter().enumerate() {
            if pagg.count[i] && col.store != SIFT_COLS_STR {
                let nm = sift_pg_base::guard::cstr_or_empty(
                    (*names.as_ptr().add(i)).map_or(ptr::null(), |n| n.as_ptr().cast_const()),
                );
                let msg = cstr_of(&format!("\"{nm}\" is not a text column"));
                return pg_option_err(c"count_columns", opt_cstr(index, 4), &msg);
            }
        }
        pagg.dict_hash = view.dict_lookup != SIFT_COL_DICT_OFF;
        for i in 0..n {
            pagg.lookup[i] = view.dict_lookup == SIFT_COL_DICT_ON
                || pagg.count[i]
                || (view.dict_lookup == SIFT_COL_DICT_AUTO && (pagg.set[i] || pagg.point_tid[i]));
        }
        for a in 1..=(view.natts as usize) {
            let is_ret = *view.ret.add(a);
            if is_ret && view.dict_lookup == SIFT_COL_DICT_AUTO {
                let fid = (*view.first.add(a)) as usize;
                if fid < SIFT_COL_MAX_COLS {
                    pagg.lookup[fid] = true;
                }
            }
        }
        if !view.count_cols_off {
            for (i, col) in sift_pg_base::guard::opt_slice(sc.cols_ptr(), n).iter().enumerate() {
                if col.store == SIFT_COLS_STR && col.col_type == SIFT_COLT_TEXT && pagg.lookup[i] {
                    pagg.count[i] = true;
                }
            }
        }
        relops_parse_key_cut_rs(
            index,
            sc,
            col_names,
            sift_pg_base::guard::opt_slice_mut(view.cut, SIFT_COL_CUT_MAX),
            &mut *view.ncut,
        )
    }
}
pub unsafe extern "C" fn sift_f1_init_rel(
    index: *mut HostRel,
    r: *mut sift_abi::handles::SiftColRel,
    defs: *const SiftColDef,
    names: *mut *mut c_char,
) {
    unsafe {
        pg_global::result(|| {
            let (r, defs, names) = (r.as_ref(), PgRef::from_raw(defs), PgRef::from_raw(names.cast()));
            let (Some(r), Some(defs), Some(names)) = (r, defs, names) else {
                return Err(SiftError::invariant("index setup without its buffers"));
            };
            f1_init_rel_impl(&*index, r, defs, names)
        })
    };
}
pub unsafe extern "C" fn sift_f1_stored_layout(index: *mut HostRel, hash: *mut u32, flags: *mut u32) -> bool {
    let mut ok = false;
    unsafe {
        pg_global::result(|| {
            let r = pg_leaf!(RootStats; i32s_0: 1, p0: index).try_run()?;
            sift_pg_base::guard::write_opt(hash, r.u32s_0);
            sift_pg_base::guard::write_opt(flags, r.u32s_1);
            ok = r.b0 && (r.u32s_1 & SIFT_COL_META_FLAG) != 0;
            Ok(())
        });
    }
    ok
}
fn f1_rekey_layout_impl(index: &HostRel, schema: &SiftColSchema, cur_mcxt: &HostMemCtx) -> Result<bool, SiftError> {
    unsafe {
        let (snap, entries_ptr, nentries, _, _, _, _, _, _) = dir_read_snap(index, 0, false, false)?;
        let same_res: Result<bool, SiftError> = (|| {
            let entries = crate::guard::opt_slice(entries_ptr, nentries.max(0) as usize);
            let mut same = true;
            for e in entries {
                if !same {
                    break;
                }
                if e.kind == SIFT_SEG_IMMUTABLE {
                    let seg = cseg_open_impl(index, e, cur_mcxt)?;
                    let sl_res = crate::pg::pg_try_call(|| {
                        let desc = sift_pg_base::sys::pg_relation_desc(index.as_ptr().cast());
                        sift_pg_table::col_am::rel::sift_cschema_same_leaves(
                            (*seg).schema.cast(),
                            core::ptr::from_ref(schema).cast(),
                            desc.cast(),
                        )
                    });
                    let close_r = cseg_close_impl(seg);
                    same = sl_res?;
                    close_r?;
                }
            }
            Ok(same)
        })();
        if !snap.is_null() {
            crate::execution_kernels::sift_dir_free(snap.cast());
        }
        if !same_res? {
            return Ok(false);
        }
        let hash = schema.hash;
        let _r_rk = pg_leaf!(RootStats; i32s_0: 2, p0: index.as_ptr(), u32s_0: hash).try_run()?;
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_f1_rekey_layout(
    index: *mut HostRel,
    schema: *const SiftColSchema,
    _hash: u32,
    _attno: c_int,
    _from: *const c_char,
    _to: *const c_char,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_global::result(|| {
            ok = f1_rekey_layout_impl(&*index, &*schema, &*cur_mcxt())?;
            Ok(())
        });
    }
    ok
}
pub unsafe extern "C" fn sift_f1_alter_check(index: *mut HostRel, _before: u64) {
    unsafe { pg_global::result(|| relops_alter_check_rs(&*index)) };
}
pub unsafe extern "C" fn sift_f1_check_build_features(heap: *mut HostRel, index: *mut HostRel) {
    unsafe {
        pg_global::result(|| relops_check_build_features_rs(heap.as_ref(), &*index));
    }
}
