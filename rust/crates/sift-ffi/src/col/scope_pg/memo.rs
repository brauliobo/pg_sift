//! Port of `postgres/am/scope/memo.c` to Rust (`sift-ffi::col::scope_pg::memo`).

use super::{RELATION_RELATION_ID, ScopeSpecsRaw};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering;
use sift_abi::ffi::CSiftColDef;
use sift_abi::pg::INVALID_OID;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f1_store::abi_consts::SIFT_COL_FORMAT_PRESENCE;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::abi::shared_types::CSiftColSchema;
use sift_pg_base::cstr::cstr_lossy;
use sift_pg_base::guard::{opt_slice, opt_slice_mut, write_error};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::mcxt::PgMcxtGuard;
use sift_pg_base::pg::pg_try_eb;
use sift_pg_base::sys::pg::{
    self, AttrNumber, CommandCounterIncrement, Datum, DefElem, ItemPointerData, List, LockTuple, Natts_pg_class, Node,
    Relation, RelationData, ReleaseSysCache, RowExclusiveLock, SearchSysCache1, SysCacheGetAttr, SysCacheIdentifier,
    UnlockTuple, defGetString, get_attnum, get_atttype, heap_freetuple, heap_modify_tuple, index_open,
    index_reloptions, lappend, makeDefElem, makeString, pstrdup, table_close, table_open, transformRelOptions,
    untransformRelOptions,
};
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_col::common::SIFT_SCOPE_JOURNALS;
use sift_pg_col::host::types::{SiftConnSpecC, SiftConnSpecsC};
use sift_pg_f1::abi::bm::SiftConnStampC;
use sift_pg_f1::scope::fill::ScopeSrcC;
use sift_pg_f1::store::ops::CSiftDirChange;

const ACCESS_SHARE_LOCK: c_int = 1;
const SIFT_CONN_OK: c_int = 0;
const INPLACE_UPDATE_TUPLE_LOCK: c_int = 7;

#[repr(C)]
struct F1RelHead {
    nconn: c_int,
    conn_found: [c_int; 8],
}

unsafe extern "C" {
    fn sift_pg_raise_status(frame: *mut c_void, st: SiftStatus, err: *const SiftErrBuf) -> !;
}

#[inline]
fn option_holds(options: Datum, name: *const c_char, value: *const c_char) -> bool {
    // SAFETY: `options` is 0 or a PG `text[]` reloptions datum; `name`/`value` are NUL-terminated.
    unsafe {
        let want_name = CStr::from_ptr(name);
        for d in PgListRef::<DefElem>::from_raw(untransformRelOptions(options)).iter().flatten() {
            if CStr::from_ptr((*d.as_ptr()).defname) == want_name {
                return !value.is_null() && CStr::from_ptr(defGetString(d.as_ptr())) == CStr::from_ptr(value);
            }
        }
        value.is_null()
    }
}

fn write_options(index: Relation, defs: *mut List, reset: bool, validate: bool) {
    // SAFETY: Runs on a PG backend thread inside a catalog-modifying statement.
    unsafe {
        let pgclass = table_open(RELATION_RELATION_ID, RowExclusiveLock as c_int);
        sift_pg_runtime::crt::catalog_callbacks::sift_catalog_write_guard(c"an index option".as_ptr());
        CommandCounterIncrement();
        let relid = (*index).rd_id;
        let tuple = SearchSysCache1(SysCacheIdentifier::RELOID, relid as usize);
        if tuple.is_null() {
            let mut eb = SiftErrBuf::default();
            let err = SiftError::invariant(format!("sift_col: no pg_class row for index {relid}"));
            let st = write_error(&mut eb, &err);
            sift_pg_raise_status(ptr::null_mut(), st, &raw const eb);
        }
        let mut otid: ItemPointerData = (*tuple).t_self;
        LockTuple(pgclass, &raw mut otid, INPLACE_UPDATE_TUPLE_LOCK);
        let mut isnull = false;
        let old = SysCacheGetAttr(
            SysCacheIdentifier::RELOID,
            tuple,
            pg::Anum_pg_class_reloptions as AttrNumber,
            &raw mut isnull,
        );
        let old_d = if isnull { 0 } else { old };
        let mut todo: *mut List = ptr::null_mut();
        for def in PgListRef::<DefElem>::from_raw(defs).iter().flatten() {
            let want = if reset { ptr::null() } else { defGetString(def.as_ptr()) };
            if !option_holds(old_d, (*def.as_ptr()).defname, want) {
                todo = lappend(todo, def.as_ptr().cast());
            }
        }
        if !todo.is_null() {
            #[cfg(feature = "pg17")]
            let validnsps = ptr::null_mut();
            #[cfg(not(feature = "pg17"))]
            let validnsps = ptr::null();
            let newopts = transformRelOptions(old_d, todo, ptr::null(), validnsps, false, reset);
            if validate {
                let amopts = (*(*index).rd_indam).amoptions;
                let _ = index_reloptions(amopts, newopts, true);
            }
            let natts = Natts_pg_class as usize;
            let mut values = [0usize; 64];
            let mut nulls = [false; 64];
            let mut repl = [false; 64];
            let idx = (pg::Anum_pg_class_reloptions - 1) as usize;
            debug_assert!(natts <= values.len() && idx < natts);
            values[idx] = newopts;
            nulls[idx] = newopts == 0;
            repl[idx] = true;
            let newtuple = heap_modify_tuple(tuple, (*pgclass).rd_att, values.as_ptr(), nulls.as_ptr(), repl.as_ptr());
            sift_pg_runtime::crt::catalog_callbacks::sift_cat_update(pgclass.cast(), newtuple.cast());
            heap_freetuple(newtuple);
        }
        UnlockTuple(pgclass, &raw mut otid, INPLACE_UPDATE_TUPLE_LOCK);
        ReleaseSysCache(tuple);
        table_close(pgclass, RowExclusiveLock as c_int);
        if !todo.is_null() {
            CommandCounterIncrement();
            sift_pg_runtime::maint::core::sift_maint_options_written(index.cast::<HostRel>().as_ref());
        }
    }
}

unsafe extern "C" fn r3_lower_dir_fn(
    m: *mut sift_abi::handles::SiftMetaPageData,
    d: *mut sift_abi::handles::SiftDirectoryData,
    _e: *mut c_void,
    a: *mut c_void,
) {
    // SAFETY: `m`, `d`, and `a` are live directory/meta/stamps pointers passed by `sift_dir_update`.
    unsafe {
        if let (Some(m), Some(d)) = (m.as_mut(), d.as_mut())
            && !a.is_null()
        {
            sift_pg_f1::scope::floor_sample::sift_rs_scope_floor_lower_cb(m, d, &*a.cast());
        }
    }
}

unsafe extern "C" fn r3_put_dir_fn(
    m: *mut sift_abi::handles::SiftMetaPageData,
    _d: *mut sift_abi::handles::SiftDirectoryData,
    _e: *mut c_void,
    a: *mut c_void,
) {
    // SAFETY: `m` and `a` are live meta/stamps pointers passed by `sift_dir_update`.
    unsafe {
        if let Some(m) = m.as_mut()
            && !a.is_null()
        {
            sift_pg_f1::scope::floor_sample::sift_rs_scope_floor_put_cb(m, &*a.cast());
        }
    }
}

macro_rules! memo_c_exports {
    ($($name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;)*) => {
        $(
            #[unsafe(no_mangle)]
            #[allow(unused_braces, unused_unsafe)]
            pub extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller upholds PostgreSQL FFI contract.
                unsafe { $body }
            }
        )*
    };
}

memo_c_exports! {
    sift_col_set_option(index: Relation, name: *const c_char, value: *const c_char) -> () => {
        let arg = if value.is_null() { ptr::null_mut() } else { makeString(pstrdup(value)).cast::<Node>() };
        let def = makeDefElem(name.cast_mut(), arg, -1);
        let list = lappend(ptr::null_mut(), def.cast());
        write_options(index, list, value.is_null(), true);
    };
    sift_col_set_options(index: Relation, defs: *mut List) -> () => {
        write_options(index, defs, false, false);
    };
    sift_pg_f1_col_set_option(p: *mut c_void, name: *mut c_void, value: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || sift_col_set_option(p.cast(), name.cast(), value.cast()))
    };
    sift_pg_f1_scope_info(
        p: *mut c_void, mcxt: *mut c_void, out_result: *mut u64, out_num: *mut i64,
        out_ptr2: *mut *mut c_void, out_ptr3: *mut *mut c_void, out_value: *mut u64, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let idx = p.cast::<HostRel>();
            if !sift_pg_col::am::index_api::sift_col_is_index(idx) {
                *out_result = 0;
                return;
            }
            let sp = sift_pg_agg_plan::plan::pb::exports::sift_scope_specs(&*idx).cast::<ScopeSpecsRaw>();
            if sp.is_null() {
                *out_result = 0;
                return;
            }
            *out_num = i64::from((*sp).n);
            *out_ptr2 = sp.cast();
            *out_ptr3 = sift_pg_col::am::index_api::sift_col_rel_private(idx, mcxt.cast());
            *out_value = u64::from((*(*p.cast::<RelationData>()).rd_index).indrelid);
            *out_result = 1;
        })
    };
    sift_pg_f1_scope_relation(
        p: *mut c_void, specs: *mut c_void, num: i64, src0: *mut c_void, num2: i64,
        rel_p: *mut c_void, heap: *mut c_void, mcxt: *mut c_void,
        out_result: *mut u64, out_num: *mut i64, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out_num = num;
            let sp = (*specs.cast::<ScopeSpecsRaw>()).s[num as usize];
            let src = &mut *src0.cast::<ScopeSrcC>();
            if num2 == 0 {
                let r = &*rel_p.cast::<CSiftColRel>();
                src.btree = sift_pg_col::scope::tramps::sift_scope_relation_index(
                    heap.cast::<HostRel>().as_ref(),
                    p.cast::<HostRel>().as_ref(),
                    sp.cast::<sift_abi::handles::SiftScopeSpec>().as_ref(),
                    Some(&mut src.rel),
                    Some(&mut src.a),
                    Some(&mut src.b),
                );
                {
                    let _sw = PgMcxtGuard::switch(mcxt.cast());
                    src.km = sift_pg_agg_plan::plan::scope::keymap::sift_keymap_open(src.rel.cast(), src.b, true);
                    src.kma = sift_pg_agg_plan::plan::scope::keymap::sift_keymap_transient(
                        src.rel.as_ref(),
                        src.a,
                    );
                }
                let schema = &*r.schema.cast::<CSiftColSchema<CSiftColDef>>();
                let leaf = r.scope_leaf[num as usize] as usize;
                let attno = schema.cols()[leaf].attno as usize;
                *out_num = i64::from(opt_slice(r.first, r.natts.max(0) as usize + 1)[attno]);
                *out_result = if !(*sp).joined.is_null() { 3 } else { 1 };
            } else {
                src.btree = sift_pg_col::scope::tramps::sift_scope_hop_index(
                    heap.cast::<HostRel>().as_ref(),
                    p.cast::<HostRel>().as_ref(),
                    sp.cast::<sift_abi::handles::SiftScopeSpec>().as_ref(),
                    num2 as c_int,
                    Some(&mut src.rel),
                    Some(&mut src.a),
                    Some(&mut src.b),
                );
                *out_result = 0;
            }
        })
    };
    sift_pg_f1_scope_config(p: *mut c_void, nj_out: *mut c_void, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let sp = &*sift_pg_agg_plan::plan::pb::exports::sift_scope_specs(&*p.cast::<HostRel>()).cast::<ScopeSpecsRaw>();
            let n = sp.n.max(0) as usize;
            for (dst, &s) in opt_slice_mut(nj_out.cast::<c_int>(), n).iter_mut().zip(&sp.s[..n]) {
                *dst = if !(*s).joined.is_null() { SIFT_SCOPE_JOURNALS as c_int } else { 1 };
            }
            *out_result = sp.n as u64;
        })
    };
    sift_pg_f1_scope_count(p: *mut c_void, heap: *mut c_void, out_result: *mut u64, out_num: *mut i64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let idx = p.cast::<HostRel>();
            let n = if sift_pg_col::am::index_api::sift_col_is_index(idx) {
                let sp = sift_pg_agg_plan::plan::pb::exports::sift_scope_specs(&*idx).cast::<ScopeSpecsRaw>();
                if sp.is_null() { 0 } else { i64::from((*sp).n) }
            } else {
                0
            };
            *out_num = n;
            *out_result = u64::from(pg::RelationGetNumberOfBlocksInFork(heap.cast(), pg::ForkNumber::MAIN_FORKNUM));
        })
    };
    sift_pg_f1_scope_attribute(p: *mut c_void, heap: *mut c_void, scope: i64, out_result: *mut u64, out_num: *mut i64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let sp = &*sift_pg_agg_plan::plan::pb::exports::sift_scope_specs(&*p.cast::<HostRel>()).cast::<ScopeSpecsRaw>();
            let relid = (*heap.cast::<RelationData>()).rd_id;
            let att = get_attnum(relid, (*sp.s[scope as usize]).fk);
            *out_num = i64::from(att);
            *out_result = u64::from(get_atttype(relid, att));
        })
    };
    sift_pg_f1_scope_journal(
        p: *mut c_void, scope: i64, value: u64, value2: u64, ratio: f64, se: f64,
        num: i64, run_blocks: u64, nblocks: u64, out_value: *mut u64, out_value2: *mut u64, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out_value = value;
            *out_value2 = value2;
            let sp = &*(*sift_pg_agg_plan::plan::pb::exports::sift_scope_specs(&*p.cast::<HostRel>()).cast::<ScopeSpecsRaw>()).s[scope as usize];
            let sigmas = f64::from_bits(value);
            let rows = f64::from_bits(value2);
            if ratio - sigmas * se > sp.max_multiplicity {
                let scaled = (rows / ((num as f64) * f64::from(run_blocks as u32)) * f64::from(nblocks as u32)) as u64;
                let est = (ratio * (scaled as f64)) as u64;
                sift_pg_f1::build::pg::ops::sift_scope_refuse(PgRef::from_raw(sp.key_name), sp.max_multiplicity, est, scaled, true, 0.0, 0.0);
            }
        })
    };
    sift_pg_f1_scope_limit_error(max_entries: u64, _p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        let e = SiftError::limit(
            format!("the rows of a batch expand to more than {} scope entries", max_entries as u32),
            "Declare the scope with fewer keys for each member, or build the index on partitions of the table.",
        )
        .with_detail("Each row has an entry for every scope key of its member.");
        write_error(&mut *err, &e)
    };
    sift_pg_f1_scope_index_error(p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        let rd = (*p.cast::<RelationData>()).rd_rel;
        let name = cstr_lossy((*rd).relname.data.as_ptr());
        let minor = sift_pg_col::settings::sift_col_format_minor.load(Ordering::Relaxed);
        let e = SiftError::unsupported(
            format!("sift_col index \"{name}\" has a scope, which sift.col_format_minor {minor} cannot write"),
            "Build it at the normal setting, or build the index without the scope, which an older library reads.",
        )
        .with_detail(format!(
            "A scope needs the units cut by key, written at sift.col_format_minor {SIFT_COL_FORMAT_PRESENCE} or more, and a release before 5.0 cannot read it."
        ));
        write_error(&mut *err, &e)
    };
    sift_pg_f1_keymap_collect_begin(p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || sift_pg_agg_plan::plan::scope::keymap::sift_keymap_collect_begin(p.cast()))
    };
    sift_pg_f1_keymap_collect_end(p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let _ = sift_pg_agg_plan::plan::scope::keymap::sift_keymap_collect_end(p.cast(), false);
        })
    };
    sift_pg_f1_keymap_code(km: *mut c_void, datum: u64, out_result: *mut u64, out_num: *mut i64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out_result = u64::from(sift_pg_agg_plan::plan::scope::keymap::sift_keymap_code(
                km.cast::<CSiftKeyMap>().as_mut(),
                datum as usize,
                out_num.as_mut(),
            ));
        })
    };
    sift_pg_f1_keymap_typid(km: *mut c_void, out_result: *mut u64) -> () => {
        *out_result = u64::from(sift_pg_agg_plan::plan::scope::keymap::sift_keymap_typid(km.cast::<CSiftKeyMap>().as_ref()));
    };
    sift_pg_f1_keymap_collation(pr: *mut c_void, out_result: *mut u64) -> () => {
        *out_result = u64::from(sift_pg_agg_plan::plan::scope::keymap::sift_keymap_collation(pr.cast::<CSiftKeyMap>().as_ref()));
    };
    sift_pg_f1_keymap_datum(p: *mut c_void, num: i64, out_result: *mut u64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out_result = sift_pg_agg_plan::plan::scope::keymap::sift_keymap_datum(p.cast::<CSiftKeyMap>().as_ref(), num) as u64;
        })
    };
    sift_pg_f1_lower_directory(p: *mut c_void, mine: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let chg = CSiftDirChange { fn_cb: Some(r3_lower_dir_fn), arg: NonNull::new(mine), ..CSiftDirChange::default() };
            sift_pg_f1::store::abi::sift_dir_update(p.cast(), &raw const chg);
        })
    };
    sift_pg_f1_put_directory(p: *mut c_void, fs: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let chg = CSiftDirChange { fn_cb: Some(r3_put_dir_fn), arg: NonNull::new(fs), ..CSiftDirChange::default() };
            sift_pg_f1::store::abi::sift_dir_update(p.cast(), &raw const chg);
        })
    };
    sift_pg_f1_keymap_type(typid: u64, datum: u64, out_result: *mut u64, out_num: *mut i64, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            if !sift_pg_agg_plan::plan::scope::col_keys::sift_keymap_type(typid as u32) {
                *out_result = 0;
            } else {
                *out_num = sift_pg_agg_plan::plan::scope::keymap::sift_member_hash(typid as u32, datum as usize) as i64;
                *out_result = 1;
            }
        })
    };
    sift_pg_f1_col_is_index(
        p: *mut c_void, mcxt: *mut c_void, out_result: *mut u64,
        out_ptr2: *mut *mut c_void, out_ptr3: *mut *mut c_void, out_value: *mut u64, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let idx = p.cast::<HostRel>();
            let rel = if sift_pg_col::am::index_api::sift_col_is_index(idx) {
                sift_pg_col::am::index_api::sift_col_rel(idx).cast::<CSiftColRel>()
            } else {
                ptr::null_mut()
            };
            if rel.is_null() || (*rel).f1.is_null() || (*(*rel).f1.cast::<F1RelHead>()).nconn == 0 {
                *out_result = 0;
                return;
            }
            let priv_rel = sift_pg_col::am::index_api::sift_col_rel_private(idx, mcxt.cast()).cast::<CSiftColRel>();
            *out_ptr2 = priv_rel.cast();
            *out_ptr3 = sift_pg_f1::conn::pg::io::sift_conn_specs(idx.as_ref()).cast();
            *out_value = u64::from((*(*p.cast::<RelationData>()).rd_index).indrelid);
            *out_result = (*(*priv_rel).f1.cast::<F1RelHead>()).nconn as u64;
        })
    };
    sift_pg_f1_conn_index_column(
        p: *mut c_void, p2: *mut c_void, rel_p: *mut c_void, specs: *mut c_void, num: i64,
        out_result: *mut u64, out_ptr3: *mut *mut c_void, out_num2: *mut i64,
        out_num: *mut i64, out_num3: *mut i64, out_value: *mut f64, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out_num = num;
            let (heap, index) = (p.cast::<HostRel>(), p2.cast::<HostRel>());
            let r = &*rel_p.cast::<CSiftColRel>();
            let s = &*(*specs.cast::<SiftConnSpecsC>()).c[num as usize].cast::<SiftConnSpecC>();
            let att = get_attnum((*p.cast::<RelationData>()).rd_id, s.fk);
            let a = sift_pg_f1::conn::pg::io::sift_conn_index_column(index.as_ref(), att) as usize;
            let mut parent: *mut HostRel = ptr::null_mut();
            let pidx = sift_pg_col::am::index_api::sift_conn_route_serving(
                heap.as_ref(),
                index.as_ref(),
                Some(&*ptr::from_ref(s).cast()),
                Some(&mut parent),
            );
            *out_ptr3 = parent.cast();
            *out_num2 = i64::from((*r.f1.cast::<F1RelHead>()).conn_found[num as usize]);
            *out_num = i64::from(opt_slice(r.first, r.natts.max(0) as usize + 1)[a]);
            if pidx != INVALID_OID {
                *out_num3 = i64::from(get_attnum((*parent.cast::<RelationData>()).rd_id, s.parent_key));
                *out_value = sift_pg_f1::conn::pg::fill::sift_conn_rows_of(parent.as_ref());
            }
            *out_result = u64::from(pidx);
        })
    };
    sift_pg_f1_conn_route_serving(
        p: *mut c_void, heap: *mut c_void, specs: *mut c_void, num: i64, snap: *mut c_void,
        out_result: *mut u64, out_ptr2: *mut *mut c_void, out_ptr3: *mut *mut c_void,
        out_value: *mut u64, out_value2: *mut u64, out_value3: *mut f64, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let index = p.cast::<HostRel>();
            let s = &*(*specs.cast::<SiftConnSpecsC>()).c[num as usize].cast::<SiftConnSpecC>();
            let mut parent: *mut HostRel = ptr::null_mut();
            let pidx = sift_pg_col::am::index_api::sift_conn_route_serving(
                heap.cast::<HostRel>().as_ref(),
                index.as_ref(),
                Some(&*ptr::from_ref(s).cast()),
                Some(&mut parent),
            );
            *out_ptr2 = parent.cast();
            *out_ptr3 = ptr::null_mut();
            *out_result = 0;
            if pidx != INVALID_OID {
                let pi = index_open(pidx, ACCESS_SHARE_LOCK);
                let mut now = SiftConnStampC::default();
                #[cfg(feature = "testing")]
                sift_pg_col::pg_prim::sift_col_test_inval(&*index);
                *out_ptr3 = pi.cast();
                let v = sift_pg_f1::conn::pg::walk::sift_conn_take(
                    parent.as_ref(),
                    pi.cast::<HostRel>().as_ref(),
                    snap.cast::<HostSnap>().as_ref(),
                    Some(&mut now),
                ) == SIFT_CONN_OK;
                *out_value = now.lineage;
                *out_value2 = if v { u64::from(sift_pg_f1::conn::pg::walk::sift_conn_horizon(pi.cast::<HostRel>().as_ref())) } else { 0 };
                *out_value3 = f64::from((*(*pi).rd_rel).reltuples).max(1.0);
                *out_result = u64::from(v);
            }
        })
    };
}
