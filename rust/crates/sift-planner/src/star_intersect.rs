//! Pure-Rust star-join dimension key-set intersection, dominance, subset
//! mapping, and overlap hash-table sizing analysis (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const STAR_MAX_DIMS: usize = 16;
pub const STAR_MAX_KEYS: usize = 8;
pub const STAR_SRC_ATTR: u32 = 0;
pub const STAR_SRC_ELEM: u32 = 1;
pub const STAR_SRC_DIM: u32 = 2;
pub const STAR_KEY_CLASS_STR: u32 = 2;

pub const INTERSECT_MAX_HT_CAP: u32 = 262_144;
pub const INTERSECT_MAX_BYTES: u64 = 4 * 1024 * 1024;
pub const INTERSECT_MAX_KEEP: u64 = 256 * 1024;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarXDimMeta {
    pub mode: u32,
    pub nkeys: c_int,
    pub kx: [c_int; STAR_MAX_KEYS],
    pub fsrc: [u32; STAR_MAX_KEYS],
    pub fatt: [c_int; STAR_MAX_KEYS],
    pub fdim: [c_int; STAR_MAX_KEYS],
    pub fslot: [c_int; STAR_MAX_KEYS],
    pub ftype: [u32; STAR_MAX_KEYS],
    pub ktype: [u32; STAR_MAX_KEYS],
}

#[derive(Copy, Clone, Debug, Default)]
pub struct StarDimSummary {
    pub nkeys: c_int,
    pub ndistinct: u32,
    pub kcls: [u32; STAR_MAX_KEYS],
    pub null_safe: u32,
    pub date_to_ts_mask: u32,
    pub dim_date_to_ts_mask: u32,
    pub eligible: bool,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SubsetFilter {
    pub dim_idx: usize,
    pub map: [usize; STAR_MAX_KEYS],
}

#[derive(Debug)]
pub struct StarIntersectPlan<'a> {
    pub xdim: &'a [CSiftStarXDimMeta],
    pub dims: [StarDimSummary; STAR_MAX_DIMS],
}

impl<'a> StarIntersectPlan<'a> {
    pub fn new(xdim: &'a [CSiftStarXDimMeta], dims: [StarDimSummary; STAR_MAX_DIMS]) -> Self {
        Self { xdim, dims }
    }

    pub fn keys_match(&self, da: usize, ka: usize, db: usize, kb: usize) -> bool {
        let xa = &self.xdim[da];
        let xb = &self.xdim[db];
        let a = &self.dims[da];
        let b = &self.dims[db];
        let ma = a.date_to_ts_mask | a.dim_date_to_ts_mask;
        let mb = b.date_to_ts_mask | b.dim_date_to_ts_mask;
        if xa.kx[ka] != 0 || xb.kx[kb] != 0 || xa.fsrc[ka] != xb.fsrc[kb] {
            return false;
        }
        match xa.fsrc[ka] {
            STAR_SRC_ATTR => {
                if xa.fatt[ka] != xb.fatt[kb] {
                    return false;
                }
            }
            STAR_SRC_ELEM => {
                if xa.fslot[ka] != xb.fslot[kb] {
                    return false;
                }
            }
            STAR_SRC_DIM => {
                if xa.fdim[ka] != xb.fdim[kb] || xa.fslot[ka] != xb.fslot[kb] {
                    return false;
                }
            }
            _ => return false,
        }
        if a.kcls[ka] != b.kcls[kb] {
            return false;
        }
        if ((a.null_safe >> ka) & 1) != 0 || ((b.null_safe >> kb) & 1) != 0 {
            return false;
        }
        if ((ma >> ka) & 1) != ((mb >> kb) & 1) {
            return false;
        }
        if a.kcls[ka] == STAR_KEY_CLASS_STR
            && (xa.ftype[ka] != xb.ftype[kb] || xa.ktype[ka] != xb.ktype[kb])
        {
            return false;
        }
        true
    }

    pub fn map_subset(&self, da: usize, db: usize, map: &mut [usize; STAR_MAX_KEYS]) -> bool {
        let na = self.dims[da].nkeys as usize;
        let nb = self.dims[db].nkeys as usize;
        for (kb, slot) in map.iter_mut().enumerate().take(nb) {
            let mut found = None;
            for ka in 0..na {
                if self.keys_match(da, ka, db, kb) {
                    found = Some(ka);
                    break;
                }
            }
            let Some(ka) = found else {
                return false;
            };
            *slot = ka;
        }
        true
    }

    pub fn same_key_set(&self, da: usize, db: usize) -> bool {
        let mut m1 = [0usize; STAR_MAX_KEYS];
        let mut m2 = [0usize; STAR_MAX_KEYS];
        self.map_subset(da, db, &mut m1) && self.map_subset(db, da, &mut m2)
    }

    pub fn map_overlap(
        &self,
        da: usize,
        db: usize,
        ka_out: &mut [usize; STAR_MAX_KEYS],
        kb_out: &mut [usize; STAR_MAX_KEYS],
    ) -> usize {
        let na = self.dims[da].nkeys as usize;
        let nb = self.dims[db].nkeys as usize;
        let mut nc = 0usize;
        for ka in 0..na {
            for kb in 0..nb {
                if self.keys_match(da, ka, db, kb) {
                    ka_out[nc] = ka;
                    kb_out[nc] = kb;
                    nc += 1;
                    break;
                }
            }
        }
        nc
    }

    pub fn find_dominated(&self) -> [bool; STAR_MAX_DIMS] {
        let mut dominated = [false; STAR_MAX_DIMS];
        let nd = self.xdim.len();
        for d in 0..nd {
            if !self.dims[d].eligible || dominated[d] || self.dims[d].nkeys < 2 {
                continue;
            }
            for e in (d + 1)..nd {
                if !self.dims[e].eligible
                    || dominated[e]
                    || self.dims[e].nkeys < 2
                    || !self.same_key_set(d, e)
                {
                    continue;
                }
                if self.dims[e].ndistinct < self.dims[d].ndistinct {
                    dominated[d] = true;
                    break;
                }
                dominated[e] = true;
            }
        }
        dominated
    }

    pub fn collect_subsets(&self, d: usize, subs: &mut [SubsetFilter; STAR_MAX_DIMS]) -> usize {
        let mut nsubs = 0usize;
        for e in 0..self.xdim.len() {
            if e == d || !self.dims[e].eligible {
                continue;
            }
            let mut map = [0usize; STAR_MAX_KEYS];
            if self.map_subset(d, e, &mut map) {
                subs[nsubs] = SubsetFilter { dim_idx: e, map };
                nsubs += 1;
            }
        }
        nsubs
    }
}

pub fn overlap_ht_capacity(ndistinct: u32, budget: u64) -> Option<u32> {
    let lim = (budget / 4).min(INTERSECT_MAX_BYTES);
    if ndistinct == 0 {
        return None;
    }
    let mut cap = 16u32;
    while u64::from(cap) < u64::from(ndistinct) * 2 && cap < INTERSECT_MAX_HT_CAP {
        cap *= 2;
    }
    if u64::from(cap) < u64::from(ndistinct) * 2 || u64::from(cap) * 4 > lim {
        return None;
    }
    Some(cap)
}
