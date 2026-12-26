//! Rust orchestration for common Table AM catalog/slot/trigger/WAL helpers
//! (replacing `src/host_pg/table_am_pg.c` logic).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::table::am::opts_leaf::{
    config_get_rs, f1_opt_bool_rs, f1_opt_int_rs, f1_opt_str_rs, f1_opts_load_rs, opt_rel_open,
    opt_require_any_priv,
};
use crate::table::am::router::sift_tbl_paths_trg_notify;
use crate::table::common::{INVALID_OID, pg_alloc_in, tbl_pg_ptr, tbl_pg_val, tbl_pg_void};
use crate::table::f2::leaf::{
    OP_CFG_SCAN_BEGIN, OP_CFG_SCAN_END, OP_CFG_SCAN_NEXT, OP_CHECK_REQ, OP_OPS_CALL, OP_OPT_SRF,
    OP_SLOT_TUP, OP_TRG_READ, Q_OPT_F1_STR_GUC, pfree, syscat, syscat_ptr, tbl_call, tbl_q_ptr,
};

use crate::abi::consts::ACCESS_SHARE_LOCK;
const REPLICA_IDENTITY_NOTHING: u64 = b'n' as u64;
const REPLICA_IDENTITY_FULL: u64 = b'f' as u64;

/// Resolves `sift.<relname>` OID or `INVALID_OID` if schema/table missing.
pub(crate) fn sift_cat_oid_rs(relname: &core::ffi::CStr) -> Result<u32, SiftError> {
    let nsp = syscat(8, &[c"sift".as_ptr().cast_mut().cast()], &[], 0, 0)? as u32;
    if nsp == INVALID_OID {
        return Ok(INVALID_OID);
    }
    Ok(syscat(
        9,
        &[relname.as_ptr().cast_mut().cast()],
        &[u64::from(nsp)],
        0,
        0,
    )? as u32)
}

/// Reads all `(name, val)` option rows for `relid` from `sift.table_option_values`,
/// invoking `visit` for each row.
pub(crate) fn read_option_rows_rs(
    relid: u32,
    missing_ok: bool,
    mut visit: impl FnMut(*const c_char, *const c_char) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let cid = sift_cat_oid_rs(c"table_option_values")?;
    if cid == INVALID_OID {
        return Ok(());
    }
    let cfg = syscat_ptr(36, &[], &[u64::from(cid)], ACCESS_SHARE_LOCK as i64)?;
    let scan = tbl_call(
        OP_CFG_SCAN_BEGIN,
        &[cfg],
        &[u64::from(relid), u64::from(missing_ok)],
        &[],
    )?
    .u[0] as usize as *mut c_void;
    let mut res = Ok(());
    loop {
        match tbl_call(OP_CFG_SCAN_NEXT, &[cfg, scan], &[], &[]) {
            Ok(step) => {
                if step.p[0].is_null() {
                    break;
                }
                if let Err(e) = visit(step.p[1].cast(), step.p[2].cast()) {
                    res = Err(e);
                    break;
                }
            }
            Err(e) => {
                res = Err(e);
                break;
            }
        }
    }
    let _ = tbl_call(OP_CFG_SCAN_END, &[scan], &[], &[]);
    let _ = syscat(41, &[cfg], &[], ACCESS_SHARE_LOCK as i64, 0);
    res
}

/// Invalidates relcache for `relid` after option catalog changes.
pub(crate) fn opt_invalidate_rs(relid: u32) -> Result<(), SiftError> {
    let _ = tbl_call(OP_CHECK_REQ, &[], &[u64::from(relid)], &[8])?;
    Ok(())
}

/// Direct C-ABI entrypoint `sift_tbl_read_rows` (called by `table_f2_aux_pg.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_read_rows(
    relid: u32,
    missing_ok: bool,
    visit: unsafe extern "C" fn(*const c_char, *const c_char, *mut c_void),
    arg: *mut c_void,
) {
    // SAFETY: invokes fallible catalog scan inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            read_option_rows_rs(relid, missing_ok, |name, val| {
                visit(name, val, arg);
                Ok(())
            })
        });
    }
}

/// Direct C-ABI entrypoint `sift_tbl_opt_invalidate`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_opt_invalidate(relid: u32) {
    // SAFETY: invokes relcache invalidation inside `SiftFfiFrame`.
    unsafe { tbl_pg_void(ptr::null_mut(), || opt_invalidate_rs(relid)) };
}

/// Rust implementation of `sift_tbl_slot_values` (detoasting external varlena attrs).
pub(crate) fn slot_values_rs(
    desc: *mut c_void,
    slot: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let a = tbl_call(OP_SLOT_TUP, &[slot], &[], &[0])?;
    let base_vals = a.p[0].cast::<u64>();
    let isnull = a.p[1].cast::<bool>();
    let eff_desc = if desc.is_null() { a.p[2] } else { desc };
    let natts = a.u[0] as usize;
    let mut vals = base_vals;
    for i in 0..natts {
        // SAFETY: `isnull` and `base_vals` have `natts` elements from `slot_getallattrs`.
        if unsafe { *isnull.add(i) } {
            continue;
        }
        let d = unsafe { *vals.add(i) };
        let ext = tbl_call(OP_SLOT_TUP, &[eff_desc], &[d], &[2, i as i64])?.u[0] != 0;
        if ext {
            if vals == base_vals {
                vals = pg_alloc_in(ptr::null_mut(), natts * core::mem::size_of::<u64>(), false)?
                    .cast();
                unsafe { ptr::copy_nonoverlapping(base_vals, vals, natts) };
            }
            let det = tbl_call(OP_SLOT_TUP, &[], &[d], &[1])?.u[0];
            unsafe { *vals.add(i) = det };
        }
    }
    Ok(vals.cast())
}

/// Rust implementation of `sift_tbl_slot_values_free`.
pub(crate) fn slot_values_free_rs(_desc: *mut c_void, slot: *mut c_void, values: *mut c_void) {
    // SAFETY: frees only detoasted copies differing from `slot->tts_values`.
    unsafe {
        let Ok(a) = tbl_call(OP_SLOT_TUP, &[slot], &[], &[0]) else {
            return;
        };
        let base_vals = a.p[0].cast::<u64>();
        let natts = a.u[0] as usize;
        let vals = values.cast::<u64>();
        if vals != base_vals {
            for i in 0..natts {
                let v = *vals.add(i);
                if v != *base_vals.add(i) {
                    pfree(v as usize as *mut c_void);
                }
            }
            pfree(vals.cast());
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tbl_slot_values(
    desc: *mut c_void,
    slot: *mut c_void,
) -> *mut c_void {
    // SAFETY: detoasts slot values inside `SiftFfiFrame`.
    unsafe { tbl_pg_ptr(ptr::null_mut(), || slot_values_rs(desc, slot)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tbl_slot_values_free(
    desc: *mut c_void,
    slot: *mut c_void,
    values: *mut c_void,
) {
    slot_values_free_rs(desc, slot, values);
}

fn identity_of_vals_rs(
    rel: *mut c_void,
    values: *mut u64,
    isnull: *mut bool,
) -> Result<*mut c_void, SiftError> {
    let a = tbl_call(OP_SLOT_TUP, &[rel], &[], &[6])?;
    let repl = a.u[0];
    let natts = a.u[1] as usize;
    let bms = a.p[0];
    if repl == REPLICA_IDENTITY_NOTHING {
        return Ok(ptr::null_mut());
    }
    if repl == REPLICA_IDENTITY_FULL {
        let h = tbl_call(OP_SLOT_TUP, &[rel, values.cast(), isnull.cast()], &[], &[4])?.u[0];
        return Ok(h as usize as *mut c_void);
    }
    if bms.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut keyed = vec![true; natts];
    let mut any = false;
    for (i, slot_null) in keyed.iter_mut().enumerate() {
        let member = tbl_call(OP_SLOT_TUP, &[bms], &[], &[7, i as i64])?.u[0] != 0;
        if member {
            any = true;
        }
        // SAFETY: `isnull` has `natts` entries.
        *slot_null = unsafe { *isnull.add(i) } || !member;
    }
    let _ = tbl_call(OP_SLOT_TUP, &[bms], &[], &[8]);
    if !any {
        return Ok(ptr::null_mut());
    }
    let h = tbl_call(
        OP_SLOT_TUP,
        &[rel, values.cast(), keyed.as_mut_ptr().cast()],
        &[],
        &[4],
    )?
    .u[0];
    Ok(h as usize as *mut c_void)
}

/// Forms replica identity key tuple from either a slot (`from_slot = true`) or `HeapTuple`.
pub(crate) fn identity_tuple_rs(
    rel: *mut c_void,
    src: *mut c_void,
    from_slot: bool,
) -> Result<(*mut c_void, bool), SiftError> {
    if from_slot {
        let a = tbl_call(OP_SLOT_TUP, &[src], &[], &[0])?;
        let h = identity_of_vals_rs(rel, a.p[0].cast(), a.p[1].cast())?;
        return Ok((h, !h.is_null()));
    }
    let a = tbl_call(OP_SLOT_TUP, &[rel], &[], &[6])?;
    let repl = a.u[0];
    let natts = a.u[1] as usize;
    if !a.p[0].is_null() {
        let _ = tbl_call(OP_SLOT_TUP, &[a.p[0]], &[], &[8]);
    }
    if repl == REPLICA_IDENTITY_FULL {
        return Ok((src, false));
    }
    if repl == REPLICA_IDENTITY_NOTHING {
        return Ok((ptr::null_mut(), false));
    }
    let mut vals = vec![0u64; natts];
    let mut isnull = vec![false; natts];
    let _ = tbl_call(
        OP_SLOT_TUP,
        &[
            rel,
            src,
            vals.as_mut_ptr().cast(),
            isnull.as_mut_ptr().cast(),
        ],
        &[],
        &[5],
    )?;
    let h = identity_of_vals_rs(rel, vals.as_mut_ptr(), isnull.as_mut_ptr())?;
    Ok((h, !h.is_null()))
}

/// Direct C-ABI entrypoint `sift_tbl_slot_old_key` (called by `table_f2_dml_pg.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_slot_old_key(rel: *mut c_void, old: *mut c_void) -> *mut c_void {
    // SAFETY: forms replica identity key tuple inside `SiftFfiFrame`.
    unsafe { tbl_pg_ptr(rel, || Ok(identity_tuple_rs(rel, old, true)?.0)) }
}

/// Rust helper for `sift_tbl_detoast_slot_tuple`.
pub(crate) fn detoast_slot_tuple_rs(
    rel: *mut c_void,
    slot: *mut c_void,
) -> Result<(*mut c_void, bool), SiftError> {
    let base_a = tbl_call(OP_SLOT_TUP, &[slot], &[], &[0])?;
    let base_vals = base_a.p[0];
    let vals = slot_values_rs(ptr::null_mut(), slot)?;
    let extra = if vals == base_vals {
        ptr::null_mut()
    } else {
        vals
    };
    let res = tbl_call(OP_SLOT_TUP, &[rel, slot, extra], &[], &[3]);
    if !extra.is_null() {
        slot_values_free_rs(ptr::null_mut(), slot, vals);
    }
    let a = res?;
    Ok((a.p[0], a.u[0] != 0))
}

/// Direct C-ABI entrypoint `sift_tbl_detoast_slot_tuple` (called by `table_f2_dml_pg.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_detoast_slot_tuple(
    rel: *mut c_void,
    slot: *mut c_void,
    should_free: *mut bool,
) -> *mut c_void {
    // SAFETY: detoasts slot tuple inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_ptr(rel, || {
            let (mtup, sf) = detoast_slot_tuple_rs(rel, slot)?;
            *should_free = sf;
            Ok(mtup)
        })
    }
}

/// Direct Rust implementation behind `PG_FUNCTION_INFO_V1(sift_table_paths_trg)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_paths_trg_rs(fcinfo: *mut c_void) -> *mut c_void {
    // SAFETY: extracts trigger OIDs via leaf op and notifies path change in Rust.
    unsafe {
        let mut old_id: u32 = INVALID_OID;
        let mut new_id: u32 = INVALID_OID;
        let mut is_upd = false;
        let ret = tbl_pg_ptr(ptr::null_mut(), || {
            let a = tbl_call(OP_TRG_READ, &[fcinfo], &[], &[0])?;
            old_id = a.u[0] as u32;
            new_id = a.u[1] as u32;
            is_upd = a.u[2] != 0;
            Ok(a.p[0])
        });
        sift_tbl_paths_trg_notify(old_id, is_upd, new_id);
        ret
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_opts_load(st: *mut c_void) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let a = tbl_call(OP_OPT_SRF, &[st], &[], &[4])?;
            let opts = f1_opts_load_rs(a.u[0] as u32, a.p[0].cast())?;
            let _ = tbl_call(OP_OPT_SRF, &[st, opts.cast()], &[], &[5])?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_opt_bool(st: *const c_void, id: c_int) -> bool {
    f1_opt_bool_rs(
        tbl_q_ptr(Q_OPT_F1_STR_GUC, st, ptr::null(), -1).cast(),
        id as usize,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_opt_int(st: *const c_void, id: c_int) -> c_int {
    f1_opt_int_rs(
        tbl_q_ptr(Q_OPT_F1_STR_GUC, st, ptr::null(), -1).cast(),
        id as usize,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_opt_str(st: *const c_void, id: c_int) -> *const c_char {
    f1_opt_str_rs(
        tbl_q_ptr(Q_OPT_F1_STR_GUC, st, ptr::null(), -1).cast(),
        id as usize,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tblref_in_rs(
    input: *const c_char,
    context: *mut c_void,
    is_null: *mut bool,
) -> u32 {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let ns = syscat_ptr(33, &[input.cast_mut().cast(), context], &[], 0)?;
            *is_null = ns.is_null();
            if ns.is_null() {
                return Ok(INVALID_OID);
            }
            let rv = syscat_ptr(32, &[ns], &[], 0)?;
            Ok(syscat(29, &[rv], &[], 0, 0)? as u32)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_table_option_values_trg_rs(fcinfo: *mut c_void) -> *mut c_void {
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            let a = tbl_call(OP_TRG_READ, &[fcinfo], &[], &[1])?;
            let (old_rel, new_rel, is_upd) = (a.u[0] as u32, a.u[1] as u32, a.u[2] != 0);
            if is_upd && old_rel != INVALID_OID {
                opt_invalidate_rs(old_rel)?;
            }
            let cur_rel = if is_upd { new_rel } else { old_rel };
            if cur_rel == INVALID_OID {
                return Ok(ptr::null_mut());
            }
            opt_invalidate_rs(cur_rel)?;
            Ok(a.p[0])
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_table_options_rs(fcinfo: *mut c_void, relid: u32) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let (rel, _, _) = opt_rel_open(relid, None, ACCESS_SHARE_LOCK as i64)?;
            let res: Result<(), SiftError> = (|| {
                opt_require_any_priv(rel)?;
                let ops = syscat_ptr(22, &[rel], &[], 0)?;
                let init = tbl_call(OP_OPT_SRF, &[fcinfo, rel], &[], &[0])?;
                for i in 0..init.i[0] {
                    let item = tbl_call(OP_OPT_SRF, &[init.p[0]], &[], &[1, i])?;
                    let name_cstr: *const c_char = item.p[0].cast();
                    let stored = config_get_rs(relid, name_cstr)?;
                    let mut setting: *const c_char = ptr::null();
                    let def = tbl_call(
                        OP_OPS_CALL,
                        &[ops, name_cstr.cast_mut().cast(), (&raw mut setting).cast()],
                        &[],
                        &[2],
                    )?
                    .u[0] as usize as *mut c_void;
                    let _ = tbl_call(
                        OP_OPT_SRF,
                        &[fcinfo, stored.cast(), def, setting.cast_mut().cast()],
                        &[item.u[0]],
                        &[2],
                    )?;
                }
                Ok(())
            })();
            let _ = syscat(40, &[rel], &[], ACCESS_SHARE_LOCK as i64, 0);
            res
        });
    }
}
