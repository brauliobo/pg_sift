//! Live Rust replacement for `src/col/f2/cube/route_parts.c`.
//!
//! Part-provenance entity route writer and two-pass streaming k-way merge
//! (`sift_ent_route_write_parts`, `sift_ent_route_delta_merge`, `sift_ent_route_union`).

use core::cmp::Ordering;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2a_cube_ffi::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_ENT_ROUTE_FENCE, SIFT_ENT_ROUTE_HAS_PARTS, SIFT_ENT_ROUTE_MAGIC,
    SIFT_ENT_ROUTE_MULTI, SIFT_ENT_ROUTE_PARTS_MAGIC, SIFT_ENT_ROUTE_VER, SIFT_SCOPE_SPILL_BLK,
    SiftEntRouteHeaderC, SiftEntRoutePartRecC, SiftEntRoutePartTripleC, SiftEntRoutePartsHdrC,
    SiftRouteViewC, SiftScopeSectionC, sift_f2a_bytes_read, sift_f2a_scope_stream_range,
    sift_f2a_scope_write, sift_f2a_scope_write_pad, sift_f2a_scpool_append, sift_f2a_scpool_close,
    sift_f2a_scpool_init, sift_f2a_scpool_section, sift_f2a_temp_file_limit,
};
use crate::f2a_cube_ffi::route::{
    ent_route_view_homes_inner, ent_route_view_open_inner, sift_ent_route_base_len,
};
use crate::f2a_cube_ffi::{set_err, set_err_hint};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(crate) mod merge;

pub use merge::{
    sift_rs_f2a_ent_route_delta_merge, sift_rs_f2a_ent_route_union,
    sift_rs_f2a_ent_route_write_parts,
};

const ROUTE_CUR_BATCH: usize = 256;

#[inline]
fn part_rec_cmp(x: &SiftEntRoutePartRecC, y: &SiftEntRoutePartRecC) -> Ordering {
    x.entity_id
        .cmp(&y.entity_id)
        .then_with(|| x.home.cmp(&y.home))
        .then_with(|| x.part_gen.cmp(&y.part_gen))
}

struct U64Set {
    vals: Vec<u64>,
    slots: Vec<u32>,
}

impl U64Set {
    fn new() -> Self {
        Self {
            vals: Vec::new(),
            slots: Vec::new(),
        }
    }

    #[inline]
    fn hash(mut v: u64) -> u32 {
        v ^= v >> 33;
        v = v.wrapping_mul(0xff51_afd7_ed55_8ccd);
        v ^= v >> 33;
        v as u32
    }

    fn grow_ht(&mut self, nslots: usize) {
        self.slots = vec![0u32; nslots];
        let mask = nslots - 1;
        for (i, &val) in self.vals.iter().enumerate() {
            let mut h = (Self::hash(val) as usize) & mask;
            while self.slots[h] != 0 {
                h = (h + 1) & mask;
            }
            self.slots[h] = (i + 1) as u32;
        }
    }

    fn add(&mut self, v: u64) {
        if self.slots.is_empty() {
            self.grow_ht(64);
        } else if self.vals.len() * 2 >= self.slots.len() {
            self.grow_ht(self.slots.len() * 2);
        }
        let mask = self.slots.len() - 1;
        let mut h = (Self::hash(v) as usize) & mask;
        while self.slots[h] != 0 {
            if self.vals[(self.slots[h] - 1) as usize] == v {
                return;
            }
            h = (h + 1) & mask;
        }
        self.vals.push(v);
        self.slots[h] = self.vals.len() as u32;
    }
}

struct RoutePartCur {
    v: SiftRouteViewC,
    raw: *const SiftScopeSectionC,
    raw_pos: u64,
    open: bool,
    valid: bool,
    has_parts: bool,
    fallback_gen: u64,
    keys: Vec<i64>,
    pgens: Vec<u64>,
    is_ret: Vec<bool>,
    tr_off: u64,
    tr_total: u32,
    tr_pos: u32,
    tr_buf_lo: u32,
    tr_buf_n: u32,
    tr_buf: [SiftEntRoutePartTripleC; ROUTE_CUR_BATCH],
    id_buf_lo: u32,
    id_buf_n: u32,
    id_buf: [i64; ROUTE_CUR_BATCH],
    ent_pos: u32,
    home_pos: u32,
    home_cnt: u32,
    home_buf: Vec<i64>,
    cur: SiftEntRoutePartRecC,
}

impl RoutePartCur {
    fn empty() -> Self {
        Self {
            v: SiftRouteViewC::default(),
            raw: ptr::null(),
            raw_pos: 0,
            open: false,
            valid: false,
            has_parts: false,
            fallback_gen: 0,
            keys: Vec::new(),
            pgens: Vec::new(),
            is_ret: Vec::new(),
            tr_off: 0,
            tr_total: 0,
            tr_pos: 0,
            tr_buf_lo: 0,
            tr_buf_n: 0,
            tr_buf: [SiftEntRoutePartTripleC::default(); ROUTE_CUR_BATCH],
            id_buf_lo: 0,
            id_buf_n: 0,
            id_buf: [0; ROUTE_CUR_BATCH],
            ent_pos: 0,
            home_pos: 0,
            home_cnt: 0,
            home_buf: Vec::new(),
            cur: SiftEntRoutePartRecC::default(),
        }
    }

    unsafe fn entity_id(&mut self, idx: u32, err: *mut SiftErrBuf) -> Result<i64, SiftStatus> {
        if idx < self.id_buf_lo || idx >= self.id_buf_lo + self.id_buf_n {
            self.id_buf_lo = idx;
            self.id_buf_n = (ROUTE_CUR_BATCH as u32).min(self.v.h.nentities - idx);
            // SAFETY: reads batch of entity ids.
            let st = unsafe {
                sift_f2a_bytes_read(
                    self.v.s.cast::<c_void>(),
                    self.v.ids + u64::from(idx) * 8,
                    u64::from(self.id_buf_n) * 8,
                    self.id_buf.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            };
            if !st.is_ok() {
                return Err(st);
            }
        }
        Ok(self.id_buf[(idx - self.id_buf_lo) as usize])
    }

    unsafe fn next(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        self.valid = false;
        if !self.raw.is_null() {
            // SAFETY: `self.raw` is non-null.
            let rlen = unsafe { (*self.raw).len };
            if self.raw_pos < rlen {
                let rsz = size_of::<SiftEntRoutePartRecC>() as u64;
                // SAFETY: reads next raw record.
                crate::try_status!(unsafe {
                    sift_f2a_bytes_read(
                        self.raw.cast::<c_void>(),
                        self.raw_pos,
                        rsz,
                        ptr::from_mut(&mut self.cur).cast::<c_void>(),
                        err,
                    )
                });
                self.raw_pos += rsz;
                self.valid = true;
            }
            return SiftStatus::Ok;
        }
        if !self.open {
            return SiftStatus::Ok;
        }
        if self.has_parts {
            let tsz = size_of::<SiftEntRoutePartTripleC>() as u64;
            while self.tr_pos < self.tr_total {
                if self.tr_pos >= self.tr_buf_lo + self.tr_buf_n {
                    self.tr_buf_lo = self.tr_pos;
                    self.tr_buf_n = (ROUTE_CUR_BATCH as u32).min(self.tr_total - self.tr_pos);
                    // SAFETY: reads batch of triples.
                    crate::try_status!(unsafe {
                        sift_f2a_bytes_read(
                            self.v.s.cast::<c_void>(),
                            self.tr_off + u64::from(self.tr_buf_lo) * tsz,
                            u64::from(self.tr_buf_n) * tsz,
                            self.tr_buf.as_mut_ptr().cast::<c_void>(),
                            err,
                        )
                    });
                }
                let tr = self.tr_buf[(self.tr_pos - self.tr_buf_lo) as usize];
                self.tr_pos += 1;
                if !self.is_ret.is_empty() && self.is_ret[tr.part_idx as usize] {
                    continue;
                }
                // SAFETY: reads entity id.
                let eid = match unsafe { self.entity_id(tr.entity_idx, err) } {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                self.cur = SiftEntRoutePartRecC {
                    entity_id: eid,
                    home: self.keys[tr.home_idx as usize],
                    part_gen: self.pgens[tr.part_idx as usize],
                };
                self.valid = true;
                return SiftStatus::Ok;
            }
        } else {
            while self.home_pos < self.home_cnt || self.ent_pos < self.v.h.nentities {
                if self.home_pos < self.home_cnt {
                    // SAFETY: reads entity id.
                    let eid = match unsafe { self.entity_id(self.ent_pos - 1, err) } {
                        Ok(v) => v,
                        Err(st) => return st,
                    };
                    let hp = self.home_pos as usize;
                    self.home_pos += 1;
                    self.cur = SiftEntRoutePartRecC {
                        entity_id: eid,
                        home: self.home_buf[hp],
                        part_gen: self.fallback_gen,
                    };
                    self.valid = true;
                    return SiftStatus::Ok;
                }
                let cnt = loop {
                    let mut cnt = 0u32;
                    // SAFETY: loads homes for `self.ent_pos`.
                    crate::try_status!(unsafe {
                        ent_route_view_homes_inner(
                            &self.v,
                            self.ent_pos,
                            self.home_buf.as_mut_ptr(),
                            self.home_buf.len() as u32,
                            &mut cnt,
                            err,
                        )
                    });
                    if (cnt as usize) <= self.home_buf.len() {
                        break cnt;
                    }
                    self.home_buf.resize(cnt as usize, 0);
                };
                self.home_cnt = cnt;
                self.home_pos = 0;
                self.ent_pos += 1;
            }
        }
        SiftStatus::Ok
    }

    unsafe fn rewind(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        self.raw_pos = 0;
        self.tr_pos = 0;
        self.tr_buf_lo = 0;
        self.tr_buf_n = 0;
        self.id_buf_lo = 0;
        self.id_buf_n = 0;
        self.ent_pos = 0;
        self.home_pos = 0;
        self.home_cnt = 0;
        // SAFETY: advances to first valid item.
        unsafe { self.next(err) }
    }

    unsafe fn init_section(
        &mut self,
        sec: *const SiftScopeSectionC,
        ret_sorted: &[u64],
        fallback_gen: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        // SAFETY: checks section length.
        if sec.is_null() || unsafe { (*sec).len } == 0 {
            return SiftStatus::Ok;
        }
        // SAFETY: opens route view.
        let ok = match unsafe { ent_route_view_open_inner(sec, &mut self.v, err) } {
            Ok(b) => b,
            Err(st) => return st,
        };
        if !ok {
            return SiftStatus::Ok;
        }
        self.open = true;
        self.fallback_gen = fallback_gen;
        self.has_parts = (self.v.h.flags & SIFT_ENT_ROUTE_HAS_PARTS) != 0;
        if self.has_parts {
            // SAFETY: computes base length.
            let tail_off = unsafe { sift_ent_route_base_len(&self.v.h) };
            let mut ph = SiftEntRoutePartsHdrC::default();
            let ph_sz = size_of::<SiftEntRoutePartsHdrC>() as u64;
            // SAFETY: reads parts header.
            crate::try_status!(unsafe {
                sift_f2a_bytes_read(
                    sec.cast::<c_void>(),
                    tail_off,
                    ph_sz,
                    ptr::from_mut(&mut ph).cast::<c_void>(),
                    err,
                )
            });
            self.tr_total = ph.nentries;
            self.tr_off = tail_off + ph_sz + u64::from(ph.nparts) * 8;
            self.pgens = vec![0u64; ph.nparts as usize];
            self.keys = vec![0i64; self.v.h.nhome_keys as usize];
            if ph.nparts > 0 {
                // SAFETY: reads part generations.
                crate::try_status!(unsafe {
                    sift_f2a_bytes_read(
                        sec.cast::<c_void>(),
                        tail_off + ph_sz,
                        u64::from(ph.nparts) * 8,
                        self.pgens.as_mut_ptr().cast::<c_void>(),
                        err,
                    )
                });
            }
            if self.v.h.nhome_keys > 0 {
                // SAFETY: reads home keys.
                crate::try_status!(unsafe {
                    sift_f2a_bytes_read(
                        sec.cast::<c_void>(),
                        self.v.keys,
                        u64::from(self.v.h.nhome_keys) * 8,
                        self.keys.as_mut_ptr().cast::<c_void>(),
                        err,
                    )
                });
            }
            if !ret_sorted.is_empty() && ph.nparts > 0 {
                self.is_ret = self
                    .pgens
                    .iter()
                    .map(|g| ret_sorted.binary_search(g).is_ok())
                    .collect();
            }
        } else {
            self.home_buf = vec![0i64; 16];
        }
        // SAFETY: positions cursor at start.
        unsafe { self.rewind(err) }
    }
}

fn rheap_sift_up(heap: &mut [usize], mut i: usize, curs: &[RoutePartCur]) {
    while i > 0 {
        let p = (i - 1) / 2;
        if part_rec_cmp(&curs[heap[i]].cur, &curs[heap[p]].cur) == Ordering::Less {
            heap.swap(i, p);
            i = p;
        } else {
            break;
        }
    }
}

fn rheap_sift_down(heap: &mut [usize], mut i: usize, curs: &[RoutePartCur]) {
    let n = heap.len();
    loop {
        let l = 2 * i + 1;
        let r = l + 1;
        let mut m = i;
        if l < n && part_rec_cmp(&curs[heap[l]].cur, &curs[heap[m]].cur) == Ordering::Less {
            m = l;
        }
        if r < n && part_rec_cmp(&curs[heap[r]].cur, &curs[heap[m]].cur) == Ordering::Less {
            m = r;
        }
        if m == i {
            return;
        }
        heap.swap(i, m);
        i = m;
    }
}

unsafe fn kway_next(
    curs: &mut [RoutePartCur],
    heap: &mut Vec<usize>,
    out: &mut SiftEntRoutePartRecC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if heap.is_empty() {
        return Ok(false);
    }
    let best = curs[heap[0]].cur;
    while !heap.is_empty() && part_rec_cmp(&curs[heap[0]].cur, &best) == Ordering::Equal {
        let s = heap[0];
        // SAFETY: advances cursor `s`.
        let st = unsafe { curs[s].next(err) };
        if !st.is_ok() {
            return Err(st);
        }
        if curs[s].valid {
            rheap_sift_down(heap, 0, curs);
        } else {
            let last = heap.pop().unwrap_or(0);
            if !heap.is_empty() {
                heap[0] = last;
                rheap_sift_down(heap, 0, curs);
            }
        }
    }
    *out = best;
    Ok(true)
}

unsafe fn write_empty_route_parts(
    out: *mut c_void,
    max_part_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let hd = SiftEntRouteHeaderC {
        magic: SIFT_ENT_ROUTE_MAGIC,
        version: SIFT_ENT_ROUTE_VER,
        flags: SIFT_ENT_ROUTE_HAS_PARTS,
        nentities: 0,
        noverflow: 0,
        nhome_keys: 0,
        nfences: 0,
        max_part_gen,
    };
    let ph = SiftEntRoutePartsHdrC {
        magic: SIFT_ENT_ROUTE_PARTS_MAGIC,
        nparts: 0,
        nentries: 0,
        pad: 0,
    };
    // SAFETY: writes empty header and parts header.
    crate::try_status!(unsafe { crate::f2a_cube_ffi::write_pod_st(out, &hd, err) });
    // SAFETY: writes parts header.
    crate::try_status!(unsafe { crate::f2a_cube_ffi::write_pod_st(out, &ph, err) });
    // SAFETY: pads to 8 bytes.
    unsafe { sift_f2a_scope_write_pad(out, err) }
}
