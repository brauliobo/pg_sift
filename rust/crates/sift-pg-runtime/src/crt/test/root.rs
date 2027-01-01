use crate::abi::consts::ERRCODE_INVALID_PARAMETER_VALUE;
use crate::crt::test::gucs::{CRASH_POINT_NAMES, crash_point_armed};
use crate::crt::test::{
    CtResult, TestRoot, ct_err, ct_err_code, fc_arg, fc_array_slice, fc_bool, fc_fxid, fc_i32, fc_i64, fc_jsonb,
    fc_oid, fc_text, make_bool_array, make_i64_array, res_row, sift_core_test_guc_var, sift_ring_test_start, srf_init,
    srf_per_query_mcxt, srf_put, text_datum,
};
use crate::crt::test_harnesses::{
    sift_rs_ring_test_clear, sift_rs_ring_test_count, sift_rs_ring_test_get, sift_rs_ring_test_note,
    sift_rs_ring_test_walk,
};
use crate::f1::store::host::{PG_ELEVEL_LOG, try_raise_ereport};
use crate::f1::store::ops::sift_wal_flush_inserted;
use crate::pg::externs::kill;
use crate::root::filter::{FilterRows, SiftFilter, sift_filter_block, sift_filter_sb};
use crate::root::{SIFT_BLK_PAGES, SIFT_OFFMASK_WORDS, SIFT_SB_PAGES, SIFT_SB_SHIFT};
use core::ffi::{CStr, c_char};
use core::ptr::{self, NonNull};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostCallInfo, HostRel};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{LockMode, McxtOps, OpenRel};
use sift_pg_base::pg_leaf;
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
    ("SIFT_F2_GATE_DEVICE_READ", 147),
    ("SIFT_F2_GATE_DEVICE_PLAN", 148),
    ("SIFT_F2_GATE_BUILD_SCAN", 2),
    ("SIFT_F2_GATE_BUILD_WRITE", 3),
];
pub extern "C" fn sift_crash_point(cp: i32) {
    unsafe {
        if cp != crash_point_armed() {
            return;
        }
        let tag = CRASH_POINT_NAMES.get(cp as usize).copied().unwrap_or("unknown");
        let _ = try_raise_ereport(PG_ELEVEL_LOG, 0, &format!("sift test: crash point {tag}"), None, None);
        sift_wal_flush_inserted();
        use crate::abi::externs::getpid;
        kill(getpid(), 9);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ring_test_note(site: *const c_char, at: u32) {
    unsafe {
        let name = if site.is_null() { "" } else { CStr::from_ptr(site).to_str().unwrap_or("") };
        pg_global::result(|| sift_rs_ring_test_note(name, at));
    }
}
struct TestFilter(NonNull<SiftFilter>);
impl TestFilter {
    fn has(&self, key: u64) -> bool {
        // SAFETY: `self.0` is a live `SiftFilter` built by `TestRoot` op 2.
        unsafe { FilterRows::borrow(self.0.as_ref()).has(key) }
    }
    fn block_has(&self, key: u64) -> bool {
        unsafe {
            let f = self.0.as_ptr();
            let blk = (key >> 16) as u32;
            let fs = sift_filter_sb(f, blk >> SIFT_SB_SHIFT);
            if fs.is_null() {
                return false;
            }
            let page = (blk as usize) & (SIFT_SB_PAGES - 1);
            let off = ((key & 0xFFFF) as usize).saturating_sub(1);
            let mut mask = [[0u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
            sift_filter_block(f, fs, (page / SIFT_BLK_PAGES) as i32, mask.as_mut_ptr());
            ((mask[page % SIFT_BLK_PAGES][off / 64] >> (off & 63)) & 1) != 0
        }
    }
    fn stats(&self) -> (u64, u64, u64, u64) {
        let fp = self.0.as_ptr().cast::<u8>();
        // SAFETY: `self.0` is a valid `SiftFilter` with `nsb` at +8 and counters at +32/+40/+48.
        unsafe {
            (
                u64::from(ptr::read_unaligned(fp.add(8).cast::<u32>())),
                ptr::read_unaligned(fp.add(32).cast::<u64>()),
                ptr::read_unaligned(fp.add(40).cast::<u64>()),
                ptr::read_unaligned(fp.add(48).cast::<u64>()),
            )
        }
    }
}
pub(crate) fn dispatch(id: u32, fc: &HostCallInfo) -> CtResult<Option<u64>> {
    match id {
        77 => {
            let a = unsafe { pg_leaf!(TestRoot; n0: 0).try_run()? };
            Ok(Some(u64::from(a.n1)))
        }
        78 => {
            let n = fc_i32(fc, 0)?;
            for _ in 0..n {
                unsafe { pg_leaf!(TestRoot; n1: 4, n0: 1).try_call()? };
            }
            Ok(Some(n as u64))
        }
        79 => {
            let on = fc_bool(fc, 0)?;
            unsafe { *sift_core_test_guc_var(50).cast::<bool>() = on };
            Ok(Some(u64::from(on)))
        }
        80 => {
            let mut qa = unsafe { pg_leaf!(TestRoot; n0: 0).try_run()? };
            let limit = qa.u3;
            let mut ca = unsafe { pg_leaf!(TestRoot; n1: 0, n0: 1).try_run()? };
            if !ca.b0 {
                return Ok(Some(0));
            }
            unsafe { qa.try_call()? };
            let used = qa.u2;
            if used >= limit {
                return Ok(Some(0));
            }
            ca.n1 = 1;
            ca.u0 = 1;
            unsafe { ca.try_call()? };
            if !ca.b0 {
                return Ok(Some(0));
            }
            unsafe { qa.try_call()? };
            let mut exact = qa.u2 == used + 1;
            ca.n1 = 2;
            ca.u0 = limit - used;
            unsafe { ca.try_call()? };
            if ca.b0 {
                ca.n1 = 3;
                ca.u0 = limit - used;
                unsafe { ca.try_call()? };
                exact = false;
            }
            ca.n1 = 0;
            unsafe { ca.try_call()? };
            let c2 = ca.b0;
            unsafe { qa.try_call()? };
            Ok(Some(u64::from(c2 && exact && qa.u2 == used)))
        }
        81 => {
            let a = unsafe { pg_leaf!(TestRoot; n0: 0).try_run()? };
            make_i64_array(&[a.u0 as i64, a.u1 as i64, a.u2 as i64]).map(Some)
        }
        82 => {
            let tids = fc_array_slice::<CItemPointerData>(fc, 0)?;
            let lossy = fc_array_slice::<u32>(fc, 1)?;
            let maxbytes = fc_i64(fc, 2)?;
            let probes = fc_array_slice::<CItemPointerData>(fc, 3)?;
            let a = unsafe {
                pg_leaf!(TestRoot; n0: 2, p1: lossy.as_ptr().cast_mut(), p0: tids.as_ptr().cast_mut(), i2: maxbytes, i1: lossy.len() as i64, i0: tids.len() as i64).try_run()?
            };
            let filt = TestFilter(NonNull::new(a.p2.cast()).ok_or_else(|| ct_err("filter build returned null"))?);
            let mut has = Vec::with_capacity(probes.len());
            let mut mismatches = 0i64;
            for &tid in probes {
                let key = tid.to_u64();
                let h = filt.has(key);
                if h != filt.block_has(key) {
                    mismatches += 1;
                }
                has.push(h);
            }
            let (nsb, ep, lp, tups) = filt.stats();
            let arr = make_bool_array(&has)?;
            res_row(fc, &[nsb, ep, lp, tups, arr, mismatches as u64], &[false; 6]).map(Some)
        }
        83 => {
            let rel = OpenRel::<HostRel>::open(fc_oid(fc, 0)?, LockMode::ACCESS_SHARE)?;
            let ma = unsafe { pg_leaf!(TestRoot; n0: 3, p0: rel.as_ptr()).try_run()? };
            Ok(Some(ma.i0 as u64))
        }
        84 => {
            let name = fc_text(fc, 0)?;
            for &(n, pid) in PHASE_TABLE {
                if n == name {
                    return Ok(Some(pid as u64));
                }
            }
            Err(ct_err_code(
                ERRCODE_INVALID_PARAMETER_VALUE,
                &format!("no phase gate \"{name}\" in the registry core/test_phase.h"),
                None,
            ))
        }
        90 => {
            let jb = fc_jsonb(fc, 0)?.map_or(ptr::null_mut(), NonNull::as_ptr);
            unsafe { pg_leaf!(TestRoot; n0: 5, p1: jb, p0: fc.as_ptr()).try_call()? };
            Ok(None)
        }
        91 => {
            for (idx, nm) in [(0u32, "kind"), (1, "as_vacuum"), (2, "a"), (3, "b")] {
                let (_, is_null, nargs) = fc_arg(fc, idx)?;
                if idx >= nargs || is_null {
                    return Err(ct_err_code(
                        ERRCODE_INVALID_PARAMETER_VALUE,
                        &format!("sift._test_catalog_write: {nm} must not be null"),
                        None,
                    ));
                }
            }
            let kind = fc_text(fc, 0)?;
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
                    ));
                }
            };
            unsafe {
                pg_leaf!(TestRoot; b0: fc_bool(fc, 1)?, n3: fc_oid(fc, 3)?, n2: fc_oid(fc, 2)?, n1: k, n0: 6)
                    .try_call()?
            };
            Ok(Some(0))
        }
        92 => {
            let v = fc_i64(fc, 0)? as u32;
            unsafe { sift_ring_test_start = v };
            sift_rs_ring_test_clear();
            Ok(Some(0))
        }
        93 => {
            srf_init(fc)?;
            srf_per_query_mcxt(fc)?.switch(|| -> CtResult<()> {
                let n = sift_rs_ring_test_count();
                for i in 0..n.max(0) as usize {
                    if let Some((ns, takes, wraps)) = sift_rs_ring_test_get(i) {
                        srf_put(fc, &[text_datum(&ns)?, takes, wraps], &[false; 3])?;
                    }
                }
                Ok(())
            })?;
            Ok(Some(0))
        }
        94 => {
            let slots = fc_i32(fc, 0)? as u32;
            let steps = fc_i32(fc, 1)? as u32;
            let ok = sift_rs_ring_test_walk(slots, steps)?;
            Ok(Some(u64::from(ok)))
        }
        95 => {
            let rel = OpenRel::<HostRel>::open(fc_oid(fc, 0)?, LockMode::ACCESS_SHARE)?;
            let wa = unsafe { pg_leaf!(TestRoot; n1: 0, n0: 7, p0: rel.as_ptr(), u0: fc_fxid(fc, 1)?).try_run()? };
            Ok(Some(u64::from(wa.b0)))
        }
        85 => {
            use sift_pg_base::abi::shared_types::SiftCacheLru;
            let cx = unsafe { crate::crt::entry::cache_create_context(c"sift test lru oom".as_ptr())? };
            let mut lru = SiftCacheLru {
                name: c"sift test lru oom".as_ptr(),
                htab_name: c"sift test lru oom".as_ptr(),
                keysize: 8,
                entrysize: 0x4000_0000 + 64,
                node_off: 8,
                drop_fn: None,
                hold_in_xact: false,
                kind: ptr::null(),
                cx,
                htab: ptr::null_mut(),
                lru: sift_pg_sys::pg::dlist_head {
                    head: sift_pg_sys::pg::dlist_node { prev: ptr::null_mut(), next: ptr::null_mut() },
                },
            };
            let key: u64 = 1;
            let err_returned =
                unsafe { crate::root::cache::lru::enter(&raw mut lru, (&raw const key).cast()) }.is_err();
            let err_raised = unsafe {
                sift_pg_base::pg::pg_try_call(|| {
                    crate::root::cache::lru::sift_cache_lru_enter(&raw mut lru, (&raw const key).cast())
                })
            }
            .is_err();
            unsafe { sift_pg_sys::pg::MemoryContextDelete(cx.cast()) };
            Ok(Some(u64::from(err_returned && err_raised)))
        }
        _ => Err(ct_err("unknown root test id")),
    }
}
