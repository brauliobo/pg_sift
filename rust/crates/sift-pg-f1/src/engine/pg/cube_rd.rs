use crate::abi::pg_req::{ParallelJson, ParallelPlanner};
use crate::abi::ws::{SiftSrcHistC, SiftSrcRollupC, SiftSrcUnitAggC, SiftSrcUnitC};
use crate::engine::cube_abi::{SiftSrcPresenceC, SiftSrcRollupNeedC};
use crate::engine::stored::{GroupTable, Scratch, SegmentId, UnitReader, VectorColumn};
use crate::root::rel_cache_api::col_pre_stats_impl;
use crate::store_run::F1Reader;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::acc::Acc;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg_leaf;

impl GroupTable {
    pub(crate) fn takes_cells(self) -> Result<bool, SiftError> {
        let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 0, p0: self.handle().map_or(ptr::null_mut(), sift_abi::handles::SiftAggGroup::as_ptr));
        unsafe { r.try_call()? };
        Ok(r.b0)
    }
    pub(crate) fn merge(self, keys: &mut [VectorColumn<'_>], states: &[Acc], n: usize) -> Result<(), SiftError> {
        let keys: Vec<_> = keys.iter_mut().map(|key| ptr::from_mut(&mut key.vector)).collect();
        let keys_ptr = if keys.is_empty() { ptr::null_mut() } else { keys.as_ptr().cast_mut() };
        let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: self.handle().map_or(ptr::null_mut(), sift_abi::handles::SiftAggGroup::as_ptr), p1: keys_ptr, p2: states.as_ptr().cast_mut(), u32s_0: n as u32);
        unsafe { r.try_call() }
    }
    pub(crate) fn merge_distinct(
        self,
        aggregate: usize,
        mut values: VectorColumn<'_>,
        n: usize,
    ) -> Result<(), SiftError> {
        let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 2, p0: self.handle().map_or(ptr::null_mut(), sift_abi::handles::SiftAggGroup::as_ptr), p1: ptr::from_mut(&mut values.vector), i32s_3: aggregate as c_int, u32s_0: n as u32);
        unsafe { r.try_call() }
    }
}
pub(super) fn unit_request(
    reader: F1Reader,
    source: Option<PgRef<'_, u8>>,
    unit: &SiftSrcUnitC,
    op: c_int,
) -> ParallelPlanner {
    pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: op, p0: ptr::from_ref(reader.ops()).cast_mut(), p1: source.as_ptr(), p2: ptr::from_ref(unit).cast_mut())
}
impl UnitReader<'_> {
    pub(super) fn request(&self, op: c_int) -> ParallelPlanner {
        unit_request(self.reader, self.source, &self.unit, op)
    }
    pub(crate) fn rows(&self) -> Result<c_int, SiftError> {
        Ok(unsafe { self.request(0).try_run()? }.i32s_3)
    }
    pub(crate) fn aggregate(&self, leaf: c_int) -> Result<Option<SiftSrcUnitAggC>, SiftError> {
        let mut z = SiftSrcUnitAggC::default();
        let r = ParallelPlanner { i32s_3: leaf, p3: ptr::from_mut(&mut z).cast(), ..self.request(1) };
        Ok(unsafe { r.try_run()? }.b0.then_some(z))
    }
    pub(in crate::engine) fn histogram(
        &self,
        leaf: c_int,
        need: Option<&SiftSrcRollupNeedC>,
    ) -> Result<Option<SiftSrcHistC>, SiftError> {
        let mut h = SiftSrcHistC::default();
        let mut r = if let Some(need) = need {
            ParallelPlanner {
                i32s_3: leaf,
                p3: ptr::from_ref(need).cast_mut().cast(),
                p4: ptr::from_mut(&mut h).cast(),
                ..self.request(2)
            }
        } else {
            ParallelPlanner { i32s_3: leaf, p3: ptr::from_mut(&mut h).cast(), ..self.request(9) }
        };
        unsafe { r.try_call()? };
        Ok(r.b0.then_some(h))
    }
    pub(in crate::engine) fn rollup_record(
        &self,
        list: c_int,
        need: Option<&SiftSrcRollupNeedC>,
    ) -> Result<Option<SiftSrcRollupC>, SiftError> {
        let mut ru = SiftSrcRollupC::default();
        let need_p = need.map_or(ptr::null_mut(), |n| ptr::from_ref(n).cast::<core::ffi::c_void>().cast_mut());
        let r = ParallelPlanner { i32s_3: list, p3: need_p, p4: ptr::from_mut(&mut ru).cast(), ..self.request(3) };
        Ok(unsafe { r.try_run()? }.b0.then_some(ru))
    }
    pub(in crate::engine) fn presence_record(&self, leaf: c_int) -> Result<Option<SiftSrcPresenceC>, SiftError> {
        let mut p = SiftSrcPresenceC::default();
        let r = ParallelPlanner { i32s_3: leaf, p3: ptr::from_mut(&mut p).cast(), ..self.request(4) };
        Ok(unsafe { r.try_run()? }.b0.then_some(p))
    }
    pub(crate) fn sketch(&self, leaf: c_int, scratch: &Scratch) -> Result<Option<Acc>, SiftError> {
        let mut r = ParallelPlanner { i32s_3: leaf, ..self.request(5) };
        unsafe {
            r.try_call()?;
            if !r.b0 || r.p3.is_null() {
                return Ok(None);
            }
            let mut acc = Acc::default();
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 3, p0: r.p3, p1: scratch.context().as_ptr(), p2: ptr::from_mut(&mut acc)).try_run()?;
            Ok(Some(acc))
        }
    }

    pub(crate) fn leave_out(&self, leaf: c_int) -> Result<bool, SiftError> {
        let r = ParallelPlanner { i32s_3: leaf, ..self.request(6) };
        Ok(unsafe { r.try_run()? }.b0)
    }
    pub(crate) fn can_leave_out(&self, leaf: c_int) -> Result<bool, SiftError> {
        let r = ParallelPlanner { i32s_3: leaf, ..self.request(7) };
        Ok(unsafe { r.try_run()? }.b0)
    }
    pub(crate) fn segment(&self) -> Result<Option<SegmentId>, SiftError> {
        if self.unit.nsu != 0 {
            return Ok(None);
        }
        unsafe {
            let r = self.request(8).try_run()?;
            if r.p3.is_null() {
                return Ok(None);
            }
            let seg = crate::seg::segment::Segment::from_ref(&*r.p3.cast());
            Ok(Some(SegmentId {
                locator: crate::leaf::segment_callbacks::sift_r3_rel_locator(seg),
                generation: seg.entry.seg_gen,
            }))
        }
    }

    pub(crate) fn segment_count(&self, leaf: c_int, op: c_int, text: &[u8]) -> Result<Option<u64>, SiftError> {
        let r = ParallelPlanner {
            i32s_3: leaf,
            i32s_4: op,
            p3: text.as_ptr().cast::<core::ffi::c_void>().cast_mut(),
            u32s_0: text.len() as u32,
            ..self.request(10)
        };
        let r = unsafe { r.try_run()? };
        Ok(r.b0.then_some(r.u64s_0))
    }
}

pub(crate) fn rows_per_unit_share(index: &HostRel) -> Result<f64, SiftError> {
    let stats = col_pre_stats_impl(index, false)?;
    Ok((stats.rows / stats.units.max(1.0)).min(1.0))
}
