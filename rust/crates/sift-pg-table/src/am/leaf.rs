use crate::am::opts::{config_get_rs, opt_rel_open, opt_require_any_priv};
use crate::am::router::sift_tbl_paths_trg_notify;
use crate::common::{INVALID_OID, tbl_pg_ptr, tbl_pg_val, tbl_pg_void};
use crate::f2::leaf::pfree;
use crate::f2::tuple::{ReplicaIdentity, replica_identity};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::ACCESS_SHARE_LOCK;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt as _};
use sift_pg_base::sys::pg::{HeapTupleData, MinimalTupleData};
pub fn sift_cat_oid_rs(relname: &core::ffi::CStr) -> Result<u32, SiftError> {
    let nsp = crate::f2::pg::namespace_oid(c"sift".as_ptr())?;
    if nsp == INVALID_OID {
        return Ok(INVALID_OID);
    }
    Ok(crate::f2::pg::relname_oid(relname.as_ptr(), nsp)?)
}
pub(super) fn scan_options(
    cfg: &sift_abi::HostRel,
    relid: u32,
    missing_ok: bool,
    mut visit: impl FnMut(PgRef<'_, HeapTupleData>, &CStr, &CStr) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let scan = crate::f2::pg::config_scan(cfg.as_ptr(), relid, missing_ok)?;
    let result = (|| loop {
        let step = crate::f2::pg::config_next(cfg.as_ptr(), scan)?;
        let (tuple, name, value) = unsafe {
            let Some(tuple) = PgRef::from_raw(step.tuple) else { break Ok(()) };
            (tuple, CStr::from_ptr(step.name), CStr::from_ptr(step.value))
        };
        visit(tuple, name, value)?;
    })();
    result.and(crate::f2::pg::end_scan(scan))
}
pub(super) fn read_option_rows_rs(
    relid: u32,
    missing_ok: bool,
    mut visit: impl FnMut(&CStr, &CStr) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let cid = sift_cat_oid_rs(c"table_option_values")?;
    if cid == INVALID_OID {
        return Ok(());
    }
    let cfg = crate::f2::pg::open_table(cid, ACCESS_SHARE_LOCK)?;
    let result = scan_options(unsafe { &*cfg }, relid, missing_ok, |_, name, value| visit(name, value));
    result.and(crate::f2::pg::close_table(cfg, ACCESS_SHARE_LOCK))
}
pub fn opt_invalidate_rs(relid: u32) -> Result<(), SiftError> {
    crate::f2::pg::invalidate_class(relid)?;
    Ok(())
}
pub unsafe extern "C" fn sift_tbl_read_rows(
    relid: u32,
    missing_ok: bool,
    visit: unsafe extern "C" fn(*const c_char, *const c_char, *mut c_void),
    arg: *mut c_void,
) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            read_option_rows_rs(relid, missing_ok, |name, val| {
                visit(name.as_ptr(), val.as_ptr(), arg);
                Ok(())
            })
        });
    }
}
struct SlotValues<'a> {
    base: &'a [usize],
    nulls: &'a [bool],
    flat: Option<Vec<usize>>,
}
impl Drop for SlotValues<'_> {
    fn drop(&mut self) {
        if let Some(flat) = &self.flat {
            for (&value, &original) in flat.iter().zip(self.base) {
                if value != original {
                    unsafe { pfree(ptr::with_exposed_provenance_mut(value)) };
                }
            }
        }
    }
}
impl<'a> SlotValues<'a> {
    fn read(desc: &sift_abi::PgTupleDesc, slot: &'a mut sift_abi::HostSlot) -> Result<Self, SiftError> {
        let attrs = crate::f2::pg::slot_attrs(ptr::from_mut(slot))?;
        let n = crate::f2::leaf_fast::natts(desc);
        if attrs.natts as usize != n {
            return Err(SiftError::invariant("slot and load descriptor disagree"));
        }
        unsafe {
            let base = sift_pg_base::guard::opt_slice(attrs.values, n);
            let nulls = sift_pg_base::guard::opt_slice(attrs.nulls, n);
            let mut row = Self { base, nulls, flat: None };
            for (i, (&datum, &null)) in base.iter().zip(nulls).enumerate() {
                if !null && crate::f2::leaf_fast::external_attr(i, desc, datum as u64) {
                    let flat = row.flat.get_or_insert_with(|| base.to_vec());
                    flat[i] = crate::f2::pg::detoast_external(datum)?;
                }
            }
            Ok(row)
        }
    }
}
pub fn with_slot_values<T>(
    rel: &sift_abi::HostRel,
    slot: &mut sift_abi::HostSlot,
    read: impl FnOnce(&[usize], &[bool]) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let row = SlotValues::read(crate::f2::leaf_fast::relation_desc(rel), slot)?;
    read(row.flat.as_deref().unwrap_or(row.base), row.nulls)
}
fn mask_nonkeys(nulls: &mut [bool], keys: &[bool]) {
    for (null, key) in nulls.iter_mut().zip(keys) {
        *null |= !key;
    }
}

pub(crate) fn with_identity_tuple(
    rel: &sift_abi::HostRel,
    old: PgRef<'_, HeapTupleData>,
    log: impl FnOnce(Option<PgRef<'_, HeapTupleData>>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let keys = match replica_identity(rel)? {
        ReplicaIdentity::Full => return log(Some(old)),
        ReplicaIdentity::Nothing => return log(None),
        ReplicaIdentity::Key(keys) => keys,
    };
    let desc = crate::f2::leaf_fast::relation_desc(rel).as_ptr();
    let mut vals = vec![0u64; keys.len()];
    let mut nulls = vec![false; keys.len()];
    crate::f2::pg::deform_tuple(desc, old.as_ptr(), vals.as_mut_ptr(), nulls.as_mut_ptr())?;
    mask_nonkeys(&mut nulls, &keys);
    let key = crate::f2::pg::form_tuple(desc, vals.as_mut_ptr(), nulls.as_mut_ptr())?;
    unsafe {
        let result = log(PgRef::from_raw(key));
        crate::f2::leaf::heap_freetuple(key);
        result
    }
}
pub extern "C" fn sift_tbl_slot_old_key(
    rel: Option<&sift_abi::HostRel>,
    old: Option<&mut sift_abi::HostSlot>,
) -> Option<PgRef<'static, HeapTupleData>> {
    let (Some(rel), Some(old)) = (rel, old) else { return None };
    unsafe {
        PgRef::from_raw(tbl_pg_ptr(rel.as_ptr(), || {
            let attrs = crate::f2::pg::slot_attrs(ptr::from_mut(old))?;
            let desc = crate::f2::leaf_fast::relation_desc(rel);
            let n = crate::f2::leaf_fast::natts(desc);
            if attrs.natts as usize != n {
                return Err(SiftError::invariant("slot and replica identity descriptor disagree"));
            }
            match replica_identity(rel)? {
                ReplicaIdentity::Nothing => Ok(ptr::null_mut()),
                ReplicaIdentity::Full => crate::f2::pg::form_tuple(desc.as_ptr(), attrs.values.cast(), attrs.nulls),
                ReplicaIdentity::Key(keys) => {
                    let mut nulls = sift_pg_base::guard::opt_slice(attrs.nulls, n).to_vec();
                    mask_nonkeys(&mut nulls, &keys);
                    crate::f2::pg::form_tuple(desc.as_ptr(), attrs.values.cast(), nulls.as_mut_ptr())
                }
            }
        }))
    }
}
pub fn detoast_slot_tuple_rs(
    rel: &sift_abi::HostRel,
    slot: &mut sift_abi::HostSlot,
) -> Result<crate::f2::pg::MinimalTuple, SiftError> {
    let raw = ptr::from_mut(slot);
    let mut row = SlotValues::read(crate::f2::leaf_fast::relation_desc(rel), slot)?;
    if let Some(flat) = &mut row.flat {
        crate::f2::pg::minimal_tuple(rel.as_ptr(), raw, flat.as_mut_ptr().cast())
    } else {
        drop(row);
        crate::f2::pg::minimal_tuple(rel.as_ptr(), raw, ptr::null_mut())
    }
}
pub extern "C" fn sift_tbl_detoast_slot_tuple(
    rel: Option<&sift_abi::HostRel>,
    slot: Option<&mut sift_abi::HostSlot>,
    should_free: Option<&mut bool>,
) -> Option<PgRef<'static, MinimalTupleData>> {
    let (Some(rel), Some(slot)) = (rel, slot) else { return None };
    unsafe {
        PgRef::from_raw(
            tbl_pg_ptr(rel.as_ptr(), || {
                let mt = detoast_slot_tuple_rs(rel, slot)?;
                if let Some(sf) = should_free {
                    *sf = mt.ok;
                }
                Ok(mt.tuple)
            })
            .cast(),
        )
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_paths_trg_rs(
    fcinfo: Option<PgRef<'_, sift_abi::HostCallInfo>>,
) -> Option<PgRef<'static, HeapTupleData>> {
    unsafe {
        let (mut old_id, mut new_id, mut is_upd) = (INVALID_OID, INVALID_OID, false);
        let ret = tbl_pg_ptr(ptr::null_mut(), || {
            let a = crate::f2::pg::read_trigger(fcinfo.as_ptr(), false)?;
            (old_id, new_id, is_upd) = (a.old_id, a.new_id, a.updated);
            Ok(a.tuple.cast())
        });
        sift_tbl_paths_trg_notify(old_id, is_upd, new_id);
        PgRef::from_raw(ret)
    }
}
pub extern "C" fn sift_tblref_in_rs(
    input: Option<PgRef<'_, c_char>>,
    context: Option<PgRef<'_, sift_abi::PgNode>>,
    is_null: Option<&mut bool>,
) -> u32 {
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let ns = crate::f2::pg::qualified_name(input.as_ptr(), context.as_ptr())?;
            if let Some(out) = is_null {
                *out = ns.is_null();
            }
            if ns.is_null() {
                return Ok(INVALID_OID);
            }
            let rv = crate::f2::pg::make_range(ns)?;
            Ok(crate::f2::pg::range_oid(rv)?)
        })
    }
}
pub extern "C" fn sift_table_option_values_trg_rs(
    fcinfo: Option<PgRef<'_, sift_abi::HostCallInfo>>,
) -> Option<PgRef<'static, HeapTupleData>> {
    unsafe {
        PgRef::from_raw(tbl_pg_ptr(ptr::null_mut(), || {
            let a = crate::f2::pg::read_trigger(fcinfo.as_ptr(), true)?;
            let (old_rel, new_rel, is_upd) = (a.old_id, a.new_id, a.updated);
            if is_upd && old_rel != INVALID_OID {
                opt_invalidate_rs(old_rel)?;
            }
            let cur_rel = if is_upd { new_rel } else { old_rel };
            if cur_rel == INVALID_OID {
                return Ok(ptr::null_mut());
            }
            opt_invalidate_rs(cur_rel)?;
            Ok(a.tuple.cast())
        }))
    }
}
pub extern "C" fn sift_table_options_rs(fcinfo: Option<PgRef<'_, sift_abi::HostCallInfo>>, relid: u32) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let (table, _, _) = opt_rel_open(relid, None, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
            opt_require_any_priv(&table)?;
            let rel = table.as_ptr();
            let ops = crate::f2::pg::format_ops(rel)?;
            let init = crate::f2::pg::option_names(fcinfo.as_ptr(), rel)?;
            for i in 0..(init.count as i64) {
                let item = crate::f2::pg::option_name(init.names, i as i32)?;
                let name_cstr: *const c_char = item.name.cast();
                let stored = config_get_rs(relid, CStr::from_ptr(name_cstr))?;
                let mut setting: *const c_char = ptr::null();
                let def = crate::f2::pg::option_default(ops, name_cstr, (&raw mut setting).cast())?;
                crate::f2::tuple::put_option(
                    &*fcinfo.as_ptr(),
                    stored.as_deref(),
                    core::ffi::CStr::from_ptr(def.cast()),
                    (!setting.is_null()).then(|| core::ffi::CStr::from_ptr(setting)),
                    item.datum as u64,
                )?;
            }
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_12_am_leaf: sift_pg_base::FnTable<4> = sift_pg_base::FnTable([
    sift_tbl_paths_trg_rs as *const (),
    sift_tblref_in_rs as *const (),
    sift_table_option_values_trg_rs as *const (),
    sift_table_options_rs as *const (),
]);
