//! Rust orchestration for common Table AM catalog/slot/trigger/WAL helpers
//! (replacing `src/host_pg/table_am_pg.c` logic).

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::am::opts::config_get_rs;
use crate::am::opts::opt_rel_open;
use crate::am::opts::opt_require_any_priv;
use crate::am::router::sift_tbl_paths_trg_notify;
use crate::common::{INVALID_OID, pg_alloc_in, tbl_pg_ptr, tbl_pg_val, tbl_pg_void};
use crate::f2::leaf::pfree;

use sift_pg_base::abi::consts::ACCESS_SHARE_LOCK;
const REPLICA_IDENTITY_NOTHING: u64 = b'n' as u64;
const REPLICA_IDENTITY_FULL: u64 = b'f' as u64;

/// Resolves `sift.<relname>` OID or `INVALID_OID` if schema/table missing.
pub fn sift_cat_oid_rs(relname: &core::ffi::CStr) -> Result<u32, SiftError> {
    let nsp = crate::f2::pg::namespace_oid(c"sift".as_ptr().cast_mut().cast())?;
    if nsp == INVALID_OID {
        return Ok(INVALID_OID);
    }
    Ok(crate::f2::pg::relname_oid(
        relname.as_ptr().cast_mut().cast(),
        nsp,
    )?)
}

/// Reads all `(name, val)` option rows for `relid` from `sift.table_option_values`,
/// invoking `visit` for each row.
pub fn read_option_rows_rs(
    relid: u32,
    missing_ok: bool,
    mut visit: impl FnMut(*const c_char, *const c_char) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let cid = sift_cat_oid_rs(c"table_option_values")?;
    if cid == INVALID_OID {
        return Ok(());
    }
    let cfg = crate::f2::pg::open_table(cid, ACCESS_SHARE_LOCK)?;
    let scan = crate::f2::pg::config_scan(cfg, relid, missing_ok)?;
    let mut res = Ok(());
    loop {
        match crate::f2::pg::config_next(cfg, scan) {
            Ok(step) => {
                if step.tuple.is_null() {
                    break;
                }
                if let Err(e) = visit(step.name.cast(), step.value.cast()) {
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
    let _ = crate::f2::pg::end_scan(scan);
    let _ = crate::f2::pg::close_table(cfg, ACCESS_SHARE_LOCK);
    res
}

/// Invalidates relcache for `relid` after option catalog changes.
pub fn opt_invalidate_rs(relid: u32) -> Result<(), SiftError> {
    crate::f2::pg::invalidate_class(relid)?;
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

/// Rust implementation of `sift_tbl_slot_values` (detoasting external varlena attrs).
pub fn slot_values_rs(
    desc: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> Result<*mut c_void, SiftError> {
    let a = crate::f2::pg::slot_attrs(slot.cast())?;
    let base_vals = a.values.cast::<u64>();
    let isnull = a.nulls.cast::<bool>();
    let eff_desc = if desc.is_null() { a.desc } else { desc };
    let natts = a.natts as usize;
    let mut vals = base_vals;
    for i in 0..natts {
        // SAFETY: `isnull` and `base_vals` have `natts` elements from `slot_getallattrs`.
        if unsafe { *isnull.add(i) } {
            continue;
        }
        let d = unsafe { *vals.add(i) };
        let ext = crate::f2::leaf_fast::external_attr(i as i64, eff_desc, d)? != 0;
        if ext {
            if vals == base_vals {
                vals = pg_alloc_in(ptr::null_mut(), natts * core::mem::size_of::<u64>(), false)?
                    .cast();
                unsafe { ptr::copy_nonoverlapping(base_vals, vals, natts) };
            }
            let det = crate::f2::pg::detoast_external(d as usize)? as u64;
            unsafe { *vals.add(i) = det };
        }
    }
    Ok(vals.cast())
}

/// Rust implementation of `sift_tbl_slot_values_free`.
pub fn slot_values_free_rs(_desc: *mut c_void, slot: *mut sift_abi::HostSlot, values: *mut c_void) {
    // SAFETY: frees only detoasted copies differing from `slot->tts_values`.
    unsafe {
        let Ok(a) = crate::f2::pg::slot_attrs(slot.cast()) else {
            return;
        };
        let base_vals = a.values.cast::<u64>();
        let natts = a.natts as usize;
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

pub unsafe extern "C" fn sift_rs_tbl_slot_values(
    desc: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> *mut c_void {
    // SAFETY: detoasts slot values inside `SiftFfiFrame`.
    unsafe { tbl_pg_ptr(ptr::null_mut(), || slot_values_rs(desc, slot)) }
}

pub unsafe extern "C" fn sift_rs_tbl_slot_values_free(
    desc: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    values: *mut c_void,
) {
    slot_values_free_rs(desc, slot, values);
}

fn identity_of_vals_rs(
    rel: *mut sift_abi::HostRel,
    values: *mut u64,
    isnull: *mut bool,
) -> Result<*mut c_void, SiftError> {
    let a = crate::f2::tuple::replica_identity(rel.cast())?;
    let repl = a.identity;
    let natts = a.natts as usize;
    let bms = a.attrs;
    if repl == REPLICA_IDENTITY_NOTHING {
        return Ok(ptr::null_mut());
    }
    if repl == REPLICA_IDENTITY_FULL {
        let h = crate::f2::pg::form_tuple(
            crate::f2::leaf_fast::relation_desc(rel.cast()),
            values.cast(),
            isnull.cast(),
        )?;
        return Ok(h);
    }
    if bms.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut keyed = vec![true; natts];
    let mut any = false;
    for (i, slot_null) in keyed.iter_mut().enumerate() {
        let member = crate::f2::leaf_fast::identity_member(i as i64, bms)? != 0;
        if member {
            any = true;
        }
        // SAFETY: `isnull` has `natts` entries.
        *slot_null = unsafe { *isnull.add(i) } || !member;
    }
    let _ = crate::f2::leaf_fast::free_bitmap(bms);
    if !any {
        return Ok(ptr::null_mut());
    }
    let h = crate::f2::pg::form_tuple(
        crate::f2::leaf_fast::relation_desc(rel.cast()),
        values.cast(),
        keyed.as_mut_ptr().cast(),
    )?;
    Ok(h)
}

/// Forms replica identity key tuple from either a slot (`from_slot = true`) or `HeapTuple`.
pub fn identity_tuple_rs(
    rel: *mut sift_abi::HostRel,
    src: *mut c_void,
    from_slot: bool,
) -> Result<(*mut c_void, bool), SiftError> {
    if from_slot {
        let a = crate::f2::pg::slot_attrs(src)?;
        let h = identity_of_vals_rs(rel, a.values.cast(), a.nulls.cast())?;
        return Ok((h, !h.is_null()));
    }
    let a = crate::f2::tuple::replica_identity(rel.cast())?;
    let repl = a.identity;
    let natts = a.natts as usize;
    if !a.attrs.is_null() {
        let _ = crate::f2::leaf_fast::free_bitmap(a.attrs);
    }
    if repl == REPLICA_IDENTITY_FULL {
        return Ok((src, false));
    }
    if repl == REPLICA_IDENTITY_NOTHING {
        return Ok((ptr::null_mut(), false));
    }
    let mut vals = vec![0u64; natts];
    let mut isnull = vec![false; natts];
    crate::f2::pg::deform_tuple(
        crate::f2::leaf_fast::relation_desc(rel.cast()),
        src,
        vals.as_mut_ptr().cast(),
        isnull.as_mut_ptr().cast(),
    )?;
    let h = identity_of_vals_rs(rel, vals.as_mut_ptr(), isnull.as_mut_ptr())?;
    Ok((h, !h.is_null()))
}

/// Direct C-ABI entrypoint `sift_tbl_slot_old_key` (called by `table_f2_dml_pg.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_slot_old_key(
    rel: *mut sift_abi::HostRel,
    old: *mut c_void,
) -> *mut c_void {
    // SAFETY: forms replica identity key tuple inside `SiftFfiFrame`.
    unsafe { tbl_pg_ptr(rel, || Ok(identity_tuple_rs(rel, old, true)?.0)) }
}

/// Rust helper for `sift_tbl_detoast_slot_tuple`.
pub fn detoast_slot_tuple_rs(
    rel: *mut sift_abi::HostRel,
    slot: *mut sift_abi::HostSlot,
) -> Result<(*mut c_void, bool), SiftError> {
    let base_a = crate::f2::pg::slot_attrs(slot.cast())?;
    let base_vals = base_a.values;
    let vals = slot_values_rs(ptr::null_mut(), slot)?;
    let extra = if vals == base_vals {
        ptr::null_mut()
    } else {
        vals
    };
    let res = crate::f2::pg::minimal_tuple(rel, slot.cast(), extra);
    if !extra.is_null() {
        slot_values_free_rs(ptr::null_mut(), slot, vals);
    }
    let a = res?;
    Ok((a.tuple, a.ok))
}

/// Direct C-ABI entrypoint `sift_tbl_detoast_slot_tuple` (called by `table_f2_dml_pg.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_detoast_slot_tuple(
    rel: *mut sift_abi::HostRel,
    slot: *mut sift_abi::HostSlot,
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
pub unsafe extern "C" fn sift_tbl_paths_trg_rs(fcinfo: *mut sift_abi::HostCallInfo) -> *mut c_void {
    // SAFETY: extracts trigger OIDs via leaf op and notifies path change in Rust.
    unsafe {
        let mut old_id: u32 = INVALID_OID;
        let mut new_id: u32 = INVALID_OID;
        let mut is_upd = false;
        let ret = tbl_pg_ptr(ptr::null_mut(), || {
            let a = crate::f2::pg::read_trigger(fcinfo, false)?;
            old_id = a.old_id;
            new_id = a.new_id;
            is_upd = a.updated;
            Ok(a.tuple)
        });
        sift_tbl_paths_trg_notify(old_id, is_upd, new_id);
        ret
    }
}

pub unsafe extern "C" fn sift_tblref_in_rs(
    input: *const c_char,
    context: *mut c_void,
    is_null: *mut bool,
) -> u32 {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let ns = crate::f2::pg::qualified_name(input.cast_mut().cast(), context)?;
            *is_null = ns.is_null();
            if ns.is_null() {
                return Ok(INVALID_OID);
            }
            let rv = crate::f2::pg::make_range(ns)?;
            Ok(crate::f2::pg::range_oid(rv)?)
        })
    }
}

pub unsafe extern "C" fn sift_table_option_values_trg_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> *mut c_void {
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            let a = crate::f2::pg::read_trigger(fcinfo, true)?;
            let (old_rel, new_rel, is_upd) = (a.old_id, a.new_id, a.updated);
            if is_upd && old_rel != INVALID_OID {
                opt_invalidate_rs(old_rel)?;
            }
            let cur_rel = if is_upd { new_rel } else { old_rel };
            if cur_rel == INVALID_OID {
                return Ok(ptr::null_mut());
            }
            opt_invalidate_rs(cur_rel)?;
            Ok(a.tuple)
        })
    }
}

pub unsafe extern "C" fn sift_table_options_rs(fcinfo: *mut sift_abi::HostCallInfo, relid: u32) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let (rel, _, _) = opt_rel_open(relid, None, ACCESS_SHARE_LOCK as i64)?;
            let res: Result<(), SiftError> = (|| {
                opt_require_any_priv(rel)?;
                let ops = crate::f2::pg::format_ops(rel)?;
                let init = crate::f2::pg::option_names(fcinfo, rel)?;
                for i in 0..(init.count as i64) {
                    let item = crate::f2::pg::option_name(init.names, i as i32)?;
                    let name_cstr: *const c_char = item.name.cast();
                    let stored = config_get_rs(relid, name_cstr)?;
                    let mut setting: *const c_char = ptr::null();
                    let def = crate::f2::pg::option_default(
                        ops,
                        name_cstr.cast_mut().cast(),
                        (&raw mut setting).cast(),
                    )?;
                    crate::f2::tuple::put_option(
                        fcinfo.cast(),
                        stored.cast(),
                        def,
                        setting.cast_mut().cast(),
                        item.datum as u64,
                    )?;
                }
                Ok(())
            })();
            let _ = crate::f2::pg::close_relation(rel, ACCESS_SHARE_LOCK);
            res
        });
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl12C([*const core::ffi::c_void; 6]);
unsafe impl Sync for SiftFnTbl12C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_12_am_leaf: SiftFnTbl12C = SiftFnTbl12C([
    sift_rs_tbl_slot_values as *const core::ffi::c_void,
    sift_rs_tbl_slot_values_free as *const core::ffi::c_void,
    sift_tbl_paths_trg_rs as *const core::ffi::c_void,
    sift_tblref_in_rs as *const core::ffi::c_void,
    sift_table_option_values_trg_rs as *const core::ffi::c_void,
    sift_table_options_rs as *const core::ffi::c_void,
]);
