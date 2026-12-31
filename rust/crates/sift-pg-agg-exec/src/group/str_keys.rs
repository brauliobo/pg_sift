use crate::abi::vec::SVEC_DICT32;
use crate::group::compact::{CompactGroups, text_memory_error};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::views::VecView;
use sift_agg_group::keytab::{compact_str_tag, hash_dict32_compact_batch};
use sift_host::SiftError;
/// Counts the rows `sel` of a text column in the groups of `groups`, which has room for them, and leaves the tag of
/// each row in `hashes`, 0 for a null.
///
/// # Safety
/// The column holds a value for each row, and its dictionary is valid when it has codes.
pub unsafe fn add_text_rows(
    groups: &mut CompactGroups,
    vec: &CSiftVec,
    sel: &[u16],
    hashes: &mut [u64],
) -> Result<(), SiftError> {
    let max_row = sel.iter().copied().map(usize::from).max().map_or(0, |m| m + 1);
    let vv = unsafe { VecView::with_len(vec, max_row) };
    let (table, known) = (&mut groups.table, &mut groups.code_texts);
    if vv.ty() == SVEC_DICT32 {
        let Some(dict) = vv.dict() else {
            return Err(SiftError::invariant("codes without a dictionary"));
        };
        let (codes, offsets) = (vv.u32s(), dict.offsets());
        let texts = &mut known[..dict.len()];
        hash_dict32_compact_batch(sel, vec.all_valid, vv.valid(), codes, offsets, dict.bytes(), texts, hashes);
        for (&hash, &row) in hashes.iter().zip(sel) {
            let slot = if hash == 0 {
                table.null_group()
            } else {
                let code = codes[usize::from(row)] as usize;
                match (texts[code] >> 32) as u32 {
                    0 => {
                        let slot = table.find_text(hash as u32, dict.entry(code)).ok_or_else(text_memory_error)?;
                        let off = table.slot(slot)[0] >> 32;
                        texts[code] = u64::from(hash as u32) | (off + 1) << 32;
                        groups.codes_seen += 1;
                        slot
                    }
                    off => table.slot_of_text(hash as u32, off - 1),
                }
            };
            table.add_rows(slot, 1);
        }
        return Ok(());
    }
    let views = vv.strviews();
    let text = |row: usize| unsafe { views[row].as_bytes() };
    for (hash, &row) in hashes.iter_mut().zip(sel) {
        let row = usize::from(row);
        *hash = if vv.is_valid(row) { u64::from(compact_str_tag(text(row))) } else { 0 };
    }
    for (&hash, &row) in hashes.iter().zip(sel) {
        let slot = if hash == 0 {
            table.null_group()
        } else {
            table.find_text(hash as u32, text(row.into())).ok_or_else(text_memory_error)?
        };
        table.add_rows(slot, 1);
    }
    Ok(())
}
