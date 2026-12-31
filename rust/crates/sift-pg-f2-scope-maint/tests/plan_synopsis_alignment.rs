#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::ptr;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_f2_scope_store::store_syn_rt_records::SIFT_F25_SCOPE_SYNOPSIS;
use sift_f2_wire::synopses::{
    SIFT_SCOPE_SYNOPSIS_MAGIC, SIFT_SCOPE_SYNOPSIS_VERSION, SiftScopePlanSynopsis, SiftScopePlanSynopsisHdr,
    SiftScopePlanSynopsisKey,
};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope_maint::scope::store::plan_synopsis::{CScopePlanSynopsis, sift_scope_plan_synopsis_decode};

#[test]
fn scope_plan_synopsis_decodes_keys_from_four_byte_offset_tail() {
    let keys = vec![
        SiftScopePlanSynopsisKey { scope_key: 11, row_count: 100, granule_count: 2, member_count: 3 },
        SiftScopePlanSynopsisKey { scope_key: 42, row_count: 250, granule_count: 5, member_count: 7 },
    ];
    let syn = SiftScopePlanSynopsis {
        hdr: SiftScopePlanSynopsisHdr {
            magic: SIFT_SCOPE_SYNOPSIS_MAGIC,
            version: SIFT_SCOPE_SYNOPSIS_VERSION,
            derived_link_gen: 7,
            derived_link_blk: 19,
            nderived_links: 3,
            total_keys: 2,
            ntop_keys: keys.len() as u16,
            ..SiftScopePlanSynopsisHdr::default()
        },
        top_keys: keys.clone(),
    };
    let wire = syn.encode().unwrap();

    // Place the serialized tail 4 bytes past an 8-byte boundary, matching a metapage whose inline_len is 4 mod 8.
    let mut backing = vec![0u64; (wire.len() + 12).div_ceil(8)];
    // SAFETY: `backing` has room for `4 + wire.len()` bytes.
    let tail_bytes = unsafe { core::slice::from_raw_parts_mut(backing.as_mut_ptr().cast::<u8>(), 4 + wire.len()) };
    tail_bytes[4..4 + wire.len()].copy_from_slice(&wire);
    let tail = &tail_bytes[4..4 + wire.len()];
    assert_eq!((tail.as_ptr() as usize) % 8, 4);

    let mut meta = SiftColMetaPageData::default();
    meta.common.compat_flags = SIFT_F25_SCOPE_SYNOPSIS;
    meta.derived_link_gen = 7;
    meta.derived_link_blk = 19;
    meta.nderived_links = 3;

    let mut decoded: CScopePlanSynopsis = FromZeros::new_zeroed();
    // SAFETY: `meta`, `tail`, and `decoded` are valid for the duration of the call.
    let ok = unsafe {
        sift_scope_plan_synopsis_decode(ptr::from_ref(&meta).cast(), tail.as_ptr().cast(), tail.len(), &raw mut decoded)
    };
    assert!(ok);
    assert_eq!(decoded.hdr.ntop_keys, 2);
    assert_eq!(&decoded.top_keys[..2], keys.as_slice());
}
