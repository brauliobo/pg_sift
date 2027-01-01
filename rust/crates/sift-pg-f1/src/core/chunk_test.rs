//! Stored chunks as the C unit tests and the fuzzer read them: they hand over the bytes and compare what comes back.

use crate::c::CAbiHost;
use crate::core::ctest::SiftCTestC;
use crate::core::ctest_run::ctest_run;
use crate::core::enc::chunk_zone;
use crate::core::unit_read::unit_chunk;
use crate::core::{SiftCUnitViewC, SiftCZoneC};
use crate::scan::unit::intern_texts;
use crate::table::col::dict::SiftCDictC;
use sift_f1_store::chunk::Chunk;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtRef, pg_entry};

fn parse(raw: &[u8]) -> Result<Chunk<'_>, SiftError> {
    Chunk::parse(raw).ok_or_else(|| SiftError::corrupt_data("the chunk does not parse".to_owned()))
}
fn stored_codes(codes: &[u32]) -> Vec<u8> {
    codes.iter().flat_map(|code| code.to_le_bytes()).collect()
}

#[pg_entry(slice(raw, len))]
#[unsafe(no_mangle)]
pub(crate) fn sift_test_chunk_valid(raw: &[u8]) -> Result<bool, SiftError> {
    Ok(Chunk::parse(raw).is_some())
}

/// The keys of the values at `rows`, or of all of them. `codes` are read in the place of inline texts.
#[pg_entry(slice(raw, len), slice(codes, ncodes), slice(rows, nrows), slice(keys, nkeys))]
#[unsafe(no_mangle)]
pub(crate) fn sift_test_chunk_keys(
    raw: &[u8],
    codes: Option<&[u32]>,
    rows: Option<&[u32]>,
    keys: &mut [i64],
) -> Result<(), SiftError> {
    let (stored, codes) = (parse(raw)?, codes.map(stored_codes));
    let chunk = codes.as_deref().map_or(stored, |codes| stored.with_codes(codes));
    match rows {
        Some(rows) => chunk.keys_at(&CAbiHost, rows, keys),
        None => chunk.keys_into(&CAbiHost, keys),
    }
}

#[pg_entry(slice(raw, len), slice(codes, ncodes))]
#[unsafe(no_mangle)]
pub(crate) fn sift_test_chunk_codes(raw: &[u8], entries: u32, codes: &mut [u32]) -> Result<(), SiftError> {
    parse(raw)?.dict_codes_into(&CAbiHost, entries, codes)
}

/// The number of bytes of the texts. The texts are written when `ends` and `bytes` have room for them.
#[pg_entry(slice(raw, len), slice(ends, nends), slice(bytes, nbytes))]
#[unsafe(no_mangle)]
pub(crate) fn sift_test_chunk_texts(raw: &[u8], ends: &mut [u32], bytes: &mut [u8]) -> Result<i64, SiftError> {
    let (from_ends, from_bytes) = parse(raw)?.texts(&CAbiHost)?;
    if let (Some(ends), Some(bytes)) = (ends.get_mut(..from_ends.len()), bytes.get_mut(..from_bytes.len())) {
        ends.copy_from_slice(&from_ends);
        bytes.copy_from_slice(&from_bytes);
    }
    Ok(from_bytes.len() as i64)
}

#[pg_entry(slice(raw, len), slice(tags, ntags))]
#[unsafe(no_mangle)]
pub(crate) fn sift_test_chunk_tags(raw: &[u8], tags: &mut [u8]) -> Result<bool, SiftError> {
    Ok(parse(raw)?.tags_into(tags))
}

#[pg_entry(slice(raw, len), slice(bits, nbits))]
#[unsafe(no_mangle)]
pub(crate) fn sift_test_chunk_rows_of_tag(raw: &[u8], tag: u32, bits: &mut [u64]) -> Result<(), SiftError> {
    parse(raw)?.rows_of_tag(tag as u8, bits);
    Ok(())
}

#[pg_entry(slice(raw, len), slice(zone, nzones))]
#[unsafe(no_mangle)]
pub(crate) fn sift_test_chunk_zone(raw: &[u8], store: u32, zone: &mut [SiftCZoneC]) -> Result<(), SiftError> {
    zone.fill(chunk_zone(&parse(raw)?, store as u8)?);
    Ok(())
}

/// The dictionary of the inline texts and the code of each row, in `arena`.
#[pg_entry(slice(raw, len), slice(dict, ndicts), slice(codes, narrays))]
#[unsafe(no_mangle)]
pub(crate) fn sift_test_chunk_intern(
    raw: &[u8],
    arena: McxtRef<'_>,
    dict: &mut [Option<sift_pg_base::pg::borrow::PgRef<'_, SiftCDictC>>],
    codes: &mut [Option<sift_pg_base::pg::borrow::PgRef<'_, u32>>],
) -> Result<(), SiftError> {
    let (interned, of_rows) = intern_texts(&parse(raw)?, arena, None)?;
    dict.fill(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(interned) });
    codes.fill(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(of_rows.as_mut_ptr()) });
    Ok(())
}

#[pg_entry(slice(raw, len), slice(codes, ncodes), slice(test, ntests), slice(bits, nbits))]
#[unsafe(no_mangle)]
pub(crate) fn sift_test_chunk_select(
    raw: &[u8],
    codes: Option<&[u32]>,
    test: &[SiftCTestC],
    bits: &mut [u64],
) -> Result<(), SiftError> {
    let (stored, codes) = (parse(raw)?, codes.map(stored_codes));
    let chunk = codes.as_deref().map_or(stored, |codes| stored.with_codes(codes));
    // SAFETY: the C test keeps what `test` points to for the call.
    test.iter().try_for_each(|test| unsafe { ctest_run(test, &chunk, bits) })
}

/// Whether the unit has a chunk of the leaf `col`. A chunk that breaks the format is an error.
#[pg_entry(slice(view, nviews))]
#[unsafe(no_mangle)]
pub(crate) fn sift_test_unit_chunk(view: &[SiftCUnitViewC], col: i32) -> Result<bool, SiftError> {
    // SAFETY: the C test passes a parsed view of a whole record.
    Ok(unsafe { unit_chunk(&view[0], col as usize) }?.is_some())
}

#[repr(C)]
pub(crate) struct SiftTestBatchColumn {
    n: u32,
    key: *mut i64,
    eoff: *const u32,
}

#[pg_entry(slice(batch, nbatch), slice(out, nout))]
#[unsafe(no_mangle)]
pub(crate) fn sift_test_batch_column(
    batch: &[crate::core::SiftColBatchC],
    leaf: i32,
    out: &mut [SiftTestBatchColumn],
) -> Result<(), SiftError> {
    // SAFETY: the test holds the batch and its columns for the duration of the call.
    let view = unsafe { crate::abi::F1BatchView::from_ref(&batch[0]) };
    let col = &view.cols()[leaf as usize];
    out[0] = SiftTestBatchColumn { n: col.n, key: col.key, eoff: col.eoff };
    Ok(())
}
