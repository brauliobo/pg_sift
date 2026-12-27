//! Core root SQL tests (`cache`, `crash_point`, `filter`, `index_format`, `phase`,
//! `part_lock`, `phases`, `catalog_write`, `ring`, `wal_conflict`), replacing
//! `src/host_pg/core_test_root_pg.c`.

use crate::crt::test::TestRelation;
use crate::crt::test::TestRoot;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::SiftErrBuf;
use sift_abi::ffi::CItemPointerData;

use crate::abi::consts::ERRCODE_INVALID_PARAMETER_VALUE;
use crate::crt::test::CtResult;
use crate::crt::test::ct_err;
use crate::crt::test::ct_err_code;
use crate::crt::test::f1_store::close_rel;
use crate::crt::test::fc_arg;
use crate::crt::test::fc_array_raw;
use crate::crt::test::fc_bool;
use crate::crt::test::fc_fxid;
use crate::crt::test::fc_i32;
use crate::crt::test::fc_i64;
use crate::crt::test::fc_jsonb;
use crate::crt::test::fc_oid;
use crate::crt::test::fc_text;
use crate::crt::test::gucs::CRASH_POINT_NAMES;
use crate::crt::test::gucs::crash_point_armed;
use crate::crt::test::make_bool_array;
use crate::crt::test::make_i64_array;
use crate::crt::test::res_row;
use crate::crt::test::sift_core_test_guc_var;
use crate::crt::test::sift_ring_test_start;
use crate::crt::test::srf_init;
use crate::crt::test::srf_per_query_mcxt;
use crate::crt::test::srf_put;
use crate::crt::test::text_datum;
use crate::crt::test_harnesses::{
    sift_rs_ring_test_clear, sift_rs_ring_test_count, sift_rs_ring_test_get,
    sift_rs_ring_test_note, sift_rs_ring_test_walk,
};
use crate::f1::store::host::{PG_ACCESS_SHARE_LOCK, PG_ELEVEL_LOG, raise_ereport, switch_mcxt};
use crate::f1::store::ops::sift_wal_flush_inserted;
use crate::pg::externs::kill;
use crate::root::filter::{sift_filter_block, sift_filter_has, sift_filter_sb};
use crate::root::{SIFT_BLK_PAGES, SIFT_OFFMASK_WORDS, SIFT_SB_PAGES, SIFT_SB_SHIFT};

const PHASE_TABLE: &[(&str, i32)] = &[
    ("SIFT_TEST_PHASE_COL_BUILD_SCAN", 2),
    ("SIFT_TEST_PHASE_COL_BUILD_WRITE", 3),
    ("SIFT_TEST_PHASE_COL_TAIL", 4),
    ("SIFT_TEST_PHASE_COL_FILL", 5),
    ("SIFT_TEST_PHASE_COL_JOURNAL", 6),
    ("SIFT_TEST_PHASE_TOMB", 7),
    ("SIFT_TEST_PHASE_SRUN_WRITE", 8),
    ("SIFT_TEST_PHASE_SRUN_MERGE", 9),
    ("SIFT_F2_GATE_MANIFEST", 10),
    ("SIFT_F2_GATE_COMPACT", 11),
    ("SIFT_F2_GATE_TIER", 12),
    ("SIFT_F2_GATE_SCOPE", 13),
    ("SIFT_F2_GATE_COL_DELTA", 14),
    ("SIFT_F2_GATE_SLAB_FLUSH", 15),
    ("SIFT_F2_GATE_COL_DELTA_RUN", 16),
    ("SIFT_F2_GATE_BULK_INSERT", 17),
    ("SIFT_F2_GATE_L0_SHARD", 18),
    ("SIFT_TEST_PHASE_COL_SORT_SPILL", 19),
    ("SIFT_TEST_PHASE_COL_JOURNAL_LOCK", 20),
    ("SIFT_F2_GATE_SLAB_REREAD", 21),
    ("SIFT_TEST_PHASE_COL_KEYSTORE_LOCK", 22),
    ("SIFT_F2_GATE_SCOPE_NEXT", 23),
    ("SIFT_F2_GATE_SCOPE_EM", 24),
    ("SIFT_F2_GATE_TAIL_SHRINK", 25),
    ("SIFT_F2_GATE_TRUNCATE", 26),
    ("SIFT_F2_GATE_HOT_FLUSH_PREPARE", 27),
    ("SIFT_F2_GATE_VACUUM_BULK_SETTLED", 28),
    ("SIFT_F2_GATE_PROJ_SCAN_REST", 29),
    ("SIFT_F2_GATE_CD_LOCATE", 30),
    ("SIFT_F2_GATE_CD_FETCH", 31),
    ("SIFT_F2_GATE_BITMAP_VIEW", 32),
    ("SIFT_F2_GATE_LOCKED_FETCH", 33),
    ("SIFT_F2_GATE_SCAN_VIEW", 34),
    ("SIFT_F2_GATE_ROW_STATE", 35),
    ("SIFT_F2_GATE_CD_WRITERS", 36),
    ("SIFT_F2_GATE_POINT_DELETE", 37),
    ("SIFT_F2_GATE_CD_LOG", 38),
    ("SIFT_F2_GATE_LOCATE_META", 39),
    ("SIFT_TEST_PHASE_QUARANTINE_NO_SNAPSHOT", 40),
    ("SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT", 41),
    ("SIFT_F2_GATE_KLL_VIEW", 42),
    ("SIFT_F2_GATE_SCOPE_DELTAS", 43),
    ("SIFT_F2_GATE_VALIDATE_MOVED", 44),
    ("SIFT_TEST_PHASE_COL_DELETE", 45),
    ("SIFT_F2_GATE_COMPACT_PAR_SHARE", 46),
    ("SIFT_TEST_PHASE_TOMB_SWAPPED", 47),
    ("SIFT_TEST_PHASE_BM25_MERGE_SPILL", 48),
    ("SIFT_F2_GATE_UNIQ_ABORT", 49),
    ("SIFT_TEST_PHASE_BM25_SCAN", 50),
    ("SIFT_TEST_PHASE_BM25_SPILL", 51),
    ("SIFT_TEST_PHASE_BM25_MERGE", 52),
    ("SIFT_TEST_PHASE_BM25_WRITE", 53),
    ("SIFT_TEST_PHASE_BM25_WRITE_PROGRESS", 54),
    ("SIFT_TEST_PHASE_BM25_ATTR_SOURCE", 55),
    ("SIFT_TEST_PHASE_BM25_FST_PROGRESS", 56),
    ("SIFT_TEST_PHASE_BM25_MERGE_PROGRESS", 57),
    ("SIFT_TEST_PHASE_BM25_MERGE_DONE", 58),
    ("SIFT_TEST_PHASE_BM25_SCAN_DONE", 59),
    ("SIFT_F2_GATE_CIC_PROBE", 60),
    ("SIFT_F2_GATE_COMPACT_ROWS", 61),
    ("SIFT_F2_GATE_HOT_FLUSH", 62),
    ("SIFT_F2_GATE_DEL_FINISH", 63),
    ("SIFT_F2_GATE_VACUUM_COMPACTED", 64),
    ("SIFT_F2_GATE_COMBINE", 65),
    ("SIFT_F2_GATE_SCOPE_LOOKUP", 66),
    ("SIFT_F2_GATE_HOT_SEAL", 67),
    ("SIFT_TEST_PHASE_TBL_LOAD", 68),
    ("SIFT_TEST_PHASE_TBL_PUBLISH", 69),
    ("SIFT_TEST_PHASE_TBL_STOP", 70),
    ("SIFT_F2_GATE_LOCATE_PUBLISHED", 71),
    ("SIFT_F2_GATE_LOCATE_MISS", 72),
    ("SIFT_F2_GATE_LOCATE_VISIBLE", 73),
    ("SIFT_F2_GATE_LOCATE_AGAIN", 74),
    ("SIFT_F2_GATE_SCOPE_HANDOFF", 81),
    ("SIFT_F2_GATE_VALIDATE_PLAN", 82),
    ("SIFT_F2_GATE_VALIDATE_DONE", 83),
    ("SIFT_TEST_PHASE_FACET_SPILL", 93),
    ("SIFT_F2_GATE_REHOME_WINDOW", 108),
    ("SIFT_F2_GATE_REHOME_FINISH", 109),
    ("SIFT_F2_GATE_SCOPE_HANDOFF_END", 110),
    ("SIFT_TEST_PHASE_AGG_INPUT", 111),
    ("SIFT_TEST_PHASE_AGG_HANDOFF", 112),
    ("SIFT_TEST_PHASE_MEM_SLOTS", 113),
    ("SIFT_TEST_PHASE_DERIVED_WORKER", 114),
    ("SIFT_TEST_PHASE_DERIVED_PART", 115),
    ("SIFT_F2_GATE_DEL_PREP", 116),
    ("SIFT_TEST_PHASE_DERIVED_RANGE_DONE", 117),
    ("SIFT_TEST_PHASE_DERIVED_COLLECT", 141),
    ("SIFT_TEST_PHASE_DERIVED_ROOT", 142),
    ("SIFT_TEST_PHASE_DERIVED_RETIRED", 143),
    ("SIFT_F2_GATE_MANIFEST_BUILT", 144),
    ("SIFT_F2_GATE_MANIFEST_CHECK_OWNERS", 145),
    ("SIFT_F2_GATE_BUILD_SCAN", 2),
    ("SIFT_F2_GATE_BUILD_WRITE", 3),
];

#[unsafe(no_mangle)]
pub extern "C" fn sift_crash_point(cp: i32) {
    if cp != crash_point_armed() {
        return;
    }
    let mut eb = SiftErrBuf::zeroed();
    let tag = CRASH_POINT_NAMES
        .get(cp as usize)
        .copied()
        .unwrap_or("unknown");
    let _ = raise_ereport(
        PG_ELEVEL_LOG,
        0,
        &format!("sift test: crash point {tag}"),
        None,
        None,
        &mut eb,
    );
    unsafe { sift_wal_flush_inserted() };
    use crate::abi::externs::getpid;

    unsafe { kill(getpid(), 9) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ring_test_note(site: *const c_char, at: u32) {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_ring_test_note(site, at)) };
}

fn filter_block_has(f: *const c_void, key: u64) -> bool {
    let blk = (key >> 16) as u32;
    let fs = unsafe { sift_filter_sb(f.cast(), blk >> SIFT_SB_SHIFT) };
    if fs.is_null() {
        return false;
    }
    let page = (blk as usize) & (SIFT_SB_PAGES - 1);
    let off = ((key & 0xFFFF) as usize).saturating_sub(1);
    let mut mask = [[0u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
    unsafe {
        sift_filter_block(
            f.cast(),
            fs,
            (page / SIFT_BLK_PAGES) as i32,
            mask.as_mut_ptr(),
        )
    };
    ((mask[page % SIFT_BLK_PAGES][off / 64] >> (off & 63)) & 1) != 0
}

pub(crate) fn dispatch(id: u32, fc: *mut c_void, err: *mut SiftErrBuf) -> CtResult<Option<u64>> {
    match id {
        77 => {
            let mut a = pg_leaf!(TestRoot; n0: 0);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(Some(u64::from(a.n1)))
        }
        78 => {
            let n = fc_i32(fc.cast(), 0, err)?;
            for _ in 0..n {
                let mut a = pg_leaf!(TestRoot; n1: 4, n0: 1);
                crate::crt::test::checked(unsafe { a.call(err) })?;
            }
            Ok(Some(n as u64))
        }
        79 => {
            let on = fc_bool(fc.cast(), 0, err)?;
            unsafe { *sift_core_test_guc_var(50).cast::<bool>() = on };
            Ok(Some(u64::from(on)))
        }
        80 => {
            let mut qa = pg_leaf!(TestRoot; n0: 0);
            crate::crt::test::checked(unsafe { qa.call(err) })?;
            let limit = qa.u3;
            let mut ca = pg_leaf!(TestRoot; n1: 0, n0: 1);
            crate::crt::test::checked(unsafe { ca.call(err) })?;
            if !ca.b0 {
                return Ok(Some(0));
            }
            crate::crt::test::checked(unsafe { qa.call(err) })?;
            let used = qa.u2;
            if used >= limit {
                return Ok(Some(0));
            }
            ca.n1 = 1;
            ca.u0 = 1;
            crate::crt::test::checked(unsafe { ca.call(err) })?;
            if !ca.b0 {
                return Ok(Some(0));
            }
            crate::crt::test::checked(unsafe { qa.call(err) })?;
            let mut exact = qa.u2 == used + 1;
            ca.n1 = 2;
            ca.u0 = limit - used;
            crate::crt::test::checked(unsafe { ca.call(err) })?;
            if ca.b0 {
                ca.n1 = 3;
                ca.u0 = limit - used;
                crate::crt::test::checked(unsafe { ca.call(err) })?;
                exact = false;
            }
            ca.n1 = 0;
            crate::crt::test::checked(unsafe { ca.call(err) })?;
            let c2 = ca.b0;
            crate::crt::test::checked(unsafe { qa.call(err) })?;
            Ok(Some(u64::from(c2 && exact && qa.u2 == used)))
        }
        81 => {
            let mut a = pg_leaf!(TestRoot; n0: 0);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            make_i64_array(&[a.u0 as i64, a.u1 as i64, a.u2 as i64], err).map(Some)
        }
        82 => {
            let (tids, ntid) = fc_array_raw(fc.cast(), 0, err)?;
            let (lossy, nlossy) = fc_array_raw(fc.cast(), 1, err)?;
            let maxbytes = fc_i64(fc.cast(), 2, err)?;
            let (probes, nprobe) = fc_array_raw(fc.cast(), 3, err)?;
            let mut a = pg_leaf!(TestRoot; n0: 2, p1: lossy.cast_mut(), p0: tids.cast_mut(), i2: maxbytes, i1: nlossy as i64, i0: ntid as i64);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            let f = a.p2;
            let mut has = Vec::with_capacity(nprobe);
            let mut mismatches = 0i64;
            for i in 0..nprobe {
                let tid = unsafe { *probes.cast::<CItemPointerData>().add(i) };
                let key = tid.to_u64();
                let h = unsafe { sift_filter_has(f.cast(), key) };
                if h != filter_block_has(f, key) {
                    mismatches += 1;
                }
                has.push(h);
            }
            let fp = f.cast::<u8>();
            let nsb = unsafe { ptr::read_unaligned(fp.add(8).cast::<u32>()) } as u64;
            let (ep, lp, tups) = unsafe {
                (
                    ptr::read_unaligned(fp.add(32).cast::<u64>()),
                    ptr::read_unaligned(fp.add(40).cast::<u64>()),
                    ptr::read_unaligned(fp.add(48).cast::<u64>()),
                )
            };
            let arr = make_bool_array(&has, err)?;
            res_row(
                fc.cast(),
                &[nsb, ep, lp, tups, arr, mismatches as u64],
                &[false; 6],
                err,
            )
            .map(Some)
        }
        83 => {
            let mut oa = pg_leaf!(TestRelation; n1: fc_oid(fc.cast(), 0, err)?, n0: 0, i0: PG_ACCESS_SHARE_LOCK);
            crate::crt::test::checked(unsafe { oa.call(err) })?;
            let rel = oa.p0;
            let mut ma = pg_leaf!(TestRoot; n0: 3, p0: rel);
            crate::crt::test::checked(unsafe { ma.call(err) })?;
            close_rel(rel.cast(), PG_ACCESS_SHARE_LOCK, err)?;
            Ok(Some(ma.i0 as u64))
        }
        84 => {
            let name = fc_text(fc.cast(), 0, err)?;
            for &(n, pid) in PHASE_TABLE {
                if n == name {
                    return Ok(Some(pid as u64));
                }
            }
            Err(ct_err_code(
                ERRCODE_INVALID_PARAMETER_VALUE,
                &format!("no phase gate \"{name}\" in the registry core/test_phase.h"),
                None,
                err,
            ))
        }
        85..=89 => {
            let mut a = pg_leaf!(TestRoot; n2: fc_oid(fc.cast(), 0, err)?, n1: id - 85, n0: 4, i0: i64::from(fc_i32(fc.cast(), 1, err)?));
            if id == 86 {
                a.b0 = fc_bool(fc.cast(), 2, err)?;
            }
            if id == 88 || id == 89 {
                a.i1 = i64::from(fc_i32(fc.cast(), 2, err)?);
            }
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(Some(if id == 85 {
                a.i0 as u64
            } else if id == 86 {
                u64::from(a.b0)
            } else {
                0
            }))
        }
        90 => {
            let jb = fc_jsonb(fc.cast(), 0, err)?;
            let mut a = pg_leaf!(TestRoot; n0: 5, p1: jb, p0: fc);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(None)
        }
        91 => {
            for (idx, nm) in [(0u32, "kind"), (1, "as_vacuum"), (2, "a"), (3, "b")] {
                let (_, is_null, nargs) = fc_arg(fc.cast(), idx, err)?;
                if idx >= nargs || is_null {
                    return Err(ct_err_code(
                        ERRCODE_INVALID_PARAMETER_VALUE,
                        &format!("sift._test_catalog_write: {nm} must not be null"),
                        None,
                        err,
                    ));
                }
            }
            let kind = fc_text(fc.cast(), 0, err)?;
            let k = match kind.as_str() {
                "update" => 0u32,
                "insert" => 1,
                "delete" => 2,
                "depend" => 3,
                "undepend" => 4,
                "trigger" => 5,
                "drop" => 6,
                _ => {
                    return Err(ct_err_code(
                        ERRCODE_INVALID_PARAMETER_VALUE,
                        &format!("sift._test_catalog_write: unknown kind \"{kind}\""),
                        None,
                        err,
                    ));
                }
            };
            let mut a = pg_leaf!(TestRoot; b0: fc_bool(fc.cast(), 1, err)?, n3: fc_oid(fc.cast(), 3, err)?, n2: fc_oid(fc.cast(), 2, err)?, n1: k, n0: 6);
            crate::crt::test::checked(unsafe { a.call(err) })?;
            Ok(Some(0))
        }
        92 => {
            let v = fc_i64(fc.cast(), 0, err)? as u32;
            unsafe { sift_ring_test_start = v };
            sift_rs_ring_test_clear();
            Ok(Some(0))
        }
        93 => {
            srf_init(fc.cast(), err)?;
            let old = switch_mcxt(srf_per_query_mcxt(fc.cast(), err)?.cast());
            let n = sift_rs_ring_test_count();
            let r: CtResult<()> = (|| {
                for i in 0..n {
                    let mut name: [c_char; 128] = [0; 128];
                    let mut takes = 0u64;
                    let mut wraps = 0u64;
                    if unsafe {
                        sift_rs_ring_test_get(
                            i,
                            name.as_mut_ptr(),
                            name.len(),
                            &mut takes,
                            &mut wraps,
                        )
                    } {
                        let ns = unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy();
                        srf_put(
                            fc.cast(),
                            &[text_datum(&ns, err)?, takes, wraps],
                            &[false; 3],
                            err,
                        )?;
                    }
                }
                Ok(())
            })();
            switch_mcxt(old);
            r.map(|()| Some(0))
        }
        94 => {
            let slots = fc_i32(fc.cast(), 0, err)? as u32;
            let steps = fc_i32(fc.cast(), 1, err)? as u32;
            let mut ok = false;
            let st = unsafe { sift_rs_ring_test_walk(slots, steps, &mut ok, err) };
            if st.is_ok() {
                Ok(Some(u64::from(ok)))
            } else {
                Err(st)
            }
        }
        95 => {
            let mut oa = pg_leaf!(TestRelation; n1: fc_oid(fc.cast(), 0, err)?, n0: 0, i0: PG_ACCESS_SHARE_LOCK);
            crate::crt::test::checked(unsafe { oa.call(err) })?;
            let rel = oa.p0;
            let mut wa = pg_leaf!(TestRoot; n1: 0, n0: 7, p0: rel, u0: fc_fxid(fc.cast(), 1, err)?);
            crate::crt::test::checked(unsafe { wa.call(err) })?;
            close_rel(rel.cast(), PG_ACCESS_SHARE_LOCK, err)?;
            Ok(Some(u64::from(wa.b0)))
        }
        _ => Err(ct_err("unknown root test id", err)),
    }
}
