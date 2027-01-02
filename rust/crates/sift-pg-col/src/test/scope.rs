use crate::abi::consts::SHARE_UPDATE_EXCLUSIVE_LOCK as SHARE_UPDATE_EXCL;
use crate::am::relation_access::ACCESS_SHARE_LOCK as ACCESS_SHARE;
use crate::am::relation_access::{NO_LOCK, SHARE_LOCK};
use crate::host::agg::{sift_keymap_type, sift_member_hash};
use crate::host::f1::{
    sift_col_unit_stored, sift_rs_col_begin_zones, sift_rs_col_close, sift_rs_col_log, sift_rs_col_next,
    sift_rs_col_open, sift_rs_cseg_unit_view, sift_rs_test_i64_contains, sift_rs_test_page_tombs,
    sift_rs_test_scope_floor_emit, sift_rs_test_sort_tombs_by_seq,
};
use crate::host::types::{SIFT_TOMB_DELETE, SiftColUnitC, SiftTombC};
use crate::leaves::testing;
use crate::pg_prim::{
    sift_cpg_arg_i64_array, sift_cpg_col_open_index, sift_cpg_dir_read, sift_cpg_maint_lock, sift_cpg_maint_unlock,
    sift_cpg_mcxt_current, sift_cpg_tid_datum, sift_cpg_tomb_find_seg,
};
use crate::scope::journal::SiftConnStampC;
use crate::test::misc::{TEST_ROW_EXCL as ROW_EXCL, wbuf_test_schema};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::CallArgs;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::active_snapshot;
use sift_pg_base::pg::externs::UnlockPage;
use sift_pg_base::pg::externs::index_close;
use sift_pg_base::pg::externs::relation_close;
use sift_pg_base::pg::externs::table_close;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::server::table_open;
use sift_pg_base::sys::pg_fcinfo_flinfo;
use sift_pg_base::sys::pg_fmgr_extra;
use sift_pg_base::sys::pg_fmgr_mcxt;
use sift_pg_base::sys::pg_set_fmgr_extra;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::LockPage;
use sift_pg_sys::pg::get_fn_expr_argtype;
use sift_pg_sys::pg::pfree;
const EXCL_LOCK: c_int = 7;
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
    static mut sift_test_wbuf_key_leaf: c_int;
}
use crate::test::misc::cstr_arg;
pub(super) fn open_col(oid: u32, lock: c_int, am_only: i64) -> Result<*mut c_void, SiftError> {
    unsafe {
        host_out(Default::default(), |index, eb| testing::sift_cm_test_index_open(oid, lock, am_only != 0, index, eb))
    }
}
pub(super) fn scope_spec(idx: &sift_abi::HostRel, ord: i64) -> Result<(usize, &[u8], i32), SiftError> {
    let (mut count, mut key, mut journals) = Default::default();
    unsafe {
        host_result!(testing::sift_cm_test_scope_spec(idx.as_ptr().cast(), ord, &mut count, &mut key, &mut journals))?;
        Ok((count as usize, sift_pg_base::cstr::cstr_bytes(key.cast()), journals as i32))
    }
}
fn srf_put_nonnull(rsi: crate::pg_prim::Rows<'_>, vals: &[usize]) -> Result<(), SiftError> {
    let nulls = [false; 8];
    crate::pg_prim::srf_put(rsi, &vals, &nulls)
}
fn put_tomb_row(
    rsi: crate::pg_prim::Rows<'_>,
    key: u64,
    xid: u32,
    cid: u32,
    kind: i32,
    flags: i32,
) -> Result<(), SiftError> {
    let blk = (key >> 16) as u32;
    let off = (key & 0xFFFF) as u16;
    let v = [sift_cpg_tid_datum(blk, off)?, xid as usize, cid as usize, kind as u32 as usize, flags as u32 as usize];
    crate::pg_prim::srf_put(rsi, &v, &[false; 5])
}
fn in_scope_eval_rs(fcinfo: &sift_abi::HostCallInfo, keys: &[i64]) -> Result<usize, SiftError> {
    unsafe {
        let indexoid = crate::pg_prim::rel_must_exist(fcinfo.args().value::<u32>(0))?;
        if fcinfo.args().is_null(2) {
            return Ok(0);
        }
        if fcinfo.args().is_null(1) {
            host_result!(crate::am::relation_access::sift_r3_raise_err_try(
                1,
                c"sift.in_scope: key_name must not be null".as_ptr(),
                ptr::null(),
                ptr::null()
            ))?;
            return Ok(0);
        }
        let (sc_u0, sc_u1, sc_u2, sc_i1) = {
            let mut sc_u0 = Default::default();
            let mut sc_u1 = Default::default();
            let mut sc_u2 = Default::default();
            let mut sc_i1 = Default::default();
            host_result!(testing::sift_cm_test_snapshot_key(
                fcinfo.as_ptr().cast(),
                &mut sc_u0,
                &mut sc_u1,
                &mut sc_u2,
                &mut sc_i1
            ))
            .map(|()| (sc_u0, sc_u1, sc_u2, sc_i1))
        }?;
        let (xmin, xmax, curcid, fk) = (sc_u0 as u32, sc_u1 as u32, sc_u2 as u32, sc_i1);
        let extra = pg_fmgr_extra(pg_fcinfo_flinfo(fcinfo.as_ptr().cast())).cast::<InScopeRs>();
        let stale = extra.is_null() || {
            let st = &*extra;
            st.index != indexoid
                || st.keys.as_slice() != keys
                || st.xmin != xmin
                || st.xmax != xmax
                || st.curcid != curcid
        };
        let st = if stale {
            let mut keys = keys.to_vec();
            let fn_mcxt = pg_fmgr_mcxt(pg_fcinfo_flinfo(fcinfo.as_ptr().cast()));
            let (members, n) = {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(fn_mcxt);
                let idx = open_col(indexoid, ACCESS_SHARE, 1)?;
                let hoid = (*idx.cast::<sift_abi::HostRel>()).indexed_table().unwrap_or_default();
                let heap = guard(|| table_open(hoid, ACCESS_SHARE))?;
                let kname = cstr_arg(fcinfo, 1)?;
                let mut mc_p4 = ptr::null_mut();
                let mut mc_u0: u64 = 0;
                let mr = host_result!(testing::sift_cm_test_scope_members(
                    heap.cast(),
                    idx,
                    kname.as_ptr().cast_mut().cast(),
                    keys.as_mut_ptr().cast(),
                    keys.len() as i64,
                    &mut mc_p4,
                    &mut mc_u0
                ));
                {
                    table_close(heap, NO_LOCK);
                    index_close(idx.cast(), NO_LOCK);
                }
                mr?;
                (mc_p4.cast(), mc_u0 as u32)
            };
            let state = InScopeRs { index: indexoid, xmin, xmax, curcid, keys, members, n };
            if extra.is_null() {
                {
                    let (b, _) = sift_pg_base::pg::mcxt::pg_own_box(fn_mcxt.cast(), state)?;
                    pg_set_fmgr_extra(pg_fcinfo_flinfo(fcinfo.as_ptr().cast()), b.cast());
                    b
                }
            } else {
                let old = extra.replace(state);
                if !old.members.is_null() {
                    pfree(old.members.cast());
                }
                extra
            }
        } else {
            extra
        };
        Ok(usize::from(sift_rs_test_i64_contains(sift_pg_base::guard::opt_slice((*st).members, (*st).n as usize), fk)))
    }
}
fn run_tomb_ops(fcinfo: &sift_abi::HostCallInfo, w: i64, result: &mut u64) -> Result<(), SiftError> {
    unsafe {
        if w == 6 || w == 7 {
            let rsi = crate::pg_prim::init_srf(fcinfo)?;
            let idx = open_col(fcinfo.args().value::<u32>(0), ACCESS_SHARE, 0)?;
            let r = (|| -> Result<(), SiftError> {
                let log =
                    sift_rs_col_log(&*idx.cast(), true)?.map_or(core::ptr::null_mut(), sift_abi::HostF1Log::as_ptr);
                if log.is_null() {
                    return Ok(());
                }
                if w == 6 {
                    let test_tomb_info = testing::sift_cm_test_tomb_info(log.cast());
                    let (ents, recent, nents, nrec) = (
                        test_tomb_info.entries.cast::<SiftTombC>(),
                        test_tomb_info.recent.cast::<SiftTombC>(),
                        test_tomb_info.nentries as usize,
                        test_tomb_info.nrecent as usize,
                    );
                    let n = nents + nrec;
                    let mut all = Vec::<SiftTombC>::with_capacity(n);
                    if nents > 0 {
                        all.extend_from_slice(sift_pg_base::guard::opt_slice(ents, nents));
                    }
                    if nrec > 0 {
                        all.extend_from_slice(sift_pg_base::guard::opt_slice(recent, nrec));
                    }
                    sift_rs_test_sort_tombs_by_seq(&mut all);
                    let mut st: *mut c_void = ptr::null_mut();
                    let lr = (|| -> Result<(), SiftError> {
                        let mut at = 0;
                        while let Some(&t) = all.get(at) {
                            if u16::from(t.kind) == 6 {
                                let slots = crate::host::f1::sift_dv_slots_of(
                                    all[at..].as_ptr().cast(),
                                    (all.len() - at) as u32,
                                ) as usize;
                                if slots == 0 {
                                    return Err(SiftError::corrupt_index("malformed DVEC slot sequence"));
                                }
                                if st.is_null() {
                                    let bc_res = {
                                        host_out(Default::default(), |bc_res, eb| {
                                            testing::sift_cm_test_settle_begin(idx, bc_res, eb)
                                        })
                                    }?;
                                    st = bc_res;
                                }
                                let (kc_u1, kc_p3) = {
                                    let mut kc_u1 = Default::default();
                                    let mut kc_p3 = Default::default();
                                    host_result!(testing::sift_cm_test_record_keys(
                                        st,
                                        all[at..].as_mut_ptr().cast(),
                                        slots as u64,
                                        &mut kc_u1,
                                        &mut kc_p3
                                    ))
                                    .map(|()| (kc_u1, kc_p3))
                                }?;
                                let keys = kc_p3.cast::<u64>();
                                let nkeys = kc_u1 as usize;
                                for &key in sift_pg_base::guard::opt_slice(keys, nkeys) {
                                    put_tomb_row(rsi, key, t.xid, t.cid, i32::from(SIFT_TOMB_DELETE), 0x8000)?;
                                }
                                at += slots;
                            } else {
                                put_tomb_row(rsi, t.key, t.xid, t.cid, i32::from(t.kind), i32::from(t.flags))?;
                                at += 1;
                            }
                        }
                        Ok(())
                    })();
                    if !st.is_null() {
                        let er = host_result!(testing::sift_cm_test_settle_end(st));
                        lr?;
                        er?;
                    } else {
                        lr?;
                    }
                } else {
                    let mut dv: CSiftDvRec = FromZeros::new_zeroed();
                    let mut walk = ptr::null_mut();
                    let lr = (|| -> Result<(), SiftError> {
                        loop {
                            let mut slots = 0;
                            host_result!(testing::sift_cm_test_walk_next(
                                log.cast(),
                                &mut walk,
                                (&raw mut dv).cast(),
                                &mut slots
                            ))?;
                            if slots == 0 {
                                break;
                            }
                            if slots == 1 {
                                continue;
                            }
                            let r = &dv;
                            let v = [
                                r.xid as usize,
                                r.cid as usize,
                                r.generation as usize,
                                r.desc.part as usize,
                                r.desc.count as usize,
                                usize::from(r.bitmap),
                            ];
                            srf_put_nonnull(rsi, &v)?;
                        }
                        Ok(())
                    })();
                    let er = host_result!(testing::sift_cm_test_walk_end(walk));
                    lr?;
                    er?;
                }
                Ok(())
            })();
            index_close(idx.cast(), ACCESS_SHARE);
            r
        } else if w == 10 {
            let rel = crate::test::misc::open_arg_relation(fcinfo, ROW_EXCL)?;
            let r = (|| -> Result<usize, SiftError> {
                let (snap, _segs, _nsegs, _ver, _meta) = host_out(
                    (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut()),
                    |(snap, segs, nsegs, ver, meta), eb| sift_cpg_dir_read(&*rel, snap, segs, nsegs, ver, meta, eb),
                )?;
                let e = sift_cpg_tomb_find_seg(snap.cast());
                if e.is_null() {
                    let rname = (*rel).name();
                    let msg = sift_pg_base::cstr::cstring_lossy(format!("relation \"{rname}\" has no tombstone log"));
                    host_result!(crate::am::relation_access::sift_r3_raise_err_try(
                        7,
                        msg.as_ptr(),
                        ptr::null(),
                        c"Delete a row of a sift_table, or give a column index track_changes.".as_ptr()
                    ))?;
                    return Ok(0);
                }
                let (tc_b2, tc_i1) = {
                    let mut tc_b2 = Default::default();
                    let mut tc_i1 = Default::default();
                    host_result!(testing::sift_cm_test_tomb_page(
                        rel.cast(),
                        u64::from((*e).header_blk),
                        fcinfo.args().value::<bool>(1),
                        fcinfo.args().value::<bool>(2),
                        &mut tc_b2,
                        &mut tc_i1
                    ))
                    .map(|()| (tc_b2, tc_i1))
                }?;
                crate::test::misc::res_row(fcinfo, &[usize::from(tc_b2), tc_i1 as usize], &[false; 2])
            })();
            relation_close(rel, NO_LOCK);
            *result = r? as u64;
            Ok(())
        } else if w == 11 {
            let idx = crate::test::misc::open_arg_relation(fcinfo, ROW_EXCL)?;
            let r = (|| -> Result<usize, SiftError> {
                let log = if crate::am::tramps::sift_col_is_index(idx) {
                    sift_rs_col_log(&*idx, true)?.map_or(core::ptr::null_mut(), sift_abi::HostF1Log::as_ptr)
                } else {
                    ptr::null_mut()
                };
                if log.is_null() {
                    let rname = (*idx).name();
                    crate::common::raise_col_err(
                        7,
                        &format!("relation \"{rname}\" is not a column index with a tombstone log"),
                    )?;
                    return Ok(0);
                }
                let has_b3 = !fcinfo.args().is_null(3);
                let tc_b0: bool = !fcinfo.args().is_null(1);
                let tc_b1: bool = !fcinfo.args().is_null(2);
                let mut tc_u0: u64 = 0;
                let mut tc_u1: u64 = 0;
                let mut tc_u2: u64 = 0;
                let mut tc_u3: u64 = 0;
                if tc_b0 {
                    tc_u0 = fcinfo.args().value::<i64>(1) as u64;
                }
                if tc_b1 {
                    tc_u1 = u64::from(fcinfo.args().value::<u32>(2));
                }
                {
                    host_result!(testing::sift_cm_test_tomb_channel(
                        log.cast(),
                        tc_b0,
                        tc_u0,
                        tc_b1,
                        tc_u1,
                        has_b3 && { fcinfo.args().value::<bool>(3) },
                        has_b3,
                        idx.cast(),
                        &mut tc_u2,
                        &mut tc_u3
                    ))
                }?;
                crate::test::misc::res_row(fcinfo, &[tc_u2 as usize, tc_u3 as usize], &[false; 2])
            })();
            relation_close(idx, ROW_EXCL);
            *result = r? as u64;
            Ok(())
        } else {
            let rsi = crate::pg_prim::init_srf(fcinfo)?;
            let idx = open_col(fcinfo.args().value::<u32>(0), ACCESS_SHARE, 0)?;
            let hoid = (*idx.cast::<sift_abi::HostRel>()).indexed_table().unwrap_or_default();
            let heap = guard(|| table_open(hoid, ACCESS_SHARE))?;
            let r = (|| -> Result<(), SiftError> {
                let log =
                    sift_rs_col_log(&*idx.cast(), true)?.map_or(core::ptr::null_mut(), sift_abi::HostF1Log::as_ptr);
                let test_tomb_info = testing::sift_cm_test_tomb_info(log.cast());
                let (ents, recent, nents, nrec) = (
                    test_tomb_info.entries.cast(),
                    test_tomb_info.recent.cast(),
                    test_tomb_info.nentries as u32,
                    test_tomb_info.nrecent as u32,
                );
                let src = {
                    let snap = active_snapshot()?.ok_or_else(|| SiftError::invariant("missing test snapshot"))?;
                    sift_rs_col_open(&*heap, &*idx.cast(), snap.as_ref(), &*sift_cpg_mcxt_current(), 0, None)?
                };
                let lr = (|| -> Result<(), SiftError> {
                    sift_rs_col_begin_zones(src, &[], &[], 0, u32::MAX)?;
                    let (mut unit, mut uv) =
                        (<SiftColUnitC as FromZeros>::new_zeroed(), <SiftCUnitViewC as FromZeros>::new_zeroed());
                    while sift_rs_col_next(src, &mut unit)? {
                        let Some((seg, u)) = sift_col_unit_stored(&unit) else {
                            continue;
                        };
                        if !sift_rs_cseg_unit_view(seg, u, &mut uv)? {
                            continue;
                        }
                        host_result!(testing::sift_cm_test_keyed_load((&raw mut uv).cast()))?;
                        let (v_keyed, v_nrows, v_npages) = (uv.keyed, uv.nrows, uv.npages);
                        let (mut pa, mut po, mut tm) = (0u32, 0u32, 0u32);
                        for p in 0..v_npages {
                            let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
                            let pc_res = {
                                host_out(Default::default(), |pc_res, eb| {
                                    testing::sift_cm_test_unit_page(
                                        (&raw mut uv).cast(),
                                        u64::from(unit.sb),
                                        i64::from(p),
                                        offmask.as_mut_ptr().cast(),
                                        pc_res,
                                        eb,
                                    )
                                })
                            }?;
                            let lo = pc_res << 16;
                            let (mut any, mut own) = (0u32, 0u32);
                            if !log.is_null() {
                                {
                                    sift_rs_test_page_tombs(
                                        sift_pg_base::guard::opt_slice(ents, nents as usize),
                                        lo,
                                        &offmask,
                                        &mut any,
                                        &mut own,
                                    );
                                    sift_rs_test_page_tombs(
                                        sift_pg_base::guard::opt_slice(recent, nrec as usize),
                                        lo,
                                        &offmask,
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
                            seg.entry.seg_gen as usize,
                            unit.sb as usize,
                            usize::from(v_keyed),
                            v_nrows as usize,
                            v_npages as usize,
                            pa as usize,
                            po as usize,
                            tm as usize,
                        ];
                        srf_put_nonnull(rsi, &d)?;
                    }
                    Ok(())
                })();
                let cr = host_result!(sift_rs_col_close(src.as_ptr()));
                lr.and(cr)
            })();
            {
                table_close(heap, ACCESS_SHARE);
                index_close(idx.cast(), ACCESS_SHARE);
            }
            r
        }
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
    unsafe {
        let (p, bs, k) = (&mut *arg.cast::<ParParticipantC>(), &*bs, &**kv);
        let a1 = sift_pg_base::view::slice_i32(av, 2).get(1).copied().unwrap_or(ptr::null_mut());
        p.batches += 1;
        let n_raw = usize::from(bs.n_raw);
        let nwords = n_raw.div_ceil(64) as i32;
        let k_valid = sift_pg_base::view::slice_i32(k.valid_mut_ptr(), nwords);
        let k_bytes = sift_pg_base::view::slice_i32(k.data_mut_ptr().cast::<u8>(), (n_raw * 8) as i32);
        let val_views = a1.as_ref().map(|val| {
            (
                val,
                sift_pg_base::view::slice_i32(val.valid_mut_ptr(), nwords),
                sift_pg_base::view::slice_i32(val.data_mut_ptr().cast::<u8>(), (n_raw * 8) as i32),
            )
        });
        let read_i64 = |b: &[u8], r: usize| {
            i64::from_ne_bytes(b.get(r * 8..r * 8 + 8).and_then(|s| s.try_into().ok()).unwrap_or([0; 8]))
        };
        for r in 0..n_raw {
            if !bs.all_active && ((bs.mask.get(r >> 6).copied().unwrap_or(0) >> (r & 63)) & 1) == 0 {
                continue;
            }
            let slot = if !k.all_valid && ((k_valid.get(r >> 6).copied().unwrap_or(0) >> (r & 63)) & 1) == 0 {
                63
            } else {
                read_i64(k_bytes, r) as usize
            };
            if let Some(cnt) = p.n.get_mut(slot) {
                *cnt += 1;
            }
            if let Some((val, val_valid, val_bytes)) = val_views {
                if val.all_valid || ((val_valid.get(r >> 6).copied().unwrap_or(0) >> (r & 63)) & 1) != 0 {
                    if let Some(sum) = p.sum.get_mut(slot) {
                        *sum += read_i64(val_bytes, r);
                    }
                }
            }
        }
    }
}
pub(crate) fn sift_cm_scope_hash(fcinfo: &sift_abi::HostCallInfo, result_out: &mut u64) -> Result<(), SiftError> {
    unsafe {
        let typid = get_fn_expr_argtype(pg_fcinfo_flinfo(fcinfo.as_ptr().cast()).cast(), 0);
        if !sift_keymap_type(typid) {
            return host_result!(crate::am::relation_access::sift_r3_raise_err_try(
                14,
                c"a member is a text, varchar or uuid value".as_ptr(),
                ptr::null(),
                ptr::null()
            ));
        }
        let dc_res = fcinfo.args().value::<i64>(0) as u64;
        (*result_out) = sift_member_hash(typid, dc_res as usize);
        Ok(())
    }
}
pub(crate) fn sift_cm_scope_rows(fcinfo: &sift_abi::HostCallInfo, b0: bool) -> Result<(), SiftError> {
    unsafe {
        let rsi = crate::pg_prim::init_srf(fcinfo)?;
        let idx = open_col(fcinfo.args().value::<u32>(0), ACCESS_SHARE, 1)?;
        let r = host_result!(testing::sift_cm_test_scope_rows(idx, b0, rsi.as_ptr().cast()));
        index_close(idx.cast(), ACCESS_SHARE);
        r
    }
}
pub(crate) fn sift_cm_scope_journals(
    i0: i64,
    fcinfo: &sift_abi::HostCallInfo,
    result_out: &mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let w = i0;
        if w == 5 {
            let mut idx = ptr::null_mut();
            host_result!(sift_cpg_col_open_index(fcinfo.args().value::<u32>(0), ROW_EXCL, &mut idx))?;
            let r = (|| -> Result<(), SiftError> {
                host_result!(sift_cpg_maint_lock(&*idx, true, &mut false))?;
                let dr = host_result!(testing::sift_cm_test_clear_floor(idx.cast()));
                let ur = host_result!(sift_cpg_maint_unlock(&*idx));
                dr.and(ur)
            })();
            index_close(idx, ROW_EXCL);
            r
        } else {
            let idx = open_col(fcinfo.args().value::<u32>(0), ACCESS_SHARE, 1)?;
            let r = (|| -> Result<(), SiftError> {
                let (_snap, _segs, _nsegs, _ver, meta) = host_out(
                    (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut()),
                    |(snap, segs, nsegs, ver, meta), eb| {
                        sift_cpg_dir_read(&*idx.cast(), snap, segs, nsegs, ver, meta, eb)
                    },
                )?;
                let index = &*idx.cast::<sift_abi::HostRel>();
                let (ns, _, _) = scope_spec(index, -1)?;
                if w == 3 {
                    let name_p = cstr_arg(fcinfo, 1)?;
                    let name = name_p.to_bytes();
                    let mut filled = false;
                    for i in 0..ns {
                        if scope_spec(index, i as i64)?.1 == name {
                            let mut floor = [SiftConnStampC::default(); 3];
                            host_result!(testing::sift_cm_test_scope_floor(
                                meta.cast(),
                                i as i64,
                                floor.as_mut_ptr().cast()
                            ))?;
                            filled = floor[0].lineage != 0;
                        }
                    }
                    (*result_out) = u64::from(filled);
                } else {
                    let rsi = crate::pg_prim::init_srf(fcinfo)?;
                    let mut floors = [[SiftConnStampC::default(); 3]; 8];
                    let mut nj = [0i32; 8];
                    for s in 0..ns.min(8) {
                        nj[s] = scope_spec(index, s as i64)?.2;
                        host_result!(testing::sift_cm_test_scope_floor(
                            meta.cast(),
                            s as i64,
                            floors[s].as_mut_ptr().cast()
                        ))?;
                    }
                    sift_rs_test_scope_floor_emit(&mut *rsi.as_ptr(), &nj[..ns as usize], floors.as_flattened())?;
                }
                Ok(())
            })();
            index_close(idx.cast(), ACCESS_SHARE);
            r
        }
    }
}
pub(crate) fn sift_cm_scope_evaluate(
    fcinfo: &sift_abi::HostCallInfo,
    i0: i64,
    out_b0: &mut bool,
    out_u0: &mut u64,
) -> Result<(), SiftError> {
    unsafe {
        if fcinfo.args().is_null(0) || fcinfo.args().is_null(1) || fcinfo.args().is_null(3) {
            (*out_b0) = true;
            return Ok(());
        }
        if i0 == 6 {
            let key = fcinfo.args().value::<i64>(3);
            (*out_u0) = in_scope_eval_rs(fcinfo, &[key])? as u64;
            Ok(())
        } else {
            let (mut elems, mut nulls, mut n) = (ptr::null_mut(), ptr::null_mut(), 0);
            (host_result!(sift_cpg_arg_i64_array(fcinfo, 3, &mut elems, &mut nulls, &mut n)))?;
            let mut keys = Vec::with_capacity(n.max(0) as usize);
            let elem_s = sift_pg_base::view::slice_i32(elems, n);
            for (i, &null) in sift_pg_base::view::slice_i32(nulls, n).iter().enumerate() {
                if null {
                    (*out_b0) = true;
                    return Ok(());
                }
                keys.push(elem_s[i] as i64);
            }
            (*out_u0) = in_scope_eval_rs(fcinfo, &keys)? as u64;
            Ok(())
        }
    }
}
pub(crate) fn sift_cm_scope_probe(
    fcinfo: &sift_abi::HostCallInfo,
    out_i0: &mut i64,
    out_b0: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let idx = open_col(fcinfo.args().value::<u32>(0), ACCESS_SHARE, 1)?;
        let mut sc_b0: bool = false;
        let mut sc_i3 = 0i64;
        let r = host_result!(testing::sift_cm_test_probe_journals(
            idx,
            i64::from(fcinfo.args().value::<i32>(1)),
            i64::from(fcinfo.args().value::<i32>(2)),
            &mut sc_i3,
            &mut sc_b0
        ));
        index_close(idx.cast(), NO_LOCK);
        r?;
        (*out_i0) = sc_i3;
        (*out_b0) = sc_b0;
        Ok(())
    }
}
pub(crate) fn sift_cm_scope_validate(
    idx: &sift_abi::HostRel,
    fcinfo: &sift_abi::HostCallInfo,
) -> Result<bool, SiftError> {
    unsafe {
        guard(|| LockPage(idx.as_ptr().cast(), 0, EXCL_LOCK))?;
        let result = host_out(false, |o, eb| {
            testing::sift_cm_test_scope_check(fcinfo.as_ptr().cast(), idx.as_ptr().cast(), o, eb)
        });
        UnlockPage(idx.as_ptr(), 0, EXCL_LOCK);
        result
    }
}
pub(crate) fn sift_cm_scope_tomb(
    fcinfo: &sift_abi::HostCallInfo,
    i0: i64,
    result_out: &mut u64,
) -> Result<(), SiftError> {
    run_tomb_ops(fcinfo, i0, &mut (*result_out))
}
pub(crate) fn sift_cm_scope_connect(fcinfo: &sift_abi::HostCallInfo) -> Result<(), SiftError> {
    unsafe {
        let ch = open_col(fcinfo.args().value::<u32>(0), ACCESS_SHARE, 0)?;
        let pa = open_col(fcinfo.args().value::<u32>(1), SHARE_UPDATE_EXCL, 0)?;
        let hoid = (*pa.cast::<sift_abi::HostRel>()).indexed_table().unwrap_or_default();
        let heap = guard(|| table_open(hoid, SHARE_LOCK))?;
        let r = crate::host::f1::conn_connect(&*ch.cast(), &*heap.cast(), &*pa.cast());
        table_close(heap, NO_LOCK);
        index_close(pa.cast(), NO_LOCK);
        index_close(ch.cast(), NO_LOCK);
        r
    }
}
pub(crate) fn sift_cm_scope_buffer(
    i0: i64,
    fcinfo: &sift_abi::HostCallInfo,
    result_out: &mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let k = i0;
        if k == 1 || k == 3 {
            let v = if k == 1 {
                let g = sift_col_gkept_stat;
                [g[0] as usize, g[1] as usize, g[2] as usize, g[3] as usize]
            } else {
                let g = sift_col_gdead_stat;
                [
                    g[0] as usize,
                    g[1] as usize,
                    g[2] as usize,
                    super::gucs::SIFT_CSEG_DICT_BLOCKS.load(core::sync::atomic::Ordering::Relaxed) as usize,
                ]
            };
            let out = crate::test::misc::res_row(fcinfo, &v, &[false; 4])?;
            (*result_out) = out as u64;
            Ok(())
        } else {
            let idx = open_col(fcinfo.args().value::<u32>(0), ROW_EXCL, 0)?;
            guard(|| LockPage(idx.cast(), 0, EXCL_LOCK))?;
            let r = host_result!(testing::sift_cm_test_wait(i64::from(fcinfo.args().value::<i32>(1))));
            {
                UnlockPage(idx.cast(), 0, EXCL_LOCK);
                relation_close(idx.cast(), ROW_EXCL);
            }
            r
        }
    }
}
pub(crate) fn sift_cm_scope_prepare(fcinfo: &sift_abi::HostCallInfo, result_out: &mut u64) -> Result<(), SiftError> {
    unsafe {
        let idx = open_col(fcinfo.args().value::<u32>(0), ROW_EXCL, 0)?;
        let base_hash = wbuf_test_schema()?.hash;
        let hash = base_hash ^ (fcinfo.args().value::<i32>(1) as u32);
        sift_test_wbuf_key_leaf = fcinfo.args().value::<i32>(2);
        let r = host_result!(testing::sift_cm_test_set_hash(u64::from(hash), idx));
        relation_close(idx.cast(), ROW_EXCL);
        r?;
        (*result_out) = u64::from(base_hash);
        Ok(())
    }
}
