use super::*;
use crate::cube::common::pg_bytes;
use crate::cube::evict::spill_codec;
use sift_pg_base::colz;
use sift_pg_base::pg::{PgBytes, SpillFile};
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_rs_f2a_em_merge_slot(
    a: &mut SiftEntityMonthAccC,
    dst_slot: *mut c_char,
    src_slot: *mut c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ar = &mut *a;
        let mut cube = SiftScopeCubeAccC::default();
        let mut leaf =
            [core::mem::MaybeUninit::new(<SiftScopeLeafAggC as FromZeros>::new_zeroed()); SIFT_SCOPE_MEAS_CAP as usize];
        em_slot_to_cube(ar, src_slot, &raw mut cube, leaf.as_mut_ptr().cast::<SiftScopeLeafAggC>())?;
        em_slot_add_cube(ar, dst_slot, &cube, false)?;
        sift_em_dm_merge_slot(
            &mut *dst_slot.cast::<EmSlotHdrC>(),
            em_slot_dmasks(ar, dst_slot),
            &*src_slot.cast::<EmSlotHdrC>(),
            em_slot_dmasks(ar, src_slot),
            u32::from(ar.shape.nmeas),
        );
        if !ar.slot_dims.is_null() {
            let ds = em_slot_dims(ar, slot_dim_slot(&*src_slot.cast::<EmSlotHdrC>()));
            for i in 0..(ar.ndim_all as usize) {
                sift_sdim_release(&mut *ds.add(i));
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_em_rehash(a: &mut SiftEntityMonthAccC, cap: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ar = &mut *a;
        let sz = (cap as usize) * size_of::<u32>();
        {
            pfree(ar.ht);
            ar.ht_cap = cap;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ar.mcxt);
            ar.ht = if sz > PG_MAX_ALLOC_SIZE {
                palloc_huge(sz, true).cast::<u32>()
            } else {
                palloc_in(sift_pg_base::pg::context(ar.mcxt), sz, true).cast::<u32>()
            };
            drop(_mcxt);
            let mask = cap - 1;
            for i in 0..ar.n {
                let h = &*em_slot_at(ar, i).cast::<EmSlotHdrC>();
                let mut at = em_hash(&h.k) & mask;
                while sift_pg_base::guard::opt_slice_mut(ar.ht, ar.ht_cap as usize)[at as usize] != 0 {
                    at = (at + 1) & mask;
                }
                ar.ht.add(at as usize).write(i + 1);
            }
        }
        Ok(())
    }
}
fn em_shape(s: SiftScopeShapeC) -> SiftScopeShapeC {
    SiftScopeShapeC {
        nmeas: s.nmeas,
        ndims: s.ndims,
        nrollups: s.nrollups,
        ndsets: 0,
        minmax: s.minmax,
        dim_bins: s.dim_bins && mm_any(s.bin_meas) && (s.ndims > 0 || s.nrollups > 0),
        float_meas: s.float_meas,
        bin_meas: s.bin_meas,
        rollup: s.rollup,
    }
}
pub unsafe fn sift_rs_f2a_em_begin(
    mcxt: &HostMemCtx,
    shape: SiftScopeShapeC,
    bin_cut: *const [f64; 2],
    budget: usize,
    nrows: u64,
    out: *mut *mut SiftEntityMonthAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let a_ptr = palloc_in(mcxt, size_of::<SiftEntityMonthAccC>(), true).cast::<SiftEntityMonthAccC>();
        let a = &mut *a_ptr;
        a.mcxt = mcxt.as_ptr();
        a.shape = em_shape(shape);
        a.ndim_all = u32::from(a.shape.ndims) + u32::from(a.shape.nrollups);
        a.has_cut = !bin_cut.is_null();
        if !a.has_cut {
            a.shape.dim_bins = false;
        } else {
            sift_pg_base::guard::copy_opt(bin_cut, a.bin_cut.as_mut_ptr(), SIFT_SCOPE_MEAS_CAP as usize);
        }
        a.max_entries =
            if nrows == 0 { u32::MAX } else { (nrows / SIFT_ENT_MONTH_MIN_ROWS).min(u64::from(u32::MAX)) as u32 };
        for m in 0..SIFT_SCOPE_MEAS_CAP {
            let mi = m as usize;
            if m < u32::from(a.shape.nmeas) && mm_test(a.shape.bin_meas, m) {
                a.bin_slot[mi] = a.nbins as i8;
                a.nbins += 1;
            } else {
                a.bin_slot[mi] = -1;
            }
        }
        let dm_n = (usize::from(a.shape.nmeas) + 1) & !1usize;
        a.slot_size = size_of::<EmSlotHdrC>()
            + usize::from(a.shape.nmeas) * size_of::<EmLeafC>()
            + dm_n * size_of::<u32>()
            + usize::from(a.nbins) * 5 * size_of::<u64>();
        let cfg_b = sift_f2a_em_budget_limit(budget);
        a.budget = cfg_b.max(256 * size_of::<u32>() + em_slot_width(a));
        a.fan_in = (a.budget / (2 * BLCKSZ)).clamp(16, EM_FAN_IN) as u32;
        a.frame_blk = (a.budget / (2 * (a.fan_in as usize))).clamp(BLCKSZ, EM_FRAME_BLK) as u32;
        let mut np = EM_PARTS_MAX as u32;
        while np >= 2 && (np as usize) * EM_PART_MEM * 4 > a.budget {
            np /= 2;
        }
        let tfl = sift_f2a_temp_file_limit();
        a.nparts = if tfl != 0 && np >= 2 { np } else { 0 };
        a.part_bits = a.nparts.max(1).next_power_of_two().trailing_zeros();
        *out = a_ptr;
        Ok(())
    }
}
pub unsafe fn sift_em_share(a: &mut SiftEntityMonthAccC, flag: *mut u32, hll: *mut u8) {
    a.abort_flag = flag;
    a.shared_hll = hll;
}
pub unsafe fn sift_em_set_shard(a: *mut SiftEntityMonthAccC, shard_id: u32, shard_n: u32) {
    if !a.is_null() {
        unsafe {
            let a = &mut *a;
            a.shard_id = shard_id;
            a.shard_n = shard_n;
        }
    }
}
pub unsafe fn sift_em_set_part(a: Option<&mut SiftEntityMonthAccC>, part_id: u64) {
    let Some(a) = a else {
        return;
    };
    let ar = &mut *a;
    if !ar.drop_part_id && ar.cur_part_id != part_id {
        ar.cur_part_id = part_id;
        if part_id != 0 {
            ar.nparts_seen += 1;
        }
    }
}
pub(super) fn em_close_runs(a: &mut SiftEntityMonthAccC) {
    for run in &mut a.runs[..a.nruns as usize] {
        run.f = None;
    }
    (a.nruns, a.spills) = (0, 0);
}
unsafe fn em_drop_impl(a: *mut SiftEntityMonthAccC, unwind: bool) {
    unsafe {
        if a.is_null() {
            return;
        }
        let ar = &mut *a;
        if ar.sparse {
            return;
        }
        em_release_dims(ar, true);
        ar.n = 0;
        ar.last_valid = false;
        em_close_runs(ar);
        sift_f2a_em_close_parts(&mut *a);
        if !ar.slots.is_null() {
            pfree(ar.slots);
            ar.slots = ptr::null_mut();
            ar.cap = 0;
        }
        if !ar.ht.is_null() {
            pfree(ar.ht);
            ar.ht = ptr::null_mut();
            ar.ht_cap = 0;
        }
        ar.sparse = true;
        if !unwind && !ar.abort_flag.is_null() {
            (*ar.abort_flag.cast::<AtomicU32>()).store(1, AtomicOrd::Relaxed);
        }
        sift_f2a_em_test_note_sparse_drop();
    }
}
pub unsafe fn sift_em_drop(a: *mut SiftEntityMonthAccC) {
    unsafe { em_drop_impl(a, false) };
}
pub(crate) unsafe fn sift_em_drop_unwind(a: *mut SiftEntityMonthAccC) {
    unsafe { em_drop_impl(a, true) };
}
#[inline]
pub fn sift_rs_f2a_em_flush_frame(file: &SpillFile, frame: &mut PgBytes<'_>) -> Result<(), sift_host::SiftError> {
    if frame.is_empty() {
        return Ok(());
    }
    sift_pg_base::pg::error::check_interrupts()?;
    let raw = frame.as_slice();
    let codec = spill_codec();
    let mut packed = Vec::new();
    if colz::available(codec) {
        packed.resize(colz::bound(codec, raw.len()), 0);
        let len = colz::compress(codec, if codec == SIFT_CC_ALG_ZSTD { 5 } else { 0 }, raw, &mut packed)?;
        packed.truncate(if len < raw.len() { len } else { 0 });
    }
    file.write_all(&[raw.len() as u32, packed.len() as u32])?;
    file.write(if packed.is_empty() { raw } else { &packed })?;
    frame.clear();
    Ok(())
}
/// The frame of a spill file that is read now.
#[derive(Debug, Default)]
pub(crate) struct EmFrameIn {
    bytes: Vec<u8>,
    pos: usize,
}
impl EmFrameIn {
    pub(crate) fn rest(&self) -> &[u8] {
        &self.bytes[self.pos..]
    }
    pub(crate) fn skip(&mut self, len: usize) {
        self.pos += len;
    }
    pub(crate) fn cursor(&self) -> WireCursor<'_> {
        WireCursor::new(self.rest())
    }
    /// Reads the next frame of `file` when this one is used up.
    pub(crate) fn fill(&mut self, file: &SpillFile) -> Result<(), sift_host::SiftError> {
        if self.pos < self.bytes.len() {
            return Ok(());
        }
        sift_pg_base::pg::error::check_interrupts()?;
        let [raw_len, packed_len] = file.read_one::<[u32; 2]>()?.map(|len| len as usize);
        self.bytes.resize(raw_len, 0);
        self.pos = 0;
        if packed_len == 0 {
            return file.read(&mut self.bytes);
        }
        let mut packed = vec![0; packed_len];
        file.read(&mut packed)?;
        colz::decompress(spill_codec(), &packed, &mut self.bytes)
            .map_err(|_| sift_host::SiftError::invariant("entity_month: damaged compressed spill frame"))
    }
}
pub(super) struct EmRunWriter<'a> {
    pub(super) file: SpillFile,
    pub(super) n: u64,
    pub(super) prev: u64,
    cube: Vec<u8>,
    pub(super) frame: PgBytes<'a>,
    pub(super) frame_blk: u32,
}
impl EmRunWriter<'_> {
    pub(super) unsafe fn begin(frame_blk: u32) -> Result<Self, sift_host::SiftError> {
        let (frame, file) = (unsafe { pg_bytes(1024) }?, SpillFile::for_query()?);
        Ok(Self { file, n: 0, prev: 0, cube: Vec::new(), frame, frame_blk })
    }
    pub(super) unsafe fn put(
        &mut self,
        k: &EmKeyC,
        cube: &SiftScopeCubeAccC,
        dm: *const SiftEmDayMasksC,
    ) -> Result<(), sift_host::SiftError> {
        unsafe {
            self.cube.clear();
            sift_rs_f2a_scube_write(&mut self.cube, cube)?;
            let clen = self.cube.len() as u32;
            let mut dm_tag = 0u8;
            if !dm.is_null() {
                sift_rs_f2a_em_dm_encode(dm.as_ref(), u32::from(cube.shape.nmeas), &mut self.cube, &mut dm_tag)?;
            }
            let dm_bytes = (self.cube.len() as u32 - clen) as u16;
            let rec_len = 24u32 + self.cube.len() as u32;
            if !self.frame.is_empty() && self.frame.len() as u32 + rec_len > self.frame_blk {
                sift_rs_f2a_em_flush_frame(&self.file, &mut self.frame)?;
            }
            let mut hdr = Vec::with_capacity(40);
            put_var(&mut hdr, (k.entity_id as u64).wrapping_sub(self.prev));
            put_var(&mut hdr, wire_zig(i64::from(k.month_id)));
            let dm_wide = dm_tag == SIFT_EM_DM_WIDE_LEN;
            let meta = (u64::from(clen) << 4)
                | if dm_wide { 8 } else { 0 }
                | if dm_bytes != 0 { 4 } else { 0 }
                | if k.part_id != 0 { 2 } else { 0 }
                | u64::from(k.is_excl & 1);
            put_var(&mut hdr, meta);
            if k.part_id != 0 {
                put_var(&mut hdr, k.part_id);
            }
            if dm_bytes != 0 {
                put_var(&mut hdr, u64::from(dm_bytes));
            }
            self.prev = k.entity_id as u64;
            self.frame.append(&hdr)?;
            self.frame.append(&self.cube)?;
            self.n += 1;
            Ok(())
        }
    }
}
