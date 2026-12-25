//! Phase counters the PG host increments for steps that run inside Rust.

/// In the order of the cases of `sift_compact_phase_visit`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CompactVisit {
    CompactWalk,
    AppendSource,
    AssembleLineage,
    CoalesceGranuleRuns,
    FinalizeDraftConcatRuns,
    FinalizeDraftFoldState,
    ParseEventBytes,
    ParseCorrBytes,
    EncodeEventBytes,
    WriteRootPartMerged,
    MergeOutIdx,
    CopyLegacyPartRefs,
    DraftFromLegacyEvent,
    CopyExtIfWanted,
    PinRootEntry,
    AppendScopePartRefs,
    ExpandOneHop,
    ExtractEventFoldState,
    FreeResolvedChain,
    InitResolvedFromEvent,
    PackResolvedView,
    CodeMapIsIdentity,
    FindOutput,
}
