use core::ptr;
use sift_pg_base::guard::opt_slice;

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta: i64) {}

use sift_pg_bm25::blob::{
    sift_blob_check, sift_blob_kind, sift_encode, sift_encode_bound, sift_keylist_encode,
    sift_rs_blob_n, sift_tf_quant, sift_w_for,
};
use sift_pg_bm25::chunk::{
    sift_chunk_check, sift_chunk_count, sift_chunk_encode, sift_chunk_offsets, sift_chunk_pagemask,
    sift_chunk_width, sift_rs_keylist_decode,
};
use sift_pg_bm25::livebounds_walk::{
    SiftLive2BoundEntry, SiftPartStats, SiftRsWalkAccountTermArgs, sift_rs_df_class,
    sift_rs_doc_rank, sift_rs_verify_live2_bounds, sift_rs_walk_account_term,
};
use sift_pg_bm25::merge::sift_rs_merge_irreducible;
use sift_pg_bm25::pos_phrase::sift_rs_pos_next;
use sift_pg_bm25::{
    SIFT_CT_AUTO, SIFT_GROUPED, SIFT_LIST, SiftEncOpts, SiftSegEntry, SiftTermInfo,
};

fn make_tid(blk: u32, off: u32) -> u64 {
    (u64::from(blk) << 16) | u64::from(off)
}

#[test]
fn blob_keylist_and_chunk_ffi_roundtrip() {
    assert_eq!(sift_w_for(1), 1);
    assert_eq!(sift_w_for(16), 2);
    assert_eq!(sift_w_for(32), 4);
    assert_eq!(sift_w_for(65), 16);
    assert_eq!(sift_tf_quant(0), 1);
    assert_eq!(sift_tf_quant(5), 5);
    assert_eq!(sift_tf_quant(255), 15);
    assert!(sift_encode_bound(10) >= 1000);

    let tids = [
        make_tid(0, 1),
        make_tid(0, 5),
        make_tid(3, 12),
        make_tid(256, 2),
        make_tid(512, 9),
    ];
    let mut buf = vec![0u8; sift_encode_bound(tids.len() as u32) + 64];
    // SAFETY: `tids` and `buf` are valid slices.
    let len = unsafe { sift_keylist_encode(tids.as_ptr(), tids.len() as u32, buf.as_mut_ptr()) };
    assert!(len > 4);
    // SAFETY: `buf[..len]` holds an encoded LIST blob.
    unsafe {
        assert_eq!(sift_blob_kind(buf.as_ptr()), SIFT_LIST);
        assert!(sift_blob_check(buf.as_ptr(), len).is_null());
        let mut err = ptr::null();
        assert_eq!(sift_rs_blob_n(buf.as_ptr(), &mut err), tids.len() as u32);
        assert!(err.is_null());
        let mut decoded = [0u64; 5];
        let n =
            sift_rs_keylist_decode(opt_slice(buf.as_ptr(), len), decoded.as_mut_ptr(), &mut err);
        assert!(err.is_null());
        assert_eq!(n, 5);
        assert_eq!(decoded, tids);
    }

    // Chunk encode/check/pagemask/offsets roundtrip
    let pm: [u64; 4] = [0b101, 0, 0, 0];
    let om: [u64; 16] = [0b1001, 0, 0, 0, 0, 0, 0, 0, 0b0110, 0, 0, 0, 0, 0, 0, 0];
    let mut chunk = vec![0u8; 256];
    // SAFETY: `pm`, `om`, and `chunk` are valid.
    unsafe {
        let clen = sift_chunk_encode(pm.as_ptr(), om.as_ptr(), SIFT_CT_AUTO, chunk.as_mut_ptr());
        assert!(sift_chunk_check(chunk.as_ptr(), clen as u32).is_null());
        assert_eq!(sift_chunk_count(chunk.as_ptr()), 4);
        assert_eq!(sift_chunk_width(opt_slice(chunk.as_ptr(), 4)), 1);
        let mut out_pm = [0u64; 4];
        sift_chunk_pagemask(chunk.as_ptr(), out_pm.as_mut_ptr());
        assert_eq!(out_pm, pm);
        let mut out_om = [0u64; 16];
        let np = sift_chunk_offsets(chunk.as_ptr(), pm.as_ptr(), out_om.as_mut_ptr());
        assert_eq!(np, 2);
        assert_eq!(out_om[0], 0b1001);
        assert_eq!(out_om[8], 0b0110);
    }

    let _ = SIFT_GROUPED;
    let _ = SiftEncOpts::default();
    let _ = sift_encode;
}

#[test]
fn merge_pos_and_livebounds_ffi() {
    let segs = [
        SiftSegEntry {
            kind: 1,
            bytes: 100,
            ..SiftSegEntry::default()
        },
        SiftSegEntry {
            kind: 1,
            bytes: 200,
            ..SiftSegEntry::default()
        },
        SiftSegEntry {
            kind: 1,
            bytes: 950,
            ..SiftSegEntry::default()
        },
    ];
    // SAFETY: `segs` is valid.
    let irred = unsafe { sift_rs_merge_irreducible(opt_slice(segs.as_ptr(), 3), 1000) };
    assert_eq!(irred, 1);

    // LEB128 position record: first=5, count=3 (gaps 1, 2 -> positions 5, 7, 10)
    let rec = [(5u8 << 1) | 1, 1, 1, 2];
    let (mut cnt, mut last_pos) = (0u32, 0u32);
    // SAFETY: `rec` is valid.
    unsafe {
        let end = sift_rs_pos_next(
            rec.as_ptr(),
            rec.as_ptr().add(rec.len()),
            &mut cnt,
            &mut last_pos,
        );
        assert_eq!(end, rec.as_ptr().add(rec.len()));
        assert_eq!((cnt, last_pos), (3, 10));

        let out = [
            SiftLive2BoundEntry {
                post_off: 100,
                sb: 1,
                ..Default::default()
            },
            SiftLive2BoundEntry {
                post_off: 300,
                sb: 3,
                ..Default::default()
            },
        ];
        let mut reason = 0;
        assert_eq!(
            sift_rs_verify_live2_bounds(opt_slice(out.as_ptr(), 2), 0, 10, &mut reason),
            -1
        );

        let om = [0b1111u64, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(sift_rs_doc_rank(100, 5, om.as_ptr(), 2), 107);
        assert_eq!(sift_rs_df_class(1), 0);
        assert_eq!(sift_rs_df_class(8192), 6);

        let mut ps = SiftPartStats::default();
        let inf = SiftTermInfo {
            df: 1,
            ldf: 1,
            post_off: 0,
            post_len: 0,
            codec_len: 0,
            nnib: 0,
            pos_len: 0,
            inline_pos: ptr::null(),
            inline_keys: [make_tid(1, 1), 0],
            inline_tf: [1, 0],
            flags: 0x02 | 0x04,
            max_bound: 100,
            slot: -1,
        };
        sift_rs_walk_account_term(SiftRsWalkAccountTermArgs {
            ps: &mut ps,
            packed: true,
            fmt64: true,
            shared: 0,
            len: 5,
            info: &inf,
            ng: 0,
            nrows: 0,
            fmt11_bytes: 0,
        });
        assert_eq!(ps.inline_terms, 1);
    }
}
