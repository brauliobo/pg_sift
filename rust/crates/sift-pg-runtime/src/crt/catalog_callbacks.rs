//! Core PG catalog cache, reloptions, restrict writers, leaf adapters,
//! and unified C -> Rust callback multiplexer (`sift_rs_core_cb`).

use core::ffi::{CStr, c_char, c_int, c_long, c_void};
use core::ptr;
use sift_pg_agg_abi::sys::crt_entry::EntryCatalog;
use sift_pg_agg_abi::sys::crt_entry::EntryCatalogDelete;
use sift_pg_agg_abi::sys::crt_entry::EntryCatalogInsert;
use sift_pg_agg_abi::sys::crt_entry::EntryCatalogUpdate;
use sift_pg_agg_abi::sys::crt_entry::EntryCreateHeap;
use sift_pg_agg_abi::sys::crt_entry::EntryCreateTrigger;
use sift_pg_agg_abi::sys::crt_entry::EntryDefineIndex;
use sift_pg_agg_abi::sys::crt_entry::EntryDeleteDependency;
use sift_pg_agg_abi::sys::crt_entry::EntryDeleteObject;
use sift_pg_agg_abi::sys::crt_entry::EntryExpressionDependency;
use sift_pg_agg_abi::sys::crt_entry::EntryHash;
use sift_pg_agg_abi::sys::crt_entry::EntryIndexState;
use sift_pg_agg_abi::sys::crt_entry::EntryOptionName;
use sift_pg_agg_abi::sys::crt_entry::EntryOwner;
use sift_pg_agg_abi::sys::crt_entry::EntryQuote;
use sift_pg_agg_abi::sys::crt_entry::EntryRecordDependency;
use sift_pg_agg_abi::sys::crt_entry::EntryReloptions;
use sift_pg_agg_abi::sys::crt_entry::EntryResultSet;
use sift_pg_agg_abi::sys::crt_entry::EntrySnapshot;
use sift_pg_agg_abi::sys::crt_entry::EntryStats;
use sift_pg_agg_abi::sys::crt_entry::EntryVacuumError;
use std::ffi::CString;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};

use crate::crt::cachebudget_ops::{sift_rs_r3_cache_create_context, sift_rs_r3_cache_destroy_hash};
use crate::crt::entry::CATALOG_CELL;
use crate::crt::entry::CObjectAddress;
use crate::crt::entry::CSiftCatalog;
use crate::crt::entry::CSiftOptions;
use crate::crt::entry::DEFAULT_OPTS;
use crate::crt::entry::DetermineTimeZoneOffset;
use crate::crt::entry::ERRCODE_INVALID_PARAM_VAL;
use crate::crt::entry::GetCurrentStatementStartTimestamp;
use crate::crt::entry::PG_ERROR;
use crate::crt::entry::PG_NOTICE;
use crate::crt::entry::PgReloptEnumEltDef;
use crate::crt::entry::PgReloptParseElt;
use crate::crt::entry::PgTm;
use crate::crt::entry::RELOPT_SAID;
use crate::crt::entry::core_ereport;
use crate::crt::entry::core_limits;
use crate::crt::entry::get_rel_name;
use crate::crt::entry::get_rel_relam;
use crate::crt::entry::get_rel_relkind;
use crate::crt::entry::j2date;
use crate::crt::entry::pg_get_timezone_offset;
use crate::crt::entry::pg_init_core;
use crate::crt::entry::pg_next_dst_boundary;
use crate::crt::entry::relopt_bool;
use crate::crt::entry::relopt_int;
use crate::crt::entry::relopt_real;
use crate::crt::entry::relopt_str;
use crate::crt::entry::sift_am_oid_is_derived;
use crate::crt::entry::sift_analyze_validate_stemmer;
use crate::crt::entry::sift_catalog_write_ok;
#[cfg(feature = "testing")]
use crate::crt::entry::sift_col_test_reloptions;
#[cfg(feature = "testing")]
use crate::crt::entry::sift_preagg_test_reloptions;
#[cfg(feature = "testing")]
use crate::crt::entry::sift_proj_test_reloptions;
#[cfg(feature = "testing")]
use crate::crt::entry::sift_scope_test_reloptions;
use crate::crt::entry::sysconf;
use crate::crt::host::pg_syms::sift_catalog_state;

/* ---- Catalog cache, reloptions, and notices ---- */

pub unsafe fn sift_catalog_absent() -> bool {
    unsafe { sift_catalog_state == 1 }
}

fn cat_lookup_oid(kind: i32, name: &'static CStr) -> u32 {
    let mut r = EntryCatalog::default();
    r.i32s_0 = kind;
    r.p0 = name.as_ptr().cast_mut().cast();
    unsafe { sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err)) };
    r.u32s_0
}

fn cat_lookup_func(nsp: u32, name: &'static CStr, args: &[u32]) -> u32 {
    let mut r = EntryCatalog::default();
    r.i32s_0 = 4;
    r.u32s_0 = nsp;
    r.i32s_1 = args.len() as i32;
    r.p0 = name.as_ptr().cast_mut().cast();
    r.p1 = args.as_ptr().cast_mut().cast();
    unsafe { sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err)) };
    r.u32s_1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_catalog() -> *const CSiftCatalog {
    unsafe {
        if sift_catalog_state != 0 {
            return CATALOG_CELL.0.get();
        }
        let mut c = CSiftCatalog::default();
        c.am = cat_lookup_oid(0, c"sift");
        c.col_am = cat_lookup_oid(0, c"sift_col");
        c.proj_am = cat_lookup_oid(0, c"sift_proj");
        c.preagg_am = cat_lookup_oid(0, c"sift_preagg");
        c.scope_am = cat_lookup_oid(0, c"sift_scope");
        c.tbl_am = cat_lookup_oid(1, c"sift_table");
        let nsp = cat_lookup_oid(2, c"sift");
        if nsp != 0 {
            c.match_op = cat_lookup_oid(3, c"");
            c.match_func = cat_lookup_func(nsp, c"match", &[25, 25]);
            c.match_idx_func = cat_lookup_func(nsp, c"match_idx", &[25, 25, 26]);
            c.score_func = cat_lookup_func(nsp, c"score", &[27]);
            c.max_score_func = cat_lookup_func(nsp, c"max_score", &[27]);
            c.json_build_object_func = cat_lookup_func(nsp, c"json_build_object", &[2276]);
        }
        *CATALOG_CELL.0.get() = c;
        sift_catalog_state = if c.am != 0 || c.col_am != 0 || c.tbl_am != 0 {
            2
        } else {
            1
        };
        CATALOG_CELL.0.get()
    }
}

fn relopt_first_mention(name: &str) -> bool {
    let now = unsafe { GetCurrentStatementStartTimestamp() };
    RELOPT_SAID.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.0 != now {
            st.0 = now;
            st.1.clear();
        }
        if st.1.iter().any(|s| s == name) {
            return false;
        }
        if st.1.len() < 8 {
            st.1.push(name.to_owned());
        }
        true
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rel_label(relid: u32) -> *const c_char {
    let mut r = EntryQuote::default();
    unsafe {
        let name = get_rel_name(relid);
        r.b0 = !name.is_null();
        r.p0 = name.cast();
        r.u32s_0 = relid;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
        r.p0.cast()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_relopt_alias_notice(old: *const c_char, new_nm: *const c_char) {
    let os = unsafe { CStr::from_ptr(old) }.to_string_lossy();
    if relopt_first_mention(&os) {
        let ns = unsafe { CStr::from_ptr(new_nm) }.to_string_lossy();
        let msg = CString::new(format!("reloption \"{os}\" is the older name of \"{ns}\""))
            .unwrap_or_default();
        let hint = CString::new(format!("Use \"{ns}\"; the older name keeps working."))
            .unwrap_or_default();
        unsafe { core_ereport(PG_NOTICE, 0, &msg, Some(&hint), None) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_relopt_removed_notice(name: *const c_char) {
    let ns = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    if relopt_first_mention(&ns) {
        let msg = CString::new(format!("reloption \"{ns}\" is deprecated and ignored"))
            .unwrap_or_default();
        let hint = CString::new(format!(
            "Drop it with RESET ({ns}) in an ALTER INDEX statement of the index."
        ))
        .unwrap_or_default();
        unsafe { core_ereport(PG_NOTICE, 0, &msg, Some(&hint), None) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_amoptions(reloptions: u64, validate: bool) -> *mut c_void {
    let mut r = EntryReloptions::default();
    r.u64s_0 = reloptions;
    r.b0 = validate;
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
        let o = r.p0.cast::<CSiftOptions>();
        if o.is_null() {
            return ptr::null_mut();
        }
        let mut alias_given = false;
        let mut new_given = false;
        let n = r.i32s_0;
        let dl = r.p1;
        for i in 0..n {
            let mut dr = EntryOptionName::default();
            dr.p0 = dl;
            dr.i32s_0 = i;
            sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| dr.call(err));
            let nm = CStr::from_ptr(dr.p1.cast()).to_bytes();
            if nm == b"accent_folding" {
                (*o).accent_folding_set = true;
            } else if nm == b"write_buffer_limit" {
                new_given = true;
            } else if nm == b"mutable_limit" {
                alias_given = true;
                if validate {
                    sift_relopt_alias_notice(
                        c"mutable_limit".as_ptr(),
                        c"write_buffer_limit".as_ptr(),
                    );
                }
            }
        }
        if alias_given && !new_given {
            (*o).write_buffer_limit = (*o).mutable_limit;
        }
        let pmax = core_limits()[1] as i32;
        if validate && (*o).prefix_index > pmax {
            let msg = CString::new(format!(
                "invalid prefix_index option \"{}\": must be between 0 and {pmax}",
                (*o).prefix_index
            ))
            .unwrap_or_default();
            core_ereport(PG_ERROR, ERRCODE_INVALID_PARAM_VAL, &msg, None, None);
        }
        o.cast()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_index_options(index: *mut HostRel) -> *const CSiftOptions {
    let mut r = EntryHash::default();
    r.i32s_0 = 4;
    r.p0 = index.cast();
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
        if !r.p1.is_null() {
            return r.p1.cast();
        }
        (*DEFAULT_OPTS.0.get()).write_buffer_limit = core_limits()[0] as i32;
        DEFAULT_OPTS.0.get()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_options_stemmer(opts: *const CSiftOptions) -> *const c_char {
    unsafe {
        let off = (*opts).stemmer;
        if off != 0 {
            opts.cast::<c_char>().offset(off as isize)
        } else {
            c"".as_ptr()
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_options_fields(opts: *const CSiftOptions) -> *const c_char {
    unsafe {
        let off = (*opts).fields;
        if off != 0 {
            opts.cast::<c_char>().offset(off as isize)
        } else {
            c"".as_ptr()
        }
    }
}

#[cfg(feature = "testing")]
unsafe fn test_reloptions_run(fcinfo: *mut sift_abi::HostCallInfo) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ams: [&CStr; 5] = [
            c"sift",
            c"sift_col",
            c"sift_proj",
            c"sift_preagg",
            c"sift_scope",
        ];
        let mut r0 = EntryResultSet::default();
        r0.i32s_0 = 0;
        r0.p0 = fcinfo.cast();
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r0.call(err));
        let mut tr = EntryResultSet::default();
        tr.i32s_0 = 3;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| tr.call(err));
        let mut tabs: [*const PgReloptParseElt; 5] = [
            tr.p1.cast(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
        ];
        let mut ns: [c_int; 5] = [tr.i32s_2, 0, 0, 0, 0];
        let bases: [*const u8; 5] = [
            sift_rs_amoptions(0, false).cast(),
            sift_col_test_reloptions(&mut tabs[1], &mut ns[1]),
            sift_proj_test_reloptions(&mut tabs[2], &mut ns[2]),
            sift_preagg_test_reloptions(&mut tabs[3], &mut ns[3]),
            sift_scope_test_reloptions(&mut tabs[4], &mut ns[4]),
        ];
        let mk_text = |s: &CStr| -> u64 {
            let mut r = EntryResultSet::default();
            r.i32s_0 = 2;
            r.p0 = s.as_ptr().cast_mut().cast();
            sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
            r.u64s_0
        };
        for a in 0..5 {
            for i in 0..ns[a] {
                let e = *tabs[a].add(i as usize);
                let p = bases[a].add(e.offset as usize);
                let (ty, dflt): (&CStr, CString) = match e.opttype {
                    0 => (
                        c"bool",
                        CString::new(if *p != 0 { "true" } else { "false" }).unwrap_or_default(),
                    ),
                    1 => (
                        c"int",
                        CString::new(format!("{}", ptr::read_unaligned(p.cast::<i32>())))
                            .unwrap_or_default(),
                    ),
                    2 => {
                        let v = ptr::read_unaligned(p.cast::<f64>());
                        (c"real", CString::new(format!("{v}")).unwrap_or_default())
                    }
                    3 => (
                        c"enum",
                        CString::new(format!("{}", ptr::read_unaligned(p.cast::<i32>())))
                            .unwrap_or_default(),
                    ),
                    4 => {
                        let off = ptr::read_unaligned(p.cast::<i32>());
                        let s = if off != 0 {
                            CStr::from_ptr(bases[a].add(off as usize).cast())
                                .to_bytes()
                                .to_vec()
                        } else {
                            Vec::new()
                        };
                        (c"string", CString::new(s).unwrap_or_default())
                    }
                    _ => (c"", CString::default()),
                };
                let mut vals = [
                    mk_text(ams[a]),
                    mk_text(CStr::from_ptr(e.optname)),
                    mk_text(ty),
                    mk_text(&dflt),
                ];
                let mut nulls = [false; 4];
                let mut pr = EntryResultSet::default();
                pr.i32s_0 = 1;
                pr.p0 = fcinfo.cast();
                pr.p1 = vals.as_mut_ptr().cast();
                pr.p2 = nulls.as_mut_ptr().cast();

                sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| pr.call(err));
            }
        }
    }
}

/* ---- Restrict writers ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_catalog_write_guard(what: *const c_char) {
    if !unsafe { sift_catalog_write_ok() } {
        let mut r = EntryVacuumError::default();
        r.p0 = what.cast_mut().cast();
        unsafe { sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err)) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cat_update(catalog: *mut c_void, tup: *mut c_void) {
    unsafe {
        sift_catalog_write_guard(c"a catalog update".as_ptr());
        let mut r = EntryCatalogUpdate::default();
        r.p0 = catalog;
        r.p1 = tup;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cat_insert(catalog: *mut c_void, tup: *mut c_void) {
    unsafe {
        sift_catalog_write_guard(c"a catalog insert".as_ptr());
        let mut r = EntryCatalogInsert::default();
        r.p0 = catalog;
        r.p1 = tup;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cat_delete(catalog: *mut c_void, tid: *mut c_void) {
    unsafe {
        sift_catalog_write_guard(c"a catalog delete".as_ptr());
        let mut r = EntryCatalogDelete::default();
        r.p0 = catalog;
        r.p1 = tid;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_depend(
    dependent: *const CObjectAddress,
    referenced: *const CObjectAddress,
    dep_type: c_int,
) {
    unsafe {
        sift_catalog_write_guard(c"a dependency".as_ptr());
        let mut r = EntryRecordDependency::default();
        r.p0 = dependent.cast_mut().cast();
        r.p1 = referenced.cast_mut().cast();
        r.i32s_0 = dep_type;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_depend_expr(
    dependent: *const CObjectAddress,
    expr: *mut c_void,
    rtable: *mut c_void,
    dep_type: c_int,
) {
    unsafe {
        sift_catalog_write_guard(c"a dependency".as_ptr());
        let mut r = EntryExpressionDependency::default();
        r.p0 = dependent.cast_mut().cast();
        r.p1 = expr;
        r.p2 = rtable;
        r.i32s_0 = dep_type;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_undepend(
    class_id: u32,
    object_id: u32,
    dep_type: c_int,
    ref_class_id: u32,
    ref_object_id: u32,
) {
    unsafe {
        sift_catalog_write_guard(c"a dependency".as_ptr());
        let mut r = EntryDeleteDependency::default();
        r.u32s_0 = class_id;
        r.u32s_1 = object_id;
        r.u32s_2 = ref_class_id;
        r.u32s_3 = ref_object_id;
        r.i32s_0 = dep_type;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_create_trigger(
    stmt: *mut c_void,
    relid: u32,
    funcoid: u32,
) -> CObjectAddress {
    let mut out = CObjectAddress::default();
    unsafe {
        sift_catalog_write_guard(c"a trigger".as_ptr());
        let mut r = EntryCreateTrigger::default();
        r.p0 = stmt;
        r.p1 = (&raw mut out).cast();
        r.u32s_0 = relid;
        r.u32s_1 = funcoid;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_drop_object(object: *const CObjectAddress) {
    unsafe {
        let obj = *object;
        let derived = obj.class_id == 1259
            && get_rel_relkind(obj.object_id) == (b'i' as c_char)
            && sift_am_oid_is_derived(get_rel_relam(obj.object_id));
        sift_catalog_write_guard(c"a drop".as_ptr());
        let mut r = EntryDeleteObject::default();
        r.p0 = object.cast_mut().cast();
        r.b0 = derived;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_create_index(relid: u32, stmt: *mut c_void) -> CObjectAddress {
    let mut out = CObjectAddress::default();
    unsafe {
        sift_catalog_write_guard(c"an index".as_ptr());
        let mut r = EntryDefineIndex::default();
        r.u32s_0 = relid;
        r.p0 = stmt;
        r.p1 = (&raw mut out).cast();
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_index_set_state(index: u32, action: c_int) {
    unsafe {
        sift_catalog_write_guard(c"an index state".as_ptr());
        let mut r = EntryIndexState::default();
        r.u32s_0 = index;
        r.i32s_0 = action;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_create_matview(
    name: *const c_char,
    namespace_id: u32,
    owner_id: u32,
    access_method: u32,
    tupdesc: *mut sift_abi::PgTupleDesc,
    persistence: c_char,
) -> u32 {
    unsafe {
        sift_catalog_write_guard(c"a relation".as_ptr());
        let mut r = EntryCreateHeap::default();
        r.p0 = name.cast_mut().cast();
        r.p1 = tupdesc.cast();
        r.u32s_0 = namespace_id;
        r.u32s_1 = owner_id;
        r.u32s_2 = access_method;
        r.i32s_0 = persistence as i32;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
        r.u32s_0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_change_owner(relid: u32, owner_id: u32) {
    unsafe {
        sift_catalog_write_guard(c"an owner".as_ptr());
        let mut r = EntryOwner::default();
        r.u32s_0 = relid;
        r.u32s_1 = owner_id;
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |err| r.call(err));
    }
}

pub(crate) fn sysconf_ram_bytes() -> u64 {
    const SC_PAGESIZE: c_int = 30;
    const SC_PHYS_PAGES: c_int = 85;
    let pages = unsafe { sysconf(SC_PHYS_PAGES) };
    let psize = unsafe { sysconf(SC_PAGESIZE) };
    if pages > 0 && psize > 0 {
        (pages as u64).saturating_mul(psize as u64)
    } else {
        0
    }
}

pub(crate) fn nan_probe_add(op: c_int, prev_sig: bool, next_sig: bool, want_bits: &mut u64) -> u64 {
    let prev = if prev_sig {
        0x7ff0_0000_0000_0001u64
    } else {
        0x7ff8_0000_0000_0001u64
    };
    let next8 = if next_sig {
        0x7ff0_0000_0000_0002u64
    } else {
        0x7ff8_0000_0000_0002u64
    };
    let p4 = if prev_sig {
        0x7f80_0001u32
    } else {
        0x7fc0_0001u32
    };
    let n4 = if next_sig {
        0x7f80_0002u32
    } else {
        0x7fc0_0002u32
    };
    let quiet = |bits: u64| bits | 0x0008_0000_0000_0000u64;
    let want = if op == 1 || op == 3 {
        let f4 = f32::from_bits(n4);
        quiet((f4 as f64).to_bits())
    } else {
        quiet(next8)
    };
    let mut r = EntryStats::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s_0 = op;
    r.u64s_0 = prev;
    r.u64s_1 = next8;
    r.u32s_0 = p4;
    r.u32s_1 = n4;
    let _ = unsafe { r.call(&mut eb) };
    *want_bits = want;
    r.u64s_2
}

pub(crate) unsafe fn pg_snap_read(
    snap: *const sift_abi::HostSnap,
    out: &mut crate::root::vis_snapkey::PgSnapFields,
) {
    let mut r = EntrySnapshot::default();
    let mut eb = SiftErrBuf::zeroed();
    r.p0 = snap.cast_mut().cast();
    let _ = unsafe { r.call(&mut eb) };
    (*out).mvcc = r.b0;
    (*out).suboverflowed = r.b1;
    (*out).recovery = r.b2;
    (*out).xmin = r.u32s_0;
    (*out).xmax = r.u32s_1;
    (*out).xcnt = r.u32s_2;
    (*out).subxcnt = r.i32s_0;
    (*out).xip = r.p1.cast();
    (*out).subxip = r.p2.cast();
}

pub(crate) unsafe fn tz_is_utc(tz: *const c_void) -> bool {
    let mut off: c_long = 0;
    unsafe { pg_get_timezone_offset(tz, &mut off) && off == 0 }
}

pub(crate) unsafe fn tz_next_dst(
    tz: *const c_void,
    unix_secs: i64,
    before_secs: &mut i64,
    boundary_secs: &mut i64,
) -> c_int {
    let mut boundary = 0i64;
    let (mut before, mut after): (c_long, c_long) = (0, 0);
    let (mut bdst, mut adst): (c_int, c_int) = (0, 0);
    let r = unsafe {
        pg_next_dst_boundary(
            &unix_secs,
            &mut before,
            &mut bdst,
            &mut boundary,
            &mut after,
            &mut adst,
            tz,
        )
    };
    *before_secs = before;
    *boundary_secs = boundary;
    r
}

pub(crate) unsafe fn tz_local_offset(tz: *const c_void, local: i64) -> i64 {
    use crate::abi::consts::USECS_PER_MINUTE;
    use sift_abi::pg::USECS_PER_HOUR;
    use sift_abi::pg::{USECS_PER_DAY, USECS_PER_SEC};
    const PG_EPOCH_JDATE: i32 = 2_451_545;
    let days = local / USECS_PER_DAY - i64::from(local % USECS_PER_DAY < 0);
    let rem = local - days * USECS_PER_DAY;
    let mut tm = PgTm {
        tm_sec: ((rem / USECS_PER_SEC) % 60) as c_int,
        tm_min: ((rem / USECS_PER_MINUTE) % 60) as c_int,
        tm_hour: (rem / USECS_PER_HOUR) as c_int,
        tm_mday: 0,
        tm_mon: 0,
        tm_year: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: ptr::null(),
    };
    unsafe {
        j2date(
            (days as i32) + PG_EPOCH_JDATE,
            &mut tm.tm_year,
            &mut tm.tm_mon,
            &mut tm.tm_mday,
        );
        -(DetermineTimeZoneOffset(&mut tm, tz.cast_mut()) as i64) * USECS_PER_SEC
    }
}

pub unsafe fn cache_create_context(name: *const c_char) -> *mut HostMemCtx {
    let mut out = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_rs_r3_cache_create_context(name, &mut out, &mut eb) };
    out
}

pub(crate) unsafe fn cache_destroy_hash(htab: *mut c_void) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_rs_r3_cache_destroy_hash(htab, &mut eb) };
}

pub(crate) unsafe fn hash_create(
    name: *const c_char,
    nelem: c_long,
    keysize: usize,
    entrysize: usize,
    hcxt: *mut HostMemCtx,
) -> *mut c_void {
    let mut r = EntryHash::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s_0 = 0;
    r.p0 = name.cast_mut().cast();
    r.p1 = hcxt.cast();
    r.u64s_0 = nelem as u64;
    r.u64s_1 = keysize as u64;
    r.u64s_2 = entrysize as u64;
    let _ = unsafe { r.call(&mut eb) };
    r.p2
}

pub(crate) unsafe fn hash_search(
    htab: *mut c_void,
    key: *const c_void,
    action: c_int,
    found: *mut bool,
) -> *mut c_void {
    let mut r = EntryHash::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s_0 = 1;
    r.i32s_1 = action;
    r.p0 = htab;
    r.p1 = key.cast_mut();
    r.p3 = found.cast();
    let _ = unsafe { r.call(&mut eb) };
    r.p2
}

pub unsafe fn mcxt_register_cb(
    cx: *mut HostMemCtx,
    cb: *mut crate::root::cache::slot::PgMemCtxCallback,
    func: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) {
    unsafe {
        (*cb).func = Some(func);
        (*cb).arg = arg;
        (*cb).next = ptr::null_mut();
        let mut r = EntryHash::default();
        let mut eb = SiftErrBuf::zeroed();
        r.i32s_0 = 2;
        r.p0 = cx.cast();
        r.p1 = cb.cast();
        let _ = r.call(&mut eb);
    }
}

/* ---- Reloption registration ---- */

const LOCK_SHARE_UPD_EXCL: i32 = 4;
use crate::abi::consts::LOCK_ACCESS_EXCL;

static ANALYZER_NAMES: [PgReloptEnumEltDef; 3] = [
    PgReloptEnumEltDef {
        string_val: c"text".as_ptr(),
        symbol_val: 0,
    },
    PgReloptEnumEltDef {
        string_val: c"keyword".as_ptr(),
        symbol_val: 1,
    },
    PgReloptEnumEltDef {
        string_val: ptr::null(),
        symbol_val: 0,
    },
];

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_register_options(maint_relopt_kind: u32) {
    relopt_bool(
        maint_relopt_kind,
        c"maintenance_enabled",
        c"Allow background maintenance",
        true,
        LOCK_SHARE_UPD_EXCL,
    );
    relopt_int(
        maint_relopt_kind,
        c"maintenance_cost_delay",
        c"Pacing delay in ms",
        -1,
        -1,
        100,
        LOCK_SHARE_UPD_EXCL,
    );
    relopt_int(
        maint_relopt_kind,
        c"maintenance_wal_rate",
        c"WAL ceiling in kB/s",
        -1,
        -1,
        1_048_576,
        LOCK_SHARE_UPD_EXCL,
    );
}

pub(super) fn define_reloptions() {
    unsafe {
        let k = sift_pg_base::pg::frame::pg_rs_call_out(ptr::null_mut(), 0, |out, err| {
            crate::crt::entry::sift_register_relopt_kind(out, err)
        });
        sift_maint_register_options(k);
        relopt_real(
            k,
            c"k1",
            c"BM25 term frequency saturation",
            1.2,
            0.0,
            1000,
            LOCK_ACCESS_EXCL,
        );
        relopt_real(
            k,
            c"b",
            c"BM25 document length normalization",
            0.75,
            0.0,
            1,
            LOCK_ACCESS_EXCL,
        );
        relopt_str(k, c"stemmer", c"Stemmer: none, en (Snowball English) or the name of a text search configuration (german, simple, ...; psql \\dF lists them)", (sift_analyze_validate_stemmer as *const ()).cast_mut().cast(), LOCK_ACCESS_EXCL);
        relopt_bool(k, c"case_folding", c"Fold case", true, LOCK_ACCESS_EXCL);
        relopt_bool(
            k,
            c"accent_folding",
            c"Strip accents",
            true,
            LOCK_ACCESS_EXCL,
        );
        relopt_int(
            k,
            c"write_buffer_limit",
            c"Write buffer size in kB before it is sealed for promotion",
            4096,
            64,
            1_048_576,
            LOCK_SHARE_UPD_EXCL,
        );
        relopt_int(
            k,
            c"mutable_limit",
            c"Deprecated alias of write_buffer_limit",
            4096,
            64,
            1_048_576,
            LOCK_SHARE_UPD_EXCL,
        );
        relopt_int(k, c"vacuum_segments", c"Directory entries (segments, the write buffer included) VACUUM merges the index down to; more keep VACUUM short and queries slower", 2, 1, 1024, LOCK_SHARE_UPD_EXCL);
        relopt_int(k, c"merge_fanin", c"Segments of a size tier that trigger a merge; a lower value merges more often and keeps fewer segments, a higher one merges less", 4, 2, 32, LOCK_SHARE_UPD_EXCL);
        relopt_int(
            k,
            c"build_segments",
            c"Segments written by CREATE INDEX, 0 for one per build participant",
            0,
            0,
            512,
            LOCK_ACCESS_EXCL,
        );
        relopt_bool(k, c"positions", c"Store word positions, so phrase queries are decided by the index instead of rechecked in the heap (REINDEX to apply)", true, LOCK_ACCESS_EXCL);
        relopt_str(k, c"fields", c"Names of the first sections of the indexed text (split at chr(29)) that queries can search apart: lowercase names separated by commas, as in 'title,body'", (crate::bm25::analyze_api::sift_analyze_validate_fields as *const ()).cast_mut().cast(), LOCK_ACCESS_EXCL);
        relopt_int(k, c"prefix_index", c"Index the first 1..n characters of every word, so prefix queries of up to n characters need no expansion (0 = off, REINDEX to apply)", 0, 0, 15, LOCK_ACCESS_EXCL);
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |err| {
            crate::crt::entry::sift_register_relopt_enum(k, c"analyzer".as_ptr(), c"Analyzer: text, or keyword to index each whole value as one term (facets, REINDEX to apply)".as_ptr(), ANALYZER_NAMES.as_ptr().cast_mut(), c"Valid values are \"text\" and \"keyword\".".as_ptr(), LOCK_ACCESS_EXCL, err)
        });
        relopt_int(k, c"dead_rewrite_pct", c"Percent of dead documents above which maintenance rewrites a lone segment to drop them (100 never)", 25, 1, 100, LOCK_SHARE_UPD_EXCL);
        relopt_bool(k, c"vacuum_truncate", c"VACUUM gives the free blocks at the end of the index file back to the operating system (takes a brief exclusive lock when it can)", true, LOCK_SHARE_UPD_EXCL);
    }
}

/* ---- Unified C -> Rust callback multiplexer ---- */

pub unsafe fn core_callback(
    host: &'static crate::RuntimeHost,
    id: u32,
    a: *mut c_void,
    b: u64,
) -> u64 {
    unsafe {
        match id {
            0 => {
                (host.register)();
                pg_init_core(host);
                0
            }
            2 => {
                crate::csys::shm_dsmreg::sift_rs_dsm_dir_init(a.cast());
                0
            }
            3 => {
                sift_pg_agg_plan::plan::quarantine::pg_entry::qset_init_rs(a);
                0
            }
            4 => {
                sift_pg_agg_plan::plan::quarantine::pg_entry::quar_init_rs(a);
                0
            }
            5 => {
                sift_pg_agg_plan::plan::quarantine::pg_entry::flag_forget_rs(a);
                0
            }
            6 => {
                sift_pg_agg_plan::plan::quarantine::pg_entry::quarantine_xact_rs();
                0
            }
            10 => {
                sift_pg_agg_plan::plan::quarantine::pg_entry::quarantine_rows_srf(a.cast());
                0
            }
            11 => u64::from(
                sift_pg_agg_plan::plan::quarantine::pg_entry::meta_quarantined_rs(b as u32),
            ),
            12 => {
                sift_pg_agg_plan::plan::quarantine::pg_entry::quarantine_main_rs(b);
                0
            }
            #[cfg(feature = "testing")]
            13 => {
                test_reloptions_run(a.cast());
                0
            }
            #[cfg(feature = "testing")]
            14 => sift_pg_agg_plan::plan::quarantine::pg_entry::test_quarantine_active_rs(a.cast()),
            _ => 0,
        }
    }
}
