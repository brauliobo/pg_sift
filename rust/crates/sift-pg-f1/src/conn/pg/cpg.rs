use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::abi::consts::{DEPENDENCY_NORMAL, RELKIND_RELATION, SHARE_LOCK};
use crate::abi::pg_req::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ParallelBuild, RootArgument, RootDescriptor, RootFormat, RootOptions,
};
use crate::bm25::SiftSegEntry;
use crate::build::pg::choices_par::col_final_name_impl;
use crate::col::scope::journal::sift_rs_scope_journal_tagatt;
use crate::col::track::swap::sift_rs_col_swap_origin;
use crate::common::check_host_st;
use crate::conn::SiftConnSpecC;
use crate::conn::decl::sift_conn_integer_type;
use crate::conn::driver::sift_rs_conn_enable;
use crate::conn::pg::io::{
    SiftDependScanC, check_key, conn_children_vec, conn_depend_impl, conn_index_column_impl, conn_rel_info,
    conn_relation_oid_impl, has_sift_index, journal_lineage, journal_make, opt_connect, quote_ident,
};
use crate::dml::open_table::in_context;
use crate::root::am::flush_held_impl;
use crate::root::pg_callbacks::log_build;
use crate::root::pg_callbacks::{NO_LOCK, pg_error, pg_notice, rel_meta_info};
use crate::root::rowkey::sift_col_track_on;
use crate::table::col::api::SiftColDef;
use crate::table::col_am::conn::{
    CSiftConnParent, sift_rs_conn_parents, sift_rs_conn_route_serving, sift_rs_conn_serving_index,
};
use crate::table::col_am::lock::sift_rs_col_drain_writers;
use crate::tomb::tomb::sift_tomb_is_seg;
use crate::wbuf::batches::sift_rs_cwbuf_inserted_since;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::col::SIFT_COLD_FOUND;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel, TableRel};
use sift_pg_base::pg_leaf;
pub(crate) fn parent_relations(
    heap: &HostRel,
    index: &HostRel,
    specs: &crate::conn::SiftConnSpecsC,
) -> Result<(Vec<u32>, Vec<u32>), SiftError> {
    let im = rel_meta_info(index)?;
    let hm = rel_meta_info(heap)?;
    if !im.is_col_index || !hm.is_heap_am {
        pg_error(
            ERRCODE_FEATURE_NOT_SUPPORTED,
            "connect: the index must be a sift_col index on a heap table",
            None,
            Some("Connect a sift_col index of a heap table to a sift_col index of another heap table."),
        )?;
        return Ok((Vec::new(), Vec::new()));
    }
    let mut refs = [CSiftConnParent { table: 0, index: 0, spec: ptr::null() }; 8];
    let mut n = 0i32;
    unsafe { sift_rs_conn_parents(heap, index, ptr::from_ref(specs).cast(), refs.as_mut_ptr(), &mut n)? };
    let cnt = n.max(0) as usize;
    Ok((refs[..cnt].iter().map(|r| r.table).collect(), refs[..cnt].iter().map(|r| r.index).collect()))
}
pub(crate) fn open_parent(index: &HostRel, table_oid: u32, pindex_oid: u32, start: bool) -> Result<(), SiftError> {
    let lock = if start { LockMode::SHARE_UPDATE_EXCLUSIVE } else { LockMode::ACCESS_SHARE };
    let pindex = OpenRel::<IndexRel>::open(pindex_oid, lock)?.locked_to_commit();
    if start {
        let parent = OpenRel::<TableRel>::open(table_oid, LockMode::NO_LOCK)?;
        sift_rs_conn_enable(&parent, &pindex, false, 0).map(|_| ())
    } else {
        conn_depend_impl(index.oid(), pindex.oid())
    }
}
pub(crate) fn drop_parents(index: &HostRel, keep: &[u32]) -> Result<(), SiftError> {
    let child = index.oid();
    let mut stale = Vec::new();
    unsafe {
        SiftDependScanC::each(child, false, |e| {
            if e.deptype == DEPENDENCY_NORMAL && e.subid == 0 && !keep.contains(&e.rel) {
                let rci =
                    pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 4, u32s_0: e.rel, b1: true).try_run()?;
                if rci.b0 {
                    let rsj =
                        pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 4, u32s_0: e.rel, b2: true).try_run()?;
                    if !rsj.b0 {
                        stale.push(e.rel);
                    }
                }
            }
            Ok(())
        })?;
        for old in stale {
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 4, u32s_0: child, u32s_1: old).try_run()?;
        }
    }
    Ok(())
}
pub(crate) fn open_table_of(index: &HostRel) -> Result<OpenRel<TableRel>, SiftError> {
    let im = rel_meta_info(index)?;
    Ok(OpenRel::<TableRel>::open(im.indrelid, LockMode::ACCESS_SHARE)?.locked_to_commit())
}
pub(crate) fn check_index(index: &HostRel, fk_name: &CStr) -> Result<i16, SiftError> {
    let im = rel_meta_info(index)?;
    let ran =
        unsafe { pg_leaf!(RootFormat; i32s_0: 10, u32s_0: im.indrelid, p0: fk_name.as_ptr().cast_mut()).try_run()? };
    conn_index_column_impl(index, ran.i32s_2 as i16)
}
pub(crate) fn connection_keys(
    heap: &HostRel,
    index: &HostRel,
    s: &SiftConnSpecC,
    fk: i16,
    parent_relid: u32,
    parent_key: i16,
) -> Result<Option<(c_int, u32)>, SiftError> {
    unsafe {
        let raf = pg_leaf!(RootFormat; i32s_0: 10, u32s_0: heap.oid(), p0: s.fk).try_run()?;
        if conn_index_column_impl(index, raf.i32s_2 as i16)? != fk
            || conn_relation_oid_impl(
                heap.oid(),
                (!s.parent_schema.is_null()).then(|| CStr::from_ptr(s.parent_schema)),
                CStr::from_ptr(s.parent_table),
                NO_LOCK,
                false,
            )? != parent_relid
        {
            return Ok(None);
        }
        let rap = pg_leaf!(RootFormat; i32s_0: 10, u32s_0: parent_relid, p0: s.parent_key).try_run()?;
        if rap.i32s_2 != i32::from(parent_key) {
            return Ok(None);
        }
        let rd = pg_leaf!(RootOptions; i32s_0: 4, p0: index.as_ptr()).try_run()?;
        let fk_s = sift_pg_base::guard::cstr_or_empty(s.fk);
        let flag_s = format!("{fk_s}#found");
        let mut found_col = -1;
        let ptr: *const SiftColDef = rd.p1.cast();
        for (i, d) in opt_slice(ptr, rd.i32s_3.max(0) as usize).iter().enumerate() {
            if (d.flags & SIFT_COLD_FOUND) != 0 && d.path_bytes() == flag_s.as_bytes() {
                found_col = i as c_int;
                break;
            }
        }
        let mut parent = ptr::null_mut();
        let mut srv = 0u32;
        let r = sift_rs_conn_route_serving(heap, index, ptr::from_ref(s).cast(), &mut parent, &mut srv);
        drop(OpenRel::from_open(parent.cast()));
        r?;
        Ok(Some((found_col, srv)))
    }
}
pub(crate) fn parent_info<'a>(
    heap: &'a HostRel,
    index: &HostRel,
) -> Result<impl Iterator<Item = ParallelBuild> + 'a, SiftError> {
    let im = rel_meta_info(index)?;
    let hm = rel_meta_info(heap)?;
    let ob = opt_connect(index)?.to_bytes();
    let cr = conn_rel_info(None)?;
    unsafe {
        let list = if im.is_col_index && hm.is_heap_am && if ob.is_empty() { cr.b2 } else { ob == b"auto" } {
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 5, p0: heap.as_ptr()).try_run()?.p1
        } else {
            ptr::null_mut()
        };
        Ok(sift_pg_base::pg::ast::list_iter_ptr::<core::ffi::c_void>(list.cast())
            .map(|fk| pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 1, p0: fk)))
    }
}
pub(crate) struct ForeignKeyOutcome {
    pub(crate) say: bool,
    pub(crate) fkatt: i16,
    pub(crate) conname: String,
    pub(crate) spec: Result<SiftConnSpecC, &'static str>,
}
pub(crate) fn inspect_foreign_key(
    heap: &HostRel,
    index: &HostRel,
    fk: ParallelBuild,
) -> Result<ForeignKeyOutcome, SiftError> {
    let (rfk, conname, conkey_slice) = unsafe {
        let rfk = fk.try_run()?;
        if !rfk.b0 {
            return Err(SiftError::invariant(format!("sift_col: no pg_constraint row for {}", rfk.u32s_0)));
        }
        let conkey: *const i16 = rfk.p2.cast();
        (
            rfk,
            sift_pg_base::guard::cstr_or_empty(rfk.p1.cast()).to_owned(),
            opt_slice(conkey, rfk.i32s_3.max(0) as usize),
        )
    };
    let valid = rfk.b1;
    let (confrelid, nkeys, fkatt, key) = (rfk.u32s_1, rfk.i32s_3, rfk.i32s_4 as i16, rfk.i32s_5 as i16);
    let hm = rel_meta_info(heap)?;
    let mut why = None;
    let mut say = false;
    if confrelid == hm.oid {
        why = Some("it references its own table");
    } else {
        let mut inside = false;
        for &att in conkey_slice {
            if conn_index_column_impl(index, att)? != 0 {
                inside = true;
            }
        }
        if !inside {
            why = Some("its columns are not in the index");
        }
    }
    if why.is_none() {
        let parent = OpenRel::<TableRel>::open(confrelid, LockMode::ACCESS_SHARE)?.locked_to_commit();
        let pm = rel_meta_info(&parent)?;
        if pm.relkind as u8 as u32 != RELKIND_RELATION || !pm.is_heap_am {
            why = Some("the referenced table is not a plain heap table");
        } else if !has_sift_index(&parent)? {
            why = Some("the referenced table has no sift_col index");
        }
        if why.is_none() {
            say = true;
            unsafe {
                let rht = pg_leaf!(RootDescriptor; i32s_0: i32::from(fkatt), p0: heap.as_ptr()).try_run()?;
                let rpt = pg_leaf!(RootDescriptor; i32s_0: i32::from(key), p0: parent.as_ptr()).try_run()?;
                let rfm = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0: index.as_ptr()).try_run()?;
                let mut srv = 0u32;
                let mut eb2 = SiftErrBuf::default();
                if nkeys != 1 {
                    why = Some("it has more than one column");
                } else if conn_index_column_impl(index, fkatt)? == 0 {
                    why = Some("its column is not in the index");
                } else if !valid {
                    why = Some("it is not validated");
                } else if !sift_conn_integer_type(rht.u32s_0) {
                    why = Some("its column is not an int2, int4 or int8");
                } else if !sift_conn_integer_type(rpt.u32s_0) {
                    why = Some("the referenced column is not an int2, int4 or int8");
                } else {
                    check_host_st(
                        sift_rs_conn_serving_index(&parent, key, rfm.u32s_0 as u16, &mut srv, &mut eb2),
                        &eb2,
                    )?;
                    if srv == 0 {
                        why = Some(
                            "no sift_col index of the referenced table in the format of this index is ready and tracks the referenced column",
                        );
                    }
                }
            }
        }
        if why.is_none() {
            let fk = crate::col::pg_prim::sift_cpg_get_attname(hm.oid, fkatt)?;
            let parent_key = crate::col::pg_prim::sift_cpg_get_attname(pm.oid, key)?;
            let parent_schema = if pm.nsp == hm.nsp {
                ptr::null_mut()
            } else {
                match crate::conn::pg::io::namespace_name(pm.nsp)? {
                    Some(ns) => sift_pg_base::pg::pstrdup_bytes_in_checked(core::ptr::null_mut(), (&ns).to_bytes())?,
                    None => ptr::null_mut(),
                }
            };
            let spec = SiftConnSpecC {
                fk: sift_pg_base::pg::pstrdup_bytes_in_checked(ptr::null_mut(), fk.as_bytes())?,
                parent_schema,
                parent_table: sift_pg_base::pg::pstrdup_bytes_in_checked(core::ptr::null_mut(), (pm.name).to_bytes())?,
                parent_key: sift_pg_base::pg::pstrdup_bytes_in_checked(ptr::null_mut(), parent_key.as_bytes())?,
            };
            return Ok(ForeignKeyOutcome { say, fkatt, conname, spec: Ok(spec) });
        }
    }
    let reason = why.ok_or_else(|| SiftError::invariant("missing connection refusal"))?;
    Ok(ForeignKeyOutcome { say, fkatt, conname, spec: Err(reason) })
}
pub(crate) fn log_connection(index: &HostRel, cnm: &str, why: &str, notice: bool) -> Result<(), SiftError> {
    let inm = col_final_name_impl(index)?;
    let inm = inm.to_str().unwrap_or("");
    let msg = format!("sift_col index \"{inm}\": foreign key \"{cnm}\" is not connected: {why}");
    if notice {
        pg_notice(&msg, None, None)?;
    } else {
        log_build(false, &msg)?;
    }
    Ok(())
}
pub(crate) fn explain_connection(index: &HostRel, cnm: &str, s: &SiftConnSpecC) -> Result<(), SiftError> {
    let inm = col_final_name_impl(index)?;
    let inm = inm.to_str().unwrap_or("");
    let q = |p: *const c_char| -> Result<&str, SiftError> {
        let cs = if p.is_null() { c"" } else { unsafe { CStr::from_ptr(p) } };
        quote_ident(cs)
    };
    let (qpt, qpk) = (q(s.parent_table)?, q(s.parent_key)?);
    pg_notice(
        &format!("sift_col index \"{inm}\" connected to {qpt}({qpk}) through foreign key \"{cnm}\""),
        None,
        Some("connect = 'off' on the index turns it off."),
    )
}
pub(crate) fn set_connect_option(index: &HostRel, val: &CStr) -> Result<(), SiftError> {
    let dup = sift_pg_base::pg::pstrdup_bytes_in_checked(core::ptr::null_mut(), (&val).to_bytes())?;
    let _r = unsafe {
        pg_leaf!(RootFormat; i32s_0: 16, p0: index.as_ptr(), p2: c"connect".as_ptr().cast_mut(), p3: dup).try_run()?
    };
    Ok(())
}
pub(crate) fn check_key_for_enable(heap: &HostRel, index: &HostRel, tag_att: i16) -> Result<(bool, bool), SiftError> {
    check_key(heap, index)?;
    let ch = conn_children_vec(index.oid())?;
    let _ = journal_lineage(index)?;
    let cr = conn_rel_info(Some(index))?;
    Ok((!ch.is_empty(), tag_att == 0 || cr.i32s_3 != 0))
}
pub(crate) fn create_journal(
    heap: &HostRel,
    index: &HostRel,
    read_after: bool,
    tag_att: i16,
) -> Result<u64, SiftError> {
    let mut eb2 = SiftErrBuf::default();
    let trim = unsafe {
        check_host_st(sift_rs_col_drain_writers(heap.oid(), SHARE_LOCK, &mut eb2), &eb2)?;
        let _rlk = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 0, u32s_0: heap.oid()).try_run()?;
        if read_after {
            let snap = sift_pg_base::pg::RegisteredSnap::latest()?;
            let mut rsi = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 5, p0: snap.as_ptr());
            rsi.try_call()?;
            rsi.u32s_0
        } else {
            0
        }
    };
    in_context(index, || journal_make(index, trim, tag_att))
}
pub(crate) fn directory_snapshot(index: &HostRel) -> Result<crate::store::ops::Directory, SiftError> {
    in_context(index, || {
        flush_held_impl()?;
        crate::store::ops::Directory::read(index)
    })
}
pub(crate) fn init_fill_srf(fcinfo: &sift_abi::HostCallInfo) -> Result<(), SiftError> {
    let _r = unsafe { pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo.as_ptr(), b5: true).try_run()? };
    Ok(())
}
pub(crate) fn put_fill_srf_row(
    fcinfo: &sift_abi::HostCallInfo,
    conn_idx: i32,
    segments: i64,
    filled: i64,
) -> Result<(), SiftError> {
    let mut r = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 1, p0: fcinfo.as_ptr(), i32s_3: conn_idx, i64s_0: segments, i64s_1: filled);
    unsafe { r.try_call() }
}
pub(crate) fn set_stamp_horizon(stamp: &mut crate::abi::bm::SiftConnStampC, hz: u32) -> Result<(), SiftError> {
    let _r = unsafe {
        pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 2, p0: ptr::from_mut(stamp), u32s_0: hz).try_run()?
    };
    Ok(())
}
pub(crate) fn track_segment_inserted(index: &HostRel, e: &SiftSegEntry, xmin: u32) -> Result<u64, SiftError> {
    let seg = ptr::from_ref(e);
    if sift_tomb_is_seg(&(*e).into()) {
        return Ok(0);
    }
    unsafe {
        if e.kind == SIFT_SEG_IMMUTABLE {
            let rx = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 4, p0: seg.cast_mut()).try_run()?;
            let follows = rx.b0 && sift_abi::xid::xid_follows(rx.u32s_1, xmin);
            return Ok(if !rx.b0 || follows { e.ndocs } else { 0 });
        }
        if e.kind == crate::wbuf::SIFT_SEG_WBUF_OPEN || e.kind == crate::wbuf::SIFT_SEG_WBUF_SEALED {
            let rcr = pg_leaf!(RootOptions; i32s_0: 2, p0: index.as_ptr()).try_run()?;
            return sift_rs_cwbuf_inserted_since(index, &*seg.cast(), &*rcr.p3.cast(), xmin);
        }
    }
    Ok(0)
}
#[cfg(feature = "testing")]
pub fn conn_connect(child_index: &HostRel, parent_heap: &HostRel, parent_index: &HostRel) -> Result<(), SiftError> {
    sift_rs_conn_enable(parent_heap, parent_index, false, 0)?;
    conn_depend_impl(child_index.oid(), parent_index.oid())
}
pub(crate) fn conn_build_impl(heap: &HostRel, index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let mut children = conn_children_vec(index.oid())?;
        if children.is_empty() {
            let swap = sift_rs_col_swap_origin(heap, index, false)?;
            if swap != 0 {
                children = conn_children_vec(swap)?;
            }
        }
        if !children.is_empty() && sift_col_track_on(index.as_ptr()) {
            check_key(heap, index)?;
            let mut tag_att = 0i16;
            for ch in children {
                if tag_att == 0 {
                    tag_att = sift_rs_scope_journal_tagatt(ch, heap, index)?;
                }
            }
            let _ = journal_make(index, 0, tag_att)?;
        }
        Ok(())
    }
}
pub extern "C" fn sift_conn_relation_oid(
    index_table: u32,
    schema: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>,
    name: sift_pg_base::pg::borrow::PgRef<'_, c_char>,
    lock: i32,
    missing_ok: bool,
) -> u32 {
    let mut out = 0u32;
    unsafe {
        pg_global::result(|| {
            out = conn_relation_oid_impl(
                index_table,
                schema.map(|s| CStr::from_ptr(s.as_ptr())),
                CStr::from_ptr(name.as_ptr()),
                lock,
                missing_ok,
            )?;
            Ok(())
        });
    }
    out
}
