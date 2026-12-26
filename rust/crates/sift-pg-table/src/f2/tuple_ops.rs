//! Extended fast-path Rust handlers for shared slot/tuple/SRF/validation/index-build/
//! tuplesort/truncate ops, eliminating duplicate and boilerplate C switch cases from
//! `src/host_pg/table_f1_pg.c` and `src/host_pg/table_f1_pg_slots.c`.

use crate::host::MemoryContextGetParent;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::externs::{bms_free, bms_is_member, bms_next_member};
use sift_pg_base::sys::{self, pg_layout};

use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;

use crate::am::col_opts::sift_rs_key_order_parse;
use crate::common::cstr_str;
use crate::f2::leaf::{
    OP_AST, OP_CSTR_TO_TEXT_DATUM, OP_DERIVED, OP_OPT_SRF, OP_SLOT_TUP, OP_UTIL_VAL_OP,
    SiftTblLeafArgs, syscat, tbl_call,
};
use crate::host::{mcxt_delete, sift_key_from_tid, sift_key_to_tid};
use crate::host::{sift_mem_end, sift_mem_used, sift_rs_r3_mem_init};
use crate::types::CF1IndexDelItem;
use crate::types::{OP_F1_PG_TUP, OP_F1_PG_XACT, rd_at, wr_at};
use sift_pg_base::guard::host_try;

unsafe extern "C" {
    static ActivePortal: *mut c_void;
    static SnapshotAnyData: c_void;
    fn GetHeapamTableAmRoutine() -> *const c_void;
}

#[repr(C)]
struct BuildSnapshotRs {
    cx: *mut c_void,
    _cleanup: [u8; 24],
    blocks: u64,
    scans: u64,
    snapshot: *mut c_void,
}

pub fn fast_q_ext(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> Option<u64> {
    unsafe {
        match op {
            25 => {
                let a = &mut *p0.cast_mut().cast::<SiftTblLeafArgs>();
                let h = a.p[0];
                let ix = a.p[1];
                let h_id = rd_at::<u32>(h, pg_layout().relation_id);
                let ix_id = rd_at::<u32>(ix, pg_layout().relation_id);
                let h_spc = rd_at::<u32>(h, pg_layout().relation_spc);
                let h_db = rd_at::<u32>(h, pg_layout().relation_db);
                let h_rn = rd_at::<u32>(h, pg_layout().relation_number);
                let ix_spc = rd_at::<u32>(ix, pg_layout().relation_spc);
                let ix_db = rd_at::<u32>(ix, pg_layout().relation_db);
                let ix_rn = rd_at::<u32>(ix, pg_layout().relation_number);
                a.p[2] = ActivePortal;
                a.u[0] = u64::from(h_id) | (u64::from(ix_id) << 32);
                a.u[1] = u64::from(h_spc) | (u64::from(h_db) << 32);
                a.u[2] = u64::from(h_rn) | (u64::from(ix_spc) << 32);
                a.u[3] = u64::from(ix_db) | (u64::from(ix_rn) << 32);
                let tam: *const c_void = rd_at(h, pg_layout().relation_am);
                Some(u64::from(
                    !ActivePortal.is_null() && tam == GetHeapamTableAmRoutine(),
                ))
            }
            26 => {
                let b = &mut *p1.cast_mut().cast::<BuildSnapshotRs>();
                b.blocks = i0 as u64;
                let ps: *const c_void = rd_at(p0, pg_layout().relation_stats);
                b.scans = if !ps.is_null() {
                    rd_at::<u64>(ps, pg_layout().stat_scans)
                } else {
                    0
                };
                Some(0)
            }
            _ => None,
        }
    }
}

pub fn fast_op_ext(op: u32, a: &mut SiftTblLeafArgs) -> Option<Result<(), SiftError>> {
    unsafe {
        match op {
            OP_DERIVED if a.i[0] == 16 => {
                let mut n: c_int = 0;
                let mut syn: *const c_char = ptr::null();
                let r = host_try(|eb| {
                    sift_rs_key_order_parse(
                        a.p[0].cast(),
                        a.p[2].cast(),
                        &mut n,
                        true,
                        &mut syn,
                        eb,
                    )
                });
                a.p[1] = syn.cast_mut().cast();
                a.i[0] = i64::from(n);
                a.u[0] = 0;
                Some(r)
            }
            OP_SLOT_TUP if a.i[0] == 6 => {
                let rel = a.p[0];
                let rd_rel: *const c_void = rd_at(rel, pg_layout().relation_class);
                let desc: *const c_void = rd_at(rel, pg_layout().relation_desc);
                let ri = rd_at::<u8>(rd_rel, pg_layout().class_replident);
                a.u[1] = u64::from(sys::pg_tupdesc_natts(desc.cast()) as u32);
                let res = if ri == b'd' || ri == b'i' {
                    tbl_call(OP_SLOT_TUP, &[rel], &[], &[9]).map(|r| {
                        a.p[0] = r.p[0];
                    })
                } else {
                    a.p[0] = ptr::null_mut();
                    Ok(())
                };
                a.u[0] = u64::from(ri);
                Some(res)
            }
            OP_OPT_SRF if a.i[0] == 2 => {
                let mut v = [a.u[0] as usize, 0, 0, 0];
                let nl = [false, a.p[1].is_null(), false, a.p[3].is_null()];
                let res: Result<(), SiftError> = (|| {
                    if !a.p[1].is_null() {
                        v[1] = tbl_call(OP_CSTR_TO_TEXT_DATUM, &[a.p[1]], &[], &[])?.u[0] as usize;
                    }
                    v[2] = tbl_call(OP_CSTR_TO_TEXT_DATUM, &[a.p[2]], &[], &[])?.u[0] as usize;
                    if !a.p[3].is_null() {
                        v[3] = tbl_call(OP_CSTR_TO_TEXT_DATUM, &[a.p[3]], &[], &[])?.u[0] as usize;
                    }
                    let _ = tbl_call(
                        OP_F1_PG_TUP,
                        &[a.p[0], v.as_mut_ptr().cast(), nl.as_ptr().cast_mut().cast()],
                        &[],
                        &[39],
                    )?;
                    Ok(())
                })();
                a.u[0] = 0;
                Some(res)
            }
            OP_UTIL_VAL_OP if a.i[0] == 3 => {
                let b = &mut *a.p[0].cast::<BuildSnapshotRs>();
                b.snapshot = a.p[1];
                a.u[0] = 0;
                Some(Ok(()))
            }
            OP_UTIL_VAL_OP if a.i[0] == 4 => {
                let b = &*a.p[1].cast::<BuildSnapshotRs>();
                let parent = MemoryContextGetParent(b.cx);
                let mut held = [0u8; 160];
                let r = host_try(|eb| {
                    sift_rs_r3_mem_init(
                        held.as_mut_ptr().cast(),
                        c"concurrent validation".as_ptr(),
                        parent,
                        false,
                        1,
                        1,
                        1,
                        eb,
                    )
                });
                if r.is_ok() {
                    let _ = sift_mem_used(held.as_mut_ptr().cast());
                    sift_mem_end(held.as_mut_ptr().cast());
                }
                let d = mcxt_delete(b.cx);
                a.u[0] = 0;
                Some(r.and(d))
            }
            OP_F1_PG_TUP => match a.i[0] {
                8 => {
                    let r = tbl_call(OP_SLOT_TUP, &[a.p[0], a.p[1], a.p[2]], &[], &[4, 1]);
                    match r {
                        Ok(res) => {
                            let t = res.u[0] as usize as *mut c_void;
                            if a.i[1] != 0 {
                                let ip = rd_at::<CItemPointerData>(a.p[3], 0);
                                wr_at(t, pg_layout().heap_self, ip);
                                wr_at::<u32>(t, pg_layout().heap_table, a.u[0] as u32);
                            }
                            a.u[0] = t as usize as u64;
                            Some(Ok(()))
                        }
                        Err(e) => Some(Err(e)),
                    }
                }
                9 => {
                    let r = tbl_call(OP_SLOT_TUP, &[a.p[1], a.p[0], a.p[2], a.p[3]], &[], &[5, 1]);
                    a.u[0] = 0;
                    Some(r.map(|_| ()))
                }
                32 => {
                    let n = (a.i[1] as usize).min(8);
                    let vals = a.p[1].cast::<i64>();
                    let mut v = [0usize; 8];
                    let nl = [false; 8];
                    for k in 0..n {
                        v[k] = (*vals.add(k)) as usize;
                    }
                    Some(
                        tbl_call(
                            OP_F1_PG_TUP,
                            &[a.p[0], v.as_mut_ptr().cast(), nl.as_ptr().cast_mut().cast()],
                            &[],
                            &[40],
                        )
                        .map(|r| {
                            a.u[0] = r.u[0];
                        }),
                    )
                }
                36 if a.i[1] == 0 => {
                    let rel = a.p[0];
                    let bms = a.p[1];
                    let oldt = a.p[2];
                    let mt = a.p[3];
                    let mut attr = -1i32;
                    let mut hot = true;
                    while hot {
                        attr = bms_next_member(bms, attr);
                        if attr < 0 {
                            break;
                        }
                        let an = attr - 7;
                        if an <= 0 {
                            hot = false;
                            break;
                        }
                        match tbl_call(OP_F1_PG_TUP, &[rel, oldt, mt], &[], &[36, i64::from(an)]) {
                            Ok(r) => hot = r.u[0] != 0,
                            Err(e) => return Some(Err(e)),
                        }
                    }
                    a.u[0] = u64::from(hot);
                    Some(Ok(()))
                }
                51 if a.i[1] == 0 => {
                    let tbl = a.p[0];
                    let ii = a.p[1];
                    let sc = a.p[2];
                    let res: Result<(), SiftError> = (|| {
                        let base = tbl_call(OP_F1_PG_TUP, &[tbl, ii], &[], &[51, 4])?;
                        let mut attrs = tbl_call(OP_F1_PG_TUP, &[ii], &[], &[51, 7])?.p[0];
                        if !attrs.is_null() && bms_is_member(7, attrs) {
                            bms_free(attrs);
                            attrs = ptr::null_mut();
                        }
                        let conc = rd_at::<bool>(ii, pg_layout().index_concurrent);
                        let (sn, temp) = if !sc.is_null() {
                            (rd_at::<*mut c_void>(sc, pg_layout().scan_snapshot), false)
                        } else if conc {
                            let ts = tbl_call(OP_F1_PG_XACT, &[], &[], &[17])?.u[0] as usize
                                as *mut c_void;
                            let reg = tbl_call(OP_F1_PG_XACT, &[ts], &[], &[18])?.u[0] as usize
                                as *mut c_void;
                            (reg, true)
                        } else {
                            ((&raw const SnapshotAnyData).cast_mut(), false)
                        };
                        let mvcc =
                            rd_at::<c_int>(sn, pg_layout().snap_type) == pg_layout().snapshot_mvcc;
                        let oldest = if sn == (&raw const SnapshotAnyData).cast_mut() {
                            tbl_call(OP_F1_PG_XACT, &[tbl], &[], &[10])?.u[0]
                        } else {
                            0
                        };
                        a.p[0] = base.p[0];
                        a.p[1] = base.p[1];
                        a.p[2] = base.p[2];
                        a.p[3] = sn;
                        a.p[4] = attrs;
                        a.u[0] = u64::from(temp);
                        a.u[1] = u64::from(mvcc);
                        a.u[2] = oldest;
                        Ok(())
                    })();
                    Some(res)
                }
                52 if a.i[1] == 4 => {
                    let relid = u64::from(rd_at::<u32>(a.p[0], pg_layout().relation_id));
                    let res = (|| -> Result<bool, SiftError> {
                        let lst = tbl_call(OP_F1_PG_TUP, &[], &[relid], &[52, 6])?.p[0];
                        let mut trunc = true;
                        let len = if lst.is_null() {
                            0
                        } else {
                            rd_at::<c_int>(lst, pg_layout().list_length).max(0) as usize
                        };
                        let elems: *const *mut c_void = if len > 0 {
                            rd_at(lst, pg_layout().list_elements)
                        } else {
                            ptr::null()
                        };
                        for i in 0..len {
                            let de = *elems.add(i);
                            let nsp: *const c_void = rd_at(de, pg_layout().def_namespace);
                            let nm: *const c_char = rd_at(de, pg_layout().def_name);
                            if nsp.is_null() && !nm.is_null() && cstr_str(nm) == "vacuum_truncate" {
                                trunc = tbl_call(OP_AST, &[de], &[], &[13])?.u[0] != 0;
                            }
                        }
                        Ok(trunc)
                    })();
                    Some(res.map(|v| {
                        a.u[0] = u64::from(v);
                    }))
                }
                53 if a.i[1] == 9 => {
                    let desc: *mut c_void = rd_at(a.p[0], pg_layout().relation_desc);
                    let att = a.p[1].cast::<i16>();
                    let nk = a.i[2] as usize;
                    let mut ops = [0u32; 8];
                    let mut colls = [0u32; 8];
                    let res: Result<(), SiftError> = (|| {
                        for i in 0..nk {
                            let an = (*att.add(i) - 1) as usize;
                            let at = sys::pg_tupdesc_full_attr(desc.cast(), an);
                            let tid = sys::pg_att_type(at);
                            ops[i] =
                                tbl_call(OP_F1_PG_TUP, &[], &[u64::from(tid)], &[43])?.u[0] as u32;
                            colls[i] = sys::pg_att_collation(at);
                        }
                        let r = tbl_call(
                            OP_F1_PG_TUP,
                            &[
                                desc,
                                att.cast(),
                                ops.as_mut_ptr().cast(),
                                colls.as_mut_ptr().cast(),
                            ],
                            &[],
                            &[53, 20, nk as i64],
                        )?;
                        a.p[0] = r.p[0];
                        a.p[1] = r.p[1];
                        Ok(())
                    })();
                    a.u[0] = 0;
                    Some(res)
                }
                53 if a.i[1] == 11 => {
                    let desc: *mut c_void = rd_at(a.p[0], pg_layout().relation_desc);
                    let res = (|| -> Result<(), SiftError> {
                        let _ = tbl_call(OP_F1_PG_TUP, &[a.p[1], a.p[2]], &[], &[53, 3])?;
                        let _ = tbl_call(OP_F1_PG_TUP, &[a.p[3]], &[], &[5])?;
                        let sl = tbl_call(OP_F1_PG_TUP, &[desc], &[], &[53, 21])?.p[0];
                        a.p[0] = sl;
                        Ok(())
                    })();
                    a.u[0] = 0;
                    Some(res)
                }
                53 if a.i[1] == 16 => {
                    let sl = a.p[1];
                    Some(
                        tbl_call(OP_F1_PG_TUP, &[a.p[0], sl], &[], &[53, 22]).map(|r| {
                            a.u[0] = r.u[0];
                            a.u[1] = if r.u[0] != 0 {
                                sift_key_from_tid(sl.cast::<u8>().add(pg_layout().slot_tid).cast())
                            } else {
                                0
                            };
                        }),
                    )
                }
                51 if a.i[1] == 3 => {
                    wr_at::<bool>(a.p[0], pg_layout().index_broken, true);
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                51 if a.i[1] == 10 => {
                    let ds = a.p[0];
                    a.i[0] = i64::from(rd_at::<c_int>(ds, pg_layout().del_count));
                    a.i[1] = i64::from(rd_at::<c_int>(ds, pg_layout().del_space));
                    a.u[0] = u64::from(rd_at::<bool>(ds, pg_layout().del_bottomup));
                    Some(Ok(()))
                }
                51 if a.i[1] == 11 => {
                    let ds = a.p[0];
                    let it = a.p[1].cast::<CF1IndexDelItem>();
                    let n = rd_at::<c_int>(ds, pg_layout().del_count).max(0) as usize;
                    let deltids: *const u8 = rd_at(ds, pg_layout().del_tids);
                    let status: *const u8 = rd_at(ds, pg_layout().del_status);
                    for i in 0..n {
                        let d_p = deltids.add(i * pg_layout().size_tm_indexdelete);
                        let id = rd_at::<u16>(d_p.cast(), pg_layout().del_id);
                        let st_p = status.add(usize::from(id) * pg_layout().size_tm_indexstatus);
                        *it.add(i) = CF1IndexDelItem {
                            key: sift_key_from_tid(d_p.add(pg_layout().del_tid).cast()),
                            id: i32::from(id),
                            freespace: i32::from(rd_at::<u16>(
                                st_p.cast(),
                                pg_layout().status_space,
                            )),
                            knowndeletable: rd_at::<bool>(st_p.cast(), pg_layout().status_known),
                            _pad: [0; 7],
                        };
                    }
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                51 if a.i[1] == 12 => {
                    let ds = a.p[0];
                    let it = a.p[1].cast::<CF1IndexDelItem>();
                    let deltids: *mut u8 = rd_at(ds, pg_layout().del_tids);
                    let status: *mut u8 = rd_at(ds, pg_layout().del_status);
                    for i in 0..(a.u[0] as usize) {
                        let item = *it.add(i);
                        let d_p = deltids.add(i * pg_layout().size_tm_indexdelete);
                        sift_key_to_tid(item.key, d_p.add(pg_layout().del_tid).cast());
                        wr_at::<u16>(d_p.cast(), pg_layout().del_id, item.id as u16);
                        wr_at::<bool>(
                            status
                                .add((item.id as usize) * pg_layout().size_tm_indexstatus)
                                .cast(),
                            pg_layout().status_known,
                            item.knowndeletable,
                        );
                    }
                    wr_at::<c_int>(ds, pg_layout().del_count, a.i[2] as c_int);
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                53 if a.i[1] == 13 => {
                    let r1 = tbl_call(OP_F1_PG_TUP, &[a.p[1]], &[], &[5]);
                    let r2 = tbl_call(OP_F1_PG_TUP, &[a.p[0]], &[], &[53, 5]);
                    a.u[0] = 0;
                    Some(r1.and(r2).map(|_| ()))
                }
                53 if a.i[1] == 17 => {
                    let put = a.p[1];
                    let res = tbl_call(OP_F1_PG_TUP, &[put], &[], &[0]).and_then(|_| {
                        let vals: *mut u64 = rd_at(put, pg_layout().slot_values);
                        let isn: *mut bool = rd_at(put, pg_layout().slot_isnull);
                        *vals.add(0) = a.u[0];
                        *vals.add(1) = a.u[1];
                        *isn.add(0) = false;
                        *isn.add(1) = false;
                        tbl_call(OP_F1_PG_TUP, &[put], &[], &[1])?;
                        tbl_call(
                            OP_F1_PG_TUP,
                            &[a.p[0], put, ptr::null_mut()],
                            &[],
                            &[53, 10],
                        )
                    });
                    a.u[0] = 0;
                    Some(res.map(|_| ()))
                }
                53 if a.i[1] == 19 => {
                    let r1 = tbl_call(OP_F1_PG_TUP, &[a.p[0]], &[], &[5]);
                    let r2 = tbl_call(OP_F1_PG_TUP, &[a.p[1]], &[], &[5]);
                    let r3 = tbl_call(OP_F1_PG_TUP, &[a.p[2]], &[], &[53, 5]);
                    a.u[0] = 0;
                    Some(r1.and(r2).and(r3).map(|_| ()))
                }
                55 if a.i[1] == 1 => {
                    a.u[0] = u64::from(
                        !rd_at::<*mut c_void>(a.p[0], pg_layout().relation_triggers).is_null(),
                    );
                    Some(Ok(()))
                }
                55 if a.i[1] == 0 || a.i[1] == 2 => {
                    let rel = a.p[0];
                    let par = a.i[1] == 0;
                    let rd_rel: *const c_void = rd_at(rel, pg_layout().relation_class);
                    if par && rd_at::<bool>(rd_rel, pg_layout().class_hastriggers) {
                        a.u[0] = 1;
                        return Some(Ok(()));
                    }
                    let desc: *const c_void = rd_at(rel, pg_layout().relation_desc);
                    let natts = sys::pg_tupdesc_natts(desc.cast()).max(0) as usize;
                    for i in 0..natts {
                        let at = sys::pg_tupdesc_full_attr(desc.cast(), i);
                        if par {
                            if rd_at::<u8>(at.cast(), pg_layout().att_identity) != 0 {
                                a.u[0] = 1;
                                return Some(Ok(()));
                            }
                        } else if !sys::pg_att_isdropped(at) {
                            let tid = sys::pg_att_type(at);
                            match tbl_call(OP_F1_PG_TUP, &[], &[u64::from(tid)], &[22, 2]) {
                                Ok(r) if r.u[0] != 0 => {
                                    a.u[0] = 1;
                                    return Some(Ok(()));
                                }
                                Ok(_) => {}
                                Err(e) => return Some(Err(e)),
                            }
                        }
                    }
                    let constr: *const c_void = rd_at(desc, pg_layout().desc_constr);
                    if !constr.is_null() {
                        let ndef = rd_at::<u16>(constr, pg_layout().constr_ndef) as usize;
                        let defval: *const u8 = rd_at(constr, pg_layout().constr_defs);
                        for i in 0..ndef {
                            let adbin: *mut c_void = rd_at(
                                defval.add(i * pg_layout().size_attrdefault).cast(),
                                pg_layout().default_expr,
                            );
                            match tbl_call(OP_F1_PG_TUP, &[adbin], &[u64::from(par)], &[55, 10]) {
                                Ok(r) if r.u[0] != 0 => {
                                    a.u[0] = 1;
                                    return Some(Ok(()));
                                }
                                Ok(_) => {}
                                Err(e) => return Some(Err(e)),
                            }
                        }
                        let nchk = rd_at::<u16>(constr, pg_layout().constr_ncheck) as usize;
                        let chk: *const u8 = rd_at(constr, pg_layout().constr_checks);
                        for i in 0..nchk {
                            let ccbin: *mut c_void = rd_at(
                                chk.add(i * pg_layout().size_constrcheck).cast(),
                                pg_layout().check_expr,
                            );
                            match tbl_call(OP_F1_PG_TUP, &[ccbin], &[u64::from(par)], &[55, 10]) {
                                Ok(r) if r.u[0] != 0 => {
                                    a.u[0] = 1;
                                    return Some(Ok(()));
                                }
                                Ok(_) => {}
                                Err(e) => return Some(Err(e)),
                            }
                        }
                    }
                    let ixs = match syscat(17, &[rel], &[], 0, 0) {
                        Ok(v) => v as usize as *const c_void,
                        Err(e) => return Some(Err(e)),
                    };
                    let nix = if ixs.is_null() {
                        0
                    } else {
                        rd_at::<c_int>(ixs, pg_layout().list_length).max(0) as usize
                    };
                    let elems: *const u64 = if nix > 0 {
                        rd_at(ixs, pg_layout().list_elements)
                    } else {
                        ptr::null()
                    };
                    for i in 0..nix {
                        let ixoid = (*elems.add(i)) & 0xFFFF_FFFF;
                        match tbl_call(OP_F1_PG_TUP, &[], &[ixoid, u64::from(par)], &[55, 11]) {
                            Ok(r) if r.u[0] != 0 => {
                                a.u[0] = r.u[0];
                                return Some(Ok(()));
                            }
                            Ok(_) => {}
                            Err(e) => return Some(Err(e)),
                        }
                    }
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                _ => None,
            },
            _ => None,
        }
    }
}
