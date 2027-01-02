//! PostgreSQL relation/schema/row-building helpers ported from `postgres/buf/page/relops.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::col::{
    SIFT_COLD_ASTEXT, SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLS_STR,
};
use sift_abi::ffi::{CItemPointerData, CSiftPartColIdentity};
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::handles::SiftColSchema;
use sift_abi::{HostMemCtx, HostRel, PgIndexInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::shared_types::CSiftColSchema;
use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_col::f2::kll::CSiftF2KllCols;
use sift_pg_col::host::types::SiftPreaggDecl;
use sift_pg_core::sys::root::col::abi::{SiftColRow, SiftColValue};
use sift_pg_sys::pg;
use sift_pg_table::types::CTxnStage;

use crate::f2::storage::abi::structs::CSiftF2Rel;
use crate::f2::storage::compact::epoch::sift_epoch_parse;
use crate::f2::storage::l0::ops::stage::api::sift_stage_get;
use crate::f2::storage::l0::ops::stage::stage_exports::sift_part_spec_stamp;
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;
use crate::f2::storage::root::leaf::{
    RootBoundsSpec, RootBuildRel, RootHookRelops, RootJsonKey, RootMakeRow, RootRelSizes, RootRenameHash,
    RootSchemaHash, RootStageRow, RootTimeValue,
};
use crate::f2::storage::root::rel::ops::{sift_f2s3_relops_subxact_cb_rs, sift_f2s3_relops_xact_cb_rs};
use crate::f2::storage::root::rel::rel::{CColDefInfo, CRelBuildCtx, sift_f2_holds_rows, sift_f2_rel};

const SIFT_F2_MAX_COLS: i64 = 1024;
const COL_OPTS_KO_N_OFF: usize = 184;
const COL_OPTS_KO_NAME_OFF: usize = 188;
const COL_OPTS_KO_FLAGS_OFF: usize = 220;
#[cfg(feature = "testing")]
const INDEX_KEYS_CAP: usize = pg::INDEX_MAX_KEYS as usize;
const JBV_STRING: u32 = 1;

static RELOPS_HOOKED: AtomicBool = AtomicBool::new(false);

unsafe extern "C-unwind" {
    fn sift_col_make_row(
        r: *mut CSiftColRel,
        tid: *const CItemPointerData,
        values: *const usize,
        isnull: *const bool,
        row: *mut SiftColRow,
        mcxt: *mut HostMemCtx,
    );
}

#[inline]
fn pack_tid(tid: &CItemPointerData) -> u64 {
    (u64::from(tid.block()) << 16) | u64::from(tid.ip_posid)
}

#[repr(C)]
struct ColOptsKeyOrder {
    _head: [u8; COL_OPTS_KO_N_OFF],
    ko_n: c_int,
    ko_name: [c_int; SIFT_KEY_ORDER_MAX],
    ko_flags: [u8; SIFT_KEY_ORDER_MAX],
}
const _: () = assert!(
    offset_of!(ColOptsKeyOrder, ko_n) == COL_OPTS_KO_N_OFF
        && offset_of!(ColOptsKeyOrder, ko_name) == COL_OPTS_KO_NAME_OFF
        && offset_of!(ColOptsKeyOrder, ko_flags) == COL_OPTS_KO_FLAGS_OFF
);

#[inline]
fn fill_def_info(rel: Option<&pg::RelationData>, d: &SiftColDef, out: &mut CColDefInfo) {
    let typid = match rel {
        Some(pg_rel) if d.attno > 0 => {
            // SAFETY: `pg_rel` is an open relation and `d.attno` is a 1-based attribute number.
            unsafe { (*pg::TupleDescAttr(pg_rel.rd_att, (d.attno - 1) as usize)).atttypid }
        }
        _ => 0,
    };
    *out = CColDefInfo {
        id: d.id,
        parent: d.parent,
        kind: d.kind,
        store: d.store,
        flags: d.flags,
        attno: d.attno,
        col_type: d.col_type,
        scale: d.scale,
        lanes: d.lanes,
        lane: d.lane,
        has_kinds: super::col_def_has_kinds(d),
        is_present: d.is_present(),
        name: d.name().map_or(ptr::null(), CStr::as_ptr),
        path: d.path().map_or(ptr::null(), CStr::as_ptr),
        typid,
    };
}

extern "C" fn relops_xact_cb(event: i32, _arg: *mut c_void) {
    sift_f2s3_relops_xact_cb_rs(event);
}

extern "C" fn relops_subxact_cb(event: i32, my_subid: u32, parent_subid: u32, _arg: *mut c_void) {
    sift_f2s3_relops_subxact_cb_rs(event, my_subid, parent_subid);
}

pub(crate) fn f2r_max_leaves() -> i32 {
    // SAFETY: `f2_leaves` is a static C string.
    unsafe { crate::c::sift_host_limit_get(c"f2_leaves".as_ptr(), SIFT_F2_MAX_COLS) as i32 }
}

/// # Safety
/// `rel`, `r`, `names` must be valid; `err` valid or null.
pub(crate) unsafe fn f2r_parse_options(
    rel: *mut HostRel,
    r: *mut c_void,
    names: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: parses compression and preagg reloptions on the PostgreSQL backend thread.
        unsafe {
            let pa = sift_pg_col::am::connection_api::sift_col_options_preagg(rel);
            let col_rel = &*r.cast::<CSiftColRel>();
            let schema = col_rel.schema.cast::<CSiftColSchema<SiftColDef>>();
            let ncols = (*schema).ncols();
            sift_pg_col::am::connection_api::sift_col_parse_compression(rel, names, ncols as c_int, ptr::null_mut());
            let mut decl = SiftPreaggDecl::new_zeroed();
            let mut off = false;
            let bad = (crate::host::bindings().preagg.sift_preagg_decl_parse)(
                sift_pg_base::pg::borrow::PgRef::from_raw(pa.cast_mut()),
                col_rel.schema.cast::<CSiftColSchema<SiftColDef>>().as_ref(),
                true,
                &mut decl,
                &mut off,
            );
            if !bad.is_null() {
                sift_pg_col::am::tramps::sift_col_option_error(c"preagg".as_ptr(), pa, bad);
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_hook_relops(rel: *mut HostRel, out: *mut RootHookRelops, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: registers transaction callbacks once per backend and reads relation/subxid metadata.
        unsafe {
            if !RELOPS_HOOKED.load(Ordering::Relaxed) {
                let crt = &crate::host::bindings().crt;
                (crt.sift_xact_callback)(Some(relops_xact_cb), ptr::null_mut());
                (crt.sift_subxact_callback)(Some(relops_subxact_cb), ptr::null_mut());
                RELOPS_HOOKED.store(true, Ordering::Relaxed);
            }
            (crate::host::bindings().crt.sift_xact_touch)();
            (*out).relid = (*rel.cast::<pg::RelationData>()).rd_id;
            (*out).subid = pg::GetCurrentSubTransactionId();
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `sc`, `source`, `target`, and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_rename_hash(
    sc: *const c_void,
    attno: i16,
    source: *const c_char,
    target: *const c_char,
    out: *mut RootRenameHash,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: clones schema column defs, rewrites matching path prefixes, and hashes via `sift_rs_cschema_create`.
        unsafe {
            let schema = &*sc.cast::<CSiftColSchema<SiftColDef>>();
            let cols = schema.cols();
            let ncols = cols.len();
            let defs_ptr = pg::palloc(ncols.max(1) * size_of::<SiftColDef>()).cast::<SiftColDef>();
            let defs = opt_slice_mut(defs_ptr, ncols);
            defs.copy_from_slice(cols);
            let target_bytes = if target.is_null() { &[][..] } else { CStr::from_ptr(target).to_bytes() };
            let tolen = target_bytes.len();
            for d in defs {
                if d.attno == attno
                    && let Some(path_cstr) = d.path()
                {
                    let path_bytes = path_cstr.to_bytes_with_nul();
                    if path_bytes.len() > tolen && &path_bytes[..tolen] == target_bytes {
                        let new_path = pg::psprintf(c"%s%s".as_ptr(), source, path_bytes[tolen..].as_ptr());
                        d.set_path(NonNull::new(new_path));
                    }
                }
            }
            let mut create_err = SiftErrBuf::default();
            let created = sift_pg_table::col::api::sift_rs_cschema_create(
                pg::CurrentMemoryContext.cast(),
                defs_ptr.cast(),
                ncols as c_int,
                &mut create_err,
            );
            if created.is_null() {
                crate::f2::storage::abi::sift_pg_raise_status(
                    ptr::null_mut(),
                    SiftStatus::ErrInvalidParam,
                    &create_err,
                );
            }
            (*out).renamed = (*created.cast::<CSiftColSchema<SiftColDef>>()).hash;
            (*out).original = schema.hash;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_schema_hash(rel: *mut HostRel, out: *mut RootSchemaHash, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: checks `sift_f2_holds_rows` and reads cached schema hash if empty.
        unsafe {
            let holds = sift_f2_holds_rows(&*rel);
            (*out).holds_rows = holds;
            if !holds {
                let col_rel = sift_pg_col::am::index_api::sift_col_rel(rel).cast::<CSiftColRel>();
                (*out).hash = (*(*col_rel).schema.cast::<CSiftColSchema<SiftColDef>>()).hash;
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` must be a valid open relation; `err` valid or null.
pub(crate) unsafe fn f2r_reconcile(rel: *mut HostRel, before: usize, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: runs reloption deprecation warning, list-lookup alter/reset, and column alter reconcile.
        unsafe {
            sift_pg_col::am::tramps::sift_col_warn_f2_deprecated_relopts(rel.as_ref(), before);
            let preagg = &crate::host::bindings().preagg;
            (preagg.sift_list_lookup_journal_alter)(&*rel, before as u64);
            (preagg.sift_list_lookup_reset)(&*rel, before as u64);
            sift_pg_col::am::connection_api::sift_col_alter_reconcile(rel.as_ref());
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `def` and `info` must be valid pointers.
pub(crate) unsafe fn f2r_def_info(def: *const c_void, info: *mut PgIndexInfo) {
    // SAFETY: caller guarantees `def` points to `SiftColDef` and `info` points to `CColDefInfo`.
    unsafe { fill_def_info(None, &*def.cast::<SiftColDef>(), &mut *info.cast::<CColDefInfo>()) };
}

/// # Safety
/// `schema` and `info` must be valid pointers, and `col` must be in bounds.
pub(crate) unsafe fn f2r_schema_def_info(schema: *const SiftColSchema, col: i32, info: *mut PgIndexInfo) {
    // SAFETY: caller guarantees `schema` is valid and `col` is a valid column index.
    unsafe {
        let sc = &*schema.cast::<CSiftColSchema<SiftColDef>>();
        fill_def_info(None, &sc.cols()[col as usize], &mut *info.cast::<CColDefInfo>());
    }
}

fn scope_key_supported(rel: &pg::RelationData, def: &SiftColDef) -> bool {
    if !def.path_bytes().is_empty() || def.lanes > 1 || def.kind != SIFT_COLK_SCALAR {
        return false;
    }
    if def.store == SIFT_COLS_INT {
        return true;
    }
    if def.store != SIFT_COLS_STR
        || def.lane != 0
        || def.parent >= 0
        || (def.flags & (SIFT_COLD_ASTEXT | SIFT_COLD_DERIVED | SIFT_COLD_LOSSY)) != 0
    {
        return false;
    }
    // SAFETY: `rel` is an open relation and `def.attno` is a 1-based attribute number.
    let typid = unsafe { (*pg::TupleDescAttr(rel.rd_att, (def.attno - 1) as usize)).atttypid };
    matches!(typid, pg::TEXTOID | pg::VARCHAROID | pg::UUIDOID)
}

/// # Safety
/// `rel`, `r`, and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_scope_order(
    rel: *mut HostRel,
    r: *const c_void,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: computes default key_order string for scoped indexes.
        unsafe {
            let col_rel = &*r.cast::<CSiftColRel>();
            if col_rel.nscope > 0 {
                let schema = &*col_rel.schema.cast::<CSiftColSchema<SiftColDef>>();
                let defs = schema.cols();
                let att = defs[col_rel.scope_leaf[0] as usize].attno as usize;
                let pg_rel = &*rel.cast::<pg::RelationData>();
                let indkey_vec = &(*pg_rel.rd_index).indkey;
                let indkey = indkey_vec.values.as_slice(indkey_vec.dim1.max(0) as usize);
                let natts = col_rel.natts.max(0) as usize + 1;
                let nleaves = opt_slice(col_rel.nleaves, natts);
                let first = opt_slice(col_rel.first, natts);
                if indkey[att - 1] > 0 && nleaves[att] > 0 && scope_key_supported(pg_rel, &defs[first[att] as usize]) {
                    let key = &defs[first[att] as usize];
                    let tm =
                        sift_pg_col::scope::tramps::sift_scope_time_leaf(defs.as_ptr().cast(), col_rel.scope_first);
                    let name = pg::quote_identifier(key.name().map_or(ptr::null(), CStr::as_ptr));
                    if tm >= 0 && tm != c_int::from(key.id) && defs[tm as usize].path_bytes().is_empty() {
                        *out = pg::psprintf(
                            c"%s, %s".as_ptr(),
                            name,
                            pg::quote_identifier(defs[tm as usize].name().map_or(ptr::null(), CStr::as_ptr)),
                        );
                    } else {
                        *out = name;
                    }
                }
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel`, `ctx`, and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_build_rel(
    rel: *mut HostRel,
    ctx: *mut c_void,
    out: *mut RootBuildRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: builds `CRelBuildCtx` and copies column def metadata for an uncached F2 relation.
        unsafe {
            let ctx = &mut *ctx.cast::<CRelBuildCtx>();
            let mut r = sift_pg_col::am::index_api::sift_col_rel(rel).cast::<CSiftColRel>();
            ctx.cached = (*r).f2.cast();
            if ctx.cached.is_null() {
                let pg_rel = rel.cast::<pg::RelationData>();
                let old = pg::CurrentMemoryContext;
                pg::CurrentMemoryContext = (*pg_rel).rd_indexcxt;
                let decl = pg::palloc0(size_of::<SiftPreaggDecl>()).cast::<SiftPreaggDecl>();
                let mut off = false;
                let pa = sift_pg_col::am::connection_api::sift_col_options_preagg(rel);
                let preagg = &crate::host::bindings().preagg;
                let bad = (preagg.sift_preagg_decl_parse)(
                    sift_pg_base::pg::borrow::PgRef::from_raw(pa.cast_mut()),
                    (*r).schema.cast::<CSiftColSchema<SiftColDef>>().as_ref(),
                    false,
                    &mut *decl,
                    &mut off,
                );
                if !bad.is_null() {
                    sift_pg_col::am::tramps::sift_col_option_error(c"preagg".as_ptr(), pa, bad);
                }
                let buckets = sift_pg_col::am::tramps::sift_col_options_buckets(rel.as_ref());
                let bad = (preagg.sift_preagg_buckets_parse)(
                    sift_pg_base::pg::borrow::PgRef::from_raw(buckets.cast_mut()),
                    (*r).schema.cast::<CSiftColSchema<SiftColDef>>().as_ref(),
                    false,
                    &mut *decl,
                );
                if !bad.is_null() {
                    sift_pg_col::am::tramps::sift_col_option_error(c"buckets".as_ptr(), buckets, bad);
                }
                let has_decl = (preagg.sift_preagg_decl_any)(&*decl);
                ctx.preagg = !off && (has_decl || !(preagg.sift_list_lookup_option)(&*rel).is_null());
                ctx.preagg_decl = if has_decl { decl.cast() } else { ptr::null() };
                let mut kll = CSiftF2KllCols::default();
                let sketches = sift_pg_col::am::tramps::sift_col_options_sketches(rel.as_ref());
                sift_pg_col::f2::kll::sift_f2_kll_columns(rel, r.cast(), sketches, &mut kll);
                ctx.kll_ptr = if kll.n > 0 {
                    let dst = pg::palloc(size_of::<CSiftF2KllCols>()).cast::<CSiftF2KllCols>();
                    dst.write(kll);
                    dst.cast()
                } else {
                    ptr::null_mut()
                };
                #[cfg(feature = "testing")]
                sift_pg_col::pg_prim::sift_col_test_inval(&*rel);
                r = sift_pg_col::am::index_api::sift_col_rel(rel).cast::<CSiftColRel>();
                let opts = sift_pg_col::am::relation_access::sift_col_options(rel).cast::<u8>();
                let schema = &*(*r).schema.cast::<CSiftColSchema<SiftColDef>>();
                let schema_ncols = schema.ncols() as c_int;
                ctx.indexcxt = (*pg_rel).rd_indexcxt.cast();
                ctx.ncols = if (*r).nscope > 0 { (*r).scope_first } else { schema_ncols };
                ctx.schema_ncols = schema_ncols;
                ctx.nscope = (*r).nscope;
                ctx.scope_time_leaf = if (*r).nscope > 0 {
                    sift_pg_col::scope::tramps::sift_scope_time_leaf(schema.cols().as_ptr().cast(), ctx.ncols)
                } else {
                    -1
                };
                let ko = &*opts.cast::<ColOptsKeyOrder>();
                ctx.ko_n = ko.ko_n;
                ctx.ko_flags.copy_from_slice(&ko.ko_flags);
                ctx.rel_name = (*(*pg_rel).rd_rel).relname.data.as_ptr();
                ctx.skip_opt = sift_pg_col::am::tramps::sift_col_options_skip_index(rel.as_ref());
                let opts_bytes = opt_slice(opts, pg::VARSIZE_ANY(opts.cast()));
                for k in 0..(ko.ko_n.max(0) as usize).min(ctx.ko_names.len()) {
                    ctx.ko_names[k] = usize::try_from(ko.ko_name[k])
                        .ok()
                        .and_then(|off| opts_bytes.get(off))
                        .map_or(ptr::null(), ptr::from_ref)
                        .cast();
                }
                let ts = sift_pg_col::am::tramps::sift_col_options_time_slice(rel.as_ref());
                let mut kind_u32 = 0u32;
                let terr = sift_epoch_parse(ts, &mut kind_u32, &mut ctx.epoch_mult);
                ctx.epoch_kind = kind_u32 as c_int;
                if !terr.is_null() {
                    sift_pg_col::am::tramps::sift_col_option_error(c"time_slice".as_ptr(), ts, terr);
                }
                if !(*r).shred.is_null() {
                    (crate::host::bindings().root.sift_col_shred_keep_payloads)(
                        (*r).shred.cast::<sift_pg_col::host::types::SiftColShredAdapter>().as_mut(),
                    );
                }
                pg::CurrentMemoryContext = old;
                let n = schema_ncols.max(1) as usize;
                let defs = pg::palloc(n * size_of::<CColDefInfo>()).cast::<CColDefInfo>();
                let is_json = pg::palloc(n * size_of::<bool>()).cast::<bool>();
                let json_flags = opt_slice((*r).json, (*r).natts.max(0) as usize + 1);
                let defs_sl = opt_slice_mut(defs, n);
                let is_json_sl = opt_slice_mut(is_json, n);
                let pg_rel_ref = &*pg_rel;
                for ((dst_def, dst_json), col) in defs_sl.iter_mut().zip(is_json_sl.iter_mut()).zip(schema.cols()) {
                    fill_def_info(Some(pg_rel_ref), col, dst_def);
                    *dst_json = json_flags[col.attno as usize];
                }
                (*out).defs = defs.cast();
                (*out).is_json = is_json;
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` and `f` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_publish_rel(rel: *mut HostRel, f: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: stamps partition spec and publishes `f` onto the columnar relcache entry.
        unsafe {
            let f_rel = f.cast::<CSiftF2Rel>();
            sift_part_spec_stamp((&raw mut (*f_rel).spec).cast());
            let r = sift_pg_col::am::index_api::sift_col_rel(rel).cast::<CSiftColRel>();
            (*r).f2 = f;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `out` must be a valid pointer.
pub(crate) unsafe fn f2r_rel_sizes(out: *mut RootRelSizes) {
    // SAFETY: caller guarantees `out` is valid.
    unsafe {
        (*out).preagg = size_of::<SiftPreaggDecl>();
        (*out).kll = size_of::<CSiftF2KllCols>();
        (*out).identity = size_of::<CSiftPartColIdentity>();
    }
}

/// # Safety
/// `r`, `f`, `vals`, `tid`, `values`, `isnull`, and `out` must be valid pointers; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2r_key_values(
    r: *const c_void,
    f: *const c_void,
    vals: *mut c_void,
    tid: *const c_void,
    values: *const usize,
    isnull: *const bool,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: extracts key column datums into `SiftColValue` slots and packs `tid`.
        unsafe {
            let col_rel = &*r.cast::<CSiftColRel>();
            let f_rel = &*f.cast::<CSiftF2Rel>();
            let schema = &*col_rel.schema.cast::<CSiftColSchema<SiftColDef>>();
            let cols = schema.cols();
            let key_cols = f_rel.key_cols();
            let vals_sl = opt_slice_mut(vals.cast::<SiftColValue>(), key_cols.len());
            let natts = col_rel.natts.max(0) as usize;
            let isnull_sl = opt_slice(isnull, natts);
            let values_sl = opt_slice(values, natts);
            let names_sl = opt_slice(col_rel.name, natts + 1);
            for (dst, &key_col) in vals_sl.iter_mut().zip(key_cols) {
                let d = &cols[usize::from(key_col)];
                let att = d.attno as usize;
                *dst = SiftColValue::new_zeroed();
                dst.isnull = isnull_sl[att - 1];
                if !dst.isnull {
                    (crate::host::bindings().root.sift_col_datum_values)(d, values_sl[att - 1], names_sl[att], dst);
                }
            }
            *out = pack_tid(&*tid.cast::<CItemPointerData>());
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `cx`, `values`, `key`, and `out` must be valid pointers (`cached` may be null); `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2r_root_key(
    cx: *mut HostMemCtx,
    values: *const usize,
    att: i32,
    cached: *mut c_void,
    key: *const c_char,
    len: u32,
    out: *mut RootJsonKey,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: detoasts jsonb datum in `cx` if uncached and checks container for `key`.
        unsafe {
            let old = pg::CurrentMemoryContext;
            pg::CurrentMemoryContext = cx.cast();
            let doc = if !cached.is_null() {
                cached.cast::<pg::Jsonb>()
            } else {
                let idx = att as usize;
                let raw = opt_slice(values, idx + 1)[idx];
                pg::pg_detoast_datum(raw as *mut pg::varlena).cast::<pg::Jsonb>()
            };
            let mut jk = pg::JsonbValue {
                type_: pg::jbvType(JBV_STRING),
                val: pg::JsonbValue__bindgen_ty_1 {
                    string: pg::JsonbValue__bindgen_ty_1__bindgen_ty_1 { len: len as c_int, val: key.cast_mut() },
                },
            };
            let root_hdr = (*doc).root.header;
            let root_is_object = (root_hdr & (pg::JB_FOBJECT as u32)) != 0;
            (*out).doc = doc;
            (*out).found = !root_is_object
                && !pg::findJsonbValueFromContainer(
                    &raw mut (*doc).root,
                    (pg::JB_FOBJECT | pg::JB_FARRAY) as u32,
                    &mut jk,
                )
                .is_null();
            pg::CurrentMemoryContext = old;
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel`, `f`, `rowcxt`, `tid`, `values`, `isnull`, and `out` must be valid pointers; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2r_make_row(
    rel: *mut HostRel,
    f: *mut c_void,
    rowcxt: *mut HostMemCtx,
    tid: *const c_void,
    values: *const usize,
    isnull: *const bool,
    writing: bool,
    out: *mut RootMakeRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: detoasts varlena datums in `rowcxt`, builds `SiftColRow`, and populates `RootMakeRow`.
        unsafe {
            let old = pg::CurrentMemoryContext;
            pg::CurrentMemoryContext = rowcxt.cast();
            let desc = (*rel.cast::<pg::RelationData>()).rd_att;
            let natts = (*desc).natts as usize;
            let detoasted = pg::palloc(natts.max(1) * size_of::<usize>()).cast::<usize>();
            #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
            let mut det = 0u64;
            #[cfg(feature = "testing")]
            let key_att = {
                let f_rel = &*f.cast::<CSiftF2Rel>();
                let col_rel = sift_pg_col::am::index_api::sift_col_rel(rel).cast::<CSiftColRel>();
                let cols = (*(*col_rel).schema.cast::<CSiftColSchema<SiftColDef>>()).cols();
                let mut arr = [false; INDEX_KEYS_CAP];
                if writing {
                    for &kc in f_rel.key_cols() {
                        arr[(cols[usize::from(kc)].attno - 1) as usize] = true;
                    }
                }
                arr
            };
            #[cfg(not(feature = "testing"))]
            let _ = (f, writing);
            let src_vals = opt_slice(values, natts);
            let src_null = opt_slice(isnull, natts);
            let det_vals = opt_slice_mut(detoasted, natts);
            for a in 0..natts {
                let v = src_vals[a];
                det_vals[a] = v;
                if !src_null[a] && (*pg::TupleDescAttr(desc, a)).attlen == -1 {
                    let vp = v as *const c_void;
                    if pg::VARATT_IS_EXTERNAL(vp) || (*vp.cast::<u8>() & 0x03) == 0x02 {
                        #[cfg(feature = "testing")]
                        if writing && !key_att[a] {
                            det += 1;
                        }
                        det_vals[a] = pg::pg_detoast_datum(v as *mut pg::varlena) as usize;
                    }
                }
            }
            pg::CurrentMemoryContext = old;
            let mut row = SiftColRow {
                tid: sift_host::sys_root_col_wire_types::ItemPointerData { blk_hi: 0, blk_lo: 0, off: 0 },
                ncols: 0,
                val: ptr::null_mut(),
                elem: ptr::null_mut(),
            };
            let col_rel = sift_pg_col::am::index_api::sift_col_rel(rel).cast::<CSiftColRel>();
            sift_col_make_row(col_rel, tid.cast(), detoasted, isnull, &mut row, rowcxt);
            let r_ref = &*sift_pg_col::am::index_api::sift_col_rel(rel).cast::<CSiftColRel>();
            let r_natts = r_ref.natts.max(0) as usize;
            let r_json = opt_slice(r_ref.json, r_natts + 1);
            let r_attlen = opt_slice(r_ref.attlen, r_natts + 1);
            let r_first = opt_slice(r_ref.first, r_natts + 1);
            let row_vals = opt_slice_mut(row.val, row.ncols.max(0) as usize);
            for a in 1..=r_natts {
                if !r_json[a] && !src_null[a - 1] && r_attlen[a] == -1 {
                    let v = &mut row_vals[r_first[a] as usize];
                    if v.overflow {
                        let ptr = det_vals[a - 1] as *const c_void;
                        v.xp = ptr.cast();
                        v.xplen = pg::VARSIZE_ANY(ptr) as u32;
                    }
                }
            }
            (*out).tid = pack_tid(&*tid.cast::<CItemPointerData>());
            (*out).det = det;
            (*out).no_roots = (&raw const sift_pg_col::shred::abi::sift_test_no_roots).read();
            (*out).detoasted = detoasted.cast();
            (*out).schema = r_ref.schema.cast();
            (*out).vals = row.val.cast();
            (*out).elems = row.elem.cast();
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel` and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_bounds_spec(rel: *mut HostRel, out: *mut RootBoundsSpec, err: *mut SiftErrBuf) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: reads `CSiftF2Rel` partition spec bounds and key signature.
        unsafe {
            let f = sift_f2_rel(rel);
            (*out).f = f.cast();
            (*out).nsort = (*f).spec.nsort;
            (*out).first_time = (*f).spec.time_cols[0];
            (*out).second_time = (*f).spec.time_cols[1];
            if (*f).spec.nsort > 0 {
                (*out).key_sig = sift_f2_spec_key_sig(&(*f).spec);
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel`, `val`, `out`, and relevant tuple/values pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f2r_time_value(
    rel: *mut HostRel,
    heap: *mut HostRel,
    tup: *mut pg::HeapTupleData,
    values: *const usize,
    isnull: *const bool,
    val: *mut u8,
    col: i32,
    from_tuple: bool,
    out: *mut RootTimeValue,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: extracts time column datum from either heap tuple or values array.
        unsafe {
            let r = &*sift_pg_col::am::index_api::sift_col_rel(rel).cast::<CSiftColRel>();
            let schema = &*r.schema.cast::<CSiftColSchema<SiftColDef>>();
            let r_json = opt_slice(r.json, r.natts.max(0) as usize + 1);
            let mut attno = 0i16;
            if col >= 0 && (col as usize) < schema.ncols() {
                let a = schema.cols()[col as usize].attno;
                if a > 0 && !r_json[a as usize] {
                    attno = a;
                }
            }
            if attno > 0 {
                let att_idx = (attno - 1) as usize;
                let mut dv = 0usize;
                let mut dn = false;
                if from_tuple {
                    let indkey_vec = &(*(*rel.cast::<pg::RelationData>()).rd_index).indkey;
                    let ha = indkey_vec.values.as_slice(indkey_vec.dim1.max(0) as usize)[att_idx];
                    (*out).expression = ha == 0;
                    if !(*out).expression {
                        let descr = (*heap.cast::<pg::RelationData>()).rd_att;
                        dv = pg::heap_getattr(tup, c_int::from(ha), descr, &mut dn) as usize;
                    }
                } else {
                    dn = opt_slice(isnull, att_idx + 1)[att_idx];
                    dv = opt_slice(values, att_idx + 1)[att_idx];
                }
                if !(*out).expression {
                    let val = val.cast::<SiftColValue>();
                    let mut v = SiftColValue::new_zeroed();
                    v.isnull = dn;
                    val.write(v);
                    if !dn {
                        let r2 = &*sift_pg_col::am::index_api::sift_col_rel(rel).cast::<CSiftColRel>();
                        let sc2 = &*r2.schema.cast::<CSiftColSchema<SiftColDef>>();
                        let names = opt_slice(r2.name, r2.natts.max(0) as usize + 1);
                        (crate::host::bindings().root.sift_col_datum_values)(
                            &sc2.cols()[col as usize],
                            dv,
                            names[attno as usize],
                            val,
                        );
                    }
                    (*out).found = true;
                }
            }
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}

/// # Safety
/// `rel`, `f`, `tid`, and `out` must be valid pointers; `err` valid or null.
pub(crate) unsafe fn f2r_stage_row(
    rel: *mut HostRel,
    f: *const c_void,
    tid: *const c_void,
    out: *mut RootStageRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = guard(|| {
        // SAFETY: `sift_stage_get` may flush and drop the relcache entry, so re-fetch `sift_col_rel` afterwards.
        unsafe {
            let f_rel = &*f.cast::<CSiftF2Rel>();
            let stage = sift_stage_get(&*rel, &f_rel.spec);
            let r = sift_pg_col::am::index_api::sift_col_rel(rel).cast::<CSiftColRel>();
            let rowcxt = sift_pg_col::am::index_api::sift_col_rel_rowcxt(r.as_mut());
            (*out).stage = stage.cast();
            (*out).r = r.cast();
            (*out).rowcxt = rowcxt;
            (*out).source = (*stage.cast::<CTxnStage>()).row_source;
            (*out).tid = pack_tid(&*tid.cast::<CItemPointerData>());
        }
    })
    .map_err(SiftError::from);
    // SAFETY: caller guarantees `err` is valid or null.
    super::write_status(unsafe { err.as_mut() }, res)
}
