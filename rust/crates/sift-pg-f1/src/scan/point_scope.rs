use crate::abi::src::SiftColSourceC;
use crate::abi::ws::{SIFT_COL_CMP_EQ, SIFT_COL_CMP_IN, SiftColSelC, SiftColUnitC};
use crate::common::invariant_err;
use crate::core::ctest::SiftColPredC;
use crate::scan::unit::ScanUnit;
use crate::scan::{SIFT_COLO_NOWBUF, SIFT_CUNIT_UNKNOWN, SIFT_CWBUF_LOOKUP_MAX};
use crate::table::col::api::SiftColDef;
use crate::wbuf::lookup::sift_rs_cwbuf_lookup;
use crate::wbuf::{SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED, block_sb, def_has_kinds, key_block};

use sift_abi::col::{
    SIFT_COLD_ASTEXT, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLT_DATE, SIFT_COLT_INT2, SIFT_COLT_INT4,
    SIFT_COLT_INT8, SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_UUID,
};
use sift_abi::ffi::CItemPointerData;
use sift_pg_base::pg::RelFields;
pub(crate) fn sift_col_point_tids(src: &SiftColSourceC) -> &[u64] {
    &src.ptid
}
pub unsafe fn sift_col_wbuf_lookup_ok(d: &SiftColDef, op: u32, nvals: i32) -> bool {
    unsafe {
        if (op != SIFT_COL_CMP_EQ && op != SIFT_COL_CMP_IN) || !(1..=SIFT_CWBUF_LOOKUP_MAX).contains(&nvals) {
            return false;
        }
        if d.parent >= 0
            || d.kind != SIFT_COLK_SCALAR
            || d.lanes != 0
            || d.lane != 0
            || (d.flags & (SIFT_COLD_LOSSY | SIFT_COLD_ASTEXT)) != 0
            || def_has_kinds(d)
        {
            return false;
        }
        matches!(
            d.col_type,
            SIFT_COLT_INT2
                | SIFT_COLT_INT4
                | SIFT_COLT_INT8
                | SIFT_COLT_DATE
                | SIFT_COLT_TIMESTAMP
                | SIFT_COLT_TIMESTAMPTZ
                | SIFT_COLT_TEXT
                | SIFT_COLT_UUID
        )
    }
}
pub(crate) fn sift_rs_col_wbuf_lookup(
    src: &mut SiftColSourceC,
    p: &SiftColPredC,
) -> Result<Vec<CItemPointerData>, sift_host::SiftError> {
    if src.flags & SIFT_COLO_NOWBUF == 0 {
        return Ok(Vec::new());
    }
    let mut all = Vec::<CItemPointerData>::new();
    let mut rows = 0u64;
    for seg in src.entries() {
        if seg.kind != SIFT_SEG_WBUF_OPEN && seg.kind != SIFT_SEG_WBUF_SEALED {
            continue;
        }
        let (tids, count) = sift_rs_cwbuf_lookup(src.storage(), seg, src.schema(), p)?;
        rows += count;
        all.extend(tids);
    }
    if (all.len() as u64) * 4 > rows {
        src.flags &= !SIFT_COLO_NOWBUF;
        return Ok(Vec::new());
    }
    if !all.is_empty() {
        let nblocks = src.heap().blocks()?;
        all.retain(|tid| {
            let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
            blk < nblocks
        });
    }
    Ok(all)
}
pub fn sift_col_point_lazy(src: &SiftColSourceC) -> bool {
    src.cursors.iter().any(|c| c.lazy.is_some())
}
pub(crate) fn sift_rs_col_point_next(
    sp: &mut SiftColSourceC,
    out_tids: &mut [u64],
) -> Result<u32, sift_host::SiftError> {
    let mut n = 0;
    let mut buf = [0u64; 128];
    while let Some(c) = sp.cursors.get_mut(sp.pstream as usize) {
        if n == out_tids.len() {
            break;
        }
        let Some(mut lazy) = c.lazy.take() else {
            sp.pstream += 1;
            continue;
        };
        let want = (out_tids.len() - n).min(buf.len());
        // SAFETY: begin clears streams before resetting the scan arena. Only this cursor advances it.
        let got = unsafe { lazy.stream.as_mut() }.next(&mut buf[..want])? as usize;
        if got == 0 {
            let masks = if c.cached { &mut c.cache } else { &mut c.scan };
            masks.keep = lazy.pending;
            sp.pstream += 1;
            continue;
        }
        let block = |key| block_sb(key_block(key));
        for keys in buf[..got].chunk_by(|&a, &b| block(a) == block(b)) {
            let seg = c.segment();
            let u = crate::seg::core::unit_of_sb(seg, block(keys[0]));
            if u == SIFT_CUNIT_UNKNOWN {
                return Err(invariant_err("sift_col: the addresses of a segment cut by key name no unit"));
            }
            if u >= seg.nsb || !sift_abi::bits::bit_test(&lazy.kept, u as usize) {
                continue;
            }
            if crate::seg::core::unit_dirty(seg, u)? {
                sift_abi::bits::bit_set(&mut lazy.pending, u as usize);
            } else {
                out_tids[n..n + keys.len()].copy_from_slice(keys);
                n += keys.len();
            }
        }
        c.lazy = Some(lazy);
    }
    Ok(n as u32)
}
impl ScanUnit<'_, '_> {
    fn intersect_rows(sel: &mut [u64], n: u32, rows: impl Iterator<Item = u32>) {
        let mut keep = vec![0; sel.len()];
        for row in rows.filter(|&row| row < n) {
            sift_abi::bits::bit_set(&mut keep, row as usize);
        }
        for (word, mask) in sel.iter_mut().zip(keep) {
            *word &= mask;
        }
    }
    fn cursor(&self) -> Option<&crate::scan::ColCursor> {
        let src = self.src();
        Some(&src.cursors[src.unit.cursor?])
    }
    pub(super) fn select_point_rows(&self, bits: &mut [u64], n: u32) -> Option<i32> {
        let cursor = self.cursor()?;
        let rows = cursor.prow.as_deref()?;
        let unit = &cursor.segment().units()[self.cu().u as usize];
        let base = unit.rank_base;
        let lo = rows.partition_point(|&r| u64::from(r) < base);
        let rows = rows[lo..].iter().map(|&r| u64::from(r) - base).take_while(|&r| r < u64::from(unit.nrows));
        Self::intersect_rows(bits, n, rows.map(|r| r as u32));
        Some(cursor.ppred)
    }
    fn point_narrow(&mut self, sel_bits: &mut [u64], sel_n: u32) -> Option<u32> {
        if self.select_point_rows(sel_bits, sel_n).is_none() {
            let tids = self.cursor()?.ptidv.as_deref()?;
            let cu = self.cu();
            let sb = |key| block_sb(key_block(key));
            let lo = tids.partition_point(|&k| sb(k) < cu.sb);
            let n = tids[lo..].iter().take_while(|&&k| sb(k) == cu.sb).count();
            let mut rows = vec![0; n];
            let count = cu.v.find_rows(cu.sb, &tids[lo..lo + n], &mut rows);
            Self::intersect_rows(sel_bits, sel_n, rows.into_iter().take(count as usize));
        }
        let cnt: u32 = sel_bits.iter().map(|w| w.count_ones()).sum();
        self.src_mut().cnt.point_units += 1;
        self.src_mut().cnt.point_rows += u64::from(cnt);
        Some(cnt)
    }
}
pub(crate) unsafe fn sift_rs_col_point_narrow(
    unit: &SiftColUnitC,
    sel: &mut SiftColSelC,
) -> Result<(), sift_host::SiftError> {
    let mut r = unsafe { ScanUnit::from_unit(unit) };
    let mut bits =
        unsafe { crate::common::row_mask(crate::guard::opt_slice_mut(sel.bits, sel.nwords as usize), sel.n as usize)? };
    if let Some(cnt) = r.point_narrow(&mut bits, sel.n) {
        sel.count = cnt;
    }
    Ok(())
}
