//! Opens a scope summary for a query: decides whether the summary can serve it,
//! which parts of it are read and how the pair edits since it was built apply.

use core::ffi::CStr;

use sift_f2_cube::SiftMeasMask as MeasMask;

use crate::build_scope_alg::{
    ComputeScopeOpenMasksArgs, ScopeOpenMasks, compute_scope_open_masks, select_rollup_mask,
};

#[derive(Copy, Clone, Debug)]
pub struct OpenRequest {
    /// Read for a statement's snapshot: a summary that cannot serve it is refused.
    pub live: bool,
    pub distinct: bool,
    pub complete_maps: bool,
    pub dim_bins: bool,
    pub measures: MeasMask,
    pub dim_mask: u32,
    pub nkeys: u32,
    /// The manifest was already read again once.
    pub retried: bool,
}

/// Why a summary that was built cannot be used and has to be built again.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Stale {
    Schema,
    Replaced(u64),
    NullFilter,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Opened {
    Served,
    /// The query is answered without the summary.
    Refused(&'static CStr),
    /// The manifest moved while the parts were looked up.
    Retry,
    Stale(Stale),
}

#[derive(Copy, Clone, Debug, Default)]
pub struct SummaryDsets {
    pub present: bool,
    /// Distinct sets of the declared scope.
    pub declared: u32,
    pub filtered: bool,
}

#[derive(Clone, Debug, Default)]
pub struct MaskInputs {
    pub base_measures: u32,
    pub path_meas: MeasMask,
    pub list_slots: MeasMask,
    pub float_meas: MeasMask,
    pub bin_meas: MeasMask,
    /// The base measures the summary has bins of, if it records them.
    pub base_bins: Option<MeasMask>,
    pub rollups: Vec<Vec<u8>>,
}

/// What the entity parts of the read have to decode.
#[derive(Copy, Clone, Debug)]
pub struct Need {
    pub meas: MeasMask,
    pub map: MeasMask,
    pub path_meas: MeasMask,
    pub map_meas: MeasMask,
    pub list_meas: MeasMask,
    pub dim_mask: u32,
    pub rollup_mask: u16,
    pub dset_mask: u8,
    pub distinct: bool,
    pub dim_bins: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct NamedParts {
    pub missing: u64,
    pub skipped: bool,
    pub bridged: bool,
}

/// The summary, the parts and the pair edits of one attempt to open it.
pub trait ScopeOpenHost {
    type Error;

    fn has_reference(&mut self) -> bool;
    /// Opens the summary; `false` when its schema is not the relation's.
    fn open_summary(&mut self) -> Result<bool, Self::Error>;
    fn configure(&mut self) -> Result<SummaryDsets, Self::Error>;
    /// Measures of the summary, `None` when its map or list layout changed.
    fn measures(&mut self) -> Result<Option<u32>, Self::Error>;
    fn dset_filter_meas(&mut self) -> Result<Option<u32>, Self::Error>;
    fn set_dsets(&mut self, filter: Option<u32>, ndsets: u32);
    fn mask_inputs(&mut self) -> MaskInputs;
    fn maps_match(&mut self) -> Result<bool, Self::Error>;
    fn apply_masks(&mut self, masks: &ScopeOpenMasks);
    /// Whether key `key` has a cube, and if so whether it bins base measures.
    fn key_bins_base(&mut self, key: u32) -> Result<Option<bool>, Self::Error>;
    fn summary_keys(&mut self) -> u32;
    /// The map measures that are incomplete, `None` without map measures.
    fn incomplete_maps(&mut self) -> Option<MeasMask>;
    fn open_parts(&mut self, need: &Need) -> Result<(), Self::Error>;
    fn named_parts(&mut self) -> Result<NamedParts, Self::Error>;
    fn manifest_moved(&mut self) -> Result<bool, Self::Error>;
    fn request_refresh(&mut self) -> Result<(), Self::Error>;
    fn serves_null_filter(&mut self) -> Result<bool, Self::Error>;
    /// Number of pair edits since the summary, `None` if they cannot be told.
    fn pair_edits(&mut self) -> Result<Option<u32>, Self::Error>;
    fn stamp_generation(&mut self);
    /// Hands the edits to the parts; `true` when members are stored as codes.
    fn take_edits(&mut self) -> bool;
    /// Codes of the edited members: the count and whether all have a stored one.
    fn translate_stored(&mut self) -> Result<Option<(u32, bool)>, Self::Error>;
    fn translate_transient(&mut self) -> Result<Option<u32>, Self::Error>;
    fn object_pairs(&mut self) -> Result<(), Self::Error>;
    fn probe_pairs(&mut self) -> Result<(), Self::Error>;
    fn key_unmoved(&mut self, key: u32) -> Result<bool, Self::Error>;
    fn drop_edits(&mut self);
    fn dirty_keys(&mut self) -> Result<(), Self::Error>;
    fn open_overlay(&mut self) -> Result<bool, Self::Error>;
    fn finish(&mut self) -> Result<(), Self::Error>;
}

enum Halt<E> {
    Failed(E),
    Stop(Opened),
}

impl<E> From<E> for Halt<E> {
    fn from(e: E) -> Self {
        Self::Failed(e)
    }
}

type Step<T, E> = Result<T, Halt<E>>;

fn refuse<T, E>(why: &'static CStr) -> Step<T, E> {
    Err(Halt::Stop(Opened::Refused(why)))
}

/// A summary read for a snapshot is refused; any other read of it is an error.
fn unusable<T, E>(live: bool, why: &'static CStr, stale: Stale) -> Step<T, E> {
    Err(Halt::Stop(if live {
        Opened::Refused(why)
    } else {
        Opened::Stale(stale)
    }))
}

pub fn open_scope<H: ScopeOpenHost>(host: &mut H, req: &OpenRequest) -> Result<Opened, H::Error> {
    match open(host, req) {
        Ok(()) => Ok(Opened::Served),
        Err(Halt::Stop(outcome)) => Ok(outcome),
        Err(Halt::Failed(e)) => Err(e),
    }
}

fn open<H: ScopeOpenHost>(host: &mut H, req: &OpenRequest) -> Step<(), H::Error> {
    if !host.has_reference() {
        return refuse(c"summary reference is missing");
    }
    if !host.open_summary()? {
        let why = c"summary schema differs from the current schema";
        return unusable(req.live, why, Stale::Schema);
    }
    let nmeas = shape_of_summary(host, req)?;
    let masks = select_measures(host, req, nmeas)?;
    let named = find_parts(host, req, &masks)?;
    if !host.serves_null_filter()? {
        let why = c"summary does not cover the NULL filter";
        return unusable(req.live, why, Stale::NullFilter);
    }
    apply_edits(host, req, named)?;
    if req.live && !host.open_overlay()? {
        return refuse(c"overlay columns cannot be decoded exactly");
    }
    host.finish()?;
    Ok(())
}

/// Number of measures of the summary, with its distinct sets configured.
fn shape_of_summary<H: ScopeOpenHost>(host: &mut H, req: &OpenRequest) -> Step<u32, H::Error> {
    let dsets = host.configure()?;
    if req.distinct && !(dsets.present && dsets.declared > 0) {
        return refuse(c"distinct values cannot be repaired");
    }
    let Some(nmeas) = host.measures()? else {
        return refuse(c"summary map or list layout changed");
    };
    if !dsets.filtered {
        host.set_dsets(None, u32::from(dsets.present));
        return Ok(nmeas);
    }
    let Some(filter) = host.dset_filter_meas()?.filter(|&m| m < nmeas) else {
        return refuse(c"distinct filter measure is missing");
    };
    host.set_dsets(Some(filter), 2);
    Ok(nmeas)
}

fn select_measures<H: ScopeOpenHost>(
    host: &mut H,
    req: &OpenRequest,
    nmeas: u32,
) -> Step<(ScopeOpenMasks, u16), H::Error> {
    let inputs = host.mask_inputs();
    let masks = compute_scope_open_masks(ComputeScopeOpenMasksArgs {
        live: req.live,
        nmeas,
        base_nmeas: inputs.base_measures,
        requested: req.measures,
        cfg_path_meas: inputs.path_meas,
        cfg_list_slot_mask: inputs.list_slots,
        cfg_float_meas: inputs.float_meas,
        cfg_bin_meas: inputs.bin_meas,
        has_base_bins: inputs.base_bins.is_some(),
        meta_base_bins: inputs.base_bins.unwrap_or(MeasMask::ZERO),
    });
    if !masks.valid || !host.maps_match()? {
        return refuse(c"requested measures are missing from the summary");
    }
    host.apply_masks(&masks);
    if inputs.base_bins.is_none() && req.live && req.dim_bins {
        require_dim_bins(host)?;
    }
    if req.complete_maps {
        require_complete_maps(host, masks.map_meas)?;
    }
    let rollups: Vec<&[u8]> = inputs.rollups.iter().map(Vec::as_slice).collect();
    Ok((masks, select_rollup_mask(req.live, req.dim_mask, &rollups)))
}

/// A summary without recorded base bins serves dimension bins only if its cubes
/// (all alike: the first key that has one tells) bin no base measure.
fn require_dim_bins<H: ScopeOpenHost>(host: &mut H) -> Step<(), H::Error> {
    for key in 0..host.summary_keys() {
        match host.key_bins_base(key)? {
            None => {}
            Some(true) => return refuse(c"summary lacks dimension bins"),
            Some(false) => break,
        }
    }
    Ok(())
}

fn require_complete_maps<H: ScopeOpenHost>(
    host: &mut H,
    requested: MeasMask,
) -> Step<(), H::Error> {
    match host.incomplete_maps().filter(|_| requested.any()) {
        None => refuse(c"requested map measures are missing"),
        Some(bad) if requested.and(bad).any() => refuse(c"summary map is incomplete"),
        Some(_) => Ok(()),
    }
}

fn find_parts<H: ScopeOpenHost>(
    host: &mut H,
    req: &OpenRequest,
    (masks, rollup_mask): &(ScopeOpenMasks, u16),
) -> Step<NamedParts, H::Error> {
    let live = req.live;
    host.open_parts(&Need {
        meas: masks.need_meas,
        map: masks.need_map,
        path_meas: masks.path_meas,
        map_meas: masks.map_meas,
        list_meas: masks.list_meas,
        dim_mask: if live { req.dim_mask } else { u32::MAX },
        rollup_mask: *rollup_mask,
        dset_mask: if live && !req.distinct { 0 } else { u8::MAX },
        distinct: req.distinct || !live,
        dim_bins: req.dim_bins || !live,
    })?;
    let named = host.named_parts()?;
    let lost = named.missing != 0;
    if live && (lost || named.skipped) {
        if lost && !req.retried && host.manifest_moved()? {
            return Err(Halt::Stop(Opened::Retry));
        }
        host.request_refresh()?;
        if lost {
            return refuse(c"compacted summary part has no usable bridge");
        }
    }
    if live && named.bridged {
        host.request_refresh()?;
    }
    if lost {
        return Err(Halt::Stop(Opened::Stale(Stale::Replaced(named.missing))));
    }
    Ok(named)
}

/// The members of the queried keys that changed since the summary was built.
fn apply_edits<H: ScopeOpenHost>(
    host: &mut H,
    req: &OpenRequest,
    named: NamedParts,
) -> Step<(), H::Error> {
    let mut edits = 0;
    if req.live {
        let Some(n) = host.pair_edits()? else {
            return refuse(c"pair multiplicity changed");
        };
        if named.skipped && n > 0 {
            return refuse(c"compacted summary part has no usable bridge");
        }
        edits = n;
    }
    host.stamp_generation();
    if edits == 0 {
        return Ok(());
    }
    edits = load_edit_pairs(host, edits)?;
    if edits > 0 && keys_unmoved(host, req.nkeys)? {
        host.drop_edits();
        return Ok(());
    }
    if edits > 0 && req.nkeys == 0 {
        host.dirty_keys()?;
    }
    Ok(())
}

/// Loads the pairs the edited members belong to; returns the edits left.
fn load_edit_pairs<H: ScopeOpenHost>(host: &mut H, edits: u32) -> Step<u32, H::Error> {
    if !host.take_edits() {
        host.object_pairs()?;
        return Ok(edits);
    }
    let limit = c"pair edit limit exceeded";
    let Some((n, all_stored)) = host.translate_stored()? else {
        return refuse(limit);
    };
    if all_stored {
        if n > 0 {
            host.object_pairs()?;
        }
        return Ok(n);
    }
    host.probe_pairs()?;
    match host.translate_transient()? {
        Some(n) => Ok(n),
        None => refuse(limit),
    }
}

/// The queried keys hold the same members as in the summary: the journal named
/// members of other keys whose tags collide with theirs.
fn keys_unmoved<H: ScopeOpenHost>(host: &mut H, nkeys: u32) -> Result<bool, H::Error> {
    for key in 0..nkeys {
        if !host.key_unmoved(key)? {
            return Ok(false);
        }
    }
    Ok(nkeys > 0)
}
