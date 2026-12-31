use crate::abi::bm::{
    SIFT_COL_FORMAT_ROOT, SIFT_COL_FORMAT_RUNS, SIFT_COL_FORMAT_SETS, SIFT_CPOINT_RECLEN, SIFT_SEC_DICT,
    SIFT_SEC_DICTIDX, SetsHeaderC, SetsLeafC, sift_r3_mcxt_create, sift_r3_mcxt_current,
};
use crate::pagg::types::SiftCHistDimC;
use crate::seg::core::seg_read_impl;
use crate::seg::unitbuf::unit_room;
use crate::seg::{
    SIFT_COL_PAD, SIFT_CRUN_HDR, SIFT_CSET_HDR, SegPriv, SiftColSegmentC, seg_corrupt, seg_sec_ref,
    sift_r3_seg_points_read,
};
use crate::table::col::ktab::sift_ktab_decode;
use crate::table::col::runs::SiftCRunC;
use crate::table::host_helpers::host_alloc;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
use sift_pg_base::zero::FromZeros;
/* ---------- test.c (testing feature only) ---------- */
/// Whether a segment gets a whole buffer for its units after another one failed to get its own.
pub fn unit_room_after_failure() -> Result<bool, SiftError> {
    // SAFETY: the test runs on the backend thread, and the current context outlives it.
    let outer = unsafe { McxtRef::from_raw(ptr::null_mut()) };
    let failed = PgMemCtx::small(outer, c"sift test failed segment")?;
    let private = failed.mcxt().alloc(SegPriv::default())?;
    // SAFETY: `failed` owns `private`.
    let refused = unsafe { unit_room(failed.mcxt().as_ptr(), private, 1 << 31) }.is_err();
    drop(failed);
    let next = PgMemCtx::small(outer, c"sift test next segment")?;
    let private = next.mcxt().alloc(SegPriv::default())?;
    // SAFETY: `next` owns `private`, and the buffer has `unitcap` bytes.
    unsafe {
        unit_room(next.mcxt().as_ptr(), private, 100_000)?;
        private.unitbuf.write_bytes(0x5a, private.unitcap);
    }
    Ok(refused && private.unitcap >= 100_000 + SIFT_COL_PAD)
}
pub(crate) unsafe fn sift_rs_cseg_test_super_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some((base_off, sec_len, _)) = crate::seg::sets::pagg_sub_span(seg, 0, 4, 4)? else {
            *out = false;
            return Ok(());
        };
        *off = base_off;
        *len = sec_len;
        *out = true;
        Ok(())
    }
}
#[derive(Copy, Clone)]
enum TestSpanKind {
    Runs,
    Sets,
}
unsafe fn test_sets_like_span(
    seg: *mut SiftColSegmentC,
    kind: TestSpanKind,
    off: &mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (min_fmt, min_ver, slot_off) = match kind {
            TestSpanKind::Runs => (SIFT_COL_FORMAT_RUNS, 5, 6),
            TestSpanKind::Sets => (SIFT_COL_FORMAT_SETS, 3, 2),
        };
        let Some((base_off, sec_len, ncols)) = crate::seg::sets::pagg_sub_span(seg, min_fmt, min_ver, slot_off)? else {
            *out = false;
            return Ok(());
        };
        let s = &*seg;
        let rel_off = base_off - (seg_sec_ref(s, SIFT_SEC_DICTIDX).off + ((*s.private()).pagg_end as u64));
        let sh: SetsHeaderC = crate::seg::sets::seg_read_struct(seg, base_off)?;
        let map: *mut u8 = host_alloc(ptr::null_mut(), sec_len as usize, 1, true).cast();
        let hdr_len = size_of::<SetsHeaderC>() + (sh.nleaves as usize) * size_of::<SetsLeafC>();
        sift_pg_base::zero::fill_bytes(map, 2, hdr_len);
        let dir_bytes = ((s.nsb as usize) + 1) * size_of::<u64>();
        for c in 0..ncols {
            let ci = c as i32;
            let meta = match kind {
                TestSpanKind::Runs => crate::seg::sets::seg_run_leaf_impl(seg, ci)?,
                TestSpanKind::Sets => crate::seg::sets::seg_set_leaf_impl(seg, ci)?,
            };
            let Some(meta) = meta else {
                continue;
            };
            let dir = (meta.dir_off - rel_off) as usize;
            sift_pg_base::zero::fill_bytes(map.add(dir), 2, dir_bytes);
            sift_pg_base::zero::fill_bytes(map.add(dir + dir_bytes), 1, meta.bytes as usize);
            for u in 0..s.nsb {
                match kind {
                    TestSpanKind::Runs => {
                        let mut r = SiftCRunC { kind: 0, width: 0, n: 0, nvals: 0, nnull: 0, heads: 0 };
                        let mut at = 0u64;
                        if crate::seg::sets::cseg_run_impl(seg, ci, u, &mut r, &mut at)? {
                            sift_pg_base::zero::fill_bytes(
                                map.add((at - base_off) as usize),
                                2,
                                SIFT_CRUN_HDR as usize,
                            );
                        }
                    }
                    TestSpanKind::Sets => {
                        let mut blen = 0u32;
                        let blob = crate::seg::sets::cseg_set_impl(seg, ci, u, &mut blen)?;
                        if !blob.is_null() {
                            let o: u64 =
                                crate::seg::sets::seg_read_struct(seg, base_off + (dir as u64) + u64::from(u) * 8)?;
                            sift_pg_base::zero::fill_bytes(map.add(dir + dir_bytes + (o as usize)), 2, SIFT_CSET_HDR);
                        }
                    }
                }
            }
        }
        *off = base_off;
        *len = sec_len;
        *used = map;
        *out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_test_run_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { test_sets_like_span(seg, TestSpanKind::Runs, &mut *(off), len, used, out) }
}
pub(crate) unsafe fn sift_rs_cseg_test_set_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { test_sets_like_span(seg, TestSpanKind::Sets, &mut *(off), len, used, out) }
}
pub(crate) unsafe fn sift_rs_cseg_test_ktab_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut base_off = 0u64;
        let mut sec_len = 0u64;
        if !crate::seg::sets::seg_ktab_span_impl(seg, &mut base_off, &mut sec_len)? {
            *out = false;
            return Ok(());
        }
        let map: *mut u8 = host_alloc(ptr::null_mut(), sec_len as usize, 1, false).cast();
        sift_pg_base::zero::fill_bytes(map, 1, sec_len as usize);
        let cur = sift_r3_mcxt_current();
        let cx = sift_r3_mcxt_create(cur, c"key table damage map", true)?;
        let res = (|| -> Result<(), SiftError> {
            let mut buf = vec![0u8; sec_len as usize];
            seg_read_impl(seg, base_off, sec_len as usize, buf.as_mut_ptr())?;
            let mut at = 0usize;
            loop {
                if at >= (sec_len as usize) {
                    break;
                }
                let mut d: SiftCHistDimC = FromZeros::new_zeroed();
                let n = sift_ktab_decode(
                    (*seg).schema,
                    buf.as_ptr().add(at),
                    ((sec_len as usize) - at) as u32,
                    cx,
                    &mut d as *mut SiftCHistDimC,
                );
                if n == 0 {
                    return Err(seg_corrupt(format!("The key table at {at} of the section is malformed.")));
                }
                sift_pg_base::zero::fill_bytes(map.add(at), 2, 16);
                at += n as usize;
            }
            Ok(())
        })();
        pg_mcxt_delete(cx);
        res?;
        *off = base_off;
        *len = sec_len;
        *used = map;
        *out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_test_point_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut pl = ptr::null();
        sift_r3_seg_points_read(seg, &mut pl)?;
        if pl.is_null() {
            *out = false;
            return Ok(());
        }
        let s = &*seg;
        let sec = seg_sec_ref(s, SIFT_SEC_DICT);
        let dict_end = (*s.private()).dict_end;
        let (base_off, sec_len) = (sec.off + dict_end, sec.len - dict_end);
        let hat = if s.entry.format >= SIFT_COL_FORMAT_ROOT { sec_len - 2 * 16 } else { 0 };
        let mut hdr = [0u32; 4];
        seg_read_impl(seg, base_off + hat, 16, hdr.as_mut_ptr().cast())?;
        let map: *mut u8 = host_alloc(ptr::null_mut(), sec_len as usize, 1, true).cast();
        let rec_off = if hat > 0 { hat - u64::from(hdr[2] + hdr[3]) * SIFT_CPOINT_RECLEN } else { 16 };
        sift_pg_base::zero::fill_bytes(map.add(hat as usize), 2, 16);
        sift_pg_base::zero::fill_bytes(map.add(rec_off as usize), 2, (hdr[2] as usize) * (SIFT_CPOINT_RECLEN as usize));
        sift_pg_base::zero::fill_bytes(map.add((sec_len as usize) - 16), 2, 16);
        let ncols = (*s.schema).ncols();
        for p in sift_pg_base::guard::opt_slice(pl, ncols) {
            if p.nslots > 0 {
                let bytes =
                    if p.packed { (p.words as usize) * 4 } else { (p.nslots as usize) * 8 + (p.words as usize) * 4 };
                sift_pg_base::zero::fill_bytes(map.add((p.at - base_off) as usize), 1, bytes);
            }
        }
        *off = base_off;
        *len = sec_len;
        *used = map;
        *out = true;
        Ok(())
    }
}
