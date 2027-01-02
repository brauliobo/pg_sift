//! The tree of summaries of a preaggregate of the whole index. A node merges the summaries of a few parts or
//! nodes below it, so a refresh only makes the nodes above what it changed.
use super::super::distinct::SiftDictEnc;
use super::super::merge::{PartCodes, SiftPreaggMergeDictsC};
use super::super::payload::{Payload, PayloadSection, PayloadShape, next_generation, open_payload};
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::CPreaggMergePart;
use super::abi::CPreaggIndexSpec;
use super::delta_merge::{merge_parts, sift_preagg_contrib_patch_parts, sift_preagg_union_part_dicts};
use super::engine_v2::{sift_preagg_gran_read, sift_preagg_part_open};
use crate::c::sift_host_free;
use crate::f2::consts::{
    F2C_PV_CONTRIB_TREE_FINISH, F2C_PV_GLOBAL_MERGE, F2C_PV_MARK_GLOBAL_MEMBERS, F2C_PV_MERGE_OPENED_PARTS,
    SIFT_DERIVED_CONTRIB_NODE, SIFT_PSTREAM_ADDITIVE,
};
use crate::f2::preagg::common::{
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_PREAGG_PART, bms_is_member, f2c_phase_visit, host_alloc_array,
};
use crate::f2::preagg::part::sift_host_stat_add as sift_stat_add;
use crate::f2::preagg::pdl::preagg::sift_host_preagg_check_interrupts;
use crate::host::UncommittedGuard;
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedLedger, SiftDerivedRecord};
use crate::shared::{CPreaggGran, CPreaggPart, SiftPreaggGroupHdr};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_f2_derived::record::{SIFT_DERIVED_CONTRIB_GEN_BASE, SIFT_DERIVED_GLOBAL_GEN, is_synthetic_gen};
use sift_f2_preagg::contrib_tree::{
    ContribChild, ContribKeyBound, ContribLevelBuckets, ContribNodeStrategy, PriorNode, SIFT_CONTRIB_FANOUT,
    SerializeContribSecArgs, contrib_children_hash, contrib_node_within_budget, contrib_sec_len,
    decode_contrib_children, plan_contrib_node_diff, prev_node_matches_bucket, record_mergeable, serialize_contrib_sec,
};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt::PgMemCtx;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_col::host::types::CSiftPart;
use sift_pg_core::sys::runtime::spool::RecordSpool;
use sift_pg_f2_storage::storage::part::base::api::part_section;

const LEVELS: usize = 5;
use super::super::range_finish_api::GLOBAL_ROLLUP_INPUTS;
#[cfg(feature = "testing")]
unsafe extern "C" {
    pub static mut sift_test_fail_contrib_level: c_int;
    static mut sift_merge_width: u64;
}

/// A part or a node of a level, and what the node above it says about it.
#[derive(Copy, Clone)]
struct ContributionNode {
    record: SiftDerivedRecord,
    child: ContribChild,
}

impl ContributionNode {
    /// The node over `sources`, whose record names it and its part.
    fn new(
        record: SiftDerivedRecord,
        sources: (u64, u64),
        stream_caps: u32,
        keys: (ContribKeyBound, ContribKeyBound),
    ) -> Self {
        let child = ContribChild {
            logical_id: record.link.src_gen,
            derived_gen: record.link.derived_gen,
            src_gen_lo: sources.0,
            src_gen_hi: sources.1,
            block_ref: record.part.header_blk,
            stream_caps,
            key_lo: keys.0,
            key_hi: keys.1,
        };
        Self { record, child }
    }
}

/// Where a node is in the tree.
#[derive(Copy, Clone)]
struct ContribPlace {
    level: u32,
    ordinal: u32,
    is_root: bool,
}

impl ContribPlace {
    const fn id(self) -> u64 {
        if self.is_root {
            SIFT_DERIVED_GLOBAL_GEN
        } else {
            SIFT_DERIVED_CONTRIB_GEN_BASE | (self.level as u64) << 32 | self.ordinal as u64
        }
    }
}

const fn is_node(record: &SiftDerivedRecord) -> bool {
    record.link.flags & SIFT_DERIVED_CONTRIB_NODE != 0
}

const fn level_of(record: &SiftDerivedRecord) -> usize {
    (record.link.src_ndead >> 16) as usize
}

fn sources_of(nodes: &[ContributionNode]) -> (u64, u64) {
    let ends = (nodes.first(), nodes.last());
    (ends.0.map_or(0, |node| node.child.src_gen_lo), ends.1.map_or(0, |node| node.child.src_gen_hi))
}

/// Whether the published node is still the one over `children`.
fn is_current(node: &SiftDerivedRecord, children: &[ContribChild]) -> bool {
    let [lo, hi] = [node.lookup_stamp[0].lineage, node.lookup_stamp[1].lineage];
    is_node(node) && prev_node_matches_bucket(node.link.src_ndead & 0xffff, lo, hi, node.link.src_dv_gen, children)
}

/// The published nodes by level. The root is also in its level when it is alone there.
#[derive(Default)]
struct PublishedContrib {
    levels: [Vec<SiftDerivedRecord>; LEVELS + 1],
    root: Option<SiftDerivedRecord>,
}

impl PublishedContrib {
    fn read(ledger: &SiftDerivedLedger) -> Result<Self, SiftError> {
        let mut published = Self::default();
        for at in ledger.lower(SIFT_DERIVED_CONTRIB_GEN_BASE)?..ledger.len() {
            let record = ledger.record(at)?;
            if !is_node(&record) {
                continue;
            }
            let level = published.levels.get_mut(level_of(&record)).filter(|_| level_of(&record) > 0);
            let is_root = record.link.src_gen == SIFT_DERIVED_GLOBAL_GEN;
            if is_root {
                published.root = Some(record);
            }
            if let Some(level) = level.filter(|level| !is_root || level.is_empty()) {
                level.push(record);
            }
        }
        Ok(published)
    }
}

crate::scope::store::pg::pg_safe_fns! {
    count_inputs(n: usize) => {
sift_stat_add(GLOBAL_ROLLUP_INPUTS, n as i64);
    #[cfg(feature = "testing")]
    // SAFETY: a counter of this backend.
    {
        sift_preagg_refresh_stats.contrib_children_merged += n as i64;
    }
    };
}

/// The nodes that a refresh makes, and their blocks until the build takes them.
struct TreeBuild<'a> {
    index: &'a HostRel,
    spec: &'a CPreaggIndexSpec,
    previous: Option<&'a SiftDerivedLedger>,
    budget: u64,
    blocks: UncommittedGuard,
}

impl TreeBuild<'_> {
    /// Makes the tree over `leaves`. Returns its nodes, and for each whether it was published before, or `None`
    /// if there is no such tree.
    ///
    /// # Safety
    /// The leaves are payloads of the index.
    fn nodes(&mut self, leaves: &[SiftDerivedRecord]) -> Result<Option<Vec<(SiftDerivedRecord, bool)>>, SiftError> {
        let published = self.previous.map_or_else(|| Ok(PublishedContrib::default()), PublishedContrib::read)?;
        let stream_caps = self.spec.stream_caps.summary_flags | SIFT_PSTREAM_ADDITIVE;
        let leaf = |leaf: &SiftDerivedRecord| {
            ContributionNode::new(*leaf, (leaf.link.src_gen, leaf.link.src_gen), stream_caps, Default::default())
        };
        let (mut below, mut made): (Vec<_>, _) = (leaves.iter().map(leaf).collect(), Vec::new());
        for (level, prior) in published.levels.iter().enumerate().skip(1) {
            let bounds: Vec<_> = below.iter().map(|node| (node.child.src_gen_lo, node.child.src_gen_hi)).collect();
            let fences: Vec<_> = prior.iter().map(|record| record.lookup_stamp[1].lineage).collect();
            let has_root = published.root.is_some_and(|root| level_of(&root) == level);
            let buckets = ContribLevelBuckets::new(&bounds, &fences, has_root);
            let is_root = buckets.clone().count() == 1;
            let mut nodes = Vec::new();
            for (ordinal, bucket) in buckets.enumerate() {
                let sources = &below[bucket.start..bucket.start + bucket.len];
                let prior = match bucket.prior {
                    PriorNode::None => None,
                    PriorNode::Root => published.root.as_ref(),
                    PriorNode::At(at) => Some(&prior[at]),
                };
                guard(|| sift_host_preagg_check_interrupts())?;
                let place = ContribPlace { level: level as u32, ordinal: ordinal as u32, is_root };
                let children: Vec<_> = sources.iter().map(|node| node.child).collect();
                let kept = prior.filter(|prior| is_current(prior, &children));
                let node = if let Some(kept) = kept {
                    let mut record = *kept;
                    record.link.src_gen = place.id();
                    ContributionNode::new(record, sources_of(sources), record.granule, Default::default())
                } else {
                    // SAFETY: the caller upholds the same contract.
                    let Some(node) = (self.node(place, sources, &children, prior))? else {
                        return Ok(None);
                    };
                    node
                };
                made.push((node.record, kept.is_some()));
                nodes.push(node);
            }
            if is_root {
                return Ok(Some(made));
            }
            below = nodes;
        }
        Ok(None)
    }

    /// Makes and writes the node over `sources`. Returns `None` if they cannot be merged within the budget.
    fn node(
        &mut self,
        place: ContribPlace,
        sources: &[ContributionNode],
        children: &[ContribChild],
        prior: Option<&SiftDerivedRecord>,
    ) -> Result<Option<ContributionNode>, SiftError> {
        f2c_phase_visit(F2C_PV_MERGE_OPENED_PARTS);
        #[cfg(feature = "testing")]
        // SAFETY: a setting of this backend.
        if unsafe { sift_test_fail_contrib_level > 0 && place.level >= sift_test_fail_contrib_level as u32 } {
            return Ok(None);
        }
        // SAFETY: the current context outlives this one, and the record keeps nothing in it.
        unsafe {
            let context = PgMemCtx::small(McxtRef::from_raw(ptr::null_mut()), c"sift contrib node build")?;
            context.mcxt().switch(|| {
                let updated = match prior.zip(self.previous) {
                    Some((prior, previous)) => self.update(prior, previous, sources, children)?,
                    None => None,
                };
                let payload = if updated.is_some() { updated } else { self.rebuild(sources)? };
                payload.map(|payload| self.write(place, payload, sources, children)).transpose()
            })
        }
    }

    /// The payload of `prior` once it has the `children` of now, if that is less work than to merge them all.
    fn update<'p>(
        &self,
        prior: &SiftDerivedRecord,
        previous: &SiftDerivedLedger,
        sources: &[ContributionNode],
        children: &[ContribChild],
    ) -> Result<Option<Payload<'p>>, SiftError> {
        // SAFETY: the records are payloads of the index, and the caller keeps the current context.
        unsafe {
            let part = open_payload(self.index, &prior.part)?;
            let section = part_section(self.index, &*part, SiftSectionTag::SecPreaggContrib as u16)?;
            let (known, nknown) = section.and_then(decode_contrib_children).unwrap_or_default();
            let known = &known[..nknown];
            let open = |at: usize| open_payload(self.index, &sources[at].record.part);
            let stream_caps = self.spec.stream_caps.summary_flags | SIFT_PSTREAM_ADDITIVE;
            match plan_contrib_node_diff(known, children, stream_caps) {
                ContribNodeStrategy::FullRebuild => Ok(None),
                ContribNodeStrategy::AppendMerge { added } => {
                    let parts: Vec<_> =
                        core::iter::once(Ok(part)).chain(added.iter().map(open)).collect::<Result<_, _>>()?;
                    self.merge(&parts)
                }
                ContribNodeStrategy::RetractPatch { retired, added } => {
                    let mut left = Vec::with_capacity(retired.len());
                    for child in retired.iter().map(|at| &known[at]) {
                        match previous.find(child.logical_id)? {
                            Some((_, record)) if record.link.derived_gen == child.derived_gen => {
                                left.push(open_payload(self.index, &record.part)?);
                            }
                            _ => return Ok(None),
                        }
                    }
                    let added: Vec<_> = added.iter().map(open).collect::<Result<_, _>>()?;
                    let index = self.index.as_ptr();
                    let patched = guard(|| sift_preagg_contrib_patch_parts(&*index, part, &left, &added))?;
                    let Some(patched) = patched else {
                        return Ok(None);
                    };
                    count_inputs(left.len() + added.len());
                    let mut payload = Payload::new(PayloadSection::new(SiftSectionTag::SecPreagg, patched));
                    payload.push_copy(self.index, &*part, SiftSectionTag::SecDicts)?;
                    Ok(Some(payload))
                }
            }
        }
    }

    /// The payload of all `sources` together.
    fn rebuild<'p>(&self, sources: &[ContributionNode]) -> Result<Option<Payload<'p>>, SiftError> {
        let sizes: Vec<_> = sources.iter().map(|node| node.record.part.nbytes).collect();
        let fixed = size_of::<PartCodes>()
            + size_of::<CPreaggMergePart>()
            + size_of::<CPreaggPart>()
            + 256
            + self.spec.plan.ncols as usize * size_of::<*const u32>();
        if !contrib_node_within_budget(self.budget, &sizes, fixed as u64, BLCKSZ as u64) {
            return Ok(None);
        }
        // SAFETY: as in `update`. The counter is of this backend.
        unsafe {
            #[cfg(feature = "testing")]
            {
                sift_merge_width = sift_merge_width.max(sources.len() as u64);
            }
            let open = |node: &ContributionNode| open_payload(self.index, &node.record.part);
            self.merge(&sources.iter().map(open).collect::<Result<Vec<_>, _>>()?)
        }
    }

    unsafe fn merge<'p>(&self, parts: &[*const CSiftPart]) -> Result<Option<Payload<'p>>, SiftError> {
        // SAFETY: the parts are open, and the caller keeps the current context.
        unsafe {
            let Some((section, dicts)) = guard(|| self.merged_section(parts))? else {
                return Ok(None);
            };
            count_inputs(parts.len());
            let mut payload = Payload::new(PayloadSection::new(SiftSectionTag::SecPreagg, section));
            payload.push_dicts(dicts, self.spec.plan.ncols, 0)?;
            Ok(Some(payload))
        }
    }

    /// Merges the summaries of `parts` under dictionaries that have the values of all of them.
    unsafe fn merged_section<'p>(&self, parts: &[*const CSiftPart]) -> Option<(&'p [u8], *const *const SiftDictEnc)> {
        let (index, n, ncols) = (self.index.as_ptr(), parts.len(), self.spec.plan.ncols);
        // SAFETY: the parts are open, and each array has room for all of them or for all columns.
        unsafe {
            let codes = host_alloc_array::<PartCodes>(n, false);
            let inputs = host_alloc_array::<CPreaggMergePart>(n, false);
            let dicts = host_alloc_array::<*mut SiftDictEnc>(ncols.max(1) as usize, true);
            for (at, &part) in parts.iter().enumerate() {
                let summary = sift_preagg_part_open(index, part);
                if summary.is_null() {
                    return None;
                }
                let base = host_alloc_array::<*const u32>(ncols.max(0) as usize, true);
                codes.add(at).write(PartCodes { base, derived: [ptr::null(); 2] });
                inputs.add(at).write(CPreaggMergePart::whole(index, summary, codes.add(at)));
            }
            for leaf in sift_pg_base::pg::ast::bms_iter(self.spec.dict_leaves.cast()) {
                let mut of_part = [ptr::null::<u32>(); SIFT_CONTRIB_FANOUT + 1];
                let is_image = bms_is_member(leaf, self.spec.image_leaves.cast());
                let dict = dicts.add(leaf as usize);
                if !sift_preagg_union_part_dicts(
                    index.cast::<sift_abi::HostRel>().as_ref(),
                    leaf,
                    parts.as_ptr(),
                    n as c_int,
                    is_image,
                    dict,
                    of_part.as_mut_ptr(),
                ) {
                    return None;
                }
                for (at, &of_part) in of_part[..n].iter().enumerate() {
                    *(*codes.add(at)).base.add(leaf as usize) = of_part;
                }
            }
            let dicts = dicts.cast_const().cast();
            let known = SiftPreaggMergeDictsC { base: dicts, derived: ptr::null(), ncols, nderived: 0 };
            let section = merge_parts(opt_slice(inputs, n), SIFT_PREAGG_PART as i32, Some(&known))?;
            Some((section, dicts))
        }
    }

    fn write(
        &mut self,
        place: ContribPlace,
        payload: Payload<'_>,
        sources: &[ContributionNode],
        children: &[ContribChild],
    ) -> Result<ContributionNode, SiftError> {
        let (plan, caps) = (&self.spec.plan, &self.spec.stream_caps);
        let stream_caps = caps.summary_flags | SIFT_PSTREAM_ADDITIVE;
        let part_gen = next_generation(self.index)?;
        let mut contrib = vec![0; contrib_sec_len(children.len())];
        serialize_contrib_sec(
            SerializeContribSecArgs {
                level: place.level,
                logical_id: place.id(),
                derived_gen: part_gen,
                block_ref: INVALID_BLOCK_NUMBER,
                nbytes: 0,
                ncubes: plan.ncubes as u32,
                nmeasures: u32::from(plan.cube[0].nmeasures),
                cube_mask: 1u32.checked_shl(plan.ncubes as u32).map_or(u32::MAX, |bit| bit - 1),
                stream_caps,
                meas_caps: &caps.meas_flags,
                key_lo: &ContribKeyBound::default(),
                key_hi: &ContribKeyBound::default(),
                children,
            },
            &mut contrib,
        );
        let mut payload: Payload<'_> = payload;
        payload.push(PayloadSection::new(SiftSectionTag::SecPreaggContrib, &contrib));
        let rows = sources.iter().map(|node| node.record.part.nrows).sum();
        let shape = PayloadShape { level: 1, ncols: plan.ncols, rows, ngranules: 1, granule_rows: 0 };
        let mut record = SiftDerivedRecord::default();
        payload.write_as(self.index, part_gen, shape, &mut record, &mut self.blocks)?;
        record.link.src_gen = place.id();
        record.link.src_dv_gen = contrib_children_hash(children);
        record.link.src_ndead = place.level << 16 | children.len() as u32;
        record.link.flags = SIFT_DERIVED_CONTRIB_NODE;
        record.granule = stream_caps;
        let covered = sources_of(sources);
        (record.lookup_stamp[0].lineage, record.lookup_stamp[1].lineage) = covered;
        // SAFETY: the payload was just written.
        let keys = unsafe {
            let part = open_payload(self.index, &record.part)?;
            guard(|| key_bounds(&*self.index.as_ptr(), &*part))?
        };
        Ok(ContributionNode::new(record, covered, stream_caps, keys))
    }
}

crate::scope::store::pg::pg_safe_fns! {
    /// Lowest and highest group keys of a part, or empty bounds if it has no groups.
    key_bounds(index: &HostRel, part: &CSiftPart) -> (ContribKeyBound, ContribKeyBound) => {
// SAFETY: the caller passes an open part, and the cells of a granule have their number.
    {
        let Some(summary) = sift_preagg_part_open(index.as_ptr(), part).as_ref() else {
            return Default::default();
        };
        if summary.hdr.ncubes < 1 || summary.hdr.ngranules < 1 {
            return Default::default();
        }
        let mut granule = CPreaggGran::default();
        sift_preagg_gran_read(index.as_ptr(), summary, 0, 0, &mut granule);
        if granule.ncells == 0 {
            sift_pg_base::guard::free_opt(granule.cells);
            return Default::default();
        }
        let cube = &summary.cube[0];
        let bound = |cell: u32| {
            let group = &*granule.cells.byte_add(cell as usize * cube.cell_size()).cast::<SiftPreaggGroupHdr>();
            let (dim_null_mask, ndims) = (u32::from(group.dim_null_mask), u32::from(cube.ndims));
            ContribKeyBound { dim_null_mask, ndims, keys: group.keys }
        };
        let bounds = (bound(0), bound(granule.ncells as u32 - 1));
        sift_host_free(granule.cells);
        bounds
    }
    };
}

crate::scope::store::pg::pg_safe_fns! {
    /// Marks the records of the build that the summary of the whole index has in it, or none of them.
    pub(crate) mark_global_members(build: &mut SiftDerivedBuild<'_>, is_written: bool, skip_synthetic: bool,) -> Result<(), SiftError> => {
f2c_phase_visit(F2C_PV_MARK_GLOBAL_MEMBERS);
    let mark = |record: &mut SiftDerivedRecord| {
        let link = &mut record.link;
        link.flags &= !SIFT_DERIVED_GLOBAL_MEMBER;
        let is_source = !skip_synthetic || !is_synthetic_gen(link.src_gen);
        if is_written && is_source && record_mergeable(link.derived_gen, link.flags) {
            link.flags |= SIFT_DERIVED_GLOBAL_MEMBER;
        }
    };
    let Some(records) = build.ledger.output.records else {
        // SAFETY: the build owns its records.
        { build.ledger.records.as_mut_slice() }.iter_mut().for_each(mark);
        return Ok(());
    };
    // SAFETY: the spool lives for the rest of the build.
    let updated = RecordSpool::begin((build.budget / 16) as usize)?;
    records.rewind()?;
    for _ in 0..build.ledger.len() {
        let mut record = records.read()?;
        mark(&mut record);
        updated.push(&record)?;
    }
    // SAFETY: the old spool is replaced immediately.
    { records.close() };
    build.ledger.output.records = Some(updated);
    Ok(())
    };
}

crate::scope::store::pg::pg_safe_fns! {
    /// Appends the tree of summaries over the parts of a refreshed index. Returns `false` if it has none.
    ///
    /// # Safety
    /// The index is open, and both ledgers are its own.
    pub(crate) contrib_tree_finish(index: &HostRel, spec: &CPreaggIndexSpec, previous: Option<&SiftDerivedLedger>, build: &mut SiftDerivedBuild<'_>,) -> Result<bool, SiftError> => {
f2c_phase_visit(F2C_PV_CONTRIB_TREE_FINISH);
    let mut leaves = Vec::new();
    for at in 0..build.ledger.len() {
        let record = build.ledger.record(at)?;
        if !is_synthetic_gen(record.link.src_gen) && record_mergeable(record.link.derived_gen, record.link.flags) {
            leaves.push(record);
        }
    }
    if leaves.len() <= 1 {
        return Ok(false);
    }
    f2c_phase_visit(F2C_PV_GLOBAL_MERGE);
    // SAFETY: the current context outlives the tree.
    let blocks = UncommittedGuard::new(index);
    let mut tree = TreeBuild { index, spec, previous, budget: build.budget, blocks };
    // SAFETY: the caller upholds the same contract.
    let nodes = tree.nodes(&leaves);
    let Ok(Some(nodes)) = nodes else {
        tree.blocks.finish(false);
        #[cfg(feature = "testing")]
        if nodes.is_ok() {
            // SAFETY: a counter of this backend.
            { sift_preagg_refresh_stats.contrib_tree_fallbacks += 1 };
        }
        return nodes.map(|_| false);
    };
    build.guard.absorb(&mut tree.blocks)?;
    mark_global_members(build, true, true)?;
    for (record, is_carried) in &nodes {
        build.append(record, *is_carried)?;
    }
    Ok(true)
    };
}
