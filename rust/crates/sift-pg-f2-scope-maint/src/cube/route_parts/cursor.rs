use super::*;
use sift_f2_cube::route_parts::RouteSource;
pub(super) struct RoutePartCur<'a> {
    section: &'a SiftScopeSectionC,
    v: SiftRouteViewC,
    raw: bool,
    raw_pos: u64,
    open: bool,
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
}
impl<'a> RoutePartCur<'a> {
    pub(super) unsafe fn open(
        section: &'a SiftScopeSectionC,
        raw: bool,
        retired: &[u64],
        fallback_gen: u64,
    ) -> Result<Self, sift_host::SiftError> {
        let mut cursor = Self {
            section,
            v: SiftRouteViewC::default(),
            raw,
            raw_pos: 0,
            open: false,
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
        };
        if !raw && section.len != 0 {
            cursor.init_section(retired, fallback_gen)?;
        }
        Ok(cursor)
    }
    fn entity_id(&mut self, idx: u32) -> Result<i64, sift_host::SiftError> {
        if idx < self.id_buf_lo || idx >= self.id_buf_lo + self.id_buf_n {
            self.id_buf_lo = idx;
            self.id_buf_n = (ROUTE_CUR_BATCH as u32).min(self.v.h.nentities - idx);
            unsafe {
                sift_f2a_bytes_read(
                    self.v.s,
                    self.v.ids + u64::from(idx) * 8,
                    u64::from(self.id_buf_n) * 8,
                    self.id_buf.as_mut_ptr().cast(),
                )?;
            }
        }
        Ok(self.id_buf[(idx - self.id_buf_lo) as usize])
    }
}
impl RouteSource for RoutePartCur<'_> {
    type Error = sift_host::SiftError;
    fn read(&mut self) -> Result<Option<SiftEntRoutePartRecC>, Self::Error> {
        unsafe {
            if self.raw {
                if self.raw_pos >= self.section.len {
                    return Ok(None);
                }
                let rec = crate::f2::cube::read_pod(self.section, self.raw_pos)?;
                self.raw_pos += size_of::<SiftEntRoutePartRecC>() as u64;
                return Ok(Some(rec));
            }
            if !self.open {
                return Ok(None);
            }
            if self.has_parts {
                let tsz = size_of::<SiftEntRoutePartTripleC>() as u64;
                while self.tr_pos < self.tr_total {
                    if self.tr_pos >= self.tr_buf_lo + self.tr_buf_n {
                        self.tr_buf_lo = self.tr_pos;
                        self.tr_buf_n = (ROUTE_CUR_BATCH as u32).min(self.tr_total - self.tr_pos);
                        sift_f2a_bytes_read(
                            self.v.s,
                            self.tr_off + u64::from(self.tr_buf_lo) * tsz,
                            u64::from(self.tr_buf_n) * tsz,
                            self.tr_buf.as_mut_ptr().cast(),
                        )?;
                    }
                    let tr = self.tr_buf[(self.tr_pos - self.tr_buf_lo) as usize];
                    self.tr_pos += 1;
                    if !self.is_ret.is_empty() && self.is_ret[tr.part_idx as usize] {
                        continue;
                    }
                    let eid = self.entity_id(tr.entity_idx)?;
                    return Ok(Some(SiftEntRoutePartRecC {
                        entity_id: eid,
                        home: self.keys[tr.home_idx as usize],
                        part_gen: self.pgens[tr.part_idx as usize],
                    }));
                }
            } else {
                while self.home_pos < self.home_cnt || self.ent_pos < self.v.h.nentities {
                    if self.home_pos < self.home_cnt {
                        let eid = self.entity_id(self.ent_pos - 1)?;
                        let hp = self.home_pos as usize;
                        self.home_pos += 1;
                        return Ok(Some(SiftEntRoutePartRecC {
                            entity_id: eid,
                            home: self.home_buf[hp],
                            part_gen: self.fallback_gen,
                        }));
                    }
                    let cnt = loop {
                        let mut cnt = 0u32;
                        ent_route_view_homes_inner(
                            &self.v,
                            self.ent_pos,
                            self.home_buf.as_mut_ptr(),
                            self.home_buf.len() as u32,
                            &mut cnt,
                        )?;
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
            Ok(None)
        }
    }
    fn rewind(&mut self) {
        self.raw_pos = 0;
        self.tr_pos = 0;
        self.tr_buf_lo = 0;
        self.tr_buf_n = 0;
        self.id_buf_lo = 0;
        self.id_buf_n = 0;
        self.ent_pos = 0;
        self.home_pos = 0;
        self.home_cnt = 0;
    }
}
impl RoutePartCur<'_> {
    fn init_section(
        &mut self,
        ret_sorted: &[u64],
        fallback_gen: u64,
    ) -> Result<(), sift_host::SiftError> {
        unsafe {
            let sec = self.section;
            let ok = ent_route_view_open_inner(sec, &mut self.v)?;
            if !ok {
                return Ok(());
            }
            self.open = true;
            self.fallback_gen = fallback_gen;
            self.has_parts = (self.v.h.flags & SIFT_ENT_ROUTE_HAS_PARTS) != 0;
            if self.has_parts {
                let tail_off = sift_ent_route_base_len(&self.v.h);
                let mut ph = SiftEntRoutePartsHdrC::default();
                let ph_sz = size_of::<SiftEntRoutePartsHdrC>() as u64;
                sift_f2a_bytes_read(sec, tail_off, ph_sz, ptr::from_mut(&mut ph).cast())?;
                self.tr_total = ph.nentries;
                self.tr_off = tail_off + ph_sz + u64::from(ph.nparts) * 8;
                self.pgens = vec![0u64; ph.nparts as usize];
                self.keys = vec![0i64; self.v.h.nhome_keys as usize];
                if ph.nparts > 0 {
                    sift_f2a_bytes_read(
                        sec,
                        tail_off + ph_sz,
                        u64::from(ph.nparts) * 8,
                        self.pgens.as_mut_ptr().cast(),
                    )?;
                }
                if self.v.h.nhome_keys > 0 {
                    sift_f2a_bytes_read(
                        sec,
                        self.v.keys,
                        u64::from(self.v.h.nhome_keys) * 8,
                        self.keys.as_mut_ptr().cast(),
                    )?;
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
            Ok(())
        }
    }
}
