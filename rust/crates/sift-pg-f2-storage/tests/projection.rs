#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use sift_f2_derived::proj::ProjLink;
use sift_pg_f2_storage::storage::derived::core::{
    SiftProjColumns, SiftProjKey, SiftProjSpec, proj_link_of, sift_proj_links, sift_proj_spec_uses,
};

#[test]
fn matching_links_preserve_order_and_zero_generations() {
    let mut links = [0, 0, 3, 3, 3, 5, u64::MAX].map(|src_gen| ProjLink { src_gen, ..Default::default() });
    links[1].proj_gen = 1;
    links[3].proj_gen = 4;
    for len in 0..=links.len() {
        let prefix = &links[..len];
        for id in [0, 1, 2, 3, 4, 5, 6, u64::MAX] {
            let matches = sift_proj_links(prefix, id);
            assert_eq!(matches.first(), proj_link_of(prefix, id));
            assert!(matches.iter().eq(prefix.iter().filter(|link| link.src_gen == id)));
        }
    }
}

#[test]
fn key_and_include_survive_missing_column_metadata() {
    let mut spec =
        SiftProjSpec { nkeys: 1, key: Default::default(), all_columns: true, ninclude: 1, include: Default::default() };
    spec.key[0] = SiftProjKey { leaf: 1, ..Default::default() };
    spec.include[0] = 3;
    let cols = SiftProjColumns { n: 4, col: core::ptr::null() };
    assert_eq!(unsafe { sift_proj_spec_uses(&spec, &cols) }, [false, true, false, true]);
}
