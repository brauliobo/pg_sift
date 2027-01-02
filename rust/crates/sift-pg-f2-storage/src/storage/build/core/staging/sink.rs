//! Writes the rows of a merged partition as a part, or as one for each of its epochs.

use crate::storage::build::core::StreamWriter;
use sift_f2_l0::stage::Cursor;
use sift_host::SiftError;
use sift_pg_base::pg::PgBox;
use sift_pg_base::zero::FromZeros;

use super::merge::At;
use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::build::core::build::Build;
use crate::f2::storage::build::core::pg::build::sift_r3_bld_gate_write_try;
use crate::f2::storage::build::core::stream_finish::{
    part_stream_release_parts_impl, sift_r3_part_stream_abort, sift_r3_part_stream_finish,
};
use crate::f2::storage::build::core::stream_write::{
    sift_r3_part_stream_begin, sift_r3_part_stream_free, sift_r3_part_stream_push_cursor_row,
};
use crate::f2::storage::codec::p1::CBuildSharedCodecs;
use crate::f2::storage::compact::epoch::EpochCut;

/// How much a part is expected to hold.
#[derive(Copy, Clone, Debug)]
pub struct Estimate {
    pub rows: usize,
    pub bytes: usize,
}

#[derive(Debug)]
pub struct PartSink<'a, 'r> {
    build: &'a mut Build<'r>,
    range: usize,
    codecs: Option<&'a CBuildSharedCodecs>,
    estimate: Estimate,
    epochs: Option<EpochCut>,
    epoch: i64,
    writer: Option<PgBox<'a, StreamWriter<'a>>>,
    /// A part that is written but that the build does not know yet.
    unrecorded: Option<CPartDesc>,
}

impl<'a, 'r> PartSink<'a, 'r> {
    pub fn new(
        build: &'a mut Build<'r>,
        range: usize,
        codecs: Option<&'a CBuildSharedCodecs>,
        estimate: Estimate,
        epochs: Option<EpochCut>,
    ) -> Self {
        Self { build, range, codecs, estimate, epochs, epoch: 0, writer: None, unrecorded: None }
    }

    pub fn push(&mut self, row: &Cursor<At>, epoch: i64) -> Result<(), SiftError> {
        if self.epoch != epoch {
            self.finish()?;
        }
        let writer = match &mut self.writer {
            Some(writer) => writer,
            None => {
                self.epoch = epoch;
                let mut writer =
                    unsafe { sift_r3_part_stream_begin(self.build, self.range, self.codecs, self.estimate)? };
                if let Some(cut) = &self.epochs {
                    writer.split_epochs = true;
                    writer.extra_part_flags = cut.part_flag(epoch);
                }
                self.writer.insert(writer)
            }
        };
        unsafe { sift_r3_part_stream_push_cursor_row(writer, row) }
    }

    /// Ends the part that is being written, if there is one.
    pub fn finish(&mut self) -> Result<(), SiftError> {
        let Some(writer) = self.writer.as_deref_mut() else { return Ok(()) };
        let mut desc = CPartDesc::new_zeroed();
        // SAFETY: the writer is open, and the rows it returns live until it is freed.
        unsafe {
            let ended = sift_r3_part_stream_finish(writer, &mut desc)?;
            self.unrecorded = Some(desc);
            self.build.record_part(self.range, &desc, ended)?;
            self.unrecorded = None;
            if let Some(writer) = self.writer.take() {
                sift_r3_part_stream_free(writer)?;
            }
            if self.epochs.is_some() { sift_r3_bld_gate_write_try() } else { Ok(()) }
        }
    }
}

impl Drop for PartSink<'_, '_> {
    fn drop(&mut self) {
        // SAFETY: after an error the writer is still open, and nobody else knows the part.
        unsafe {
            if let Some(mut writer) = self.writer.take() {
                sift_r3_part_stream_abort(&mut writer);
                // The error that ended the merge is the one to report.
                let _ = sift_r3_part_stream_free(writer);
            }
            if let Some(desc) = &self.unrecorded {
                part_stream_release_parts_impl(self.build.index, self.build.ranges[self.range].id, core::slice::from_ref(desc));
            }
        }
    }
}
