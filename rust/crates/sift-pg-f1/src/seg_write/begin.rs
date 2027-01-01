use crate::abi::bm::{SIFT_COL_CUT_MAX, SiftMemTrackerC, pg_mem_init_sub, sift_r3_mem_rebase};
use crate::bm25::SiftSegEntry;
use crate::c::sift_host_pin_heap;
use crate::common::zero_si;
use crate::core::batch_dead::FoundColumns;
use crate::leaf::pg;
use crate::pagg::types::SiftCPaggSpecC;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::{ColSegWriter, col_write_minor};
use crate::table::col::api::{SIFT_COLS_STR, SiftColSchema};
use crate::table::col::dict::sift_cdict_create;
use crate::table::col::dict_ser::SiftCcPolicyC;
use core::ffi::c_int;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::zero::FromZeros;
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_colw_begin<'p>(
    wt: Option<&sift_abi::HostWriteTarget>,
    seg_gen: u64,
    schema: &SiftColSchema,
    pol: Option<&[SiftCcPolicyC]>,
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
            if pol.is_some_and(|p| p.len() != s.ncols()) {
                return Err(SiftError::invariant("one policy per column required"));
            }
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
            let sw = NonNull::new(
                pg::sw_begin(wt.map_or(ptr::null_mut(), sift_abi::HostWriteTarget::as_ptr), seg_gen)?.cast(),
            )
            .ok_or_else(|| SiftError::invariant("missing segment stream"))?;
            let found = FoundColumns::new(sift_pg_base::pg::context(mcxt), s)?;
            let mut dict = vec![None; ncols];
            for (slot, col) in dict.iter_mut().zip(s.cols()) {
                if col.store == SIFT_COLS_STR {
                    *slot = Some(
                        NonNull::new(sift_cdict_create(dcxt))
                            .ok_or_else(|| SiftError::invariant("missing segment dictionary"))?,
                    );
                }
            }
            let mut sis = [zero_si(); 6];
            super::init_si_array(sift_pg_base::pg::context(mcxt), &mut sis)?;
            let [vblob, cube, ecube, xcube, xecube, buf] = sis;
            let pagg: SiftCPaggSpecC = FromZeros::new_zeroed();
            let mut writer = Box::new(ColSegWriter {
                tracker,
                kg: None,
                kg_known: false,
                wt: wt.map(NonNull::from),
                fill: Default::default(),
                found,
                index_rows: 0,
                seg_gen,
                schema: *schema,
                pol: pol.map(NonNull::from),
                mcxt: NonNull::from(sift_pg_base::pg::context(mcxt)),
                scxt: NonNull::from(sift_pg_base::pg::context(scxt)),
                dcxt: NonNull::from(sift_pg_base::pg::context(dcxt)),
                pcxt: NonNull::from(sift_pg_base::pg::context(pcxt)),
                sw,
                dict,
                dictmap: (0..ncols).map(|_| Default::default()).collect(),
                inl: vec![false; ncols],
                zones: Default::default(),
                mirror: Vec::new(),
                mirror_bytes: Vec::new(),
                lst: Default::default(),
                pagg,
                lagg: Default::default(),
                cubeoff: Default::default(),
                cube,
                ecubeoff: Default::default(),
                ecube,
                xcubeoff: Default::default(),
                xcube,
                xecubeoff: Default::default(),
                xecube,
                excepts: false,
                anyexc: false,
                anymeaslen: false,
                pmask: Default::default(),
                sbdir: Default::default(),
                nsb: 0,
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
                kt: Default::default(),
                ktab: zero_si(),
                cnt: Default::default(),
                pt: Default::default(),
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
                dform: Default::default(),
                buf,
                vunit: Default::default(),
                vblob,
                anyver: false,
                vmin: 0,
                vmax: 0,
            });
            super::grow_units(&mut writer)?;
            sift_r3_mem_rebase(&mut writer.tracker)?;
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
        wt: Option<&sift_abi::HostWriteTarget>,
        seg_gen: u64,
        schema: &SiftColSchema,
        pol: Option<&[SiftCcPolicyC]>,
        format: c_int,
        parent: &'p HostMemCtx,
        budget: usize,
    ) -> Result<Self, SiftError> {
        unsafe {
            let cx = crate::common::allocset_create(Some(parent), c"sift_col build segment")?.into_raw();
            let cx = PgMemCtx::from_owned(cx).ok_or_else(|| SiftError::invariant("no memory context"))?;
            let own = sift_pg_base::pg::context(cx.mcxt().as_ptr());
            let writer = sift_rs_colw_begin(wt, seg_gen, schema, pol, format, own, budget)?;
            Ok(Self { writer, cx })
        }
    }

    /// The context that the caller's work for this segment runs in.
    pub(crate) fn context(&self) -> &HostMemCtx {
        self.cx.mcxt()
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
