pub use sift_col_am::gorder_seek::{
    GordGrpSpan, SIFT_CGORD_GRP_PACK_MIN, SIFT_CGORD_GRP_PACKED, SIFT_CGORD_POS, SIFT_CGORD_SEEK,
    SIFT_CPOINT_TID_MAXOFF, addr_codes_slice, encode_grp_pack_spans, encode_pos_chunk, encode_seek_addrs,
    encode_seek_chunk, encode_seek_keys,
};
pub use sift_pg_col::host::types::{SIFT_CGORD_SUB, SIFT_CGORD_SUBS};

/// C-ABI mirror of `SiftCGOrdDir` in `src/col/f1/gorder/gorder.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdDirC {
    pub first: i64,
    pub off: u32,
    pub klen: u32,
    pub alen: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftCGOrdGrp` in `src/col/f1/gorder/gorder.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdGrpC {
    pub group: i64,
    pub vstart: u32,
    pub vcount: u32,
    pub nstart: u32,
    pub ncount: u32,
}
sift_pg_base::from_zeros!(SiftCGOrdGrpC);

pub fn encode_grp_pack_vec(out: &mut Vec<u8>, gs: &[SiftCGOrdGrpC], nvals: u32) -> u32 {
    let mut spans = Vec::with_capacity(gs.len());
    for g in gs {
        spans.push(GordGrpSpan { group: g.group, vstart: g.vstart, vcount: g.vcount, ncount: g.ncount });
    }
    encode_grp_pack_spans(out, &spans, nvals)
}
