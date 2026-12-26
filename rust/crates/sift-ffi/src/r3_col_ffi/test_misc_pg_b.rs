//! Rust orchestration for `SIFT_TESTING` Format 1 scope/tomblog/conn/wbuf leaf ops
//! (replaces `sift_cpg_f1t_b_leaf` and `leaf_tomb_ops` previously in `col_f1_pg_test.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_host::SiftError;

use crate::agg2_planner_ffi::col_scope_keys::sift_keymap_type;
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip7_core_root::SIFT_OFFMASK_WORDS;
use crate::guard::host_try;
use crate::plan_pg_ffi::agg2_scope_keymap::sift_member_hash;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, cpg_call, sift_cpg_active_snap, sift_cpg_arg_bool, sift_cpg_arg_cstr,
    sift_cpg_arg_i32, sift_cpg_arg_i64, sift_cpg_arg_i64_array, sift_cpg_arg_isnull,
    sift_cpg_arg_oid, sift_cpg_arg_type, sift_cpg_arg_xid, sift_cpg_col_open_index,
    sift_cpg_dir_read, sift_cpg_fn_extra, sift_cpg_fn_mcxt, sift_cpg_index_close,
    sift_cpg_lock_page, sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_mcxt_current,
    sift_cpg_mcxt_switch, sift_cpg_pfree, sift_cpg_rel_close, sift_cpg_rel_indrelid,
    sift_cpg_rel_must_exist, sift_cpg_rel_name, sift_cpg_rel_open, sift_cpg_result_row,
    sift_cpg_set_fn_extra, sift_cpg_srf_init, sift_cpg_srf_put, sift_cpg_table_close,
    sift_cpg_table_open, sift_cpg_tid_datum, sift_cpg_tomb_find_seg, sift_cpg_unlock_page,
};
use crate::r3_col_ffi::test_misc_pg::{sift_cm_test_op, wbuf_test_schema_ptr};
use crate::r3_f1_bm_ffi::root::test_scope_sql::{
    SiftConnStampC, sift_rs_test_i64_contains, sift_rs_test_scope_floor_emit,
};
use crate::r3_f1_bm_ffi::root::test_sql::{
    sift_rs_test_page_tombs, sift_rs_test_sort_tombs_by_seq,
};
use crate::r3_f1_bm_ffi::root::tomblog::sift_rs_col_log;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_unit_view;
use crate::r3_f1_bm_ffi::track::SiftTombC;
use crate::r3_f1_ws_ffi::abi::SiftColUnitC;
use crate::r3_f1_ws_ffi::scan::source::ops::{
    sift_rs_col_begin_zones, sift_rs_col_close, sift_rs_col_next, sift_rs_col_open,
};
use crate::r3_f1_ws_ffi::scan::unit::seg::sift_col_unit_stored;

use super::am_host_a::{ACCESS_SHARE_LOCK as ACCESS_SHARE, NO_LOCK, SHARE_LOCK};
use super::test_misc_pg::TEST_ROW_EXCL as ROW_EXCL;
use crate::abi::consts::SHARE_UPDATE_EXCLUSIVE_LOCK as SHARE_UPDATE_EXCL;
use crate::r3_f1_bm_ffi::track::SIFT_TOMB_DELETE;

const EXCL_LOCK: c_int = 7;
const SIFT_TOMB_CAP: usize = 254;

#[repr(C)]
struct InScopeRs {
    index: u32,
    xmin: u32,
    xmax: u32,
    curcid: u32,
    keys: Vec<i64>,
    members: *mut i64,
    n: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct SiftDvDescC {
    part: u32,
    count: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct SiftDvRecC {
    xid: u32,
    cid: u32,
    gen_id: u64,
    desc: SiftDvDescC,
    bitmap: bool,
    _pad: [u8; 7],
    _tail: [u8; 1040],
}

use crate::flip2_f1::SiftCUnitViewC;

unsafe extern "C" {
    static mut sift_col_gkept_stat: [i64; 4];
    static mut sift_col_gdead_stat: [i64; 4];
    static mut sift_cseg_dict_blocks: u64;
    static mut sift_test_wbuf_key_leaf: c_int;
}

fn cstr_arg(fcinfo: *mut c_void, i: c_int) -> Result<*mut c_char, SiftError> {
    let mut p = ptr::null_mut();
    host_try(|eb| unsafe { sift_cpg_arg_cstr(fcinfo, i, &mut p, eb) })?;
    Ok(p)
}

fn open_col(oid: u32, lock: c_int, am_only: i64) -> Result<*mut c_void, SiftError> {
    let mut oc = CpgCall::default()
        .u(0, u64::from(oid))
        .i(0, i64::from(lock))
        .i(1, am_only);
    cpg_call(sift_cm_test_op, 2, &mut oc)?;
    Ok(oc.p[0])
}

fn put_tomb_row(
    rsi: *mut c_void,
    key: u64,
    xid: u32,
    cid: u32,
    kind: i32,
    flags: i32,
) -> Result<(), SiftError> {
    let blk = (key >> 16) as u32;
    let off = (key & 0xFFFF) as u16;
    let mut td = 0usize;
    host_try(|eb| unsafe { sift_cpg_tid_datum(blk, off, &mut td, eb) })?;
    let v = [
        td,
        xid as usize,
        cid as usize,
        kind as u32 as usize,
        flags as u32 as usize,
    ];
    host_try(|eb| unsafe { sift_cpg_srf_put(rsi, v.as_ptr(), [false; 5].as_ptr(), eb) })
}

fn in_scope_eval_rs(fcinfo: *mut c_void, keys: &[i64]) -> Result<usize, SiftError> {
    let mut indexoid = 0u32;
    host_try(|eb| unsafe {
        sift_cpg_rel_must_exist(sift_cpg_arg_oid(fcinfo, 0), &mut indexoid, eb)
    })?;
    if unsafe { sift_cpg_arg_isnull(fcinfo, 2) } {
        return Ok(0);
    }
    if unsafe { sift_cpg_arg_isnull(fcinfo, 1) } {
        host_try(|eb| unsafe {
            crate::r3_col_ffi::am_host_a::sift_r3_raise_err_try(
                1,
                c"sift.in_scope: key_name must not be null".as_ptr(),
                ptr::null(),
                ptr::null(),
                eb,
            )
        })?;
        return Ok(0);
    }
    let mut sc = CpgCall::default().p(0, fcinfo).i(0, 9);
    cpg_call(sift_cm_test_op, 37, &mut sc)?;
    let (xmin, xmax, curcid, fk) = (sc.u[0] as u32, sc.u[1] as u32, sc.u[2] as u32, sc.i[1]);
    let extra = unsafe { sift_cpg_fn_extra(fcinfo) }.cast::<InScopeRs>();
    let stale = extra.is_null()
        || unsafe {
            let st = &*extra;
            st.index != indexoid
                || st.keys.as_slice() != keys
                || st.xmin != xmin
                || st.xmax != xmax
                || st.curcid != curcid
        };
    let st = if stale {
        let fn_mcxt = unsafe { sift_cpg_fn_mcxt(fcinfo) };
        let old = unsafe { sift_cpg_mcxt_switch(fn_mcxt) };
        let r = (|| -> Result<(*mut i64, u32), SiftError> {
            let idx = open_col(indexoid, ACCESS_SHARE, 1)?;
            let mut heap = ptr::null_mut();
            let hoid = unsafe { sift_cpg_rel_indrelid(idx) };
            host_try(|eb| unsafe { sift_cpg_table_open(hoid, ACCESS_SHARE, &mut heap, eb) })?;
            let kname = cstr_arg(fcinfo, 1)?;
            let mut mc = CpgCall::default()
                .i(0, 4)
                .i(1, keys.len() as i64)
                .p(1, heap)
                .p(2, idx)
                .p(3, kname.cast())
                .p(5, keys.as_ptr().cast_mut().cast());
            let mr = cpg_call(sift_cm_test_op, 37, &mut mc);
            unsafe {
                sift_cpg_table_close(heap, NO_LOCK);
                sift_cpg_index_close(idx, NO_LOCK);
            }
            mr?;
            Ok((mc.p[4].cast(), mc.u[0] as u32))
        })();
        unsafe { sift_cpg_mcxt_switch(old) };
        let (members, n) = r?;
        if extra.is_null() {
            let b = Box::into_raw(Box::new(InScopeRs {
                index: indexoid,
                xmin,
                xmax,
                curcid,
                keys: keys.to_vec(),
                members,
                n,
            }));
            unsafe { sift_cpg_set_fn_extra(fcinfo, b.cast()) };
            b
        } else {
            unsafe {
                sift_cpg_pfree((*extra).members.cast());
                (*extra).members = members;
                (*extra).n = n;
                (*extra).keys = keys.to_vec();
                (*extra).index = indexoid;
                (*extra).xmin = xmin;
                (*extra).xmax = xmax;
                (*extra).curcid = curcid;
            }
            extra
        }
    } else {
        extra
    };
    Ok(usize::from(unsafe {
        sift_rs_test_i64_contains((*st).members, (*st).n, fk)
    }))
}

fn run_tomb_ops(fcinfo: *mut c_void, w: i64, c: &mut CpgCall) -> Result<(), SiftError> {
    if w == 6 || w == 7 {
        let mut rsi = ptr::null_mut();
        host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
        let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
        let r = (|| -> Result<(), SiftError> {
            let mut log = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_col_log(idx, true, &mut log, eb) })?;
            if log.is_null() {
                return Ok(());
            }
            if w == 6 {
                let mut lc = CpgCall::default().i(0, 0).p(1, log);
                cpg_call(sift_cm_test_op, 38, &mut lc)?;
                let (ents, recent, nents, nrec) = (
                    lc.p[2].cast::<SiftTombC>(),
                    lc.p[3].cast::<SiftTombC>(),
                    lc.u[0] as usize,
                    lc.u[1] as usize,
                );
                let n = nents + nrec;
                let mut all = Vec::<SiftTombC>::with_capacity(n);
                if nents > 0 {
                    all.extend_from_slice(unsafe { core::slice::from_raw_parts(ents, nents) });
                }
                if nrec > 0 {
                    all.extend_from_slice(unsafe { core::slice::from_raw_parts(recent, nrec) });
                }
                unsafe { sift_rs_test_sort_tombs_by_seq(all.as_mut_ptr(), n as u32) };
                let mut st: *mut c_void = ptr::null_mut();
                let mut i = 0usize;
                let lr = (|| -> Result<(), SiftError> {
                    while i < n {
                        let t = all[i];
                        if u16::from(t.kind) == 6 {
                            let slots = unsafe {
                                crate::f1_tbl_dml_ffi::f1_tomb_dv::sift_dv_slots_of(
                                    (&all[i] as *const SiftTombC).cast(),
                                    (n - i) as u32,
                                )
                            } as usize;
                            if st.is_null() {
                                let mut bc = CpgCall::default().i(0, 3).i(1, 0).p(1, idx);
                                cpg_call(sift_cm_test_op, 38, &mut bc)?;
                                st = bc.p[2];
                            }
                            let mut kc = CpgCall::default()
                                .i(0, 3)
                                .i(1, 1)
                                .p(1, st)
                                .p(2, (&raw const all[i]).cast_mut().cast())
                                .u(0, slots as u64);
                            cpg_call(sift_cm_test_op, 38, &mut kc)?;
                            let keys = kc.p[3].cast::<u64>();
                            let nkeys = kc.u[1] as usize;
                            for k in 0..nkeys {
                                put_tomb_row(
                                    rsi,
                                    unsafe { *keys.add(k) },
                                    t.xid,
                                    t.cid,
                                    i32::from(SIFT_TOMB_DELETE),
                                    0x8000,
                                )?;
                            }
                            i += slots;
                        } else {
                            put_tomb_row(
                                rsi,
                                t.key,
                                t.xid,
                                t.cid,
                                i32::from(t.kind),
                                i32::from(t.flags),
                            )?;
                            i += 1;
                        }
                    }
                    Ok(())
                })();
                if !st.is_null() {
                    let mut ec = CpgCall::default().i(0, 3).i(1, 2).p(1, st);
                    let er = cpg_call(sift_cm_test_op, 38, &mut ec);
                    lr?;
                    er?;
                } else {
                    lr?;
                }
            } else {
                let mut walk = [0u8; 256];
                let mut buf = [MaybeUninit::<SiftTombC>::zeroed(); SIFT_TOMB_CAP];
                let mut dv = MaybeUninit::<SiftDvRecC>::zeroed();
                let mut wc = CpgCall::default()
                    .i(0, 3)
                    .i(1, 3)
                    .p(1, walk.as_mut_ptr().cast())
                    .p(2, log);
                cpg_call(sift_cm_test_op, 38, &mut wc)?;
                let lr = (|| -> Result<(), SiftError> {
                    loop {
                        let mut nc = CpgCall::default()
                            .i(0, 3)
                            .i(1, 4)
                            .p(1, walk.as_mut_ptr().cast())
                            .p(2, buf.as_mut_ptr().cast())
                            .p(4, dv.as_mut_ptr().cast());
                        cpg_call(sift_cm_test_op, 38, &mut nc)?;
                        if nc.p[3].is_null() {
                            break;
                        }
                        if nc.u[0] == 1 {
                            continue;
                        }
                        let r = unsafe { dv.assume_init_ref() };
                        let v = [
                            r.xid as usize,
                            r.cid as usize,
                            r.gen_id as usize,
                            r.desc.part as usize,
                            r.desc.count as usize,
                            usize::from(r.bitmap),
                        ];
                        host_try(|eb| unsafe {
                            sift_cpg_srf_put(rsi, v.as_ptr(), [false; 6].as_ptr(), eb)
                        })?;
                    }
                    Ok(())
                })();
                let mut ec = CpgCall::default()
                    .i(0, 3)
                    .i(1, 5)
                    .p(1, walk.as_mut_ptr().cast());
                let er = cpg_call(sift_cm_test_op, 38, &mut ec);
                lr?;
                er?;
            }
            Ok(())
        })();
        unsafe { sift_cpg_index_close(idx, ACCESS_SHARE) };
        r
    } else if w == 10 {
        let mut oid = 0u32;
        host_try(|eb| unsafe {
            sift_cpg_rel_must_exist(sift_cpg_arg_oid(fcinfo, 0), &mut oid, eb)
        })?;
        let mut rel = ptr::null_mut();
        host_try(|eb| unsafe { sift_cpg_rel_open(oid, ROW_EXCL, &mut rel, eb) })?;
        let r = (|| -> Result<usize, SiftError> {
            let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
                (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
            host_try(|eb| unsafe {
                sift_cpg_dir_read(
                    rel, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
                )
            })?;
            let e = unsafe { sift_cpg_tomb_find_seg(snap) };
            if e.is_null() {
                let rname = unsafe { CStr::from_ptr(sift_cpg_rel_name(rel)) }.to_string_lossy();
                let msg =
                    std::ffi::CString::new(format!("relation \"{rname}\" has no tombstone log"))
                        .unwrap();
                host_try(|eb| unsafe {
                    crate::r3_col_ffi::am_host_a::sift_r3_raise_err_try(
                        7,
                        msg.as_ptr(),
                        ptr::null(),
                        c"Delete a row of a sift_table, or give a column index track_changes."
                            .as_ptr(),
                        eb,
                    )
                })?;
                return Ok(0);
            }
            let mut tc = CpgCall::default()
                .i(0, 1)
                .p(1, rel)
                .u(0, u64::from(unsafe { (*e).header_blk }))
                .b(0, unsafe { sift_cpg_arg_bool(fcinfo, 1) })
                .b(1, unsafe { sift_cpg_arg_bool(fcinfo, 2) });
            cpg_call(sift_cm_test_op, 38, &mut tc)?;
            let mut out = 0usize;
            let vals = [usize::from(tc.b[2]), tc.i[1] as usize];
            host_try(|eb| unsafe {
                sift_cpg_result_row(fcinfo, vals.as_ptr(), [false; 2].as_ptr(), &mut out, eb)
            })?;
            Ok(out)
        })();
        unsafe { sift_cpg_rel_close(rel, NO_LOCK) };
        c.u[0] = r? as u64;
        Ok(())
    } else if w == 11 {
        let mut oid = 0u32;
        host_try(|eb| unsafe {
            sift_cpg_rel_must_exist(sift_cpg_arg_oid(fcinfo, 0), &mut oid, eb)
        })?;
        let mut idx = ptr::null_mut();
        host_try(|eb| unsafe { sift_cpg_rel_open(oid, ROW_EXCL, &mut idx, eb) })?;
        let r = (|| -> Result<usize, SiftError> {
            let mut log = ptr::null_mut();
            if unsafe { crate::r3_col_ffi::am_tramps::sift_col_is_index(idx) } {
                host_try(|eb| unsafe { sift_rs_col_log(idx, true, &mut log, eb) })?;
            }
            if log.is_null() {
                let rname = unsafe { CStr::from_ptr(sift_cpg_rel_name(idx)) }.to_string_lossy();
                let msg = std::ffi::CString::new(format!(
                    "relation \"{rname}\" is not a column index with a tombstone log"
                ))
                .unwrap();
                host_try(|eb| unsafe {
                    crate::r3_col_ffi::am_host_a::sift_r3_raise_err_try(
                        7,
                        msg.as_ptr(),
                        ptr::null(),
                        ptr::null(),
                        eb,
                    )
                })?;
                return Ok(0);
            }
            let has_b3 = !unsafe { sift_cpg_arg_isnull(fcinfo, 3) };
            let mut tc = CpgCall::default()
                .i(0, 2)
                .p(1, idx)
                .p(2, log)
                .b(0, !unsafe { sift_cpg_arg_isnull(fcinfo, 1) })
                .b(1, !unsafe { sift_cpg_arg_isnull(fcinfo, 2) })
                .b(3, has_b3)
                .b(2, has_b3 && unsafe { sift_cpg_arg_bool(fcinfo, 3) });
            if tc.b[0] {
                tc.u[0] = unsafe { sift_cpg_arg_i64(fcinfo, 1) } as u64;
            }
            if tc.b[1] {
                tc.u[1] = u64::from(unsafe { sift_cpg_arg_xid(fcinfo, 2) });
            }
            cpg_call(sift_cm_test_op, 38, &mut tc)?;
            let mut out = 0usize;
            let vals = [tc.u[2] as usize, tc.u[3] as usize];
            host_try(|eb| unsafe {
                sift_cpg_result_row(fcinfo, vals.as_ptr(), [false; 2].as_ptr(), &mut out, eb)
            })?;
            Ok(out)
        })();
        unsafe { sift_cpg_rel_close(idx, ROW_EXCL) };
        c.u[0] = r? as u64;
        Ok(())
    } else {
        let mut rsi = ptr::null_mut();
        host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
        let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
        let hoid = unsafe { sift_cpg_rel_indrelid(idx) };
        let mut heap = ptr::null_mut();
        host_try(|eb| unsafe { sift_cpg_table_open(hoid, ACCESS_SHARE, &mut heap, eb) })?;
        let r = (|| -> Result<(), SiftError> {
            let mut log = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_col_log(idx, true, &mut log, eb) })?;
            let mut lc = CpgCall::default().i(0, 0).p(1, log);
            cpg_call(sift_cm_test_op, 38, &mut lc)?;
            let (ents, recent, nents, nrec) = (
                lc.p[2].cast(),
                lc.p[3].cast(),
                lc.u[0] as u32,
                lc.u[1] as u32,
            );
            let mut snap = ptr::null_mut();
            let mut src = ptr::null_mut();
            host_try(|eb| unsafe { sift_cpg_active_snap(&mut snap, eb) })?;
            host_try(|eb| unsafe {
                sift_rs_col_open(
                    heap,
                    idx,
                    snap,
                    sift_cpg_mcxt_current(),
                    0,
                    ptr::null(),
                    ptr::null(),
                    &mut src,
                    eb,
                )
            })?;
            let lr = (|| -> Result<(), SiftError> {
                host_try(|eb| unsafe {
                    sift_rs_col_begin_zones(src, ptr::null(), 0, ptr::null(), 0, 0, u32::MAX, eb)
                })?;
                let (mut unit, mut uv) = (
                    MaybeUninit::<SiftColUnitC>::zeroed(),
                    MaybeUninit::<SiftCUnitViewC>::zeroed(),
                );
                while {
                    let mut more = false;
                    host_try(|eb| unsafe {
                        sift_rs_col_next(src, unit.as_mut_ptr(), &mut more, eb)
                    })?;
                    more
                } {
                    let uref = unsafe { unit.assume_init_ref() };
                    let (mut seg_raw, mut u) = (ptr::null_mut::<c_void>(), 0u32);
                    if !unsafe { sift_col_unit_stored(uref, &mut seg_raw, &mut u) } {
                        continue;
                    }
                    let seg = seg_raw.cast::<SiftColSegmentC>();
                    let mut ok = false;
                    host_try(|eb| unsafe {
                        sift_rs_cseg_unit_view(seg, u, uv.as_mut_ptr().cast(), &mut ok, eb)
                    })?;
                    if !ok {
                        continue;
                    }
                    let mut kc = CpgCall::default()
                        .i(0, 4)
                        .i(1, 0)
                        .p(1, uv.as_mut_ptr().cast());
                    cpg_call(sift_cm_test_op, 38, &mut kc)?;
                    let (v_keyed, v_nrows, v_npages) = {
                        let vref = unsafe { uv.assume_init_ref() };
                        (vref.keyed, vref.nrows, vref.npages)
                    };
                    let (mut pa, mut po, mut tm) = (0u32, 0u32, 0u32);
                    for p in 0..v_npages {
                        let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
                        let mut pc = CpgCall::default()
                            .i(0, 4)
                            .i(1, 1)
                            .i(2, i64::from(p))
                            .u(0, u64::from(uref.sb))
                            .p(1, uv.as_mut_ptr().cast())
                            .p(2, offmask.as_mut_ptr().cast());
                        cpg_call(sift_cm_test_op, 38, &mut pc)?;
                        let lo = pc.u[1] << 16;
                        let (mut any, mut own) = (0u32, 0u32);
                        if !log.is_null() {
                            unsafe {
                                sift_rs_test_page_tombs(
                                    ents,
                                    nents,
                                    lo,
                                    offmask.as_ptr(),
                                    &mut any,
                                    &mut own,
                                );
                                sift_rs_test_page_tombs(
                                    recent,
                                    nrec,
                                    lo,
                                    offmask.as_ptr(),
                                    &mut any,
                                    &mut own,
                                );
                            }
                        }
                        pa += u32::from(any > 0);
                        po += u32::from(own > 0);
                        tm += own;
                    }
                    let d = [
                        unsafe { (*seg).entry.seg_gen } as usize,
                        uref.sb as usize,
                        usize::from(v_keyed),
                        v_nrows as usize,
                        v_npages as usize,
                        pa as usize,
                        po as usize,
                        tm as usize,
                    ];
                    host_try(|eb| unsafe {
                        sift_cpg_srf_put(rsi, d.as_ptr(), [false; 8].as_ptr(), eb)
                    })?;
                }
                Ok(())
            })();
            let cr = host_try(|eb| unsafe { sift_rs_col_close(src, eb) });
            lr.and(cr)
        })();
        unsafe {
            sift_cpg_table_close(heap, ACCESS_SHARE);
            sift_cpg_index_close(idx, ACCESS_SHARE);
        }
        r
    }
}

/// Rust-side dispatcher replacing `sift_cpg_f1t_b_leaf` for `test_f1_sql_b_exec.rs`.
pub(super) fn f1t_b_leaf_rs(op: i32, c: &mut CpgCall) -> Result<(), SiftError> {
    let fcinfo = c.p[0];
    match op {
        1 => {
            let typid = unsafe { sift_cpg_arg_type(fcinfo, 0) };
            if !sift_keymap_type(typid) {
                return host_try(|eb| unsafe {
                    crate::r3_col_ffi::am_host_a::sift_r3_raise_err_try(
                        14,
                        c"a member is a text, varchar or uuid value".as_ptr(),
                        ptr::null(),
                        ptr::null(),
                        eb,
                    )
                });
            }
            let mut dc = CpgCall::default().p(0, fcinfo).i(0, 0);
            cpg_call(sift_cm_test_op, 37, &mut dc)?;
            c.u[0] = unsafe { sift_member_hash(typid, dc.u[1] as usize) };
            Ok(())
        }
        2 => {
            let mut rsi = ptr::null_mut();
            host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
            let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 1)?;
            let mut sc = CpgCall::default().i(0, 1).p(1, idx).p(2, rsi).b(0, c.b[0]);
            let r = cpg_call(sift_cm_test_op, 37, &mut sc);
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE) };
            r
        }
        3 => {
            let w = c.i[0];
            if w == 5 {
                let mut idx = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_cpg_col_open_index(sift_cpg_arg_oid(fcinfo, 0), ROW_EXCL, &mut idx, eb)
                })?;
                let r = (|| -> Result<(), SiftError> {
                    host_try(|eb| unsafe { sift_cpg_maint_lock(idx, true, eb) })?;
                    let mut dc = CpgCall::default().i(0, 2).p(1, idx);
                    let dr = cpg_call(sift_cm_test_op, 33, &mut dc);
                    let ur = host_try(|eb| unsafe { sift_cpg_maint_unlock(idx, eb) });
                    dr.and(ur)
                })();
                unsafe { sift_cpg_index_close(idx, ROW_EXCL) };
                r
            } else {
                let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 1)?;
                let r = (|| -> Result<(), SiftError> {
                    let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
                        (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
                    host_try(|eb| unsafe {
                        sift_cpg_dir_read(
                            idx, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, eb,
                        )
                    })?;
                    let mut spc = CpgCall::default().i(0, 2).i(2, -1).p(1, idx);
                    cpg_call(sift_cm_test_op, 37, &mut spc)?;
                    let ns = spc.i[1] as usize;
                    if w == 3 {
                        let name_p = cstr_arg(fcinfo, 1)?;
                        let name = unsafe { CStr::from_ptr(name_p) }.to_bytes();
                        let mut filled = false;
                        for i in 0..ns {
                            let mut ic = CpgCall::default().i(0, 2).i(2, i as i64).p(1, idx);
                            cpg_call(sift_cm_test_op, 37, &mut ic)?;
                            if unsafe { CStr::from_ptr(ic.p[2].cast()) }.to_bytes() == name {
                                let mut floor = [SiftConnStampC::default(); 3];
                                let mut fc = CpgCall::default()
                                    .i(0, 3)
                                    .i(1, i as i64)
                                    .p(1, meta)
                                    .p(2, floor.as_mut_ptr().cast());
                                cpg_call(sift_cm_test_op, 37, &mut fc)?;
                                filled = floor[0].lineage != 0;
                            }
                        }
                        c.u[0] = u64::from(filled);
                    } else {
                        let mut rsi = ptr::null_mut();
                        host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
                        let mut floors = [[SiftConnStampC::default(); 3]; 8];
                        let mut nj = [0i32; 8];
                        for s in 0..ns.min(8) {
                            let mut ic = CpgCall::default().i(0, 2).i(2, s as i64).p(1, idx);
                            cpg_call(sift_cm_test_op, 37, &mut ic)?;
                            nj[s] = ic.i[3] as i32;
                            let mut fc = CpgCall::default()
                                .i(0, 3)
                                .i(1, s as i64)
                                .p(1, meta)
                                .p(2, floors[s].as_mut_ptr().cast());
                            cpg_call(sift_cm_test_op, 37, &mut fc)?;
                        }
                        host_try(|eb| unsafe {
                            sift_rs_test_scope_floor_emit(
                                rsi,
                                ns as c_int,
                                nj.as_ptr(),
                                floors[0].as_ptr(),
                                eb,
                            )
                        })?;
                    }
                    Ok(())
                })();
                unsafe { sift_cpg_index_close(idx, ACCESS_SHARE) };
                r
            }
        }
        4 => {
            if unsafe {
                sift_cpg_arg_isnull(fcinfo, 0)
                    || sift_cpg_arg_isnull(fcinfo, 1)
                    || sift_cpg_arg_isnull(fcinfo, 3)
            } {
                c.b[0] = true;
                return Ok(());
            }
            if c.i[0] == 6 {
                let key = unsafe { sift_cpg_arg_i64(fcinfo, 3) };
                c.u[0] = in_scope_eval_rs(fcinfo, &[key])? as u64;
                Ok(())
            } else {
                let (mut elems, mut nulls, mut n) = (ptr::null_mut(), ptr::null_mut(), 0);
                host_try(|eb| unsafe {
                    sift_cpg_arg_i64_array(fcinfo, 3, &mut elems, &mut nulls, &mut n, eb)
                })?;
                let mut keys = Vec::with_capacity(n.max(0) as usize);
                for i in 0..(n.max(0) as usize) {
                    if unsafe { *nulls.add(i) } {
                        c.b[0] = true;
                        return Ok(());
                    }
                    keys.push(unsafe { *elems.add(i) } as i64);
                }
                c.u[0] = in_scope_eval_rs(fcinfo, &keys)? as u64;
                Ok(())
            }
        }
        6 => {
            let mut sc = CpgCall::default().i(0, 2).i(2, c.i[0]).p(1, c.p[0]);
            cpg_call(sift_cm_test_op, 37, &mut sc)?;
            c.i[1] = sc.i[3];
            Ok(())
        }
        7 => {
            let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 1)?;
            let mut sc = CpgCall::default()
                .i(0, 5)
                .i(1, i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 1) }))
                .i(2, i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 2) }))
                .p(1, idx);
            let r = cpg_call(sift_cm_test_op, 37, &mut sc);
            unsafe { sift_cpg_index_close(idx, NO_LOCK) };
            r?;
            c.i[0] = sc.i[3];
            c.b[0] = sc.b[0];
            Ok(())
        }
        8 => {
            let idx = c.p[1];
            host_try(|eb| unsafe { sift_cpg_lock_page(idx, 0, EXCL_LOCK, eb) })?;
            let mut sc = CpgCall::default().p(0, fcinfo).p(1, idx).i(0, 6);
            let r = cpg_call(sift_cm_test_op, 37, &mut sc);
            unsafe { sift_cpg_unlock_page(idx, 0, EXCL_LOCK) };
            r?;
            c.b[0] = sc.b[0];
            Ok(())
        }
        9 => run_tomb_ops(fcinfo, c.i[0], c),
        10 => {
            let ch = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
            let pa = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 1) }, SHARE_UPDATE_EXCL, 0)?;
            let mut heap = ptr::null_mut();
            let hoid = unsafe { sift_cpg_rel_indrelid(pa) };
            host_try(|eb| unsafe { sift_cpg_table_open(hoid, SHARE_LOCK, &mut heap, eb) })?;
            let mut sc = CpgCall::default().i(0, 7).p(1, ch).p(2, heap).p(3, pa);
            let r = cpg_call(sift_cm_test_op, 37, &mut sc);
            unsafe {
                sift_cpg_table_close(heap, NO_LOCK);
                sift_cpg_index_close(pa, NO_LOCK);
                sift_cpg_index_close(ch, NO_LOCK);
            }
            r
        }
        11 => {
            let k = c.i[0];
            if k == 1 || k == 3 {
                let v =
                    if k == 1 {
                        let g = unsafe { sift_col_gkept_stat };
                        [g[0] as usize, g[1] as usize, g[2] as usize, g[3] as usize]
                    } else {
                        let g = unsafe { sift_col_gdead_stat };
                        [g[0] as usize, g[1] as usize, g[2] as usize, unsafe {
                            sift_cseg_dict_blocks
                        }
                            as usize]
                    };
                let mut out = 0usize;
                host_try(|eb| unsafe {
                    sift_cpg_result_row(fcinfo, v.as_ptr(), [false; 4].as_ptr(), &mut out, eb)
                })?;
                c.u[0] = out as u64;
                Ok(())
            } else {
                let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ROW_EXCL, 0)?;
                host_try(|eb| unsafe { sift_cpg_lock_page(idx, 0, EXCL_LOCK, eb) })?;
                let mut sc = CpgCall::default()
                    .i(0, 8)
                    .i(1, i64::from(unsafe { sift_cpg_arg_i32(fcinfo, 1) }));
                let r = cpg_call(sift_cm_test_op, 37, &mut sc);
                unsafe {
                    sift_cpg_unlock_page(idx, 0, EXCL_LOCK);
                    sift_cpg_rel_close(idx, ROW_EXCL);
                }
                r
            }
        }
        12 => {
            let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ROW_EXCL, 0)?;
            let schema = wbuf_test_schema_ptr()?.cast::<SiftColSchema>();
            let base_hash = unsafe { (*schema).hash };
            let hash = base_hash ^ (unsafe { sift_cpg_arg_i32(fcinfo, 1) } as u32);
            unsafe { sift_test_wbuf_key_leaf = sift_cpg_arg_i32(fcinfo, 2) };
            let mut dc = CpgCall::default().i(0, 3).p(1, idx).u(0, u64::from(hash));
            let r = cpg_call(sift_cm_test_op, 33, &mut dc);
            unsafe { sift_cpg_rel_close(idx, ROW_EXCL) };
            r?;
            c.u[0] = u64::from(base_hash);
            Ok(())
        }
        13 => {
            let mut dc = CpgCall::default().i(0, 4).p(1, c.p[0]);
            cpg_call(sift_cm_test_op, 33, &mut dc)
        }
        _ => Ok(()),
    }
}

#[repr(C)]
struct ParParticipantC {
    n: [i64; 64],
    sum: [i64; 64],
    batches: i64,
    runs: i64,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_par_count_rows(
    arg: *mut c_void,
    bs: *const crate::agg_exec_f2_ffi::CSiftBatchSel,
    kv: *const *mut crate::agg_exec_f2_ffi::CSiftVec,
    av: *const *mut crate::agg_exec_f2_ffi::CSiftVec,
) {
    let p = unsafe { &mut *arg.cast::<ParParticipantC>() };
    let bs = unsafe { &*bs };
    let k = unsafe { &**kv };
    let a1 = unsafe { *av.add(1) };
    p.batches += 1;
    for r in 0..usize::from(bs.n_raw) {
        if !bs.all_active && ((bs.mask[r >> 6] >> (r & 63)) & 1) == 0 {
            continue;
        }
        let slot = if !k.all_valid && ((unsafe { *k.valid.add(r >> 6) } >> (r & 63)) & 1) == 0 {
            63
        } else {
            unsafe { *k.data.cast::<i64>().add(r) as usize }
        };
        p.n[slot] += 1;
        if !a1.is_null() {
            let v1 = unsafe { &*a1 };
            if v1.all_valid || ((unsafe { *v1.valid.add(r >> 6) } >> (r & 63)) & 1) != 0 {
                p.sum[slot] += unsafe { *v1.data.cast::<i64>().add(r) };
            }
        }
    }
}
