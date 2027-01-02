use crate::am::col_opts::sift_skip_index_syntax;
use crate::am::leaf::{opt_invalidate_rs, read_option_rows_rs, sift_cat_oid_rs};
use crate::common::{
    CScopeDecl, INVALID_OID, TABLE_ERR_FEATURE_NOT_SUPPORTED, TABLE_ERR_INVALID_PARAM, TABLE_ERR_UNDEFINED_COLUMN,
    pg_alloc_in, pg_strdup_in, raise_pg_err, tbl_pg_val, tbl_pg_void,
};
use crate::f2::api_ddl::sift_tbl_f2_paths_changed;
use crate::f2::leaf::{F1_OPT_META, pfree};
use crate::host::{
    sift_conn_parse, sift_epoch_parse, sift_f2_attr_lossless_str, sift_f2s_pair_types, sift_preagg_decl_parse,
    store_open_impl,
};
use crate::leaf::ddl::ddl_define_leaves_try;
use crate::row::cost_opts::{sift_rs_tbl_f1_opt_find, sift_rs_tbl_f2_option_kind};
use crate::types::{CSiftF2Store, SiftPreaggDecl};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::pg::{DATEOID, FLOAT4OID, FLOAT8OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, OpenRel, RelFields};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::f2::kll::{sift_rs_f2_kll_columns, sift_rs_f2_kll_validate};
use sift_scope_plan::decl::parse_scope_option_strict;
use sift_table_f2::options::{DOCUMENTED_KINDS, HIDDEN_KINDS, OptKind, option_kind};
use std::ffi::CString;
pub const SIFT_TBLOPT_N: usize = 17;
const SIFT_TBL_F2_OPTIONS: usize = 13;

pub const ROW_EXCL_LOCK: i64 = 3;
const OPT_UNIT_KB: i64 = 1;
const OPT_UNIT_MB: i64 = 2;
fn validate_scope_opt(text: &CStr, rel: &HostRel) -> Result<Option<String>, SiftError> {
    let Ok(s) = text.to_str() else {
        return Ok(Some("invalid UTF-8 in scope option".into()));
    };
    let decls = match parse_scope_option_strict(s) {
        Ok(d) => d,
        Err(pe) => {
            return Ok(Some(pe.message.to_string()));
        }
    };
    let rname = rel.name();
    for d in &decls {
        let fk = std::ffi::CString::new(d.fk.as_str()).unwrap_or_default();
        let info = crate::f2::leaf_fast::attribute(0, rel, Some(fk.as_c_str()))?;
        if info.number <= 0 || info.usable == 0 {
            return Err(raise_pg_err(
                TABLE_ERR_UNDEFINED_COLUMN,
                &format!("scope of table \"{rname}\" names the column \"{}\", which it does not have", d.fk),
                None,
                None,
            ));
        }
    }
    Ok(None)
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftTblOptsRs {
    set: u32,
    val: [c_int; SIFT_TBLOPT_N],
    text: [*mut c_char; SIFT_TBLOPT_N],
}
use crate::am::col_opts::{CSiftKeyOrderItem as CKeyOrderItem, sift_rs_key_order_parse};
const EMPTY_KEY: CKeyOrderItem = CKeyOrderItem { name: ptr::null_mut(), flags: 0 };
fn parse_int_in(v: &CStr, unit: i64, lo: i64, hi: i64) -> Result<bool, SiftError> {
    let a = crate::f2::pg::parse_integer(v.as_ptr(), unit as i32)?;
    let x = a.value as i64;
    Ok(a.ok && x >= lo && x <= hi)
}
pub(super) fn parse_bool_rs(v: &CStr) -> Result<(bool, bool), SiftError> {
    let a = crate::f2::leaf_fast::parse_bool(v)?;
    Ok((a.valid != 0, a.value != 0))
}
fn parse_real_rs(v: &CStr) -> Result<(bool, f64), SiftError> {
    let a = crate::f2::leaf_fast::parse_float(v)?;
    Ok((a.valid != 0, f64::from_bits(a.bits)))
}
use sift_pg_base::abi::consts::RELATION_RELATION_ID;
const ACL_ANY_READ_WRITE: u64 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);
pub(super) fn opt_rel_open(
    relid: u32,
    write_fn: Option<&CStr>,
    lock: LockMode,
) -> Result<(OpenRel, bool, bool), SiftError> {
    if let Some(fn_name) = write_fn {
        crate::f2::pg::require_writable(fn_name.as_ptr())?;
        let id = crate::f2::pg::require_relation(relid)?;
        if !crate::f2::pg::owner_check(id, RELATION_RELATION_ID, 0)? {
            let rk = u64::from(crate::f2::pg::rel_kind(relid)?);
            crate::f2::pg::acl_error(core::ptr::null(), relid, rk as i8, 2)?;
        }
    }
    let id = crate::f2::pg::require_relation(relid)?;
    let rel = OpenRel::<HostRel>::open(id, lock)?;
    let rel = if write_fn.is_some() { rel.locked_to_commit() } else { rel };
    crate::f2::pg::require_table(rel.as_ptr())?;
    if write_fn.is_some() && !crate::f2::pg::owner_check(relid, RELATION_RELATION_ID, 0)? {
        let rk = u64::from(crate::f2::pg::rel_kind(relid)?);
        let rname = crate::f2::leaf_fast::relation_cname(&rel).as_ptr();
        crate::f2::pg::acl_error(rname, relid, rk as i8, 2)?;
    }
    let ops = crate::f2::pg::format_ops(rel.as_ptr())?;
    let fl = crate::f2::pg::option_flags(unsafe { &*ops.cast() })? as u64;
    Ok((rel, (fl & 1) != 0, (fl & 2) != 0))
}
pub fn opt_require_any_priv(rel: &HostRel) -> Result<(), SiftError> {
    let relid = crate::leaf::rel_id(rel);
    if crate::f2::pg::acl_mask(relid as u32, ACL_ANY_READ_WRITE)? == 0 {
        let rk = u64::from(crate::f2::pg::rel_kind(relid as u32)?);
        let rname = crate::f2::leaf_fast::relation_cname(rel).as_ptr();
        crate::f2::pg::acl_error(rname, relid as u32, rk as i8, 1)?;
    }
    Ok(())
}
pub(super) enum Edit<'a> {
    Set(&'a CStr, &'a CStr),
    Reset(Option<&'a CStr>),
}
pub(super) fn change_option(relid: u32, edit: Edit<'_>) -> Result<(), SiftError> {
    let name = match edit {
        Edit::Set(key, _) => Some(key),
        Edit::Reset(key) => key,
    };
    let cid = sift_cat_oid_rs(c"table_option_values")?;
    if cid == INVALID_OID {
        crate::f2::leaf_fast::missing_options()?
    }
    let cfg = crate::f2::pg::open_table(cid, ROW_EXCL_LOCK as i32)?;
    let mut found = false;
    let result = (|| {
        crate::am::leaf::scan_options(unsafe { &*cfg }, relid, false, |tuple, key, _| {
            if name.is_none_or(|n| n == key) {
                crate::f2::pg::delete_tuple(cfg, tuple.as_ptr())?;
                found = true;
            }
            Ok(())
        })?;
        if let Edit::Set(key, value) = edit {
            crate::f2::pg::insert_option(cfg, key.as_ptr(), value.as_ptr(), relid)?;
            found = true;
        }
        Ok::<_, SiftError>(())
    })();
    result.and(crate::f2::pg::close_table(cfg, 0))?;
    if found {
        opt_invalidate_rs(relid)?;
        crate::f2::pg::command_increment()?
    }
    Ok(())
}
pub(super) fn config_get_rs(relid: u32, name: &CStr) -> Result<Option<CString>, SiftError> {
    let mut found = None;
    read_option_rows_rs(relid, false, |key, val| {
        if found.is_none() && key == name {
            found = Some(val.to_owned())
        }
        Ok(())
    })?;
    Ok(found)
}
fn f2_value_valid(k: usize, value: &CStr) -> Result<bool, SiftError> {
    let kind = if k < 100 { DOCUMENTED_KINDS[k] } else { HIDDEN_KINDS[k - 100] };
    let valid = match kind {
        OptKind::L0 => {
            let a = crate::f2::pg::parse_integer(value.as_ptr(), 0)?;
            a.ok && (a.value == -1 || a.value >= 2)
        }
        OptKind::Scale => {
            let (ok, sc) = parse_real_rs(value)?;
            ok && (sc == -1.0 || (0.0..=1.0).contains(&sc))
        }
        OptKind::Text => !value.is_empty(),
        OptKind::Bool => parse_bool_rs(value)?.0,
        OptKind::Pct => parse_int_in(value, 0, 1, 100)?,
        OptKind::Kb | OptKind::Mb => {
            parse_int_in(value, if kind == OptKind::Kb { OPT_UNIT_KB } else { OPT_UNIT_MB }, 0, i64::from(i32::MAX))?
        }
    };
    Ok(valid)
}
pub unsafe extern "C" fn sift_tbl_f2_option_check_set(
    rel: *mut HostRel,
    name: *const c_char,
    value: *const c_char,
    out: *mut *const c_char,
) -> bool {
    unsafe {
        tbl_pg_val(rel.as_ref(), || {
            let name = if name.is_null() { c"" } else { core::ffi::CStr::from_ptr(name) };
            let value = if value.is_null() { c"" } else { core::ffi::CStr::from_ptr(value) };
            let Some(k) = name.to_str().ok().and_then(option_kind) else {
                *out = c"no such option".as_ptr();
                return Ok(false);
            };
            if !f2_value_valid(k, value)? {
                *out = c"the value does not fit the type of the option".as_ptr();
                return Ok(false);
            }
            let mut why = ptr::null();
            let rel = &*rel;
            match k {
                0 if !crate::row::cost_opts::sift_rs_tbl_f2_check_compression(value) => {
                    why = c"compression is a policy (auto, none, lz4[:level], zstd[:level]) or a list \"policy; column=policy; ...\"".as_ptr();
                }
                1 if value != c"off" && value != c"auto" => {
                    let mut items = [EMPTY_KEY; SIFT_KEY_ORDER_MAX];
                    match sift_rs_key_order_parse(value, &mut items, true)? {
                        Err(reason) => why = reason.as_ptr(),
                        Ok(n) => check_key_order_items(rel, None, &items[..n])?,
                    }
                }
                2 => {
                    crate::f2::defaults_paths::sift_rs_tbl_f2_paths_check_opt(rel, rel.oid(), Some(value))?;
                    sift_tbl_f2_paths_changed(rel.as_ptr());
                }
                5 if value != c"off" => {
                    if let Some(msg) = validate_scope_opt(value, rel)? {
                        why = pg_strdup_in(ptr::null_mut(), msg.as_bytes())?;
                    }
                }
                6 if value != c"off" && value != c"auto" && value != c"auto:" => {
                    if let Some(reason) = sift_conn_parse(value) {
                        *out = reason.as_ptr();
                        return Ok(false);
                    }
                    return Ok(true);
                }
                7 => {
                    let st = store_open_impl(rel)?.as_ptr();
                    let mut decl: SiftPreaggDecl = FromZeros::new_zeroed();
                    why = sift_preagg_decl_parse(
                        sift_pg_base::pg::borrow::PgRef::from_raw(value.as_ptr().cast_mut()),
                        (*st).schema.cast::<crate::col::api::SiftColSchema>().as_ref(),
                        true,
                        &mut decl,
                        &mut false,
                    );
                }
                8 => {
                    sift_rs_f2_kll_validate(Some(value))?;
                    sift_rs_f2_kll_columns(rel, None, Some(value))?;
                }
                9 => why = sift_epoch_parse(value.as_ptr(), ptr::null_mut(), ptr::null_mut()),
                10 => why = sift_skip_index_syntax(value).map_or(ptr::null(), CStr::as_ptr),
                100.. if !crate::f2::leaf_fast::is_binary_upgrade() => crate::f2::leaf_fast::ignored_option(rel, name)?,
                _ => {}
            }

            if !why.is_null() {
                *out = why;
            }
            Ok(why.is_null())
        })
    }
}
fn option_names_array<const N: usize>(names: [&CStr; N]) -> usize {
    crate::am::pg_val(None, || {
        let mut datums = [0u64; N];
        for (out, name) in datums.iter_mut().zip(names) {
            *out = crate::f2::pg::text_datum(name.as_ptr())? as u64
        }
        crate::f2::pg::names_array(datums.as_mut_ptr(), N as i32)
    })
}
pub extern "C" fn sift_tbl_f2_option_names_array() -> usize {
    option_names_array(sift_table_f2::options::F2_OPTION_NAMES)
}
pub extern "C" fn sift_tbl_f1_option_names() -> usize {
    option_names_array(sift_table_f1::options::OPTION_NAMES)
}
pub unsafe extern "C" fn sift_tbl_f2_load_options(
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    cx: *mut HostMemCtx,
) {
    unsafe {
        tbl_pg_void(rel.as_ref(), || {
            let relid = crate::leaf::rel_id(&*rel);
            let st = &mut *store;
            let empty = pg_strdup_in(cx, b"")?;
            st.opts.key_order = empty;
            st.opts.paths = empty;
            st.opts.compression = empty;
            st.opts.scope = empty;
            st.opts.connect = empty;
            st.opts.preagg = empty;
            st.opts.sketches = empty;
            st.opts.skip_index = empty;
            st.opts.time_slice = empty;
            st.opts.compact_l0_threshold = -1;
            st.opts.dead_scale_factor = -1.0;
            st.opts.auto_maint = true;
            st.opts.vacuum_truncate = true;
            st.opts.track_changes = true;
            read_option_rows_rs(relid, true, |name, val| {
                let idx = sift_rs_tbl_f2_option_kind(name);
                if !(0..SIFT_TBL_F2_OPTIONS as i32).contains(&idx) {
                    return Ok(());
                }
                match idx {
                    3 | 11 => {
                        let a = crate::f2::pg::parse_integer(val.as_ptr(), 0)?;
                        if a.ok {
                            if idx == 3 {
                                st.opts.dead_rewrite_pct = a.value;
                            } else {
                                st.opts.compact_l0_threshold = a.value;
                            }
                        }
                    }
                    12 => {
                        let (ok, f) = parse_real_rs(val)?;
                        if ok {
                            st.opts.dead_scale_factor = f;
                        }
                    }
                    4 => {
                        let (ok, b) = parse_bool_rs(val)?;
                        if ok {
                            st.opts.auto_maint = b;
                        }
                    }
                    _ => {
                        let dup = pg_strdup_in(cx, val.to_bytes())?;
                        match idx {
                            0 => st.opts.compression = dup,
                            1 => st.opts.key_order = dup,
                            2 => st.opts.paths = dup,
                            5 => st.opts.scope = dup,
                            6 => st.opts.connect = dup,
                            7 => st.opts.preagg = dup,
                            8 => st.opts.sketches = dup,
                            9 => st.opts.time_slice = dup,
                            10 => st.opts.skip_index = dup,
                            _ => {}
                        }
                    }
                }
                Ok(())
            })?;
            let (mut kind, mut mult) = (0u32, 0u32);
            if sift_epoch_parse(st.opts.time_slice, &mut kind, &mut mult).is_null() {
                st.epoch_kind = kind as i32;
                st.epoch_mult = mult;
            } else {
                st.epoch_kind = 0;
            }
            ddl_define_leaves_try(&*rel, st)
        });
    }
}
pub extern "C" fn sift_tbl_f2_apply_key_order(rel: Option<&HostRel>, store: Option<&mut CSiftF2Store>) {
    let (Some(rel), Some(st)) = (rel, store) else { return };
    unsafe {
        crate::am::pg_void(Some(rel), || {
            st.nkey = 0;
            let spec_ptr = st.opts.key_order;
            if spec_ptr.is_null() {
                return Ok(());
            }
            let spec_text = CStr::from_ptr(spec_ptr);
            let spec = spec_text.to_str().unwrap_or_default();
            if spec == "off" {
                return Ok(());
            }
            if spec.is_empty() || spec == "auto" {
                if st.nscopes > 0 {
                    let sc = &*st.scopes.cast::<CScopeDecl>();
                    let attno = i64::from(*st.leaf_attno.add(sc.member_leaf as usize));
                    let ai = crate::f2::leaf_fast::attribute(attno, &*rel, None)?;
                    if sift_f2s_pair_types(ai.typid as u32, INT8OID)
                        && (*st.kinds.add(sc.member_leaf as usize) == SIFT_CELL_INT as i32
                            || sift_f2_attr_lossless_str(ptr::from_mut(st).cast(), ai.attr))
                    {
                        st.spec.sort_flags[st.nkey as usize] = 0;
                        st.key_cols[st.nkey as usize] = sc.member_leaf as u16;
                        st.nkey += 1;
                        if sc.time_leaf >= 0 && sc.time_leaf != sc.member_leaf {
                            st.spec.sort_flags[st.nkey as usize] = 0;
                            st.key_cols[st.nkey as usize] = sc.time_leaf as u16;
                            st.nkey += 1;
                        }
                        return Ok(());
                    }
                }
                let pk = crate::f2::pg::primary_key(rel.as_ptr())?;
                let first_pk = pk.attnum as i64;
                if first_pk > 0 {
                    let ai = crate::f2::leaf_fast::attribute(first_pk, &*rel, None)?;
                    let typ = ai.typid as u32;
                    if ai.usable != 0 && ai.property != 0 && typ != FLOAT4OID && typ != FLOAT8OID {
                        st.spec.sort_flags[st.nkey as usize] = 0;
                        st.key_cols[st.nkey as usize] = *st.att_first.add(first_pk as usize) as u16;
                        st.nkey += 1;
                        return Ok(());
                    }
                }
                let natts = pk.natts as i64;
                for c in 1..=natts {
                    let ai = crate::f2::leaf_fast::attribute(c, &*rel, None)?;
                    let t = ai.typid as u32;
                    if ai.usable != 0 && (t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID) {
                        st.spec.sort_flags[st.nkey as usize] = 0;
                        st.key_cols[st.nkey as usize] = *st.att_first.add(c as usize) as u16;
                        st.nkey += 1;
                        return Ok(());
                    }
                }
                return Ok(());
            }
            let mut items = [EMPTY_KEY; SIFT_KEY_ORDER_MAX];
            let count = match sift_rs_key_order_parse(spec_text, &mut items, true)? {
                Ok(count) => count,
                Err(syntax) => {
                    let err = syntax.to_str().unwrap_or_default();
                    return Err(raise_pg_err(
                        TABLE_ERR_INVALID_PARAM,
                        &format!("invalid value for key_order: \"{spec}\""),
                        Some(err),
                        None,
                    ));
                }
            };
            check_key_order_items(&*rel, Some(st), &items[..count])
        });
    }
}
fn check_key_order_items(
    rel: &HostRel,
    mut store: Option<&mut CSiftF2Store>,
    items: &[CKeyOrderItem],
) -> Result<(), SiftError> {
    unsafe {
        let rname = crate::f2::leaf_fast::relation_name(&*rel);
        for item in items {
            let name = item.name;
            if name.is_null() {
                return Err(SiftError::invariant("missing parsed key order column"));
            }
            let name = CStr::from_ptr(name);
            let info = crate::f2::leaf_fast::attribute(0, rel, Some(name))?;
            let att = info.number;
            let has_leaf = info.usable != 0;
            let is_virtual = info.property != 0;
            let col = name.to_str().unwrap_or_default();
            if att > 0 && is_virtual {
                return Err(raise_pg_err(
                    TABLE_ERR_FEATURE_NOT_SUPPORTED,
                    &format!(
                        "key_order names the column \"{col}\", a virtual generated column, which table \"{rname}\" does not store"
                    ),
                    None,
                    Some("Name a stored column in key_order."),
                ));
            }
            let missing = att <= 0
                || match store.as_deref() {
                    None => !has_leaf,
                    Some(st) => att as usize > st.natts as usize || *st.att_first.add(att as usize) < 0,
                };
            if missing {
                return Err(raise_pg_err(
                    TABLE_ERR_UNDEFINED_COLUMN,
                    &format!("key_order names the column \"{col}\", which table \"{rname}\" does not have"),
                    None,
                    None,
                ));
            }
            if let Some(st) = store.as_deref_mut() {
                st.spec.sort_flags[st.nkey as usize] = item.flags;
                st.key_cols[st.nkey as usize] = *st.att_first.add(att as usize) as u16;
                st.nkey += 1;
            }
            pfree(item.name.cast());
        }
        Ok(())
    }
}
pub fn f1_opts_load_rs(relid: u32, cxt: &HostMemCtx) -> Result<&SiftTblOptsRs, SiftError> {
    unsafe {
        let cxt = cxt.as_ptr();
        let opts = pg_alloc_in(cxt, core::mem::size_of::<SiftTblOptsRs>(), true)?.cast::<SiftTblOptsRs>();
        read_option_rows_rs(relid, false, |name, val| {
            let id = sift_rs_tbl_f1_opt_find(name);
            let mut ok = false;
            let mut v: c_int = 0;
            if (0..SIFT_TBLOPT_N as i32).contains(&id) {
                let (kind, unit_kind, _, _) = F1_OPT_META[id as usize];
                if kind == 0 {
                    let (p_ok, b) = parse_bool_rs(val)?;
                    ok = p_ok;
                    v = c_int::from(b);
                } else if kind == 1 {
                    let unit = match unit_kind {
                        1 => OPT_UNIT_KB,
                        2 => OPT_UNIT_MB,
                        _ => 0,
                    };
                    let a = crate::f2::pg::parse_integer(val.as_ptr(), unit as i32)?;
                    ok = a.ok;
                    v = a.value;
                } else {
                    ok = true;
                }
            }
            if ok {
                let uid = id as usize;
                let bytes = val.to_bytes();
                let dup = pg_strdup_in(cxt, bytes)?;
                (*opts).set |= 1u32 << uid;
                (*opts).val[uid] = v;
                (*opts).text[uid] = dup;
            } else {
                crate::f2::leaf_fast::log_option(name, val, u64::from(relid))?;
            }
            Ok(())
        })?;
        Ok(&*opts)
    }
}
pub fn f1_opt_bool_rs(o: &SiftTblOptsRs, id: usize) -> bool {
    if (o.set & (1u32 << id)) != 0 { o.val[id] != 0 } else { crate::f2::leaf_fast::f1_default_bool(id) }
}
pub fn f1_opt_int_rs(o: &SiftTblOptsRs, id: usize) -> c_int {
    if (o.set & (1u32 << id)) != 0 { o.val[id] } else { crate::f2::leaf_fast::f1_default_i32(id) }
}
pub fn f1_opt_str_rs(o: &SiftTblOptsRs, id: usize) -> std::borrow::Cow<'_, CStr> {
    let text = o.text[id];
    if !text.is_null() {
        std::borrow::Cow::Borrowed(unsafe { CStr::from_ptr(text) })
    } else {
        crate::f2::leaf_fast::f1_default_text(id)
    }
}
