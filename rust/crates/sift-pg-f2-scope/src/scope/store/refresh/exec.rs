use sift_f2_scope_store::refresh_exec::{find_restamp_hdr_offset, parse_restamp_trailer};
pub(crate) fn sift_rs_f2b_restamp_parse_trailer(
    trailer: &[u8],
    nsec_out: &mut u32,
    dir_off_out: &mut u64,
) -> bool {
    let raw = trailer;
    let Some((nsec, dir_off)) = parse_restamp_trailer(raw) else {
        return false;
    };
    *nsec_out = nsec;
    *dir_off_out = dir_off;
    true
}
pub(crate) fn sift_rs_f2b_restamp_find_hdr(
    dir_bytes: &[u8],
    nsec: u32,
    min_hdr_len: u64,
    hdr_off_out: &mut u64,
) -> bool {
    let raw = dir_bytes;
    let Some(off) = find_restamp_hdr_offset(raw, nsec, min_hdr_len) else {
        return false;
    };
    *hdr_off_out = off;
    true
}
