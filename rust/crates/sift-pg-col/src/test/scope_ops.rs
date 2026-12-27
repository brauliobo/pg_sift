//! Rust orchestration for `SIFT_TESTING` Format 1 scope/tomblog/conn/wbuf leaf ops
//! (replaces `sift_cpg_f1t_b_leaf` and `leaf_tomb_ops` previously in `col_f1_pg_test.c`).

use crate::leaves::pg_leaf;
use crate::leaves::testing;
use core::ffi::{CStr, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_host::SiftError;

use crate::guard::host_try;
use crate::host::agg::{sift_keymap_type, sift_member_hash};
use crate::host::f1::{
    sift_col_unit_stored, sift_rs_col_begin_zones, sift_rs_col_close, sift_rs_col_log,
    sift_rs_col_next, sift_rs_col_open, sift_rs_cseg_unit_view, sift_rs_test_i64_contains,
    sift_rs_test_page_tombs, sift_rs_test_scope_floor_emit, sift_rs_test_sort_tombs_by_seq,
};
use crate::host::types::{SiftColSchema, SiftColSegmentC, SiftColUnitC, SiftTombC};
use crate::pg_prim::{
    sift_cpg_active_snap, sift_cpg_arg_bool, sift_cpg_arg_i32, sift_cpg_arg_i64,
    sift_cpg_arg_i64_array, sift_cpg_arg_isnull, sift_cpg_arg_oid, sift_cpg_arg_type,
    sift_cpg_arg_xid, sift_cpg_col_open_index, sift_cpg_dir_read, sift_cpg_fn_extra,
    sift_cpg_fn_mcxt, sift_cpg_index_close, sift_cpg_lock_page, sift_cpg_maint_lock,
    sift_cpg_maint_unlock, sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_pfree,
    sift_cpg_rel_close, sift_cpg_rel_indrelid, sift_cpg_rel_must_exist, sift_cpg_rel_name,
    sift_cpg_set_fn_extra, sift_cpg_srf_put, sift_cpg_table_close, sift_cpg_table_open,
    sift_cpg_tid_datum, sift_cpg_tomb_find_seg, sift_cpg_unlock_page,
};
use crate::scope::journal::SiftConnStampC;
use crate::test::misc_pg::wbuf_test_schema_ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use crate::abi::consts::SHARE_UPDATE_EXCLUSIVE_LOCK as SHARE_UPDATE_EXCL;
use crate::am::relation_access::{ACCESS_SHARE_LOCK as ACCESS_SHARE, NO_LOCK, SHARE_LOCK};
use crate::host::types::SIFT_TOMB_DELETE;
use crate::test::misc_pg::TEST_ROW_EXCL as ROW_EXCL;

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

use crate::host::types::{CSiftDvRec, SiftCUnitViewC};

unsafe extern "C" {
    static mut sift_col_gkept_stat: [i64; 4];
    static mut sift_col_gdead_stat: [i64; 4];
    static mut sift_cseg_dict_blocks: u64;
    static mut sift_test_wbuf_key_leaf: c_int;
}

use super::misc_pg::cstr_arg;
pub(super) fn open_col(oid: u32, lock: c_int, am_only: i64) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_leaf!(
            [index],
            testing::sift_cm_test_index_open,
            oid,
            lock,
            am_only != 0
        )
    }
}

fn scope_spec(idx: *mut c_void, ord: i64) -> Result<(i64, *mut c_void, i64), SiftError> {
    unsafe {
        pg_leaf!(
            [count, key, journals],
            testing::sift_cm_test_scope_spec,
            idx,
            ord
        )
    }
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
    unsafe { pg_leaf!(sift_cpg_tid_datum, blk, off, &mut td) }?;
    let v = [
        td,
        xid as usize,
        cid as usize,
        kind as u32 as usize,
        flags as u32 as usize,
    ];
    unsafe { pg_leaf!(sift_cpg_srf_put, rsi, v.as_ptr(), [false; 5].as_ptr()) }
}

fn in_scope_eval_rs(fcinfo: *mut sift_abi::HostCallInfo, keys: &[i64]) -> Result<usize, SiftError> {
    let mut indexoid = 0u32;
    unsafe {
        pg_leaf!(
            sift_cpg_rel_must_exist,
            sift_cpg_arg_oid(fcinfo, 0),
            &mut indexoid
        )
    }?;
    if unsafe { sift_cpg_arg_isnull(fcinfo, 2) } {
        return Ok(0);
    }
    if unsafe { sift_cpg_arg_isnull(fcinfo, 1) } {
        unsafe {
            pg_leaf!(
                crate::am::relation_access::sift_r3_raise_err_try,
                1,
                c"sift.in_scope: key_name must not be null".as_ptr(),
                ptr::null(),
                ptr::null()
            )
        }?;
        return Ok(0);
    }
    let (sc_u0, sc_u1, sc_u2, sc_i1) = unsafe {
        pg_leaf!(
            [sc_u0, sc_u1, sc_u2, sc_i1],
            testing::sift_cm_test_snapshot_key,
            fcinfo.cast()
        )
    }?;
    let (xmin, xmax, curcid, fk) = (sc_u0 as u32, sc_u1 as u32, sc_u2 as u32, sc_i1);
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
            let hoid = unsafe { sift_cpg_rel_indrelid(idx.cast()) };
            unsafe { pg_leaf!(sift_cpg_table_open, hoid, ACCESS_SHARE, &mut heap) }?;
            let kname = cstr_arg(fcinfo, 1)?;
            let mut mc_p4: *mut c_void = ptr::null_mut();
            let mut mc_u0: u64 = 0;
            let mr = unsafe {
                pg_leaf!(
                    testing::sift_cm_test_scope_members,
                    heap.cast(),
                    idx,
                    kname.cast(),
                    keys.as_ptr().cast_mut().cast(),
                    keys.len() as i64,
                    &mut mc_p4,
                    &mut mc_u0
                )
            };
            unsafe {
                sift_cpg_table_close(heap, NO_LOCK);
                sift_cpg_index_close(idx.cast(), NO_LOCK);
            }
            mr?;
            Ok((mc_p4.cast(), mc_u0 as u32))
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

fn run_tomb_ops(
    fcinfo: *mut sift_abi::HostCallInfo,
    w: i64,
    result: &mut u64,
) -> Result<(), SiftError> {
    if w == 6 || w == 7 {
        let rsi = unsafe { crate::pg_prim::init_srf(fcinfo) }?;
        let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
        let r = (|| -> Result<(), SiftError> {
            let mut log = ptr::null_mut();
            unsafe { pg_leaf!(sift_rs_col_log, idx.cast(), true, &mut log) }?;
            if log.is_null() {
                return Ok(());
            }
            if w == 6 {
                let test_tomb_info = unsafe { testing::sift_cm_test_tomb_info(log) };
                let (ents, recent, nents, nrec) = (
                    test_tomb_info.entries.cast::<SiftTombC>(),
                    test_tomb_info.recent.cast::<SiftTombC>(),
                    test_tomb_info.nentries as usize,
                    test_tomb_info.nrecent as usize,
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
                                crate::host::f1::sift_dv_slots_of(
                                    (&all[i] as *const SiftTombC).cast(),
                                    (n - i) as u32,
                                )
                            } as usize;
                            if st.is_null() {
                                let bc_res = unsafe {
                                    pg_leaf!([bc_res], testing::sift_cm_test_settle_begin, idx)
                                }?;
                                st = bc_res;
                            }
                            let (kc_u1, kc_p3) = unsafe {
                                pg_leaf!(
                                    [kc_u1, kc_p3],
                                    testing::sift_cm_test_record_keys,
                                    st,
                                    (&raw const all[i]).cast_mut().cast(),
                                    slots as u64
                                )
                            }?;
                            let keys = kc_p3.cast::<u64>();
                            let nkeys = kc_u1 as usize;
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
                    let er = unsafe { pg_leaf!(testing::sift_cm_test_settle_end, st) };
                    lr?;
                    er?;
                } else {
                    lr?;
                }
            } else {
                let mut walk = [0u8; 256];
                let mut buf = [MaybeUninit::<SiftTombC>::zeroed(); SIFT_TOMB_CAP];
                let mut dv = MaybeUninit::<CSiftDvRec>::zeroed();
                unsafe {
                    pg_leaf!(
                        testing::sift_cm_test_walk_begin,
                        walk.as_mut_ptr().cast(),
                        log
                    )
                }?;
                let lr = (|| -> Result<(), SiftError> {
                    loop {
                        let (nc_p3, nc_u0) = unsafe {
                            pg_leaf!(
                                [nc_p3, nc_u0],
                                testing::sift_cm_test_walk_next,
                                walk.as_mut_ptr().cast(),
                                buf.as_mut_ptr().cast(),
                                dv.as_mut_ptr().cast()
                            )
                        }?;
                        if nc_p3.is_null() {
                            break;
                        }
                        if nc_u0 == 1 {
                            continue;
                        }
                        let r = unsafe { dv.assume_init_ref() };
                        let v = [
                            r.xid as usize,
                            r.cid as usize,
                            r.generation as usize,
                            r.desc.part as usize,
                            r.desc.count as usize,
                            usize::from(r.bitmap),
                        ];
                        unsafe {
                            pg_leaf!(sift_cpg_srf_put, rsi, v.as_ptr(), [false; 6].as_ptr())
                        }?;
                    }
                    Ok(())
                })();
                let er =
                    unsafe { pg_leaf!(testing::sift_cm_test_walk_end, walk.as_mut_ptr().cast()) };
                lr?;
                er?;
            }
            Ok(())
        })();
        unsafe { sift_cpg_index_close(idx.cast(), ACCESS_SHARE) };
        r
    } else if w == 10 {
        let rel = super::misc_pg::open_arg_relation(fcinfo, ROW_EXCL)?;
        let r = (|| -> Result<usize, SiftError> {
            let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
                (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
            host_try(|eb| unsafe {
                sift_cpg_dir_read(
                    rel.cast(),
                    &mut snap,
                    &mut segs,
                    &mut nsegs,
                    &mut ver,
                    &mut meta,
                    eb,
                )
            })?;
            let e = unsafe { sift_cpg_tomb_find_seg(snap) };
            if e.is_null() {
                let rname =
                    unsafe { CStr::from_ptr(sift_cpg_rel_name(rel.cast())) }.to_string_lossy();
                let msg =
                    std::ffi::CString::new(format!("relation \"{rname}\" has no tombstone log"))
                        .unwrap();
                unsafe {
                    pg_leaf!(
                        crate::am::relation_access::sift_r3_raise_err_try,
                        7,
                        msg.as_ptr(),
                        ptr::null(),
                        c"Delete a row of a sift_table, or give a column index track_changes."
                            .as_ptr()
                    )
                }?;
                return Ok(0);
            }
            let (tc_b2, tc_i1) = unsafe {
                pg_leaf!(
                    [tc_b2, tc_i1],
                    testing::sift_cm_test_tomb_page,
                    rel.cast(),
                    u64::from({ (*e).header_blk }),
                    { sift_cpg_arg_bool(fcinfo, 1) },
                    { sift_cpg_arg_bool(fcinfo, 2) }
                )
            }?;
            super::misc_pg::res_row(fcinfo, &[usize::from(tc_b2), tc_i1 as usize], &[false; 2])
        })();
        unsafe { sift_cpg_rel_close(rel.cast(), NO_LOCK) };
        *result = r? as u64;
        Ok(())
    } else if w == 11 {
        let idx = super::misc_pg::open_arg_relation(fcinfo, ROW_EXCL)?;
        let r = (|| -> Result<usize, SiftError> {
            let mut log = ptr::null_mut();
            if unsafe { crate::am::tramps::sift_col_is_index(idx.cast()) } {
                unsafe { pg_leaf!(sift_rs_col_log, idx.cast(), true, &mut log) }?;
            }
            if log.is_null() {
                let rname =
                    unsafe { CStr::from_ptr(sift_cpg_rel_name(idx.cast())) }.to_string_lossy();
                crate::common::raise_col_err(
                    7,
                    &format!("relation \"{rname}\" is not a column index with a tombstone log"),
                )?;
                return Ok(0);
            }
            let has_b3 = !unsafe { sift_cpg_arg_isnull(fcinfo, 3) };
            let tc_b0: bool = !unsafe { sift_cpg_arg_isnull(fcinfo, 1) };
            let tc_b1: bool = !unsafe { sift_cpg_arg_isnull(fcinfo, 2) };
            let mut tc_u0: u64 = 0;
            let mut tc_u1: u64 = 0;
            let mut tc_u2: u64 = 0;
            let mut tc_u3: u64 = 0;
            if tc_b0 {
                tc_u0 = unsafe { sift_cpg_arg_i64(fcinfo, 1) } as u64;
            }
            if tc_b1 {
                tc_u1 = u64::from(unsafe { sift_cpg_arg_xid(fcinfo, 2) });
            }
            unsafe {
                pg_leaf!(
                    testing::sift_cm_test_tomb_channel,
                    log,
                    tc_b0,
                    tc_u0,
                    tc_b1,
                    tc_u1,
                    has_b3 && { sift_cpg_arg_bool(fcinfo, 3) },
                    has_b3,
                    idx.cast(),
                    &mut tc_u2,
                    &mut tc_u3
                )
            }?;
            super::misc_pg::res_row(fcinfo, &[tc_u2 as usize, tc_u3 as usize], &[false; 2])
        })();
        unsafe { sift_cpg_rel_close(idx.cast(), ROW_EXCL) };
        *result = r? as u64;
        Ok(())
    } else {
        let rsi = unsafe { crate::pg_prim::init_srf(fcinfo) }?;
        let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
        let hoid = unsafe { sift_cpg_rel_indrelid(idx.cast()) };
        let mut heap = ptr::null_mut();
        unsafe { pg_leaf!(sift_cpg_table_open, hoid, ACCESS_SHARE, &mut heap) }?;
        let r = (|| -> Result<(), SiftError> {
            let mut log = ptr::null_mut();
            unsafe { pg_leaf!(sift_rs_col_log, idx.cast(), true, &mut log) }?;

            let test_tomb_info = unsafe { testing::sift_cm_test_tomb_info(log) };
            let (ents, recent, nents, nrec) = (
                test_tomb_info.entries.cast(),
                test_tomb_info.recent.cast(),
                test_tomb_info.nentries as u32,
                test_tomb_info.nrecent as u32,
            );
            let src = unsafe { open_test_col_source(heap, idx.cast()) }?;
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
                    unsafe { pg_leaf!(sift_rs_col_next, src, unit.as_mut_ptr(), &mut more) }?;
                    more
                } {
                    let uref = unsafe { unit.assume_init_ref() };
                    let (mut seg_raw, mut u) = (ptr::null_mut::<c_void>(), 0u32);
                    if !unsafe { sift_col_unit_stored(uref, &mut seg_raw, &mut u) } {
                        continue;
                    }
                    let seg = seg_raw.cast::<SiftColSegmentC>();
                    let mut ok = false;
                    unsafe {
                        pg_leaf!(
                            sift_rs_cseg_unit_view,
                            seg,
                            u,
                            uv.as_mut_ptr().cast(),
                            &mut ok
                        )
                    }?;
                    if !ok {
                        continue;
                    }
                    unsafe { pg_leaf!(testing::sift_cm_test_keyed_load, uv.as_mut_ptr().cast()) }?;
                    let (v_keyed, v_nrows, v_npages) = {
                        let vref = unsafe { uv.assume_init_ref() };
                        (vref.keyed, vref.nrows, vref.npages)
                    };
                    let (mut pa, mut po, mut tm) = (0u32, 0u32, 0u32);
                    for p in 0..v_npages {
                        let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
                        let pc_res = unsafe {
                            pg_leaf!(
                                [pc_res],
                                testing::sift_cm_test_unit_page,
                                uv.as_mut_ptr().cast(),
                                u64::from(uref.sb),
                                i64::from(p),
                                offmask.as_mut_ptr().cast()
                            )
                        }?;
                        let lo = pc_res << 16;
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
                    unsafe { pg_leaf!(sift_cpg_srf_put, rsi, d.as_ptr(), [false; 8].as_ptr()) }?;
                }
                Ok(())
            })();
            let cr = unsafe { pg_leaf!(sift_rs_col_close, src) };
            lr.and(cr)
        })();
        unsafe {
            sift_cpg_table_close(heap, ACCESS_SHARE);
            sift_cpg_index_close(idx.cast(), ACCESS_SHARE);
        }
        r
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
    bs: *const crate::host::types::agg::CSiftBatchSel,
    kv: *const *mut crate::host::types::agg::CSiftVec,
    av: *const *mut crate::host::types::agg::CSiftVec,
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

unsafe fn open_test_col_source(
    heap: *mut sift_abi::HostRel,
    idx: *mut sift_abi::HostRel,
) -> Result<*mut c_void, SiftError> {
    let (mut snap, mut src, nil) = (ptr::null_mut(), ptr::null_mut(), ptr::null());
    unsafe { pg_leaf!(sift_cpg_active_snap, &mut snap) }?;
    let cx = unsafe { sift_cpg_mcxt_current() };
    host_try(|eb| unsafe {
        sift_rs_col_open(heap, idx, snap, cx, 0, nil, ptr::null(), &mut src, eb)
    })?;
    Ok(src)
}

pub(crate) fn sift_cm_scope_hash(
    fcinfo: *mut sift_abi::HostCallInfo,
    result_out: &mut u64,
) -> Result<(), SiftError> {
    let typid = unsafe { sift_cpg_arg_type(fcinfo, 0) };
    if !sift_keymap_type(typid) {
        return unsafe {
            pg_leaf!(
                crate::am::relation_access::sift_r3_raise_err_try,
                14,
                c"a member is a text, varchar or uuid value".as_ptr(),
                ptr::null(),
                ptr::null()
            )
        };
    }
    let dc_res = unsafe { pg_leaf!([dc_res], testing::sift_cm_test_argument, fcinfo.cast()) }?;
    (*result_out) = unsafe { sift_member_hash(typid, dc_res as usize) };
    Ok(())
}

pub(crate) fn sift_cm_scope_rows(
    fcinfo: *mut sift_abi::HostCallInfo,
    b0: bool,
) -> Result<(), SiftError> {
    let rsi = unsafe { crate::pg_prim::init_srf(fcinfo) }?;
    let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 1)?;
    let r = unsafe { pg_leaf!(testing::sift_cm_test_scope_rows, idx, b0, rsi) };
    unsafe { sift_cpg_index_close(idx.cast(), ACCESS_SHARE) };
    r
}

pub(crate) fn sift_cm_scope_journals(
    i0: i64,
    fcinfo: *mut sift_abi::HostCallInfo,
    result_out: &mut u64,
) -> Result<(), SiftError> {
    let w = i0;
    if w == 5 {
        let mut idx = ptr::null_mut();
        unsafe {
            pg_leaf!(
                sift_cpg_col_open_index,
                sift_cpg_arg_oid(fcinfo, 0),
                ROW_EXCL,
                &mut idx
            )
        }?;
        let r = (|| -> Result<(), SiftError> {
            unsafe { pg_leaf!(sift_cpg_maint_lock, idx, true) }?;
            let dr = unsafe { pg_leaf!(testing::sift_cm_test_clear_floor, idx.cast()) };
            let ur = unsafe { pg_leaf!(sift_cpg_maint_unlock, idx) };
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
                    idx.cast(),
                    &mut snap,
                    &mut segs,
                    &mut nsegs,
                    &mut ver,
                    &mut meta,
                    eb,
                )
            })?;
            let (spc_i1, _, _) = scope_spec(idx, -1)?;
            let ns = spc_i1 as usize;
            if w == 3 {
                let name_p = cstr_arg(fcinfo, 1)?;
                let name = unsafe { CStr::from_ptr(name_p) }.to_bytes();
                let mut filled = false;
                for i in 0..ns {
                    let (_, ic_p2, _) = scope_spec(idx, i as i64)?;
                    if unsafe { CStr::from_ptr(ic_p2.cast()) }.to_bytes() == name {
                        let mut floor = [SiftConnStampC::default(); 3];
                        unsafe {
                            pg_leaf!(
                                testing::sift_cm_test_scope_floor,
                                meta,
                                i as i64,
                                floor.as_mut_ptr().cast()
                            )
                        }?;
                        filled = floor[0].lineage != 0;
                    }
                }
                (*result_out) = u64::from(filled);
            } else {
                let rsi = unsafe { crate::pg_prim::init_srf(fcinfo) }?;
                let mut floors = [[SiftConnStampC::default(); 3]; 8];
                let mut nj = [0i32; 8];
                for s in 0..ns.min(8) {
                    let (_, _, ic_i3) = scope_spec(idx, s as i64)?;
                    nj[s] = ic_i3 as i32;
                    unsafe {
                        pg_leaf!(
                            testing::sift_cm_test_scope_floor,
                            meta,
                            s as i64,
                            floors[s].as_mut_ptr().cast()
                        )
                    }?;
                }
                unsafe {
                    pg_leaf!(
                        sift_rs_test_scope_floor_emit,
                        rsi,
                        ns as c_int,
                        nj.as_ptr(),
                        floors[0].as_ptr()
                    )
                }?;
            }
            Ok(())
        })();
        unsafe { sift_cpg_index_close(idx.cast(), ACCESS_SHARE) };
        r
    }
}

pub(crate) fn sift_cm_scope_evaluate(
    fcinfo: *mut sift_abi::HostCallInfo,
    i0: i64,
    out_b0: &mut bool,
    out_u0: &mut u64,
) -> Result<(), SiftError> {
    if unsafe {
        sift_cpg_arg_isnull(fcinfo, 0)
            || sift_cpg_arg_isnull(fcinfo, 1)
            || sift_cpg_arg_isnull(fcinfo, 3)
    } {
        (*out_b0) = true;
        return Ok(());
    }
    if i0 == 6 {
        let key = unsafe { sift_cpg_arg_i64(fcinfo, 3) };
        (*out_u0) = in_scope_eval_rs(fcinfo, &[key])? as u64;
        Ok(())
    } else {
        let (mut elems, mut nulls, mut n) = (ptr::null_mut(), ptr::null_mut(), 0);
        unsafe {
            pg_leaf!(
                sift_cpg_arg_i64_array,
                fcinfo,
                3,
                &mut elems,
                &mut nulls,
                &mut n
            )
        }?;
        let mut keys = Vec::with_capacity(n.max(0) as usize);
        for i in 0..(n.max(0) as usize) {
            if unsafe { *nulls.add(i) } {
                (*out_b0) = true;
                return Ok(());
            }
            keys.push(unsafe { *elems.add(i) } as i64);
        }
        (*out_u0) = in_scope_eval_rs(fcinfo, &keys)? as u64;
        Ok(())
    }
}

pub(super) fn journal_count(idx: *mut c_void, ord: i64) -> Result<c_int, SiftError> {
    Ok(scope_spec(idx, ord)?.2 as c_int)
}

pub(crate) fn sift_cm_scope_probe(
    fcinfo: *mut sift_abi::HostCallInfo,
    out_i0: &mut i64,
    out_b0: &mut bool,
) -> Result<(), SiftError> {
    let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 1)?;
    let mut sc_b0: bool = false;
    let mut sc_i3: i64 = 0;
    let r = unsafe {
        pg_leaf!(
            testing::sift_cm_test_probe_journals,
            idx,
            i64::from({ sift_cpg_arg_i32(fcinfo, 1) }),
            i64::from({ sift_cpg_arg_i32(fcinfo, 2) }),
            &mut sc_i3,
            &mut sc_b0
        )
    };
    unsafe { sift_cpg_index_close(idx.cast(), NO_LOCK) };
    r?;
    (*out_i0) = sc_i3;
    (*out_b0) = sc_b0;
    Ok(())
}

pub(crate) fn sift_cm_scope_validate(
    p1: *mut c_void,
    fcinfo: *mut sift_abi::HostCallInfo,
    result_out: &mut bool,
) -> Result<(), SiftError> {
    let idx = p1;
    unsafe { pg_leaf!(sift_cpg_lock_page, idx.cast(), 0, EXCL_LOCK) }?;
    let mut sc_res: bool = false;
    let r = unsafe {
        pg_leaf!(
            testing::sift_cm_test_scope_check,
            fcinfo.cast(),
            idx,
            &mut sc_res
        )
    };
    unsafe { sift_cpg_unlock_page(idx.cast(), 0, EXCL_LOCK) };
    r?;
    (*result_out) = sc_res;
    Ok(())
}

pub(crate) fn sift_cm_scope_tomb(
    fcinfo: *mut sift_abi::HostCallInfo,
    i0: i64,
    result_out: &mut u64,
) -> Result<(), SiftError> {
    run_tomb_ops(fcinfo, i0, &mut (*result_out))
}

pub(crate) fn sift_cm_scope_connect(fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    let ch = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ACCESS_SHARE, 0)?;
    let pa = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 1) }, SHARE_UPDATE_EXCL, 0)?;
    let mut heap = ptr::null_mut();
    let hoid = unsafe { sift_cpg_rel_indrelid(pa.cast()) };
    unsafe { pg_leaf!(sift_cpg_table_open, hoid, SHARE_LOCK, &mut heap) }?;
    let r = unsafe { pg_leaf!(testing::sift_cm_test_connect, ch, heap.cast(), pa) };
    unsafe {
        sift_cpg_table_close(heap, NO_LOCK);
        sift_cpg_index_close(pa.cast(), NO_LOCK);
        sift_cpg_index_close(ch.cast(), NO_LOCK);
    }
    r
}

pub(crate) fn sift_cm_scope_buffer(
    i0: i64,
    fcinfo: *mut sift_abi::HostCallInfo,
    result_out: &mut u64,
) -> Result<(), SiftError> {
    let k = i0;
    if k == 1 || k == 3 {
        let v = if k == 1 {
            let g = unsafe { sift_col_gkept_stat };
            [g[0] as usize, g[1] as usize, g[2] as usize, g[3] as usize]
        } else {
            let g = unsafe { sift_col_gdead_stat };
            [
                g[0] as usize,
                g[1] as usize,
                g[2] as usize,
                unsafe { sift_cseg_dict_blocks } as usize,
            ]
        };
        let out = super::misc_pg::res_row(fcinfo, &v, &[false; 4])?;
        (*result_out) = out as u64;
        Ok(())
    } else {
        let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ROW_EXCL, 0)?;
        unsafe { pg_leaf!(sift_cpg_lock_page, idx.cast(), 0, EXCL_LOCK) }?;
        let r = unsafe {
            pg_leaf!(
                testing::sift_cm_test_wait,
                i64::from({ sift_cpg_arg_i32(fcinfo, 1) })
            )
        };
        unsafe {
            sift_cpg_unlock_page(idx.cast(), 0, EXCL_LOCK);
            sift_cpg_rel_close(idx.cast(), ROW_EXCL);
        }
        r
    }
}

pub(crate) fn sift_cm_scope_prepare(
    fcinfo: *mut sift_abi::HostCallInfo,
    result_out: &mut u64,
) -> Result<(), SiftError> {
    let idx = open_col(unsafe { sift_cpg_arg_oid(fcinfo, 0) }, ROW_EXCL, 0)?;
    let schema = wbuf_test_schema_ptr()?.cast::<SiftColSchema>();
    let base_hash = unsafe { (*schema).hash };
    let hash = base_hash ^ (unsafe { sift_cpg_arg_i32(fcinfo, 1) } as u32);
    unsafe { sift_test_wbuf_key_leaf = sift_cpg_arg_i32(fcinfo, 2) };
    let r = unsafe { pg_leaf!(testing::sift_cm_test_set_hash, u64::from(hash), idx) };
    unsafe { sift_cpg_rel_close(idx.cast(), ROW_EXCL) };
    r?;
    (*result_out) = u64::from(base_hash);
    Ok(())
}

pub(crate) fn sift_cm_scope_unlock(p0: *mut c_void) -> Result<(), SiftError> {
    unsafe { pg_leaf!(testing::sift_cm_test_update_dir, p0) }
}
