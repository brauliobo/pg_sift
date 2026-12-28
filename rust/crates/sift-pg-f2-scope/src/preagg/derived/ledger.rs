use crate::preagg::derived::epochs::SiftDerivedEpoch;
use sift_f2_derived::ledger_ops::{
    ComputeLedgerPublishMetaArgs, check_legacy_link_page_header, compute_ledger_publish_meta,
};
use sift_f2_wire::epoch_wire::SiftDerivedEpoch as WireEpoch;
#[inline]
pub(crate) fn to_wire_epoch(e: &SiftDerivedEpoch) -> WireEpoch {
    WireEpoch {
        src_gen: e.src_gen,
        dv_gen: e.dv_gen,
        ndead: e.ndead,
        part_id: e.part_id,
        settled: e.settled,
    }
}
#[inline]
pub(crate) fn from_wire_epoch(e: WireEpoch) -> SiftDerivedEpoch {
    SiftDerivedEpoch {
        src_gen: e.src_gen,
        dv_gen: e.dv_gen,
        ndead: e.ndead,
        part_id: e.part_id,
        settled: e.settled,
    }
}
pub(crate) struct SiftRsDerivedCheckLegacyLinkHeaderArgs<'a0> {
    pub(crate) page_used: usize,
    pub(crate) link_header_size: usize,
    pub(crate) legacy_record_bytes: usize,
    pub(crate) link_cap: usize,
    pub(crate) n: u16,
    pub(crate) derived_state: u8,
    pub(crate) link_mode: u8,
    pub(crate) out_ok: &'a0 mut bool,
}
pub(crate) fn sift_rs_derived_check_legacy_link_header(
    SiftRsDerivedCheckLegacyLinkHeaderArgs {
        page_used,
        link_header_size,
        legacy_record_bytes,
        link_cap,
        n,
        derived_state,
        link_mode,
        out_ok,
    }: SiftRsDerivedCheckLegacyLinkHeaderArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    *out_ok = check_legacy_link_page_header(
        page_used,
        link_header_size,
        legacy_record_bytes,
        link_cap,
        n,
        derived_state,
        link_mode,
    );
    Ok(())
}
pub(crate) struct SiftRsDerivedLedgerPublishMetaArgs<'a0, 'a1, 'a2> {
    pub(crate) compat_flags: &'a0 mut u64,
    pub(crate) ro_compat_flags: &'a1 mut u64,
    pub(crate) format_minor: &'a2 mut u16,
    pub(crate) directory: bool,
    pub(crate) v3: bool,
    pub(crate) v4: bool,
    pub(crate) has_diag: bool,
    pub(crate) has_lookup_refs: bool,
    pub(crate) has_slices: bool,
    pub(crate) has_contrib_node: bool,
    pub(crate) link_mode: u8,
    pub(crate) corr_ack_seq: u64,
    pub(crate) next_slice_id: u32,
    pub(crate) links_base_rows: bool,
    pub(crate) scope_absorbed: bool,
    pub(crate) f25_write_allowed: bool,
    pub(crate) f24_write_allowed: bool,
}
pub(crate) fn sift_rs_derived_ledger_publish_meta(
    SiftRsDerivedLedgerPublishMetaArgs {
        compat_flags,
        ro_compat_flags,
        format_minor,
        directory,
        v3,
        v4,
        has_diag,
        has_lookup_refs,
        has_slices,
        has_contrib_node,
        link_mode,
        corr_ack_seq,
        next_slice_id,
        links_base_rows,
        scope_absorbed,
        f25_write_allowed,
        f24_write_allowed,
    }: SiftRsDerivedLedgerPublishMetaArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    let (cf, rcf, fm) = (
        &mut *compat_flags,
        &mut *ro_compat_flags,
        &mut *format_minor,
    );
    let res = compute_ledger_publish_meta(ComputeLedgerPublishMetaArgs {
        compat_flags: *cf,
        ro_compat_flags: *rcf,
        format_minor: *fm,
        directory,
        v3,
        v4,
        has_diag,
        has_lookup_refs,
        has_slices,
        has_contrib_node,
        link_mode,
        corr_ack_seq,
        next_slice_id,
        links_base_rows,
        scope_absorbed,
        f25_write_allowed,
        f24_write_allowed,
    });
    *cf = res.compat_flags;
    *rcf = res.ro_compat_flags;
    *fm = res.format_minor;
    Ok(())
}
