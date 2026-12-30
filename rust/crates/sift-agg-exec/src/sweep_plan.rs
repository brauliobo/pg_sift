//! Pure-Rust sweep-line partition planner and band router (`#![forbid(unsafe_code)]`).

use sift_vec::{VEC_LEN, VEC_WORDS};

pub const SWEEP_ACTIVE: usize = 64;
pub const SWEEP_FAR: f64 = 1e30;
pub const SIFT_PACK_MAX_BYTES: u32 = 12;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SweepPlace {
    pub tier: u8,
    pub u: u64,
}

impl SweepPlace {
    #[inline]
    pub fn cmp_place(self, other: Self) -> core::cmp::Ordering {
        self.tier
            .cmp(&other.tier)
            .then_with(|| self.u.cmp(&other.u))
    }

    #[inline]
    pub fn as_f64(self) -> f64 {
        if self.tier != 1 {
            if self.tier == 0 {
                -SWEEP_FAR
            } else {
                SWEEP_FAR
            }
        } else {
            ((self.u ^ (1u64 << 63)) as i64) as f64
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct SweepUnit {
    pub ref_idx: u32,
    pub g: u32,
    pub rows: u32,
    pub lrows: u32,
    pub exact: bool,
    pub lo: SweepPlace,
    pub dlo: f64,
    pub dhi: f64,
    pub llo: f64,
    pub lhi: f64,
}

#[derive(Copy, Clone, Debug)]
struct Piece {
    lo: f64,
    hi: f64,
    rows: f64,
}

#[derive(Debug)]
pub struct SweepPlan {
    pub desc: bool,
    pub nulls_first: bool,
    pub units: Vec<SweepUnit>,
    pub front: Vec<SweepPlace>,
    pub read: usize,
    pub total_rows: f64,
    pub inexact_rows: u32,
    pub band_head: Vec<i32>,
    pub next_row: [i16; VEC_LEN],
    pub seen: [u32; VEC_LEN],
}

#[inline]
pub fn places_of(desc: bool, a: i64, b: i64) -> (SweepPlace, f64, f64) {
    let ua = (a as u64) ^ (1u64 << 63);
    let ub = (b as u64) ^ (1u64 << 63);
    let pa = SweepPlace {
        tier: 1,
        u: if desc { !ua } else { ua },
    };
    let pb = SweepPlace {
        tier: 1,
        u: if desc { !ub } else { ub },
    };
    let lo = if pa.cmp_place(pb) != core::cmp::Ordering::Greater {
        pa
    } else {
        pb
    };
    let da = pa.as_f64();
    let db = pb.as_f64();
    (lo, da.min(db), da.max(db))
}

pub fn sweep_pays(units: &mut [SweepUnit]) -> bool {
    let (mut zoned, mut total) = (0u32, 0.0f64);
    for u in units.iter() {
        if u.exact && (u.rows + u.lrows) > 0 {
            zoned += 1;
        }
        total += f64::from(u.rows + u.lrows);
    }
    if zoned < 2 {
        return false;
    }
    let mut lo = SWEEP_FAR;
    let mut hi = -SWEEP_FAR;
    for u in units.iter() {
        if u.exact && u.rows > 0 {
            lo = lo.min(u.dlo);
            hi = hi.max(u.dhi);
        }
    }
    if lo <= hi {
        for u in units.iter_mut() {
            if !u.exact {
                u.dlo = lo;
                u.dhi = hi;
            }
        }
    }
    let mut act = [Piece {
        lo: 0.0,
        hi: 0.0,
        rows: 0.0,
    }; SWEEP_ACTIVE];
    let (mut na, mut held, mut peak) = (0usize, 0.0f64, 0.0f64);
    for i in 0..units.len() {
        let front = if i + 1 < units.len() {
            units[i + 1].lo.as_f64()
        } else {
            SWEEP_FAR
        };
        peak = peak.max(held + f64::from(units[i].rows + units[i].lrows));
        if na + 2 > SWEEP_ACTIVE {
            return false;
        }
        act[na] = Piece {
            lo: units[i].dlo,
            hi: units[i].dhi,
            rows: f64::from(units[i].rows),
        };
        na += 1;
        if units[i].lrows > 0 {
            act[na] = Piece {
                lo: units[i].llo,
                hi: units[i].lhi,
                rows: f64::from(units[i].lrows),
            };
            na += 1;
        }
        held = 0.0;
        let mut k = 0usize;
        for a in 0..na {
            let e = act[a];
            if e.hi < front {
                continue;
            }
            let frac = if front <= e.lo {
                1.0
            } else {
                (e.hi - front) / (e.hi - e.lo)
            };
            held += e.rows * frac;
            act[k] = e;
            k += 1;
        }
        na = k;
    }
    peak * 2.0 <= total
}

impl SweepPlan {
    pub fn build(
        desc: bool,
        nulls_first: bool,
        mut units: Vec<SweepUnit>,
        total_rows: f64,
        inexact_rows: u32,
    ) -> Option<Self> {
        let n_u = units.len();
        if n_u < 2 {
            return None;
        }
        units.sort_by(|x, y| {
            x.lo.cmp_place(y.lo)
                .then_with(|| x.ref_idx.cmp(&y.ref_idx))
                .then_with(|| x.g.cmp(&y.g))
        });
        if !sweep_pays(&mut units) {
            return None;
        }
        let mut front = Vec::with_capacity(n_u);
        for i in 0..(n_u - 1) {
            front.push(units[i + 1].lo);
        }
        front.push(SweepPlace { tier: 3, u: 0 });
        Some(Self {
            desc,
            nulls_first,
            units,
            front,
            read: 0,
            total_rows,
            inexact_rows,
            band_head: vec![-1i32; n_u],
            next_row: [-1i16; VEC_LEN],
            seen: [0u32; VEC_LEN],
        })
    }

    #[inline]
    pub fn value_place(&self, v: i64) -> SweepPlace {
        let u = (v as u64) ^ (1u64 << 63);
        SweepPlace {
            tier: 1,
            u: if self.desc { !u } else { u },
        }
    }

    #[inline]
    pub fn null_place(&self) -> SweepPlace {
        SweepPlace {
            tier: if self.nulls_first { 0 } else { 2 },
            u: 0,
        }
    }

    #[inline]
    pub fn band_of(&self, p: SweepPlace) -> usize {
        self.read
            + self.front[self.read..self.units.len() - 1]
                .partition_point(|&f| p.cmp_place(f) != core::cmp::Ordering::Less)
    }

    #[inline]
    pub fn next_unit(&self) -> Option<(u32, u32)> {
        let u = self.units.get(self.read)?;
        Some((u.ref_idx, u.g))
    }

    #[inline]
    pub fn advance_read(&mut self) {
        self.read += 1;
    }

    #[inline]
    pub fn band_meta(&self, b: u32, emit: u32, spec_groups_est: u32) -> (u32, u32) {
        let bu = b as usize;
        let n = self.units.len() as u32;
        let rem = n - emit;
        let est_open = if bu == self.read {
            1
        } else if self.inexact_rows > 0
            && self.read < self.units.len()
            && !self.units[self.read].exact
        {
            rem.min(self.inexact_rows)
        } else {
            1
        };
        let groups_est = if bu == self.read && self.units[bu].exact {
            (spec_groups_est / n.max(1)).min(self.units[bu].rows + self.units[bu].lrows)
        } else {
            0
        };
        (est_open, groups_est)
    }

    pub fn route_batch_with<F>(
        &mut self,
        sel_n_raw: u16,
        sel_mask: &[u64],
        mut read_row: F,
        bands_out: &mut [u32],
        masks_out: &mut [u64],
        counts_out: &mut [u16],
    ) -> u32
    where
        F: FnMut(usize) -> Option<i64>,
    {
        let mut n_seen = 0usize;
        let n_words = usize::from(sel_n_raw).div_ceil(64);
        for (w, &raw_bits) in sel_mask.iter().enumerate().take(n_words) {
            let mut bits = raw_bits;
            if w + 1 == n_words && (sel_n_raw & 63) != 0 {
                bits &= (1u64 << (sel_n_raw & 63)) - 1;
            }
            while bits != 0 {
                let r = (w << 6) + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let pl = match read_row(r) {
                    Some(v) => self.value_place(v),
                    None => self.null_place(),
                };
                let b = self.band_of(pl);
                if self.band_head[b] < 0 {
                    self.seen[n_seen] = b as u32;
                    n_seen += 1;
                }
                self.next_row[r] = self.band_head[b] as i16;
                self.band_head[b] = r as i32;
            }
        }
        for i in 0..n_seen {
            let b = self.seen[i] as usize;
            let mut cur = self.band_head[b];
            self.band_head[b] = -1;
            let m_slice = &mut masks_out[i * VEC_WORDS..(i + 1) * VEC_WORDS];
            m_slice.fill(0);
            let mut cnt = 0u16;
            while cur >= 0 {
                let cu = cur as usize;
                m_slice[cu >> 6] |= 1u64 << (cu & 63);
                cnt += 1;
                cur = i32::from(self.next_row[cu]);
            }
            bands_out[i] = b as u32;
            counts_out[i] = cnt;
        }
        n_seen as u32
    }
}
