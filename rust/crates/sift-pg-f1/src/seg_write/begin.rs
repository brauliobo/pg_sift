use crate::abi::bm::{
    SIFT_COL_CUT_MAX, SiftColSBRefC, SiftMemTrackerC, VersUnitC, pg_mem_init_sub, sift_r3_mem_rebase,
};
use crate::bm25::SiftSegEntry;
use crate::c::sift_host_pin_heap;
use crate::common::zero_si;
use crate::core::batch_dead::sift_cfound_create;
use crate::core::{SIFT_PAGEMASK_WORDS, SiftCZoneC};
use crate::leaf::pg;
use crate::pagg::types::{SiftCLeafAggC, SiftCPaggSpecC};
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::{ColSegWriter, col_write_minor};
use crate::table::col::api::{SIFT_COLS_STR, SiftColSchema};
use crate::table::col::dict::{SiftCDictC, sift_cdict_create};
use crate::table::col::dict_ser::SiftCcPolicyC;
use crate::table::host_helpers::host_alloc;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::zero::FromZeros;
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_colw_begin<'p>(
    wt: *mut c_void,
    seg_gen: u64,
    schema: &SiftColSchema,
    pol: *const SiftCcPolicyC,
    format: c_int,
    parent: &'p HostMemCtx,
    budget: usize,
) -> Result<&'p mut ColSegWriter, SiftError> {
    unsafe {
        let mcxt = sift_pg_base::pg::mcxt::mcxt_create_small(parent.as_ptr(), c"sift col segment writer")?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
        let res = (|| -> Result<*mut ColSegWriter, SiftError> {
            sift_host_pin_heap();
            let s = schema;
            let ncols = s.ncols();
            let mut tracker = SiftMemTrackerC::default();
            pg_mem_init_sub(&mut tracker, c"col_writer", sift_pg_base::pg::context(mcxt), budget)?;
            let mut scxt = ptr::null_mut();
            let mut dcxt = ptr::null_mut();
            let mut pcxt = ptr::null_mut();
            for (name, dst) in [
                (c"sift col order spool", &mut scxt),
                (c"sift col writer dict", &mut dcxt),
                (c"sift col writer points", &mut pcxt),
            ] {
                *dst = sift_pg_base::pg::mcxt::mcxt_create_small(mcxt, name)?;
            }
            let sw = pg::sw_begin(wt.cast(), seg_gen)?.cast();
            let (
                found,
                dict,
                dictmap,
                inl,
                capsb,
                vunit,
                zones,
                lagg,
                cubeoff,
                ecubeoff,
                xcubeoff,
                xecubeoff,
                pmask,
                sbdir,
            ) = {
                let found =
                    sift_cfound_create(sift_pg_base::pg::context(mcxt), s).map_or(ptr::null_mut(), ptr::from_mut);
                let dict: *mut *mut SiftCDictC =
                    host_alloc(mcxt, ncols.max(1) * size_of::<*mut SiftCDictC>(), 8, true).cast();
                let dictmap: *mut *mut u32 = host_alloc(mcxt, ncols.max(1) * size_of::<*mut u32>(), 8, true).cast();
                let inl: *mut bool = host_alloc(mcxt, ncols.max(1) * size_of::<bool>(), 1, true).cast();
                for c in 0..ncols {
                    if (s.cols()[c]).store == SIFT_COLS_STR {
                        *dict.add(c) = sift_cdict_create(dcxt);
                    }
                }
                let capsb = 64u32;
                let cap = capsb as usize;
                let vunit: *mut VersUnitC = host_alloc(mcxt, cap * size_of::<VersUnitC>(), 8, true).cast();
                let zones: *mut SiftCZoneC =
                    host_alloc(mcxt, cap * ncols.max(1) * size_of::<SiftCZoneC>(), 8, false).cast();
                let lagg: *mut SiftCLeafAggC =
                    host_alloc(mcxt, cap * ncols.max(1) * size_of::<SiftCLeafAggC>(), 8, false).cast();
                let cubeoff: *mut u64 = host_alloc(mcxt, (cap + 1) * size_of::<u64>(), 8, false).cast();
                let ecubeoff: *mut u64 = host_alloc(mcxt, (cap + 1) * size_of::<u64>(), 8, false).cast();
                let xcubeoff: *mut u64 = host_alloc(mcxt, (cap + 1) * size_of::<u64>(), 8, false).cast();
                let xecubeoff: *mut u64 = host_alloc(mcxt, (cap + 1) * size_of::<u64>(), 8, false).cast();
                let pmask: *mut u64 = host_alloc(mcxt, cap * SIFT_PAGEMASK_WORDS * size_of::<u64>(), 8, false).cast();
                let sbdir: *mut SiftColSBRefC = host_alloc(mcxt, cap * size_of::<SiftColSBRefC>(), 8, false).cast();
                (
                    found, dict, dictmap, inl, capsb, vunit, zones, lagg, cubeoff, ecubeoff, xcubeoff, xecubeoff,
                    pmask, sbdir,
                )
            };
            let mut sis = [zero_si(); 6];
            super::init_si_array(sift_pg_base::pg::context(mcxt), &mut sis)?;
            let [vblob, cube, ecube, xcube, xecube, buf] = sis;
            sift_r3_mem_rebase(&mut tracker)?;
            let pagg: SiftCPaggSpecC = FromZeros::new_zeroed();
            let writer = Box::new(ColSegWriter {
                tracker,
                kg: None,
                kg_known: false,
                wt,
                fill: ptr::null_mut(),
                found,
                index_rows: 0,
                seg_gen,
                schema,
                pol,
                mcxt,
                scxt,
                dcxt,
                pcxt,
                sw,
                dict,
                dictmap,
                inl,
                zones,
                mirror: Vec::new(),
                mirror_bytes: Vec::new(),
                lst: ptr::null_mut(),
                lstlen: 0,
                pagg,
                lagg,
                cubeoff,
                cube,
                ecubeoff,
                ecube,
                xcubeoff,
                xcube,
                xecubeoff,
                xecube,
                excepts: false,
                anyexc: false,
                anymeaslen: false,
                pmask,
                sbdir,
                nsb: 0,
                capsb,
                rows: 0,
                sb_lo: 0,
                sb_hi: 0,
                keycol: 0,
                arrival: false,
                ncut: 0,
                cut: [0; SIFT_COL_CUT_MAX],
                aim_rows: 0,
                keyed: false,
                first_lo: None,
                format: col_write_minor(s, format as u8, true),
                setting: format as u8,
                set: Vec::new(),
                anysets: false,
                anypres: false,
                anyrunl: false,
                run: Vec::new(),
                anyruns: false,
                anyheads: false,
                hll: Vec::new(),
                anyhll: false,
                kt: ptr::null_mut(),
                ktab: zero_si(),
                cnt: ptr::null_mut(),
                pt: ptr::null_mut(),
                anypoints: false,
                anyord: false,
                anydual: false,
                anydense: false,
                anytextord: false,
                anytextperm: false,
                wantord: false,
                wantends: false,
                anyends: false,
                anycompact: false,
                anyseek: false,
                anypacked: false,
                anytids: false,
                inexact: false,
                dform: ptr::null_mut(),
                buf,
                vunit,
                vblob,
                anyver: false,
                vmin: 0,
                vmax: 0,
            });
            let (raw, _) = crate::pg::mcxt::pg_own_box(mcxt, *writer)?;
            Ok(raw)
        })();
        drop(_old_mcxt);
        Ok(&mut *res?)
    }
}
/// A segment writer in a memory context of its own, which goes with it.
#[derive(Debug)]
pub(crate) struct SegWriter<'p> {
    writer: &'p mut ColSegWriter,
    cx: PgMemCtx<'p>,
}

impl<'p> SegWriter<'p> {
    /// # Safety
    /// As [`sift_rs_colw_begin`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn begin(
        wt: *mut c_void,
        seg_gen: u64,
        schema: &SiftColSchema,
        pol: *const SiftCcPolicyC,
        format: c_int,
        parent: &'p HostMemCtx,
        budget: usize,
    ) -> Result<Self, SiftError> {
        unsafe {
            let cx = crate::common::allocset_create(Some(parent), c"sift_col build segment")?;
            let cx = PgMemCtx::from_owned(cx).ok_or_else(|| SiftError::invariant("no memory context"))?;
            let own = sift_pg_base::pg::context(cx.mcxt().as_ptr());
            let writer = sift_rs_colw_begin(wt, seg_gen, schema, pol, format, own, budget)?;
            Ok(Self { writer, cx })
        }
    }

    /// The context that the caller's work for this segment runs in.
    pub(crate) fn context(&self) -> &HostMemCtx {
        // SAFETY: the context lives until this value is dropped.
        unsafe { sift_pg_base::pg::context(self.cx.mcxt().as_ptr()) }
    }

    /// Writes the segment out and gives its memory back.
    ///
    /// # Safety
    /// As [`sift_rs_colw_finish`].
    pub(crate) unsafe fn finish(self, entry: &mut SiftSegEntry) -> Result<(), SiftError> {
        unsafe { sift_rs_colw_finish(self.writer, entry) }
    }
}

impl core::ops::Deref for SegWriter<'_> {
    type Target = ColSegWriter;
    fn deref(&self) -> &ColSegWriter {
        self.writer
    }
}

impl core::ops::DerefMut for SegWriter<'_> {
    fn deref_mut(&mut self) -> &mut ColSegWriter {
        self.writer
    }
}
