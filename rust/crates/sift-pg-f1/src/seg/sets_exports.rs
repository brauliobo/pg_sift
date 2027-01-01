//! The key tables of a segment, and what its set summaries, runs and sketches say for a unit.
use crate::pagg::types::SiftCHistDimC;
use crate::seg::blob::Blob;
use crate::seg::segment::Segment;
use crate::seg::sets::{SETS, SKETCHES, key_tables_span, open_set};
use crate::seg::{
    SIFT_CRUN_HDR, SIFT_CSET_PLIST_K, SIFT_CSET_PRES_K, SIFT_CSET_RUNS_K, SiftCHeadEntC, SiftCPresenceC, seg_corrupt,
};
use crate::table::col::ktab::sift_ktab_decode;
use crate::table::col::runs::{SiftCRunC, sift_crun_head_counts, sift_crun_total};
use crate::table::col::setsum_query::sift_cset_members;
use crate::table::host_helpers::host_alloc;
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::hll::sift_hll_check;
/// Which keys leaf `col` has in unit `u`: words that are good until the next set is read, or a list of keys.
pub(crate) fn unit_presence(seg: Segment<'_>, col: c_int, u: u32) -> Result<Option<SiftCPresenceC>, SiftError> {
    let blob = SETS.blob(seg, col, u)?;
    if blob.is_empty() {
        return Ok(None);
    }
    let set = open_set(&blob, col, u)?;
    Ok(match set.kind {
        SIFT_CSET_PLIST_K | SIFT_CSET_RUNS_K => {
            // SAFETY: the list has room for all members of the set, whose bytes are in `blob`.
            let keys = unsafe {
                let keys: *mut i64 = host_alloc(ptr::null_mut(), (set.n as usize).max(1) * 8, 8, false).cast();
                for (i, key) in sift_cset_members(&set).enumerate() {
                    keys.add(i).write(key);
                }
                keys
            };
            Some(SiftCPresenceC { nkeys: set.n, keys, ..Default::default() })
        }
        SIFT_CSET_PRES_K => Some(SiftCPresenceC {
            wbase: set.base / 64,
            nwords: set.nbits / 64,
            words: set.data.as_ptr(),
            ..Default::default()
        }),
        _ => None,
    })
}
/// The sketch of leaf `col` in unit `u`, empty when there is none.
pub(crate) fn unit_sketch(seg: Segment<'_>, col: c_int, u: u32) -> Result<Blob<'_>, SiftError> {
    let blob = SKETCHES.blob(seg, col, u)?;
    // SAFETY: the bytes are those of `blob`.
    if !blob.is_empty() && !unsafe { sift_hll_check(blob.as_ptr(), blob.len() as u32) } {
        return Err(seg_corrupt(format!("The sketch of leaf {col} in unit {u} is malformed.")));
    }
    Ok(blob)
}
fn read_key_tables(seg: Segment<'_>, at: u64, bytes: u64) -> Result<(), SiftError> {
    let mut buf = vec![0u8; bytes as usize];
    seg.read(at, &mut buf)?;
    let mut tables: Vec<&SiftCHistDimC> = Vec::new();
    let mut rest = &buf[..];
    while !rest.is_empty() {
        let table = seg.memory().alloc::<SiftCHistDimC>(FromZeros::new_zeroed())?;
        // SAFETY: the table and its parts go into the memory context of the segment, which has its schema.
        let n = unsafe { sift_ktab_decode(seg.schema(), rest, seg.memory(), table) };
        if n == 0 || tables.iter().any(|other| other.leaf == table.leaf) {
            let at = buf.len() - rest.len();
            return Err(seg_corrupt(format!("The key table at {at} of the section is malformed.")));
        }
        tables.push(table);
        rest = &rest[n as usize..];
    }
    for table in tables {
        seg.state().change_leaf(table.leaf as usize, |leaf| leaf.key_table = Some(table));
    }
    seg.state().key_tables_read.set(true);
    Ok(())
}
/// The keys of leaf `col` over the whole segment.
pub(crate) fn key_table(seg: Segment<'_>, col: c_int) -> Result<Option<&SiftCHistDimC>, SiftError> {
    let Some((at, bytes)) = key_tables_span(seg)? else {
        return Ok(None);
    };
    if !seg.state().key_tables_read.get() {
        read_key_tables(seg, at, bytes)?;
    }
    Ok(seg.state().leaf(col as usize).key_table)
}
/// The bytes of the run that is `at` in the stream.
pub(crate) fn run_blob(seg: Segment<'_>, at: u64, run: &SiftCRunC) -> Result<Vec<u8>, SiftError> {
    // SAFETY: the run is a reference.
    let mut blob = vec![0u8; sift_crun_total(run) as usize];
    seg.read(at, &mut blob)?;
    Ok(blob)
}
/// The number of heads that a run has: of its lowest and of its highest keys.
pub(crate) fn run_head_count(run: &SiftCRunC) -> usize {
    let (mut lowest, mut highest) = (0u32, 0u32);
    sift_crun_head_counts(run.heads, run.n, &mut lowest, &mut highest);
    (lowest + highest) as usize
}
/// Reads the [`run_head_count`] heads of the run that is `at` in the stream.
pub(crate) fn read_run_heads(
    seg: Segment<'_>,
    at: u64,
    run: &SiftCRunC,
    heads: &mut [SiftCHeadEntC],
) -> Result<(), SiftError> {
    seg.read(at + SIFT_CRUN_HDR as u64 + u64::from(run.n) * u64::from(run.width), heads)
}
/// Reads the row numbers of the values of the run that is `at` in the stream, `width` bytes each.
pub(crate) fn read_run_rows(seg: Segment<'_>, at: u64, run: &SiftCRunC, rows: &mut [u8]) -> Result<(), SiftError> {
    let bytes = run.nvals as usize * usize::from(run.width);
    seg.read(at + SIFT_CRUN_HDR as u64, &mut rows[..bytes])
}
