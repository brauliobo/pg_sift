//! Format 1 relation ops & options initialization (`src/col/f1/rel_ops.c` cutover).

use core::cell::UnsafeCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::pg::{
    DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_STR, SIFT_COLT_TEXT, SiftColDef, SiftColSchema};
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_CUT_MAX, SIFT_COL_MAX_COLS, SIFT_SEG_IMMUTABLE, SIFT_SUPER_MIN_FAN,
};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ERRCODE_FEATURE_NOT_SUPPORTED, call3, cstr_of, cur_mcxt, dir_read_snap, opt_str, pg_error,
    pg_notice, pg_option_err, rel_meta_info,
};
use crate::r3_f1_bm_ffi::root::a3_rel_am::{
    relops_alter_check_rs, relops_check_build_features_rs, relops_init_prepare_rs,
    relops_init_specs_part2_rs, relops_pagg_hash_rs, relops_parse_key_cut_rs,
};
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl};

const SIFT_COL_META_FLAG: u32 = 0x0001_0000;
const SIFT_COL_DICT_AUTO: c_int = 0;
const SIFT_COL_DICT_ON: c_int = 1;
const SIFT_COL_DICT_OFF: c_int = 2;
const SIFT_CGORD_OL_AUTO: u8 = 0;
const SIFT_CGORD_OL_WHOLE: u8 = 1;

#[repr(C)]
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

struct SyncSaid(UnsafeCell<RollupSkipSaid>);
// SAFETY: Postgres backend is single-threaded.
unsafe impl Sync for SyncSaid {}

static ROLLUP_SAID: SyncSaid = SyncSaid(UnsafeCell::new(RollupSkipSaid { relid: 0, xid: 0 }));

/// Public C entrypoint `sift_f1_max_leaves`.
///
/// # Safety
/// Safe to call from C/PG backend.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_max_leaves() -> c_int {
    // SAFETY: reads `sift_limit(col_leaves, SIFT_COL_MAX_COLS)`.
    unsafe { crate::c_host::sift_host_limit_get(c"col_leaves".as_ptr(), 128) as c_int }
}

/// Public C entrypoint `sift_f1_derived_leaves`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_derived_leaves(
    index: *mut c_void,
    r: *mut c_void,
    defs: *mut SiftColDef,
    n: c_int,
    max: c_int,
) -> c_int {
    let mut out = 0;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut req = SiftF1APgReq::sub(0)
                    .p(0, index)
                    .p(1, r)
                    .p(2, defs.cast())
                    .i(3, n)
                    .i(4, max);
                call3(13, &mut req)?;
                out = req.i32s[2];
                Ok(())
            })
        });
    }
    out
}

unsafe fn f1_init_rel_impl(
    index: *mut c_void,
    r: *mut c_void,
    defs: *const SiftColDef,
    names: *mut *mut c_char,
) -> Result<(), SiftError> {
    let (view, building, relid, top_xid) = unsafe { relops_init_prepare_rs(index, r, names)? };
    let pagg = unsafe { &mut *view.pagg };
    if !pagg.skipped.is_null() && relid == building {
        let said = unsafe { &mut *ROLLUP_SAID.0.get() };
        if !(said.relid == building && said.xid == top_xid) {
            said.relid = building;
            said.xid = top_xid;
            let meta = unsafe { rel_meta_info(index)? };
            let nm = unsafe { CStr::from_ptr(meta.name) }.to_str().unwrap_or("");
            let sk = unsafe { CStr::from_ptr(pagg.skipped) }
                .to_str()
                .unwrap_or("");
            unsafe {
                pg_notice(
                    &format!("sift_col index \"{nm}\": left out of the rollups: {sk}"),
                    None,
                    None,
                )?;
            }
        }
    }

    pagg.minmax = view.cube_minmax;
    pagg.key_table = view.key_table;
    pagg.super_fan = view.superunit;
    if view.nscope > 0 && u32::from(pagg.super_fan) >= SIFT_SUPER_MIN_FAN {
        for d in 0..(pagg.ndims.max(0) as usize) {
            let leaf = pagg.dim[d].leaf;
            let ok = !pagg.dim[d].cal
                && unsafe {
                    crate::flip2_f1::pagg_types::sift_cdsets_leaf_ok(
                        view.schema.cast(),
                        i32::from(leaf),
                    )
                };
            if (leaf as usize) < SIFT_COL_MAX_COLS {
                pagg.dsets[leaf as usize] = ok;
            }
        }
    }

    if view.ko_n > 2 {
        return unsafe {
            pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!(
                    "key_order lists {} columns, an index of format major 1 takes at most two",
                    view.ko_n
                ),
                None,
                Some("List 'group, key'."),
            )
        };
    }
    for i in 0..(view.ko_n.max(0) as usize).min(4) {
        if view.ko_flags[i] != 0 {
            return unsafe {
                pg_error(
                    ERRCODE_FEATURE_NOT_SUPPORTED,
                    "key_order orders a column descending or with its NULLs first, which an index of format major 1 cannot",
                    None,
                    Some("Take DESC and NULLS FIRST out of key_order."),
                )
            };
        }
    }
    let n = view.ncols as usize;
    if !view.ko_lead_str.is_null() {
        for k in 0..2 {
            let cptr = if k == 0 {
                view.ko_lead_str
            } else {
                view.ko_last_str
            };
            if cptr.is_null() {
                continue;
            }
            let target = unsafe { CStr::from_ptr(cptr) }.to_bytes();
            let mut found = false;
            for i in 0..n {
                if unsafe { CStr::from_ptr(*names.add(i)) }.to_bytes() == target {
                    found = true;
                    break;
                }
            }
            if !found {
                let ts = core::str::from_utf8(target).unwrap_or("");
                let msg = cstr_of(&format!("column \"{ts}\" is not a column of the index"));
                return unsafe {
                    pg_option_err(c"key_order".as_ptr(), opt_str(index, 2), msg.as_ptr())
                };
            }
        }
    }

    unsafe { relops_init_specs_part2_rs(index, defs, names, view.schema, view.pagg)? };

    if pagg.gorder_group > 0 {
        let gidx = (pagg.gorder_group - 1) as usize;
        if unsafe { (*defs.add(gidx)).attno } == 1 {
            for i in 0..n {
                if unsafe { (*defs.add(i)).attno } == 2 && pagg.glayout[i] == SIFT_CGORD_OL_AUTO {
                    pagg.glayout[i] = SIFT_CGORD_OL_WHOLE;
                }
            }
        }
    }

    for i in 0..n {
        if !pagg.hll[i] {
            continue;
        }
        let attno = unsafe { (*defs.add(i)).attno };
        let col_name = unsafe { CStr::from_ptr(*names.add(i)) }
            .to_str()
            .unwrap_or("");
        let mut r_at = SiftF1APgReq::sub(i32::from(attno)).p(0, index);
        unsafe { call3(4, &mut r_at)? };
        let typid = r_at.u32s[0];
        let det_coll = r_at.b[1];
        let ok_type = matches!(
            typid,
            INT2OID
                | INT4OID
                | INT8OID
                | DATEOID
                | TIMESTAMPOID
                | TIMESTAMPTZOID
                | TEXTOID
                | VARCHAROID
                | UUIDOID
        );
        if !ok_type {
            let mut r_tp = SiftF1APgReq::sub(0).u(0, typid);
            unsafe { call3(2, &mut r_tp)? };
            let tname = unsafe { CStr::from_ptr(r_tp.p[1].cast()) }
                .to_str()
                .unwrap_or("");
            let msg = cstr_of(&format!(
                "\"{col_name}\" is a {tname} column, whose hash a unit cannot compute (char(n) and name hash differently from text)"
            ));
            return unsafe {
                pg_option_err(c"hll_columns".as_ptr(), opt_str(index, 3), msg.as_ptr())
            };
        }
        if (typid == TEXTOID || typid == VARCHAROID) && !det_coll {
            let msg = cstr_of(&format!(
                "\"{col_name}\" has a nondeterministic collation, whose hash is not that of its bytes"
            ));
            return unsafe {
                pg_option_err(c"hll_columns".as_ptr(), opt_str(index, 3), msg.as_ptr())
            };
        }
        if pagg.set[i] && pagg.keyauto {
            pagg.set[i] = false;
            pagg.pres[i] = false;
        } else if pagg.set[i] {
            let msg = cstr_of(&format!(
                "\"{col_name}\" is in key_columns, which keeps its distinct keys exactly"
            ));
            return unsafe {
                pg_option_err(c"hll_columns".as_ptr(), opt_str(index, 3), msg.as_ptr())
            };
        }
    }

    let sc = unsafe { &*view.schema };
    for i in 0..n {
        let col = unsafe { &*sc.cols.add(i) };
        if pagg.count[i] && col.store != SIFT_COLS_STR {
            let nm = unsafe { CStr::from_ptr(*names.add(i)) }
                .to_str()
                .unwrap_or("");
            let msg = cstr_of(&format!("\"{nm}\" is not a text column"));
            return unsafe {
                pg_option_err(c"count_columns".as_ptr(), opt_str(index, 4), msg.as_ptr())
            };
        }
    }
    pagg.dict_hash = view.dict_lookup != SIFT_COL_DICT_OFF;
    for i in 0..n {
        pagg.lookup[i] = view.dict_lookup == SIFT_COL_DICT_ON
            || pagg.count[i]
            || (view.dict_lookup == SIFT_COL_DICT_AUTO && (pagg.set[i] || pagg.point_tid[i]));
    }
    for a in 1..=(view.natts as usize) {
        let is_ret = unsafe { *view.ret.add(a) };
        if is_ret && view.dict_lookup == SIFT_COL_DICT_AUTO {
            let fid = unsafe { *view.first.add(a) } as usize;
            if fid < SIFT_COL_MAX_COLS {
                pagg.lookup[fid] = true;
            }
        }
    }
    if !view.count_cols_off {
        for i in 0..n {
            let col = unsafe { &*sc.cols.add(i) };
            if col.store == SIFT_COLS_STR && col.col_type == SIFT_COLT_TEXT && pagg.lookup[i] {
                pagg.count[i] = true;
            }
        }
    }

    unsafe {
        relops_parse_key_cut_rs(
            index,
            view.schema,
            names,
            view.ncols,
            view.cut,
            view.ncut,
            SIFT_COL_CUT_MAX as c_int,
        )
    }
}

/// Public C entrypoint `sift_f1_init_rel`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_init_rel(
    index: *mut c_void,
    r: *mut c_void,
    defs: *const SiftColDef,
    names: *mut *mut c_char,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { f1_init_rel_impl(index, r, defs, names) })
        });
    }
}

/// Public C entrypoint `sift_f1_stored_layout`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_stored_layout(
    index: *mut c_void,
    hash: *mut u32,
    flags: *mut u32,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut r = SiftF1APgReq::sub(1).p(0, index);
                call3(7, &mut r)?;
                if !hash.is_null() {
                    *hash = r.u32s[0];
                }
                if !flags.is_null() {
                    *flags = r.u32s[1];
                }
                ok = r.b[0] && (r.u32s[1] & SIFT_COL_META_FLAG) != 0;
                Ok(())
            })
        });
    }
    ok
}

unsafe fn f1_rekey_layout_impl(
    index: *mut c_void,
    schema: *const SiftColSchema,
    cur_mcxt: *mut HostMemCtx,
) -> Result<bool, SiftError> {
    let (snap, entries_ptr, nentries, _, _, _, _, _, _) =
        unsafe { dir_read_snap(index, 0, false, false)? };
    let same_res: Result<bool, SiftError> = (|| {
        let entries = unsafe { crate::guard::opt_slice(entries_ptr, nentries as usize) };
        let mut same = true;
        for e in entries {
            if !same {
                break;
            }
            if e.kind == SIFT_SEG_IMMUTABLE {
                let seg = unsafe { cseg_open_impl(index, e as *const SiftSegEntry, cur_mcxt)? };
                let mut r_sl = SiftF1APgReq::sub(5)
                    .p(0, unsafe { (*seg).schema }.cast_mut().cast())
                    .p(1, schema.cast_mut().cast())
                    .p(2, index);
                let sl_res = unsafe { call3(0, &mut r_sl) };
                let close_r = unsafe { cseg_close_impl(seg) };
                sl_res?;
                close_r?;
                same = r_sl.b[0];
            }
        }
        Ok(same)
    })();
    if !snap.is_null() {
        unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
    }
    if !same_res? {
        return Ok(false);
    }
    let hash = unsafe { (*schema).hash };
    let mut r_rk = SiftF1APgReq::sub(2).p(0, index).u(0, hash);
    unsafe { call3(7, &mut r_rk)? };
    Ok(true)
}

/// Public C entrypoint `sift_f1_rekey_layout`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_rekey_layout(
    index: *mut c_void,
    schema: *const SiftColSchema,
    _hash: u32,
    _attno: c_int,
    _from: *const c_char,
    _to: *const c_char,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                ok = f1_rekey_layout_impl(index, schema, cur_mcxt())?;
                Ok(())
            })
        });
    }
    ok
}

/// Public C entrypoint `sift_f1_alter_check`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_alter_check(index: *mut c_void, _before: u64) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { relops_alter_check_rs(index) })
        });
    }
}

/// Public C entrypoint `sift_f1_check_build_features`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_check_build_features(heap: *mut c_void, index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { relops_check_build_features_rs(heap, index) })
        });
    }
}

/// Public C entrypoint `sift_col_pagg_hash`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_pagg_hash(index: *mut c_void) -> u32 {
    let mut h = 0u32;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                h = relops_pagg_hash_rs(index)?;
                Ok(())
            })
        });
    }
    h
}
