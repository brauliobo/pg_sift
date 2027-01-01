use super::*;
#[derive(Clone, Copy)]
pub(crate) enum KeyValue<'a> {
    Int(i64),
    Text(&'a [u8]),
}
impl CSkipReader {
    pub(crate) fn covers(&self, col: i32) -> bool {
        (1..=SKIP_NKINDS as u8)
            .filter_map(SkipKind::from_u8)
            .any(|kind| kind != SkipKind::DictBitset && find_entry(self, col, kind) >= 0)
    }
}
/// Whether a scan for `col = value` reads granule `g`, by every filter but the bitset of dictionary codes.
pub(crate) unsafe fn skip_keeps(
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    r: &mut CSkipReader,
    g: u32,
    col: i32,
    value: KeyValue<'_>,
) -> Result<bool, sift_host::SiftError> {
    let mut ent = [-1; SKIP_NKINDS + 1];
    let (mut tri, mut ntri) = ([0u64; MAX_TRIGRAMS], 0);
    let (scalar, mut hash) = match value {
        KeyValue::Int(v) => {
            ent[SkipKind::IntBitset64 as usize] = find_entry(r, col, SkipKind::IntBitset64);
            (v, skip_hash_i64(v))
        }
        KeyValue::Text(s) => {
            ntri = windows(s, false, &mut tri);
            if ntri > 0 {
                ent[SkipKind::TrigramSb as usize] = find_entry(r, col, SkipKind::TrigramSb);
            }
            (0, skip_hash_bytes(s))
        }
    };
    for kind in [SkipKind::ExactSet, SkipKind::BloomSb] {
        ent[kind as usize] = find_entry(r, col, kind);
    }
    let query = CSkipQuery {
        op: SIFT_COL_CMP_EQ,
        scalar,
        is_int: matches!(value, KeyValue::Int(_)),
        ent,
        hashes: &raw mut hash,
        nhashes: 1,
        ivals: ptr::null(),
        nivals: 0,
        tri,
        ntri,
        dict: ptr::null(),
    };
    // SAFETY: the caller opened `r` on `part`, which has granule `g`.
    let verdict = unsafe {
        sift_rs_skip_probe_kind(
            sift_pg_col::host::types::PartReader::borrow(rel, part)?,
            &mut *r,
            &query,
            g,
            false,
            &mut 0,
        )?
    };
    Ok(verdict != SIFT_SKIP_PRUNE)
}
