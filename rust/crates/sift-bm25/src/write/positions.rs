use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use sift_page::ByteSink;

use super::input::Input;
use super::workspace::{Spool, Workspace, read_all};
use crate::posting::posblk::{SIFT_POS_EVERY, posblk_put};
use crate::posting::posblk_stream::{
    BLK_RAW, PosStreamBits, posblk_stream_plan, posblk_stream_put_gap, posblk_stream_write_preamble,
};
use crate::write::workspace::SpoolMark;

const IN_MEMORY: u64 = 1024 * 1024;
const CHECK_EVERY: u32 = 8192;

/// Encodes `records` position records as one block. Returns its length.
pub(super) fn encode_block<W: Workspace>(
    records: u32,
    raw: &W::Spool,
    sink: &mut W::Spool,
    work: &W,
) -> Result<usize, SiftError> {
    let start = sink.tell();
    if raw.tell() <= IN_MEMORY {
        let mut bytes = vec![0; raw.tell() as usize];
        sift_page::ByteSource::read(&mut read_all(raw)?, 0, &mut bytes)?;
        let mut block = Vec::new();
        posblk_put(&bytes, records as usize, &mut block)?;
        sink.write(&block)?;
    } else {
        encode_large(records as usize, raw, sink, work)?;
    }
    Ok((sink.tell() - start) as usize)
}

fn encode_large<W: Workspace>(records: usize, raw: &W::Spool, sink: &mut W::Spool, work: &W) -> Result<(), SiftError> {
    let (mut first, mut count) = ([0; SIFT_POS_EVERY], [0; SIFT_POS_EVERY]);
    let mut sum = 0;
    for_each_gap(raw, records, work, |record, start, gaps, gap| {
        (first[record], count[record]) = (start, gaps);
        sum += u64::from(gap.unwrap_or(0));
        Ok(())
    })?;
    let (first, count) = (&first[..records], &count[..records]);
    let Some(plan) = posblk_stream_plan(first, count, count.iter().sum(), sum, raw.tell() as usize) else {
        sink.write(&[BLK_RAW])?;
        return sink.append(&mut read_all(raw)?);
    };
    sink.write(&[plan.header])?;
    let mut bits = PosStreamBits::with_capacity(BLCKSZ);
    posblk_stream_write_preamble(&mut bits, plan, first, count);
    let halves: &[bool] = if plan.multi == 0 {
        &[]
    } else if plan.kr == 0 {
        &[true]
    } else {
        &[false, true]
    };
    for &upper in halves {
        for_each_gap(raw, records, work, |_, _, _, gap| {
            if let Some(gap) = gap {
                posblk_stream_put_gap(&mut bits, gap, plan.kr, upper);
            }
            if bits.buffered_len() >= BLCKSZ { sink.write(&bits.take_bytes()) } else { Ok(()) }
        })?;
    }
    bits.flush_pad();
    sink.write(&bits.take_bytes())
}

/// Gives each record its first position and its number of gaps, once with each gap, or once without when it has none.
fn for_each_gap<W: Workspace>(
    raw: &W::Spool,
    records: usize,
    work: &W,
    mut each: impl FnMut(usize, u32, u32, Option<u32>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let mut input = Input::new(raw.reader(SpoolMark::default())?, BLCKSZ);
    for record in 0..records {
        let head = input.number()? as u32;
        let gaps = if head & 1 == 0 { 0 } else { input.number()? as u32 + 1 };
        if gaps == 0 {
            each(record, head >> 1, 0, None)?;
        }
        for i in 0..gaps {
            each(record, head >> 1, gaps, Some(input.number()? as u32))?;
            if i % CHECK_EVERY == 0 {
                work.check()?;
            }
        }
    }
    Ok(())
}
