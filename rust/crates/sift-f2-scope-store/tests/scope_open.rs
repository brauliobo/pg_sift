use core::convert::Infallible;

use sift_f2_cube::SiftMeasMask;
use sift_f2_scope_store::build_scope_alg::ScopeOpenMasks;
use sift_f2_scope_store::scope_open::{
    MaskInputs, NamedParts, Need, OpenRequest, Opened, ScopeOpenHost, Stale, SummaryDsets,
    open_scope,
};

struct Host {
    schema: bool,
    named: NamedParts,
    moved: bool,
    edits: u32,
    unmoved: bool,
    refreshes: u32,
    dirty: bool,
    finished: bool,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            schema: true,
            named: NamedParts::default(),
            moved: false,
            edits: 0,
            unmoved: false,
            refreshes: 0,
            dirty: false,
            finished: false,
        }
    }
}

impl ScopeOpenHost for Host {
    type Error = Infallible;

    fn has_reference(&mut self) -> bool {
        true
    }
    fn open_summary(&mut self) -> Result<bool, Infallible> {
        Ok(self.schema)
    }
    fn configure(&mut self) -> Result<SummaryDsets, Infallible> {
        Ok(SummaryDsets::default())
    }
    fn measures(&mut self) -> Result<Option<u32>, Infallible> {
        Ok(Some(1))
    }
    fn dset_filter_meas(&mut self) -> Result<Option<u32>, Infallible> {
        Ok(None)
    }
    fn set_dsets(&mut self, _: Option<u32>, _: u32) {}
    fn mask_inputs(&mut self) -> MaskInputs {
        MaskInputs::default()
    }
    fn maps_match(&mut self) -> Result<bool, Infallible> {
        Ok(true)
    }
    fn apply_masks(&mut self, _: &ScopeOpenMasks) {}
    fn key_bins_base(&mut self, _: u32) -> Result<Option<bool>, Infallible> {
        Ok(None)
    }
    fn summary_keys(&mut self) -> u32 {
        0
    }
    fn incomplete_maps(&mut self) -> Option<SiftMeasMask> {
        None
    }
    fn open_parts(&mut self, _: &Need) -> Result<(), Infallible> {
        Ok(())
    }
    fn named_parts(&mut self) -> Result<NamedParts, Infallible> {
        Ok(self.named)
    }
    fn manifest_moved(&mut self) -> Result<bool, Infallible> {
        Ok(self.moved)
    }
    fn request_refresh(&mut self) -> Result<(), Infallible> {
        self.refreshes += 1;
        Ok(())
    }
    fn serves_null_filter(&mut self) -> Result<bool, Infallible> {
        Ok(true)
    }
    fn pair_edits(&mut self) -> Result<Option<u32>, Infallible> {
        Ok(Some(self.edits))
    }
    fn stamp_generation(&mut self) {}
    fn take_edits(&mut self) -> bool {
        false
    }
    fn translate_stored(&mut self) -> Result<Option<(u32, bool)>, Infallible> {
        Ok(None)
    }
    fn translate_transient(&mut self) -> Result<Option<u32>, Infallible> {
        Ok(None)
    }
    fn object_pairs(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
    fn probe_pairs(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
    fn key_unmoved(&mut self, _: u32) -> Result<bool, Infallible> {
        Ok(self.unmoved)
    }
    fn drop_edits(&mut self) {
        self.edits = 0;
    }
    fn dirty_keys(&mut self) -> Result<(), Infallible> {
        self.dirty = true;
        Ok(())
    }
    fn open_overlay(&mut self) -> Result<bool, Infallible> {
        Ok(true)
    }
    fn finish(&mut self) -> Result<(), Infallible> {
        self.finished = true;
        Ok(())
    }
}

const LIVE: OpenRequest = OpenRequest {
    live: true,
    distinct: false,
    complete_maps: false,
    dim_bins: false,
    measures: SiftMeasMask::ZERO,
    dim_mask: 0,
    nkeys: 0,
    retried: false,
};

const LOST: NamedParts = NamedParts {
    missing: 9,
    skipped: false,
    bridged: false,
};

#[test]
fn an_unusable_summary_is_refused_live_and_stale_otherwise() {
    for (live, outcome) in [
        (
            true,
            Opened::Refused(c"summary schema differs from the current schema"),
        ),
        (false, Opened::Stale(Stale::Schema)),
    ] {
        let mut host = Host {
            schema: false,
            ..Host::default()
        };
        let req = OpenRequest { live, ..LIVE };
        assert_eq!(open_scope(&mut host, &req), Ok(outcome));
    }
}

#[test]
fn a_lost_part_is_looked_up_again_once_then_refused() {
    let refused = Opened::Refused(c"compacted summary part has no usable bridge");
    for (live, moved, retried, outcome, refreshes) in [
        (true, true, false, Opened::Retry, 0),
        (true, true, true, refused, 1),
        (true, false, false, refused, 1),
        (false, true, false, Opened::Stale(Stale::Replaced(9)), 0),
    ] {
        let mut host = Host {
            named: LOST,
            moved,
            ..Host::default()
        };
        let req = OpenRequest {
            live,
            retried,
            ..LIVE
        };
        assert_eq!(open_scope(&mut host, &req), Ok(outcome));
        assert_eq!(host.refreshes, refreshes);
    }
}

#[test]
fn edits_of_unmoved_keys_are_dropped_and_unkeyed_reads_mark_dirty_keys() {
    for (nkeys, unmoved, edits, dirty) in [
        (1, true, 0, false),
        (1, false, 2, false),
        (0, true, 2, true),
    ] {
        let mut host = Host {
            edits: 2,
            unmoved,
            ..Host::default()
        };
        let req = OpenRequest { nkeys, ..LIVE };
        assert_eq!(open_scope(&mut host, &req), Ok(Opened::Served));
        assert_eq!(
            (host.edits, host.dirty, host.finished),
            (edits, dirty, true)
        );
    }
}
