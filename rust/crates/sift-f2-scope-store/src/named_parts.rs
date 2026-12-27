//! Finds the parts a scope summary names among those of a plan, following the
//! compaction bridge from a retired part to its replacements.

use std::collections::{HashMap, HashSet};

/// Replacement generations followed before a retired part counts as missing.
pub(crate) const BRIDGE_MAX_HOPS: u32 = 4;

/// Where a named part was found.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PartSource {
    /// Part `index` of partition `partition` of the plan.
    Live { partition: u32, index: u32 },
    /// The retired part of a bridge record held by the host.
    Retired(u32),
}

/// What the bridge holds about a retired part.
#[derive(Clone, Debug, Default)]
pub struct BridgeRecord {
    pub handle: u32,
    pub part_id: u64,
    /// The inputs of the compaction that retired the part.
    pub old_gens: Vec<u64>,
    /// The outputs, each with the signature of the deletes it took over.
    pub new_gens: Vec<(u64, u64)>,
}

#[derive(Copy, Clone, Debug)]
pub struct PlanPartition {
    pub part_id: u64,
    pub nparts: u32,
    pub has_col_delta: bool,
}

pub trait NamedPartsHost {
    type Error;

    fn pin_bridge(&mut self) -> Result<(), Self::Error>;
    fn lookup(&mut self, part_gen: u64) -> Result<Option<BridgeRecord>, Self::Error>;
    /// Collects the deletes of `source` not covered by `sig`; `false` if unknown.
    fn deletes(&mut self, source: PartSource, part_id: u64, sig: u64) -> Result<bool, Self::Error>;
    fn mark_replacements(&mut self, new_gens: &[(u64, u64)]) -> Result<(), Self::Error>;
    fn is_replacement(&mut self, part_gen: u64) -> Result<bool, Self::Error>;
    fn mark_unnamed(
        &mut self,
        handle: u32,
        old: u32,
        part_id: u64,
        dead: Option<u32>,
    ) -> Result<(), Self::Error>;
    fn dead_len(&self) -> u32;
    /// Indexes the deletes collected since `from`.
    fn index_dead(&mut self, from: u32) -> Result<Option<u32>, Self::Error>;
    /// Whether the query can do without summary part `entry`.
    fn skippable(&mut self, entry: u32) -> Result<bool, Self::Error>;
    fn add(
        &mut self,
        entry: u32,
        source: PartSource,
        part_id: u64,
        dead: Option<u32>,
    ) -> Result<(), Self::Error>;
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct NamedPartsResult {
    /// Generation of a named part that could not be resolved, or 0.
    pub missing: u64,
    pub skipped: bool,
    pub bridged: bool,
}

struct Resolved {
    source: PartSource,
    part_id: u64,
    dead: Option<u32>,
}

struct Plan<'a> {
    partitions: &'a [PlanPartition],
    live: HashMap<u64, (u32, u32)>,
    part_ids: HashSet<u64>,
    named: HashSet<u64>,
}

impl<'a> Plan<'a> {
    fn new(partitions: &'a [PlanPartition], gens: &[u64], named: &[u64]) -> Self {
        let places = partitions
            .iter()
            .enumerate()
            .flat_map(|(k, p)| (0..p.nparts).map(move |j| (k as u32, j)));
        let mut live = HashMap::with_capacity(gens.len());
        for (&part_gen, place) in gens.iter().zip(places) {
            live.entry(part_gen).or_insert(place);
        }
        Self {
            partitions,
            live,
            part_ids: partitions.iter().map(|p| p.part_id).collect(),
            named: named.iter().copied().collect(),
        }
    }

    fn live_part(&self, part_gen: u64) -> Option<(PartSource, PlanPartition)> {
        self.live.get(&part_gen).map(|&(partition, index)| {
            let source = PartSource::Live { partition, index };
            (source, self.partitions[partition as usize])
        })
    }

    /// Resolves a replacement output, at `hop` compactions after the named part;
    /// returns the partition of the last part reached.
    fn descendant<H: NamedPartsHost>(
        &self,
        host: &mut H,
        part_gen: u64,
        sig: u64,
        hop: u32,
    ) -> Result<Option<u64>, H::Error> {
        if let Some((source, p)) = self.live_part(part_gen) {
            let usable = !p.has_col_delta && host.deletes(source, p.part_id, sig)?;
            return Ok(usable.then_some(p.part_id));
        }
        let Some(record) = self.lookup(host, part_gen, hop)? else {
            return Ok(None);
        };
        let source = PartSource::Retired(record.handle);
        if !host.deletes(source, record.part_id, sig)? {
            return Ok(None);
        }
        Ok(self.follow(host, &record, hop)?.map(|r| r.part_id))
    }

    fn lookup<H: NamedPartsHost>(
        &self,
        host: &mut H,
        part_gen: u64,
        hop: u32,
    ) -> Result<Option<BridgeRecord>, H::Error> {
        if hop == BRIDGE_MAX_HOPS {
            return Ok(None);
        }
        host.lookup(part_gen)
    }

    /// Checks that every output of the record's compaction can be served and
    /// marks its inputs the summary does not name.
    fn follow<H: NamedPartsHost>(
        &self,
        host: &mut H,
        record: &BridgeRecord,
        hop: u32,
    ) -> Result<Option<Resolved>, H::Error> {
        if record.old_gens.iter().any(|g| self.live.contains_key(g)) {
            return Ok(None);
        }
        host.mark_replacements(&record.new_gens)?;
        let from = host.dead_len();
        let mut part_id = record.part_id;
        for &(part_gen, sig) in &record.new_gens {
            match self.descendant(host, part_gen, sig, hop + 1)? {
                Some(id) => part_id = id,
                None => return Ok(None),
            }
        }
        let dead = host.index_dead(from)?;
        for (old, part_gen) in record.old_gens.iter().enumerate() {
            if !self.named.contains(part_gen) && !host.is_replacement(*part_gen)? {
                host.mark_unnamed(record.handle, old as u32, part_id, dead)?;
            }
        }
        Ok(self.part_ids.contains(&part_id).then_some(Resolved {
            source: PartSource::Retired(record.handle),
            part_id,
            dead,
        }))
    }
}

/// Adds the parts `named` by the summary to the read; `gens` lists the parts of
/// the plan's partitions in order.
pub fn resolve_named_parts<H: NamedPartsHost>(
    host: &mut H,
    partitions: &[PlanPartition],
    gens: &[u64],
    named: &[u64],
) -> Result<NamedPartsResult, H::Error> {
    let plan = Plan::new(partitions, gens, named);
    let mut out = NamedPartsResult::default();
    let mut pinned = false;
    for (entry, &part_gen) in named.iter().enumerate().filter(|(_, g)| **g != 0) {
        let entry = entry as u32;
        if let Some((source, p)) = plan.live_part(part_gen) {
            host.add(entry, source, p.part_id, None)?;
            continue;
        }
        if !pinned {
            host.pin_bridge()?;
            pinned = true;
        }
        let resolved = match plan.lookup(host, part_gen, 0)? {
            Some(record) => plan.follow(host, &record, 0)?,
            None => None,
        };
        match resolved {
            Some(r) => host.add(entry, r.source, r.part_id, r.dead)?,
            None if host.skippable(entry)? => out.skipped = true,
            None => {
                out.missing = part_gen;
                break;
            }
        }
    }
    out.bridged = out.missing == 0 && pinned;
    Ok(out)
}
