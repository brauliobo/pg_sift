use crate::SiftTermFreq;
use sift_bm25::wbuf_pack::{PACK_PAYLOAD_HEAD, PACK_TERM, PACK_TERM_POS, UnpackedDocHead};
/// Fills `terms` with those of a packed document.
pub(crate) fn unpack_doc_terms<'t>(packed: &'t [u8], head: &UnpackedDocHead, terms: &mut Vec<SiftTermFreq<'t>>) {
    let stride = if head.has_pos { PACK_TERM_POS } else { PACK_TERM };
    let (mut text, mut positions) = (&packed[head.text_off..], &packed[head.pos_off..]);
    terms.extend(packed[PACK_PAYLOAD_HEAD..head.text_off].chunks_exact(stride).map(|entry| {
        let position_bytes = if head.has_pos { u16::from_ne_bytes([entry[6], entry[7]]) } else { 0 };
        let (term, bytes);
        (term, text) = text.split_at(entry[0].into());
        (bytes, positions) = positions.split_at(position_bytes.into());
        SiftTermFreq::new(term, u32::from_ne_bytes([entry[2], entry[3], entry[4], entry[5]]), entry[1], bytes)
    }));
}
