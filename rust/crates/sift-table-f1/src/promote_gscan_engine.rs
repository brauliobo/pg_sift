#![forbid(unsafe_code)]

//! Order of the segments of a Format 1 bulk copy, and the forward and backward steps of a group scan.

use sift_abi::engine::CSiftSegEntry;
use sift_abi::format::SIFT_SEG_IMMUTABLE;

/// The immutable segments in the order of their rows.
#[must_use]
pub fn plan_bulk_copy_segments(segs: &[CSiftSegEntry]) -> Vec<&CSiftSegEntry> {
    let mut imm: Vec<&CSiftSegEntry> = segs.iter().filter(|s| s.kind == SIFT_SEG_IMMUTABLE).collect();
    sift_host::sort::sort_by_key(&mut imm[..], |s| s.sb_lo);
    imm
}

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
    type Row;

    fn col_begin(&mut self, src: i32, sb_lo: u32, sb_hi: u32) -> Result<(), Self::Err>;
    fn col_next(&mut self, src: i32) -> Result<Option<u32>, Self::Err>;
    fn unit_start(&mut self, src: i32) -> Result<u32, Self::Err>;
    fn unit_gone_err(&mut self, ordinal: u32, sb: u32) -> Self::Err;
    fn read_row(&mut self, idx: u32) -> Result<Self::Row, Self::Err>;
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
                list.push(F1UnitRef { src: k, sb, ordinal });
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

    pub fn step_prev<H: F1GScanNavHost>(&mut self, host: &mut H) -> Result<Option<H::Row>, H::Err> {
        loop {
            if self.in_unit && self.i > 1 {
                self.i -= 1;
                return host.read_row(self.i - 1).map(Some);
            }
            self.ensure_units(host)?;
            if self.uidx <= 0 {
                self.in_unit = false;
                return Ok(None);
            }
            let target = (self.uidx - 1) as usize;
            self.goto_unit(host, target)?;
            self.i = self.n + 1;
        }
    }

    pub fn step_next<H: F1GScanNavHost>(&mut self, host: &mut H) -> Result<Option<H::Row>, H::Err> {
        while !self.in_unit || self.i >= self.n {
            if !self.next_unit(host)? {
                self.in_unit = false;
                return Ok(None);
            }
        }
        let row = host.read_row(self.i)?;
        self.i += 1;
        Ok(Some(row))
    }

    #[must_use]
    pub const fn last_row_idx(&self) -> u32 {
        self.i.saturating_sub(1)
    }
}
