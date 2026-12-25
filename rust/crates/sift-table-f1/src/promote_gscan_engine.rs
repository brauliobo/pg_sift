#![forbid(unsafe_code)]

//! Safe Rust orchestration engines for:
//! - Format 1 sealed write-buffer promotion (`promote_sealed`, `sift_tbl_settle`),
//!   direct-to-group bulk copy (`sift_tbl_bulk_copy`), and verify (`tbl_verify_run`)
//!   in `src/table/f1/aux_pg.c`;
//! - Format 1 group-scan forward/backward unit navigation, lazy unit listing,
//!   and windowed vector management (`SiftTblGroupScan`) in `src/table/f1/gscan_reader_pg.c`.

use crate::gcache_engine::{F1FateMemo, PromoteCheckOutcome, SIFT_SB_PAGES};
use sift_abi::format::SIFT_SEG_IMMUTABLE;

pub const SIFT_SEG_WBUF_SEALED: u8 = 3;
pub const SIFT_TBL_SEG_WBUF: u32 = 0x0100;
pub const SIFT_COL_FORMAT_KINDS: u32 = 6;

/// Minimal segment entry metadata for Format 1 directory orchestration.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1DirSegMeta {
    pub index: usize,
    pub gen_id: u64,
    pub kind: u8,
    pub flags: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub format: u32,
}

/// Page record tuple `(off, flags, xmin, cmin)` returned by `read_sealed_page_recs`.
pub type SealedRecTuple = (u16, u16, u32, u32);
/// Decoded sealed page metadata `(vblock, records)`.
pub type SealedPageRecs = (u32, Vec<SealedRecTuple>);

/// Host abstraction for Format 1 `promote_sealed` / `bulk_copy` / `verify`.
pub trait F1AuxHost {
    type Err;

    fn flag_and_load_sealed(&mut self, seg_idx: usize) -> Result<u32, Self::Err>;
    fn read_sealed_page_recs(
        &mut self,
        seg_idx: usize,
        page_idx: u32,
    ) -> Result<Option<SealedPageRecs>, Self::Err>;
    fn xid_aborted(&mut self, xid: u32) -> bool;
    fn promote_begin_seg(
        &mut self,
        seg_idx: usize,
        npages: u32,
        unfrozen: bool,
    ) -> Result<(), Self::Err>;
    fn promote_emit_row(
        &mut self,
        seg_idx: usize,
        vblock: u32,
        off: u16,
        frozen: bool,
        xmin: u32,
        cmin: u32,
        new_sb: Option<u32>,
    ) -> Result<(), Self::Err>;
    fn promote_finish_seg(&mut self, seg_idx: usize) -> Result<(), Self::Err>;
    fn check_interrupts(&mut self) -> Result<(), Self::Err>;
}

/// Runs the full two-pass `promote_sealed` state machine in `#![forbid(unsafe_code)]` Rust.
pub fn run_promote_sealed<H: F1AuxHost>(
    host: &mut H,
    segs: &[F1DirSegMeta],
    oldest: u32,
    vacuum: bool,
    pressure: bool,
) -> Result<i32, H::Err> {
    let mut promoted = 0i32;
    for seg in segs {
        if seg.kind != SIFT_SEG_WBUF_SEALED || (seg.flags & SIFT_TBL_SEG_WBUF) == 0 {
            continue;
        }
        let npages = host.flag_and_load_sealed(seg.index)?;
        let mut fm = F1FateMemo::default();
        let mut unf = false;
        let mut wait = false;
        for p in (0..npages).rev() {
            if wait {
                break;
            }
            let Some((_, recs)) = host.read_sealed_page_recs(seg.index, p)? else {
                continue;
            };
            for &(_off, flags, xmin, _cmin) in &recs {
                match fm.check_pass1(flags, xmin, oldest, vacuum, pressure, |x| {
                    host.xid_aborted(x)
                }) {
                    PromoteCheckOutcome::Ok => {}
                    PromoteCheckOutcome::MarkUnfrozen => unf = true,
                    PromoteCheckOutcome::MustWait => {
                        wait = true;
                        break;
                    }
                }
            }
        }
        if wait {
            continue;
        }
        host.promote_begin_seg(seg.index, npages, unf)?;
        let mut fm2 = F1FateMemo::default();
        let mut cur_sb = u32::MAX;
        for p in 0..npages {
            let Some((vb, recs)) = host.read_sealed_page_recs(seg.index, p)? else {
                continue;
            };
            for &(off, flags, xmin, cmin) in &recs {
                let f = fm2.eval(flags, xmin, oldest, vacuum, |x| host.xid_aborted(x));
                if f == 1 {
                    continue;
                }
                host.check_interrupts()?;
                let sb = (u64::from(vb) / SIFT_SB_PAGES) as u32;
                let new_sb = if sb != cur_sb {
                    cur_sb = sb;
                    Some(sb)
                } else {
                    None
                };
                host.promote_emit_row(seg.index, vb, off, f == 0, xmin, cmin, new_sb)?;
            }
        }
        host.promote_finish_seg(seg.index)?;
        promoted += 1;
    }
    Ok(promoted)
}

/// Filters and sorts immutable segment indices by `sb_lo` for `sift_tbl_bulk_copy`.
#[must_use]
pub fn plan_bulk_copy_segments(segs: &[F1DirSegMeta]) -> Vec<usize> {
    let mut imm: Vec<&F1DirSegMeta> = segs
        .iter()
        .filter(|s| s.kind == SIFT_SEG_IMMUTABLE)
        .collect();
    imm.sort_by_key(|s| s.sb_lo);
    imm.into_iter().map(|s| s.index).collect()
}

/// Filters immutable segment indices for `tbl_verify_run`.
#[must_use]
pub fn plan_verify_segments(segs: &[F1DirSegMeta]) -> Vec<(usize, u64)> {
    segs.iter()
        .filter(|s| s.kind == SIFT_SEG_IMMUTABLE)
        .map(|s| (s.index, s.gen_id))
        .collect()
}

// ============================================================================
// 2. Group-Scan Forward/Backward Unit Navigation (`gscan_reader_pg.c`)
// ============================================================================

/// One enumerated unit `(src, sb, ordinal)` in range order.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1UnitRef {
    pub src: i32,
    pub sb: u32,
    pub ordinal: u32,
}

/// Host abstraction for `SiftTblGroupScan` unit navigation.
pub trait F1GScanNavHost {
    type Err;

    fn col_begin(&mut self, src: i32, sb_lo: u32, sb_hi: u32) -> Result<(), Self::Err>;
    fn col_next(&mut self, src: i32) -> Result<Option<u32>, Self::Err>;
    fn unit_start(&mut self, src: i32) -> Result<u32, Self::Err>;
    fn unit_gone_err(&mut self, ordinal: u32, sb: u32) -> Self::Err;
    fn read_rowver(&mut self, idx: u32) -> Result<(), Self::Err>;
}

/// Complete forward/backward unit navigation state replacing `cur`, `begun`,
/// `sb_lo`, `sb_hi`, `n`, `i`, `in_unit`, `units`, `nunits`, `uidx` in `SiftTblGroupScan`.
#[derive(Clone, Debug)]
pub struct F1GScanNav {
    pub nsrc: i32,
    pub cur: i32,
    pub begun: bool,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub n: u32,
    pub i: u32,
    pub in_unit: bool,
    pub units: Option<Vec<F1UnitRef>>,
    pub uidx: i64,
}

impl F1GScanNav {
    #[must_use]
    pub fn new(nsrc: i32) -> Self {
        Self {
            nsrc,
            cur: 0,
            begun: false,
            sb_lo: 0,
            sb_hi: u32::MAX,
            n: 0,
            i: 0,
            in_unit: false,
            units: None,
            uidx: -1,
        }
    }

    pub fn set_range(&mut self, sb_lo: u32, sb_hi: u32) {
        self.sb_lo = sb_lo;
        self.sb_hi = sb_hi;
        self.cur = 0;
        self.begun = false;
        self.in_unit = false;
        self.units = None;
        self.uidx = -1;
    }

    fn ensure_units<H: F1GScanNavHost>(&mut self, host: &mut H) -> Result<(), H::Err> {
        if self.units.is_some() {
            return Ok(());
        }
        let mut list = Vec::new();
        for k in 0..self.nsrc {
            let mut prev_sb = u32::MAX;
            let mut ordinal = 0u32;
            host.col_begin(k, self.sb_lo, self.sb_hi)?;
            while let Some(sb) = host.col_next(k)? {
                ordinal = if sb == prev_sb { ordinal + 1 } else { 0 };
                prev_sb = sb;
                list.push(F1UnitRef {
                    src: k,
                    sb,
                    ordinal,
                });
            }
        }
        self.units = Some(list);
        self.begun = false;
        Ok(())
    }

    fn goto_unit<H: F1GScanNavHost>(&mut self, host: &mut H, k: usize) -> Result<(), H::Err> {
        let Some(u) = self.units.as_ref().and_then(|v| v.get(k)).copied() else {
            return Ok(());
        };
        self.cur = u.src;
        self.begun = false;
        host.col_begin(u.src, u.sb, u.sb.saturating_add(1))?;
        for _ in 0..=u.ordinal {
            if host.col_next(u.src)?.is_none() {
                return Err(host.unit_gone_err(u.ordinal, u.sb));
            }
        }
        self.n = host.unit_start(u.src)?;
        self.i = 0;
        self.in_unit = true;
        self.uidx = k as i64;
        Ok(())
    }

    fn next_unit<H: F1GScanNavHost>(&mut self, host: &mut H) -> Result<bool, H::Err> {
        if let Some(ref units) = self.units {
            let next_k = self.uidx + 1;
            if next_k < 0 || next_k as usize >= units.len() {
                return Ok(false);
            }
            self.goto_unit(host, next_k as usize)?;
            return Ok(true);
        }
        while self.cur < self.nsrc {
            if !self.begun {
                host.col_begin(self.cur, self.sb_lo, self.sb_hi)?;
                self.begun = true;
            }
            if host.col_next(self.cur)?.is_some() {
                self.n = host.unit_start(self.cur)?;
                self.i = 0;
                self.in_unit = true;
                self.uidx += 1;
                return Ok(true);
            }
            self.cur += 1;
            self.begun = false;
        }
        Ok(false)
    }

    pub fn seek_end<H: F1GScanNavHost>(&mut self, host: &mut H) -> Result<(), H::Err> {
        self.ensure_units(host)?;
        self.uidx = self.units.as_ref().map_or(0, Vec::len) as i64;
        self.in_unit = false;
        Ok(())
    }

    pub fn step_prev<H: F1GScanNavHost>(&mut self, host: &mut H) -> Result<bool, H::Err> {
        loop {
            if self.in_unit && self.i > 1 {
                self.i -= 1;
                host.read_rowver(self.i - 1)?;
                return Ok(true);
            }
            self.ensure_units(host)?;
            if self.uidx <= 0 {
                self.in_unit = false;
                return Ok(false);
            }
            let target = (self.uidx - 1) as usize;
            self.goto_unit(host, target)?;
            self.i = self.n + 1;
        }
    }

    pub fn step_next<H: F1GScanNavHost>(&mut self, host: &mut H) -> Result<bool, H::Err> {
        while !self.in_unit || self.i >= self.n {
            if !self.next_unit(host)? {
                self.in_unit = false;
                return Ok(false);
            }
        }
        host.read_rowver(self.i)?;
        self.i += 1;
        Ok(true)
    }

    #[must_use]
    pub const fn last_row_idx(&self) -> u32 {
        self.i.saturating_sub(1)
    }
}
