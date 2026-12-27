use crate::abi::pg_req::{
    ParallelBuild, RootArgument, RootDescriptor, RootDirectory, RootFormat, RootOptions,
    RootPredicate,
};
use crate::leaf::pg;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;

use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::abi::engine::CErrCtx;
use crate::abi::pg_req::ERRCODE_FEATURE_NOT_SUPPORTED;

use crate::bm25::SiftSegEntry;
use crate::build::pg::choices_par::col_final_name_impl;

use crate::col::scope::journal::sift_rs_scope_journal_tagatt;
use crate::col::track::swap::sift_rs_col_swap_origin;
use crate::common::check_host_st;
use crate::conn::SiftConnSpecC;
use crate::conn::decl::sift_conn_integer_type;
use crate::conn::driver::sift_rs_conn_enable;
use crate::conn::pg::io::SiftDependScanC;
use crate::conn::pg::io::check_key;
use crate::conn::pg::io::conn_children_vec;
use crate::conn::pg::io::conn_depend_impl;
use crate::conn::pg::io::conn_index_column_impl;
use crate::conn::pg::io::conn_rel_info;
use crate::conn::pg::io::conn_relation_oid_impl;
use crate::conn::pg::io::conn_specs_impl;
use crate::conn::pg::io::conn_text_impl;
use crate::conn::pg::io::has_sift_index;
use crate::conn::pg::io::journal_lineage;
use crate::conn::pg::io::journal_make;
use crate::conn::pg::io::opt_connect;
use crate::conn::pg::io::quote_ident;
use crate::host::{sift_errctx_pop, sift_errctx_push};
use crate::root::am::flush_held_impl;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, NO_LOCK, cstr_of, cur_mcxt, dir_read_snap, index_close, index_open,
    list_len, list_nth_ptr, palloc_cur, pg_error, pg_notice, pstrdup, rel_meta_info, table_close,
    table_open,
};
use crate::root::rowkey::sift_col_track_on;
use crate::table::col::api::SiftColDef;
use crate::table::col_am::conn::{
    CSiftConnParent, sift_rs_conn_parents, sift_rs_conn_route_serving, sift_rs_conn_serving_index,
};
use crate::table::col_am::lock::sift_rs_col_drain_writers;
use crate::tomb::tomb::sift_tomb_is_seg;
use crate::wbuf::batches::sift_rs_cwbuf_inserted_since;

use crate::abi::consts::{
    DEPENDENCY_NORMAL, RELKIND_RELATION, SHARE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK,
};
use sift_abi::col::SIFT_COLD_FOUND;

crate::col::build_request!(ReadSpecs {
    arg0: *mut c_void, arg1: *mut c_void
} |c| {
    c.arg1 = unsafe { conn_specs_impl(c.arg0)? }.cast();
});

crate::col::build_request!(ParentRelations {
    number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void,
    arg3: *mut c_void, arg4: *mut c_void
} |c| {
    let (heap, index) = (c.arg0, c.arg1);
    let im = unsafe { rel_meta_info(index.cast())? };
    let hm = unsafe { rel_meta_info(heap.cast())? };
    if !im.is_col_index || !hm.is_heap_am {
        return unsafe {
            pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                "connect: the index must be a sift_col index on a heap table",
                None,
                Some(
                    "Connect a sift_col index of a heap table to a sift_col index of another heap table.",
                ),
            )
        };
    }
    let mut refs = [CSiftConnParent {
        table: 0,
        index: 0,
        spec: ptr::null(),
    }; 8];
    let mut n = 0i32;
    unsafe { sift_rs_conn_parents(heap.cast(),
                index.cast(),
                c.arg2.cast(),
                refs.as_mut_ptr(),
                &mut n) }?;
    let cnt = n.max(1) as usize;
    let tbls = unsafe { palloc_cur(cnt * size_of::<u32>(), false)? }.cast::<u32>();
    let idxs = unsafe { palloc_cur(cnt * size_of::<u32>(), false)? }.cast::<u32>();
    for i in 0..n as usize {
        unsafe {
            *tbls.add(i) = refs[i].table;
            *idxs.add(i) = refs[i].index;
        }
    }
    c.number0 = i64::from(n);
    c.arg3 = tbls.cast();
    c.arg4 = idxs.cast();
});

crate::col::build_request!(OpenParent {
    flag0: bool, arg0: *mut c_void, value0: u64, value1: u64
} |c| {
    let index = c.arg0;
    let pindex = unsafe {
        index_open(
            c.value1 as u32,
            if c.flag0 {
                SHARE_UPDATE_EXCLUSIVE_LOCK
            } else {
                ACCESS_SHARE_LOCK
            },
        )?
    };
    let step_res = if c.flag0 {
        let parent = unsafe { table_open(c.value0 as u32, NO_LOCK)? };
        let mut out_lin = 0u64;
        let mut eb2 = SiftErrBuf::zeroed();
        let st = unsafe { crate::guard::run_ffi(&mut eb2, || sift_rs_conn_enable(parent, pindex, false, 0, &mut out_lin)) };
        let _ = unsafe { table_close(parent, NO_LOCK) };
        check_host_st(st, &eb2)
    } else {
        let im = unsafe { rel_meta_info(index.cast())? };
        let pm = unsafe { rel_meta_info(pindex)? };
         conn_depend_impl(im.oid, pm.oid)
    };
    let _ = unsafe { index_close(pindex, NO_LOCK) };
    step_res?;
});

crate::col::build_request!(DropParents {
    number0: i64, arg0: *mut c_void, arg1: *mut c_void
} |c| {
    let im = unsafe { rel_meta_info(c.arg0.cast())? };
    let child = im.oid;
    let keep = unsafe { crate::guard::opt_slice(c.arg1.cast::<u32>(), c.number0.max(0) as usize) };
    let mut scan = SiftDependScanC {
        catalog: ptr::null_mut(),
        scan: ptr::null_mut(),
        dependents: false,
    };
    // SAFETY: caller upholds PG leaf call invariants.
    let _rb = unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 0, p0: ptr::from_mut(&mut scan), u32s_0: child, b0: false).try_run()? };
    let mut stale = Vec::new();
    let scan_res = (|| -> Result<(), SiftError> {
        while let Some(e) = unsafe { scan.next_edge()? } {
            if e.deptype == DEPENDENCY_NORMAL && e.subid == 0 && !keep.contains(&e.rel) {
                // SAFETY: caller upholds PG leaf call invariants.
                let rci = unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 4, u32s_0: e.rel, b1: true).try_run()? };
                if rci.b0 {
                    // SAFETY: caller upholds PG leaf call invariants.
                    let rsj = unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 4, u32s_0: e.rel, b2: true).try_run()? };
                    if !rsj.b0 {
                        stale.push(e.rel);
                    }
                }
            }
        }
        Ok(())
    })();
    let mut re = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 2, p0: ptr::from_mut(&mut scan));
    let _ = unsafe { re.try_call() };
    scan_res?;
    for old in stale {
        let mut ru =
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 4, u32s_0: child, u32s_1: old);
        unsafe { ru.try_call()? };
    }
});

crate::col::build_request!(OpenTable {
    arg0: *mut c_void, arg1: *mut c_void
} |c| {
    let im = unsafe { rel_meta_info(c.arg0.cast())? };
    c.arg1 = unsafe { table_open(im.indrelid, ACCESS_SHARE_LOCK)?.cast() };
});

crate::col::build_request!(CloseTable {
    arg0: *mut c_void
} |c| {
    unsafe { table_close(c.arg0.cast(), NO_LOCK)? };
});

crate::col::build_request!(CheckIndex {
    number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void
} |c| {
    let index = c.arg0;
    let im = unsafe { rel_meta_info(index.cast())? };
    // SAFETY: caller upholds PG leaf call invariants.
    let ran = unsafe { pg_leaf!(RootFormat; i32s_0: 10, u32s_0: im.indrelid, p0: c.arg1).try_run()? };
    let col = unsafe { conn_index_column_impl(index.cast(), ran.i32s_2 as i16)? };
    c.number0 = i64::from(col);
    if col != 0 {
        let fk = unsafe { CStr::from_ptr(c.arg1.cast()) }
            .to_str()
            .unwrap_or("");
        let cf = cstr_of(&format!("{fk}#found"));
        c.arg2 = unsafe { pstrdup(cf.as_ptr())? }.cast();
    }
});

crate::col::build_request!(ConnectionKeys {
    flag0: bool, number0: i64, number1: i64, number2: i64,
    arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64,
    value1: u64
} |c| {
    let (heap, index) = (c.arg0, c.arg1);
    let s = unsafe { &*c.arg2.cast::<SiftConnSpecC>() };
    let hm = unsafe { rel_meta_info(heap.cast())? };
    // SAFETY: caller upholds PG leaf call invariants.
    let raf = unsafe { pg_leaf!(RootFormat; i32s_0: 10, u32s_0: hm.oid, p0: s.fk).try_run()? };
    let fk_col = unsafe { conn_index_column_impl(index.cast(), raf.i32s_2 as i16)? };
    let ok_fk = i64::from(fk_col) == c.number0;
    let ok_rel = ok_fk
        && unsafe {
            conn_relation_oid_impl(hm.oid, s.parent_schema, s.parent_table, NO_LOCK, false)?
        } == c.value0 as u32;
    let ok = if ok_rel {
        let mut rap =
            pg_leaf!(RootFormat; i32s_0: 10, u32s_0: c.value0 as u32, p0: s.parent_key);
        unsafe { rap.try_call()? };
        i64::from(rap.i32s_2) == c.number1
    } else {
        false
    };
    c.flag0 = ok;
    if ok {
        // SAFETY: caller upholds PG leaf call invariants.
        let rd = unsafe { pg_leaf!(RootOptions; i32s_0: 4, p0: index).try_run()? };
        let cols_ptr = rd.p1.cast::<SiftColDef>();
        let ncols = rd.i32s_3 as usize;
        let fk_s = unsafe { CStr::from_ptr(s.fk) }.to_str().unwrap_or("");
        let flag_s = format!("{fk_s}#found");
        c.number2 = -1;
        for (i, d) in unsafe { sift_pg_base::guard::opt_slice(cols_ptr, ncols) }
            .iter()
            .enumerate()
        {
            if (d.flags & SIFT_COLD_FOUND) != 0
                && !d.path.is_null()
                && unsafe { CStr::from_ptr(d.path).to_bytes() } == flag_s.as_bytes()
            {
                c.number2 = i as i64;
                break;
            }
        }
        let mut parent = ptr::null_mut();
        let mut srv = 0u32;
        let mut eb2 = SiftErrBuf::zeroed();
        let st = unsafe {
            crate::guard::run_ffi(&mut eb2, || sift_rs_conn_route_serving(heap.cast(),
                index.cast(),
                c.arg2.cast(),
                &mut parent,
                &mut srv))
        };
        if !parent.is_null() {
            let _ = unsafe { table_close(parent.cast(), NO_LOCK) };
        }
        check_host_st(st, &eb2)?;
        c.value1 = u64::from(srv);
    }
});

crate::col::build_request!(ParentInfo {
    flag0: bool, number0: i64, arg0: *mut c_void, arg1: *mut c_void,
    arg2: *mut c_void
} |c| {
    let (heap, index) = (c.arg0, c.arg1);
    let im = unsafe { rel_meta_info(index.cast())? };
    let hm = unsafe { rel_meta_info(heap.cast())? };
    let opt = unsafe { opt_connect(index.cast())? };
    let ob = if opt.is_null() {
        b""
    } else {
        unsafe { CStr::from_ptr(opt).to_bytes() }
    };
    let cr = unsafe { conn_rel_info(ptr::null_mut())? };
    let enable =
        im.is_col_index && hm.is_heap_am && if ob.is_empty() { cr.b2 } else { ob == b"auto" };
    c.flag0 = enable;
    if enable {
        // SAFETY: caller upholds PG leaf call invariants.
        let rfks = unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 5, p0: heap).try_run()? };
        let fks = rfks.p1;
        let n = unsafe { list_len(fks.cast()) };
        let arr = if n > 0 {
            let a = unsafe { palloc_cur(n as usize * size_of::<*mut c_void>(), false)? }
                .cast::<*mut c_void>();
            for i in 0..n {
                unsafe { *a.add(i as usize) = list_nth_ptr(fks.cast(), i) };
            }
            a.cast()
        } else {
            ptr::null_mut()
        };
        c.number0 = i64::from(n);
        c.arg2 = arr;
    }
});

crate::col::build_request!(ForeignKey {
    flag0: bool, flag1: bool, number0: i64, arg0: *mut c_void,
    arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void,
    arg5: *mut c_void
} |c| {
    let (heap, index, fk) = (c.arg0, c.arg1, c.arg2);
    // SAFETY: caller upholds PG leaf call invariants.
    let rfk = unsafe { pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 1, p0: fk).try_run()? };
    if !rfk.b0 {
        return Err(SiftError::Invariant {
            msg: format!("sift_col: no pg_constraint row for {}", rfk.u32s_0),
        });
    }
    c.arg3 = rfk.p1;
    let valid = rfk.b1;
    let (confrelid, nkeys, fkatt, key) =
        (rfk.u32s_1, rfk.i32s_3, rfk.i32s_4 as i16, rfk.i32s_5 as i16);
    let conkey = rfk.p2.cast::<i16>();
    c.number0 = i64::from(fkatt);
    let hm = unsafe { rel_meta_info(heap.cast())? };
    let mut why: *const c_char = ptr::null();
    let mut say = false;
    if confrelid == hm.oid {
        why = c"it references its own table".as_ptr();
    } else {
        let mut inside = false;
        for i in 0..nkeys as usize {
            if unsafe { conn_index_column_impl(index.cast(), *conkey.add(i))? } != 0 {
                inside = true;
            }
        }
        if !inside {
            why = c"its columns are not in the index".as_ptr();
        }
    }
    let mut parent: *mut c_void = ptr::null_mut();
    let res_fk = (|| -> Result<(), SiftError> {
        if why.is_null() {
            parent = unsafe { table_open(confrelid, ACCESS_SHARE_LOCK)?.cast() };
            let pm = unsafe { rel_meta_info(parent.cast())? };
            if pm.relkind as u8 as u32 != RELKIND_RELATION || !pm.is_heap_am {
                why = c"the referenced table is not a plain heap table".as_ptr();
            } else if !unsafe { has_sift_index(parent)? } {
                why = c"the referenced table has no sift_col index".as_ptr();
            }
            if why.is_null() {
                say = true;
                // SAFETY: caller upholds PG leaf call invariants.
                let rht = unsafe { pg_leaf!(RootDescriptor; i32s_0: i32::from(fkatt), p0: heap).try_run()? };
                // SAFETY: caller upholds PG leaf call invariants.
                let rpt = unsafe { pg_leaf!(RootDescriptor; i32s_0: i32::from(key), p0: parent).try_run()? };
                // SAFETY: caller upholds PG leaf call invariants.
                let rfm = unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0: index).try_run()? };
                let mut srv = 0u32;
                let mut eb2 = SiftErrBuf::zeroed();
                if nkeys != 1 {
                    why = c"it has more than one column".as_ptr();
                } else if unsafe { conn_index_column_impl(index.cast(), fkatt)? } == 0 {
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
        c.flag0 = why.is_null();
        c.flag1 = say;
        if why.is_null() {
            let pm = unsafe { rel_meta_info(parent.cast())? };
            let s =
                unsafe { palloc_cur(size_of::<SiftConnSpecC>(), true)? }.cast::<SiftConnSpecC>();
            let fk =  crate::root::pg_callbacks::attribute_name(hm.oid, fkatt)? ;
            let parent_key =  crate::root::pg_callbacks::attribute_name(pm.oid, key)? ;
            let pschema = if pm.nsp == hm.nsp {
                ptr::null_mut()
            } else {
                 crate::conn::pg::io::namespace_name(pm.nsp)? .cast()
            };
            unsafe {
                (*s).fk = fk.cast();
                (*s).parent_schema = pschema;
                (*s).parent_table = pstrdup(pm.name)?;
                (*s).parent_key = parent_key.cast();
                c.arg4 = s.cast();
                c.arg5 = conn_text_impl(&*s)?.cast();
            }
        } else {
            c.arg4 = why.cast_mut().cast();
        }
        Ok(())
    })();
    if !parent.is_null() {
        let _ = unsafe { table_close(parent.cast(), NO_LOCK) };
    }
    res_fk?;
});

crate::col::build_request!(LogConnection {
    flag0: bool, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void
} |c| {
    let inm = unsafe { CStr::from_ptr(col_final_name_impl(c.arg0.cast())?) }
        .to_str()
        .unwrap_or("");
    let cnm = unsafe { CStr::from_ptr(c.arg1.cast()) }
        .to_str()
        .unwrap_or("");
    let why = unsafe { CStr::from_ptr(c.arg2.cast()) }
        .to_str()
        .unwrap_or("");
    let msg = format!("sift_col index \"{inm}\": foreign key \"{cnm}\" is not connected: {why}");
    if c.flag0 {
         pg_notice(&msg, None, None)? ;
    } else {
        let cm = cstr_of(&msg);

        {
            {
                let _ = unsafe { pg::build_log(false, cm.as_ptr().cast_mut().cast()) };
            }
        };
    }
});

crate::col::build_request!(ExplainConnection {
    arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void
} |c| {
    let s = unsafe { &*c.arg2.cast::<SiftConnSpecC>() };
    let inm = unsafe { CStr::from_ptr(col_final_name_impl(c.arg0.cast())?) }
        .to_str()
        .unwrap_or("");
    let qpt = unsafe { CStr::from_ptr(quote_ident(s.parent_table)?) }
        .to_str()
        .unwrap_or("");
    let qpk = unsafe { CStr::from_ptr(quote_ident(s.parent_key)?) }
        .to_str()
        .unwrap_or("");
    let cnm = unsafe { CStr::from_ptr(c.arg1.cast()) }
        .to_str()
        .unwrap_or("");

        pg_notice(
            &format!(
                "sift_col index \"{inm}\" connected to {qpt}({qpk}) through foreign key \"{cnm}\""
            ),
            None,
            Some("connect = 'off' on the index turns it off."),
        )?;

});

crate::col::build_request!(SetOptions {
    arg0: *mut c_void, arg1: *mut c_void
} |c| {
    let dup = unsafe { pstrdup(c.arg1.cast())? };
    // SAFETY: caller upholds PG leaf call invariants.
    let _r = unsafe { pg_leaf!(RootFormat; i32s_0: 16, p0: c.arg0, p2: c"connect".as_ptr().cast_mut(), p3: dup).try_run()? };
});

crate::col::build_request!(CheckKey {
    flag0: bool, flag1: bool, number0: i64, arg0: *mut c_void,
    arg1: *mut c_void
} |c| {
    let (heap, index) = (c.arg0, c.arg1);
    unsafe { check_key(heap.cast(), index.cast())? };
    let im = unsafe { rel_meta_info(index.cast())? };
    let ch =  conn_children_vec(im.oid)? ;
    let _ = unsafe { journal_lineage(index.cast())? };
    let cr = unsafe { conn_rel_info(index.cast())? };
    c.flag0 = !ch.is_empty();
    c.flag1 = (c.number0 as i16) == 0 || cr.i32s_3 != 0;
});

crate::col::build_request!(CreateJournal {
    flag0: bool, number0: i64, arg0: *mut c_void, arg1: *mut c_void,
    value0: u64
} |c| {
    let (heap, index) = (c.arg0, c.arg1);
    let hm = unsafe { rel_meta_info(heap.cast())? };
    let im = unsafe { rel_meta_info(index.cast())? };
    let mut eb2 = SiftErrBuf::zeroed();
    check_host_st(
        unsafe { sift_rs_col_drain_writers(hm.oid, SHARE_LOCK, &mut eb2) },
        &eb2,
    )?;
    // SAFETY: caller upholds PG leaf call invariants.
    let _rlk = unsafe { pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 0, u32s_0: hm.oid).try_run()? };
    let trim = if c.flag0 {
        let rsn = unsafe { pg::scan_register_snapshot(false) }?;
        let mut rsi = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 5, p0: rsn);
        let res_i = unsafe { rsi.try_call() };
        let _ = unsafe { pg::scan_unregister_snapshot(rsn.cast()) }.unwrap_or_default();
        res_i?;
        rsi.u32s_0
    } else {
        0
    };
    let mut ctx: CErrCtx = unsafe { core::mem::zeroed() };
    unsafe { sift_errctx_push(&mut ctx, im.oid) };
    let mk_res = unsafe { journal_make(index.cast(), trim, c.number0 as i16) };
    unsafe { sift_errctx_pop(&mut ctx) };
    c.value0 = mk_res?;
});

crate::col::build_request!(DirectorySnapshot {
    number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void,
    value0: u64
} |c| {
    let index = c.arg0;
    let im = unsafe { rel_meta_info(index.cast())? };
    let mut ctx: CErrCtx = unsafe { core::mem::zeroed() };
    unsafe { sift_errctx_push(&mut ctx, im.oid) };
    let r = (|| -> Result<(*mut c_void, *const SiftSegEntry, c_int, u64), SiftError> {
        flush_held_impl()?;
        // SAFETY: caller upholds PG leaf call invariants.
        let rsnap = unsafe { pg_leaf!(RootDirectory; i32s_0: 0, p0: index).try_run()? };
        Ok((rsnap.p1, rsnap.p2.cast(), rsnap.i32s_2, rsnap.u64s_1))
    })();
    unsafe { sift_errctx_pop(&mut ctx) };
    let (snap, segs, nsegs, inserted) = r?;
    c.arg1 = snap;
    c.arg2 = segs.cast_mut().cast();
    c.number0 = i64::from(nsegs);
    c.value0 = inserted;
});

crate::col::build_request!(FreeDirectory {
    arg0: *mut c_void
} |c| {
    if !c.arg0.is_null() {
        unsafe { crate::execution_kernels::sift_dir_free(c.arg0) };
    }
});

crate::col::build_request!(EnableArgs {
    arg0: *mut c_void
} |c| {
    // SAFETY: caller upholds PG leaf call invariants.
    let _r = unsafe { pg_leaf!(RootArgument; i32s_0: 0, p0: c.arg0, b5: true).try_run()? };
});

crate::col::build_request!(ReadDirectory {
    number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void
} |c| {
    let (snap, segs, nsegs, _, _, _, _, _, _) =
        unsafe { dir_read_snap(c.arg0.cast(), 0, false, false)? };
    let _ = snap;
    c.arg1 = segs.cast_mut().cast();
    c.number0 = i64::from(nsegs);
    c.arg2 = unsafe { cur_mcxt() }.cast();
});

crate::col::build_request!(StampInfo {
    number0: i64, number1: i64, number2: i64, arg0: *mut c_void
} |c| {
    let mut r = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 1, p0: c.arg0, i32s_3: c.number0 as i32, i64s_0: c.number1, i64s_1: c.number2);
    unsafe { r.try_call()? };
});

crate::col::build_request!(StampUpdate {
    arg0: *mut c_void, value0: u64
} |c| {
    // SAFETY: caller upholds PG leaf call invariants.
    let _r = unsafe { pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 2, p0: c.arg0, u32s_0: c.value0 as u32).try_run()? };
});

crate::col::build_request!(TrackSegment {
    arg0: *mut c_void, arg1: *mut c_void, value0: u64, value1: u64
} |c| {
    let index = c.arg0;
    let e = unsafe { &*c.arg1.cast::<SiftSegEntry>() };
    let xmin = c.value0 as u32;
    c.value1 = 0;
    if unsafe { sift_tomb_is_seg(c.arg1.cast()) } {
        return Ok(());
    }
    if e.kind == SIFT_SEG_IMMUTABLE {
        // SAFETY: caller upholds PG leaf call invariants.
        let rx = unsafe { pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 2, i32s_2: 4, p0: c.arg1).try_run()? };
        let follows = rx.b0 && ((rx.u32s_1.wrapping_sub(xmin)) as i32) > 0;
        c.value1 = if !rx.b0 || follows { e.ndocs } else { 0 };
    } else {
        let mut rwb = pg_leaf!(RootPredicate; i32s_0: 10, p1: c.arg1);
        unsafe {
            let _ = rwb.try_call();
        };
        if rwb.b0 {
            // SAFETY: caller upholds PG leaf call invariants.
            let rcr = unsafe { pg_leaf!(RootOptions; i32s_0: 2, p0: index).try_run()? };
            let mut ins = 0u64;
            unsafe {
                sift_rs_cwbuf_inserted_since(
                    index.cast(),
                    c.arg1.cast(),
                    rcr.p3.cast(),
                    xmin,
                    &mut ins,
                )
            }?;
            c.value1 = ins;
        }
    }
});

/// Public C entrypoint `sift_conn_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_connect(
    child_index: *mut c_void,
    parent_heap: *mut c_void,
    parent_index: *mut c_void,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let mut out_lin = 0u64;
            let mut eb2 = SiftErrBuf::zeroed();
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
    let im = unsafe { rel_meta_info(index)? };
    let mut children = conn_children_vec(im.oid)?;
    if children.is_empty() {
        let mut swap = 0u32;
        let mut eb2 = SiftErrBuf::zeroed();
        check_host_st(
            unsafe { sift_rs_col_swap_origin(heap, index, false, &mut swap, &mut eb2) },
            &eb2,
        )?;
        if swap != 0 {
            children = conn_children_vec(swap)?;
        }
    }
    if !children.is_empty() && unsafe { sift_col_track_on(index) } {
        unsafe { check_key(heap, index)? };
        let mut tag_att = 0i16;
        for ch in children {
            if tag_att == 0 {
                unsafe { sift_rs_scope_journal_tagatt(ch, heap, index, &mut tag_att) }?;
            }
        }
        let _ = unsafe { journal_make(index, 0, tag_att)? };
    }
    Ok(())
}

/// Public C entrypoint `sift_conn_relation_oid`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_relation_oid(
    index_table: u32,
    schema: *const c_char,
    name: *const c_char,
    lock: i32,
    missing_ok: bool,
) -> u32 {
    let mut out = 0u32;
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = conn_relation_oid_impl(index_table, schema, name, lock, missing_ok)?;
            Ok(())
        });
    }
    out
}

/// Public C entrypoint `sift_conn_text`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_text(s: *const SiftConnSpecC) -> *mut c_char {
    let mut out = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = conn_text_impl(&*s)?;
            Ok(())
        });
    }
    out
}
