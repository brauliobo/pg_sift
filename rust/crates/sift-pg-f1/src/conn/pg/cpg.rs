use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::abi::consts::{
    DEPENDENCY_NORMAL, RELKIND_RELATION, SHARE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK,
};
use crate::abi::engine::CErrCtx;
use crate::abi::pg_req::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ParallelBuild, RootArgument, RootDescriptor, RootFormat,
    RootOptions,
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
    SiftDependScanC, check_key, conn_children_vec, conn_depend_impl, conn_index_column_impl,
    conn_rel_info, conn_relation_oid_impl, conn_text_impl, has_sift_index, journal_lineage,
    journal_make, opt_connect, quote_ident,
};
use crate::host::{sift_errctx_pop, sift_errctx_push};
use crate::leaf::pg;
use crate::root::am::flush_held_impl;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, NO_LOCK, cstr_of, index_close, index_open, list_len, list_nth_ptr,
    palloc_cur, pg_error, pg_notice, pstrdup, rel_meta_info, table_close, table_open,
};
use crate::root::rowkey::sift_col_track_on;
use crate::table::col::api::SiftColDef;
use crate::table::col_am::conn::{
    CSiftConnParent, sift_rs_conn_parents, sift_rs_conn_route_serving, sift_rs_conn_serving_index,
};
use crate::table::col_am::lock::sift_rs_col_drain_writers;
use crate::tomb::tomb::sift_tomb_is_seg;
use crate::wbuf::batches::sift_rs_cwbuf_inserted_since;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLD_FOUND;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn parent_relations(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    specs: *mut crate::conn::SiftConnSpecsC,
) -> Result<(Vec<u32>, Vec<u32>), SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    let hm = unsafe { rel_meta_info(heap)? };
    if !im.is_col_index || !hm.is_heap_am {
        pg_error(
            ERRCODE_FEATURE_NOT_SUPPORTED,
            "connect: the index must be a sift_col index on a heap table",
            None,
            Some(
                "Connect a sift_col index of a heap table to a sift_col index of another heap table.",
            ),
        )?;
        return Ok((Vec::new(), Vec::new()));
    }
    let mut refs = [CSiftConnParent {
        table: 0,
        index: 0,
        spec: ptr::null(),
    }; 8];
    let mut n = 0i32;
    unsafe { sift_rs_conn_parents(heap, index, specs.cast(), refs.as_mut_ptr(), &mut n)? };
    let cnt = n.max(0) as usize;
    Ok((
        refs[..cnt].iter().map(|r| r.table).collect(),
        refs[..cnt].iter().map(|r| r.index).collect(),
    ))
}
pub(crate) unsafe fn open_parent(
    index: *mut sift_abi::HostRel,
    table_oid: u32,
    pindex_oid: u32,
    start: bool,
) -> Result<(), SiftError> {
    let pindex = unsafe {
        index_open(
            pindex_oid,
            if start {
                SHARE_UPDATE_EXCLUSIVE_LOCK
            } else {
                ACCESS_SHARE_LOCK
            },
        )?
    };
    let step_res = if start {
        let parent = unsafe { table_open(table_oid, NO_LOCK)? };
        let mut out_lin = 0u64;
        let r = unsafe { sift_rs_conn_enable(parent, pindex, false, 0, &mut out_lin) };
        let _ = unsafe { table_close(parent, NO_LOCK) };
        r
    } else {
        let im = unsafe { rel_meta_info(index)? };
        let pm = unsafe { rel_meta_info(pindex)? };
        conn_depend_impl(im.oid, pm.oid)
    };
    let _ = unsafe { index_close(pindex, NO_LOCK) };
    step_res
}
pub(crate) unsafe fn drop_parents(
    index: *mut sift_abi::HostRel,
    keep: &[u32],
) -> Result<(), SiftError> {
    let child = unsafe { rel_meta_info(index)? }.oid;
    let mut scan = SiftDependScanC {
        catalog: ptr::null_mut(),
        scan: ptr::null_mut(),
        dependents: false,
    };
    let _rb = unsafe {
        pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 0, p0: ptr::from_mut(&mut scan), u32s_0: child, b0: false).try_run()?
    };
    let mut stale = Vec::new();
    let scan_res = (|| -> Result<(), SiftError> {
        while let Some(e) = unsafe { scan.next_edge()? } {
            if e.deptype == DEPENDENCY_NORMAL && e.subid == 0 && !keep.contains(&e.rel) {
                let rci = unsafe {
                    pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 4, u32s_0: e.rel, b1: true).try_run()?
                };
                if rci.b0 {
                    let rsj = unsafe {
                        pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 4, u32s_0: e.rel, b2: true).try_run()?
                    };
                    if !rsj.b0 {
                        stale.push(e.rel);
                    }
                }
            }
        }
        Ok(())
    })();
    let mut re =
        pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 2, p0: ptr::from_mut(&mut scan));
    let _ = unsafe { re.try_call() };
    scan_res?;
    for old in stale {
        unsafe {
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 4, u32s_0: child, u32s_1: old)
                .try_run()?
        };
    }
    Ok(())
}
pub(crate) unsafe fn open_table_of(
    index: *mut sift_abi::HostRel,
) -> Result<*mut sift_abi::HostRel, SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    unsafe { table_open(im.indrelid, ACCESS_SHARE_LOCK) }
}
pub(crate) unsafe fn check_index(
    index: *mut sift_abi::HostRel,
    fk_name: *const c_char,
) -> Result<(i16, *const c_char), SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    let ran = unsafe {
        pg_leaf!(RootFormat; i32s_0: 10, u32s_0: im.indrelid, p0: fk_name.cast_mut()).try_run()?
    };
    let col = unsafe { conn_index_column_impl(index, ran.i32s_2 as i16)? };
    let path = if col != 0 {
        let fk = unsafe { CStr::from_ptr(fk_name) }.to_str().unwrap_or("");
        let cf = cstr_of(&format!("{fk}#found"));
        unsafe { pstrdup(cf.as_ptr())? }.cast_const()
    } else {
        ptr::null()
    };
    Ok((col, path))
}
pub(crate) unsafe fn connection_keys(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    s: &SiftConnSpecC,
    fk: i16,
    parent_relid: u32,
    parent_key: i16,
) -> Result<Option<(c_int, u32)>, SiftError> {
    let hm = unsafe { rel_meta_info(heap)? };
    let raf = unsafe { pg_leaf!(RootFormat; i32s_0: 10, u32s_0: hm.oid, p0: s.fk).try_run()? };
    if unsafe { conn_index_column_impl(index, raf.i32s_2 as i16)? } != fk
        || unsafe {
            conn_relation_oid_impl(hm.oid, s.parent_schema, s.parent_table, NO_LOCK, false)?
        } != parent_relid
    {
        return Ok(None);
    }
    let rap = unsafe {
        pg_leaf!(RootFormat; i32s_0: 10, u32s_0: parent_relid, p0: s.parent_key).try_run()?
    };
    if rap.i32s_2 != i32::from(parent_key) {
        return Ok(None);
    }
    let rd = unsafe { pg_leaf!(RootOptions; i32s_0: 4, p0: index).try_run()? };
    let fk_s = unsafe { CStr::from_ptr(s.fk) }.to_str().unwrap_or("");
    let flag_s = format!("{fk_s}#found");
    let mut found_col = -1;
    for (i, d) in unsafe { opt_slice(rd.p1.cast::<SiftColDef>(), rd.i32s_3 as usize) }
        .iter()
        .enumerate()
    {
        if (d.flags & SIFT_COLD_FOUND) != 0
            && !d.path.is_null()
            && unsafe { CStr::from_ptr(d.path).to_bytes() } == flag_s.as_bytes()
        {
            found_col = i as c_int;
            break;
        }
    }
    let mut parent = ptr::null_mut();
    let mut srv = 0u32;
    let r = unsafe {
        sift_rs_conn_route_serving(heap, index, ptr::from_ref(s).cast(), &mut parent, &mut srv)
    };
    if !parent.is_null() {
        let _ = unsafe { table_close(parent.cast(), NO_LOCK) };
    }
    r?;
    Ok(Some((found_col, srv)))
}
pub(crate) unsafe fn parent_info(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> Result<Option<Vec<*mut c_void>>, SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    let hm = unsafe { rel_meta_info(heap)? };
    let opt = unsafe { opt_connect(index)? };
    let ob = if opt.is_null() {
        b""
    } else {
        unsafe { CStr::from_ptr(opt).to_bytes() }
    };
    let cr = unsafe { conn_rel_info(ptr::null_mut())? };
    if !(im.is_col_index && hm.is_heap_am && if ob.is_empty() { cr.b2 } else { ob == b"auto" }) {
        return Ok(None);
    }
    let rfks =
        unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 5, p0: heap).try_run()? };
    let fks = rfks.p1;
    let n = unsafe { list_len(fks.cast()) };
    let mut out = Vec::with_capacity(n.max(0) as usize);
    for i in 0..n {
        out.push(unsafe { list_nth_ptr(fks.cast(), i) });
    }
    Ok(Some(out))
}
pub(crate) struct ForeignKeyOutcome {
    pub(crate) ok: bool,
    pub(crate) say: bool,
    pub(crate) fkatt: i16,
    pub(crate) conname: *const c_char,
    pub(crate) spec_or_why: *mut c_void,
    pub(crate) text: *const c_char,
}
pub(crate) unsafe fn inspect_foreign_key(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    fk: *mut c_void,
) -> Result<ForeignKeyOutcome, SiftError> {
    let rfk = unsafe { pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 1, p0: fk).try_run()? };
    if !rfk.b0 {
        return Err(SiftError::invariant(format!(
            "sift_col: no pg_constraint row for {}",
            rfk.u32s_0
        )));
    }
    let (conname, valid) = (rfk.p1.cast::<c_char>().cast_const(), rfk.b1);
    let (confrelid, nkeys, fkatt, key) =
        (rfk.u32s_1, rfk.i32s_3, rfk.i32s_4 as i16, rfk.i32s_5 as i16);
    let conkey = rfk.p2.cast::<i16>();
    let hm = unsafe { rel_meta_info(heap)? };
    let mut why: *const c_char = ptr::null();
    let mut say = false;
    if confrelid == hm.oid {
        why = c"it references its own table".as_ptr();
    } else {
        let mut inside = false;
        for i in 0..nkeys as usize {
            if unsafe { conn_index_column_impl(index, *conkey.add(i))? } != 0 {
                inside = true;
            }
        }
        if !inside {
            why = c"its columns are not in the index".as_ptr();
        }
    }
    let mut parent: *mut sift_abi::HostRel = ptr::null_mut();
    let res = (|| -> Result<ForeignKeyOutcome, SiftError> {
        if why.is_null() {
            parent = unsafe { table_open(confrelid, ACCESS_SHARE_LOCK)? };
            let pm = unsafe { rel_meta_info(parent)? };
            if pm.relkind as u8 as u32 != RELKIND_RELATION || !pm.is_heap_am {
                why = c"the referenced table is not a plain heap table".as_ptr();
            } else if !unsafe { has_sift_index(parent)? } {
                why = c"the referenced table has no sift_col index".as_ptr();
            }
            if why.is_null() {
                say = true;
                let rht = unsafe {
                    pg_leaf!(RootDescriptor; i32s_0: i32::from(fkatt), p0: heap).try_run()?
                };
                let rpt = unsafe {
                    pg_leaf!(RootDescriptor; i32s_0: i32::from(key), p0: parent).try_run()?
                };
                let rfm = unsafe {
                    pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0: index).try_run()?
                };
                let mut srv = 0u32;
                let mut eb2 = SiftErrBuf::default();
                if nkeys != 1 {
                    why = c"it has more than one column".as_ptr();
                } else if unsafe { conn_index_column_impl(index, fkatt)? } == 0 {
                    why = c"its column is not in the index".as_ptr();
                } else if !valid {
                    why = c"it is not validated".as_ptr();
                } else if !sift_conn_integer_type(rht.u32s_0) {
                    why = c"its column is not an int2, int4 or int8".as_ptr();
                } else if !sift_conn_integer_type(rpt.u32s_0) {
                    why = c"the referenced column is not an int2, int4 or int8".as_ptr();
                } else {
                    check_host_st(
                        unsafe {
                            sift_rs_conn_serving_index(
                                parent,
                                key,
                                rfm.u32s_0 as u16,
                                &mut srv,
                                &mut eb2,
                            )
                        },
                        &eb2,
                    )?;
                    if srv == 0 {
                        why = c"no sift_col index of the referenced table in the format of this index is ready and tracks the referenced column".as_ptr();
                    }
                }
            }
        }
        if why.is_null() {
            let pm = unsafe { rel_meta_info(parent)? };
            let s =
                unsafe { palloc_cur(size_of::<SiftConnSpecC>(), true)? }.cast::<SiftConnSpecC>();
            let fk = crate::root::pg_callbacks::attribute_name(hm.oid, fkatt)?;
            let parent_key = crate::root::pg_callbacks::attribute_name(pm.oid, key)?;
            let pschema = if pm.nsp == hm.nsp {
                ptr::null_mut()
            } else {
                crate::conn::pg::io::namespace_name(pm.nsp)?.cast()
            };
            let text = unsafe {
                (*s).fk = fk.cast();
                (*s).parent_schema = pschema;
                (*s).parent_table = pstrdup(pm.name)?;
                (*s).parent_key = parent_key.cast();
                conn_text_impl(&*s)?
            };
            Ok(ForeignKeyOutcome {
                ok: true,
                say,
                fkatt,
                conname,
                spec_or_why: s.cast(),
                text,
            })
        } else {
            Ok(ForeignKeyOutcome {
                ok: false,
                say,
                fkatt,
                conname,
                spec_or_why: why.cast_mut().cast(),
                text: ptr::null(),
            })
        }
    })();
    if !parent.is_null() {
        let _ = unsafe { table_close(parent, NO_LOCK) };
    }
    res
}
pub(crate) unsafe fn log_connection(
    index: *mut sift_abi::HostRel,
    conname: *const c_char,
    why: *const c_char,
    notice: bool,
) -> Result<(), SiftError> {
    let inm = unsafe { CStr::from_ptr(col_final_name_impl(index)?) }
        .to_str()
        .unwrap_or("");
    let cnm = unsafe { CStr::from_ptr(conname) }.to_str().unwrap_or("");
    let why = unsafe { CStr::from_ptr(why) }.to_str().unwrap_or("");
    let msg = format!("sift_col index \"{inm}\": foreign key \"{cnm}\" is not connected: {why}");
    if notice {
        pg_notice(&msg, None, None)?;
    } else {
        let cm = cstr_of(&msg);
        let _ = unsafe { pg::build_log(false, cm.as_ptr().cast_mut().cast()) };
    }
    Ok(())
}
pub(crate) unsafe fn explain_connection(
    index: *mut sift_abi::HostRel,
    conname: *const c_char,
    s: &SiftConnSpecC,
) -> Result<(), SiftError> {
    let inm = unsafe { CStr::from_ptr(col_final_name_impl(index)?) }
        .to_str()
        .unwrap_or("");
    let qpt = unsafe { CStr::from_ptr(quote_ident(s.parent_table)?) }
        .to_str()
        .unwrap_or("");
    let qpk = unsafe { CStr::from_ptr(quote_ident(s.parent_key)?) }
        .to_str()
        .unwrap_or("");
    let cnm = unsafe { CStr::from_ptr(conname) }.to_str().unwrap_or("");
    pg_notice(
        &format!(
            "sift_col index \"{inm}\" connected to {qpt}({qpk}) through foreign key \"{cnm}\""
        ),
        None,
        Some("connect = 'off' on the index turns it off."),
    )
}
pub(crate) unsafe fn set_connect_option(
    index: *mut sift_abi::HostRel,
    val: *const c_char,
) -> Result<(), SiftError> {
    let dup = unsafe { pstrdup(val)? };
    let _r = unsafe {
        pg_leaf!(RootFormat; i32s_0: 16, p0: index, p2: c"connect".as_ptr().cast_mut(), p3: dup)
            .try_run()?
    };
    Ok(())
}
pub(crate) unsafe fn check_key_for_enable(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    tag_att: i16,
) -> Result<(bool, bool), SiftError> {
    unsafe { check_key(heap, index)? };
    let im = unsafe { rel_meta_info(index)? };
    let ch = conn_children_vec(im.oid)?;
    let _ = unsafe { journal_lineage(index)? };
    let cr = unsafe { conn_rel_info(index)? };
    Ok((!ch.is_empty(), tag_att == 0 || cr.i32s_3 != 0))
}
pub(crate) unsafe fn create_journal(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    read_after: bool,
    tag_att: i16,
) -> Result<u64, SiftError> {
    let hm = unsafe { rel_meta_info(heap)? };
    let im = unsafe { rel_meta_info(index)? };
    let mut eb2 = SiftErrBuf::default();
    check_host_st(
        unsafe { sift_rs_col_drain_writers(hm.oid, SHARE_LOCK, &mut eb2) },
        &eb2,
    )?;
    let _rlk = unsafe {
        pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 0, u32s_0: hm.oid).try_run()?
    };
    let trim = if read_after {
        let rsn = unsafe { pg::scan_register_snapshot(false) }?;
        let mut rsi = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 5, p0: rsn);
        let res_i = unsafe { rsi.try_call() };
        let _ = unsafe { pg::scan_unregister_snapshot(rsn.cast()) }.unwrap_or_default();
        res_i?;
        rsi.u32s_0
    } else {
        0
    };
    let mut ctx: CErrCtx = FromZeros::new_zeroed();
    unsafe { sift_errctx_push(&mut ctx, im.oid) };
    let mk_res = unsafe { journal_make(index, trim, tag_att) };
    unsafe { sift_errctx_pop(&mut ctx) };
    mk_res
}
pub(crate) unsafe fn directory_snapshot(
    index: *mut sift_abi::HostRel,
) -> Result<(*mut c_void, *const SiftSegEntry, usize, u32), SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    let mut ctx: CErrCtx = FromZeros::new_zeroed();
    unsafe { sift_errctx_push(&mut ctx, im.oid) };
    let r = (|| -> Result<(*mut c_void, *const SiftSegEntry, usize, u32), SiftError> {
        flush_held_impl()?;
        let snap =
            unsafe { sift_pg_base::pg::pg_try_call(|| crate::store::abi::sift_dir_read(index))? };
        let s = unsafe { &*snap };
        Ok((
            snap.cast(),
            unsafe { s.segs_ptr().cast() },
            s.nsegs.max(0) as usize,
            s.meta_u32(700),
        ))
    })();
    unsafe { sift_errctx_pop(&mut ctx) };
    r
}
pub(crate) unsafe fn init_fill_srf(fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    let _r = unsafe { pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo, b5: true).try_run()? };
    Ok(())
}
pub(crate) unsafe fn put_fill_srf_row(
    fcinfo: *mut sift_abi::HostCallInfo,
    conn_idx: i32,
    segments: i64,
    filled: i64,
) -> Result<(), SiftError> {
    let mut r = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 1, p0: fcinfo, i32s_3: conn_idx, i64s_0: segments, i64s_1: filled);
    unsafe { r.try_call() }
}
pub(crate) unsafe fn set_stamp_horizon(
    stamp: *mut crate::abi::bm::SiftConnStampC,
    hz: u32,
) -> Result<(), SiftError> {
    let _r = unsafe {
        pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 2, p0: stamp, u32s_0: hz).try_run()?
    };
    Ok(())
}
pub(crate) unsafe fn track_segment_inserted(
    index: *mut sift_abi::HostRel,
    seg: *const SiftSegEntry,
    xmin: u32,
) -> Result<u64, SiftError> {
    if unsafe { sift_tomb_is_seg(seg.cast()) } {
        return Ok(0);
    }
    let e = unsafe { &*seg };
    if e.kind == SIFT_SEG_IMMUTABLE {
        let rx = unsafe {
            pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 4, p0: seg.cast_mut())
                .try_run()?
        };
        let follows = rx.b0 && ((rx.u32s_1.wrapping_sub(xmin)) as i32) > 0;
        return Ok(if !rx.b0 || follows { e.ndocs } else { 0 });
    }
    if e.kind == crate::wbuf::SIFT_SEG_WBUF_OPEN || e.kind == crate::wbuf::SIFT_SEG_WBUF_SEALED {
        let rcr = unsafe { pg_leaf!(RootOptions; i32s_0: 2, p0: index).try_run()? };
        let mut ins = 0u64;
        unsafe {
            sift_rs_cwbuf_inserted_since(index, seg.cast(), rcr.p3.cast(), xmin, &mut ins)?;
        }
        return Ok(ins);
    }
    Ok(0)
}
pub unsafe extern "C" fn sift_conn_connect(
    child_index: *mut sift_abi::HostRel,
    parent_heap: *mut sift_abi::HostRel,
    parent_index: *mut sift_abi::HostRel,
) {
    unsafe {
        pg_global::result(|| {
            let mut out_lin = 0u64;
            let mut eb2 = SiftErrBuf::default();
            check_host_st(
                crate::guard::run_ffi(&mut eb2, || {
                    sift_rs_conn_enable(
                        parent_heap.cast(),
                        parent_index.cast(),
                        false,
                        0,
                        &mut out_lin,
                    )
                }),
                &mut eb2,
            )?;
            let cm = rel_meta_info(child_index.cast())?;
            let pm = rel_meta_info(parent_index.cast())?;
            conn_depend_impl(cm.oid, pm.oid)
        });
    }
}
pub(crate) unsafe fn conn_build_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<(), SiftError> {
    unsafe {
        let im = rel_meta_info(index)?;
        let mut children = conn_children_vec(im.oid)?;
        if children.is_empty() {
            let mut swap = 0u32;
            let mut eb2 = SiftErrBuf::default();
            check_host_st(
                sift_rs_col_swap_origin(heap, index, false, &mut swap, &mut eb2),
                &eb2,
            )?;
            if swap != 0 {
                children = conn_children_vec(swap)?;
            }
        }
        if !children.is_empty() && sift_col_track_on(index) {
            check_key(heap, index)?;
            let mut tag_att = 0i16;
            for ch in children {
                if tag_att == 0 {
                    (sift_rs_scope_journal_tagatt(ch, heap, index, &mut tag_att))?;
                }
            }
            let _ = journal_make(index, 0, tag_att)?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_conn_relation_oid(
    index_table: u32,
    schema: *const c_char,
    name: *const c_char,
    lock: i32,
    missing_ok: bool,
) -> u32 {
    let mut out = 0u32;
    unsafe {
        pg_global::result(|| {
            out = conn_relation_oid_impl(index_table, schema, name, lock, missing_ok)?;
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_conn_text(s: *const SiftConnSpecC) -> *mut c_char {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::result(|| {
            out = conn_text_impl(&*s)?;
            Ok(())
        });
    }
    out
}
