use super::{SIFT_COL_DELTA_ENTRY_HDR_SIZE, SIFT_COL_DELTA_HDR_SIZE, SiftColDeltaEntryHdr};
use sift_host::SiftError;

pub fn split_record(bytes: &[u8]) -> Option<(SiftColDeltaEntryHdr, &[u8])> {
    let hdr = SiftColDeltaEntryHdr::decode(bytes).ok()?;
    let len = usize::from(hdr.rec_bytes);
    if len < SIFT_COL_DELTA_ENTRY_HDR_SIZE {
        return None;
    }
    Some((hdr, bytes.get(..len)?))
}

pub fn visit_records(
    data: &[u8],
    from_used: u32,
    to_used: u32,
    mut visit: impl FnMut(usize, &[u8], &SiftColDeltaEntryHdr) -> Result<bool, SiftError>,
) -> Result<(), SiftError> {
    let mut at = if from_used == 0 {
        SIFT_COL_DELTA_HDR_SIZE
    } else {
        from_used as usize
    };
    let invalid = || SiftError::invariant("a column delta page was read before it was checked");
    let data = data.get(..to_used as usize).ok_or_else(invalid)?;
    let mut rest = &data[at.min(data.len())..];
    while !rest.is_empty() {
        let (hdr, record) = split_record(rest).ok_or_else(invalid)?;
        if !visit(at, record, &hdr)? {
            break;
        }
        at += record.len();
        rest = &rest[record.len()..];
    }
    Ok(())
}
