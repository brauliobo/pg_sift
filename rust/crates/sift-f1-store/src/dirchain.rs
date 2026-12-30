#![forbid(unsafe_code)]

//! The segment directory: a flat page, or a root whose references lead through interior pages to leaves.

use crate::wire::{
    SIFT_CHAIN_LEAF_CAP, SIFT_CHAIN_LEAF_HDR_SIZE, SIFT_CHAIN_REF_SIZE, SIFT_CHAIN_ROOT_HDR_SIZE, SIFT_DIR_WIDE_MAX,
    SIFT_SEG_ENTRY_SIZE, SiftPageType,
};
use core::mem::offset_of;
use core::ops::Range;
use sift_abi::bytes::{u16_at, u32_at, u64_at};
use sift_abi::engine::CSiftSegEntry;
use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_PAGE_PAYLOAD};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

pub const SIFT_CHAIN_LEVELS_MAX: u32 = 2;
/// Directory flag: the page holds the block of a root instead of the entries.
pub const SIFT_DIR_CHAINED: u16 = 0x0001;
const DIR_HDR_BYTES: usize = 8;

/// A run of entries of one partition in a leaf, or the leaves below an interior page.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ChainRef {
    pub blk: u32,
    pub n: u16,
    pub at: u16,
    pub generation: u64,
    pub lineage: u64,
    pub lo: [u8; SIFT_BOUND_BYTES],
}
const _: () = assert!(size_of::<ChainRef>() == SIFT_CHAIN_REF_SIZE);
const _: () = assert!(offset_of!(ChainRef, blk) == 0);
const _: () = assert!(offset_of!(ChainRef, n) == 4);
const _: () = assert!(offset_of!(ChainRef, generation) == 8);
const _: () = assert!(offset_of!(ChainRef, lineage) == 16);
const _: () = assert!(offset_of!(ChainRef, lo) == 24);

impl ChainRef {
    fn parse(raw: &[u8]) -> Self {
        let mut lo = [0; SIFT_BOUND_BYTES];
        lo.copy_from_slice(&raw[24..24 + SIFT_BOUND_BYTES]);
        Self {
            blk: u32_at(raw, 0),
            n: u16_at(raw, 4),
            at: u16_at(raw, 6),
            generation: u64_at(raw, 8),
            lineage: u64_at(raw, 16),
            lo,
        }
    }

    fn starts_at_zero(&self) -> bool {
        self.lo.iter().all(|&b| b == 0)
    }
}

/// An interior page and the position of its first reference among all references read.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DirInner {
    pub r: ChainRef,
    pub leaf0: u32,
    pub _pad: u32,
}
const _: () = assert!(size_of::<DirInner>() == 72);

pub fn parse_seg_entry(raw: &[u8]) -> CSiftSegEntry {
    CSiftSegEntry {
        generation: u64_at(raw, 0),
        kind: raw[8],
        format: raw[9],
        flags: u16_at(raw, 10),
        header_blk: u32_at(raw, 12),
        sb_lo: u32_at(raw, 16),
        sb_hi: u32_at(raw, 20),
        reserved: u32_at(raw, 24),
        pad: u32_at(raw, 28),
        ndocs: u64_at(raw, 32),
        sum_dl: u64_at(raw, 40),
        bytes: u64_at(raw, 48),
    }
}

fn parse_seg_entries(raw: &[u8], at: usize, n: usize) -> impl Iterator<Item = CSiftSegEntry> {
    let entries = &raw[at * SIFT_SEG_ENTRY_SIZE..(at + n) * SIFT_SEG_ENTRY_SIZE];
    entries.chunks_exact(SIFT_SEG_ENTRY_SIZE).map(parse_seg_entry)
}

/// The pages a directory root leads to.
pub trait ChainPages {
    /// Copies the payload of a page of this type and generation; returns its bytes in use.
    fn page(
        &mut self,
        blk: u32,
        ptype: SiftPageType,
        generation: u64,
        dst: &mut [u8; SIFT_PAGE_PAYLOAD],
    ) -> Result<usize, SiftError>;
    fn corrupt(&self, detail: String) -> SiftError;
}

/// Picks the references that a key range needs, from references in the order of their partitions.
pub type KeySpan<'a> = &'a dyn Fn(&[ChainRef]) -> Result<Range<usize>, SiftError>;

/// Everything read from a directory root: the entries, and where they came from.
#[derive(Clone, Debug, Default)]
pub struct Chain {
    pub segs: Vec<CSiftSegEntry>,
    /// Entries of the whole directory; more than `segs` when a key range left some out.
    pub nall: u32,
    pub inner: Vec<DirInner>,
    pub leaves: Vec<ChainRef>,
    pub blocks: Vec<u32>,
}

struct RefPage {
    refs: Vec<ChainRef>,
    nsegs: u32,
    level: u32,
}

struct ChainReader<'a, P> {
    pages: &'a mut P,
    root: u32,
    root_cap: u32,
    keys: Option<KeySpan<'a>>,
    chain: Chain,
}

impl<P: ChainPages> ChainReader<'_, P> {
    fn fail<T>(&self, detail: String) -> Result<T, SiftError> {
        Err(self.pages.corrupt(detail))
    }

    /// References of one page; `level` is what the page above says, unknown for the root.
    fn ref_page(&mut self, blk: u32, generation: u64, level: Option<u32>) -> Result<RefPage, SiftError> {
        let mut page = [0; SIFT_PAGE_PAYLOAD];
        let used = self.pages.page(blk, SiftPageType::DirRoot, generation, &mut page)?;
        let (nrefs, nsegs, found) = (u32_at(&page, 0), u32_at(&page, 4), u32_at(&page, 8));
        if level.is_none() && !(1..=SIFT_CHAIN_LEVELS_MAX).contains(&found) {
            return self.fail(format!(
                "Directory root {blk} is of level {found}, this build reads up to level {SIFT_CHAIN_LEVELS_MAX}."
            ));
        }
        let want = level.unwrap_or(found);
        let empty_ok = level.is_none() && found == 1;
        if found != want
            || (nrefs == 0 && !empty_ok)
            || nrefs > self.root_cap
            || nsegs as usize > SIFT_DIR_WIDE_MAX
            || used != SIFT_CHAIN_ROOT_HDR_SIZE + nrefs as usize * SIFT_CHAIN_REF_SIZE
        {
            return self.fail(format!(
                "Directory page {blk} is of level {found} and holds {nrefs} references and {nsegs} entries in {used} bytes, this build reads level {want}."
            ));
        }
        let refs = page[SIFT_CHAIN_ROOT_HDR_SIZE..used].chunks_exact(SIFT_CHAIN_REF_SIZE);
        Ok(RefPage { refs: refs.map(ChainRef::parse).collect(), nsegs, level: found })
    }

    /// References to read: the first `always` ones, and those of the rest that the keys need.
    fn wanted(&self, refs: &[ChainRef], always: usize) -> Result<Range<usize>, SiftError> {
        match self.keys {
            Some(keys) if refs.len() > always => {
                let span = keys(&refs[always..])?;
                Ok(always + span.start..always + span.end)
            }
            _ => Ok(always..refs.len()),
        }
    }

    fn interior(&mut self, i: usize, r: &ChainRef) -> Result<Vec<ChainRef>, SiftError> {
        let (root, blk, n) = (self.root, r.blk, r.n);
        if r.lineage != 0 {
            let lineage = r.lineage;
            return self.fail(format!("Directory interior reference {i} of root {root} has the lineage {lineage}."));
        }
        let page = self.ref_page(blk, r.generation, Some(1))?;
        if page.nsegs != u32::from(n) || page.refs[0].lo != r.lo {
            return self.fail(format!(
                "Directory interior page {blk} holds {} entries from another bound, its root says {n}.",
                page.nsegs
            ));
        }
        if let Some(i) = page.refs.iter().position(|r| r.n == 0) {
            return self.fail(format!("Directory interior page {blk} has an empty reference {i}."));
        }
        let below: u64 = page.refs.iter().map(|r| u64::from(r.n)).sum();
        if below != u64::from(n) {
            return self.fail(format!("Directory interior page {blk} says {n} entries, its leaves hold {below}."));
        }
        Ok(page.refs)
    }

    /// References to leaves, through the interior pages of a root of level 2.
    fn leaf_refs(&mut self, top: RefPage) -> Result<Vec<ChainRef>, SiftError> {
        if top.level == 1 {
            return Ok(top.refs);
        }
        let (root, nsegs) = (self.root, top.nsegs);
        let sum: u64 = top.refs.iter().map(|r| u64::from(r.n)).sum();
        if sum != u64::from(nsegs) {
            return self.fail(format!("Directory root {root} says {nsegs} entries, its interior pages hold {sum}."));
        }
        let cap = nsegs.min((top.refs.len() as u32).saturating_mul(self.root_cap)).max(1) as usize;
        let always = top.refs.iter().take_while(|r| r.starts_at_zero()).count();
        let wanted = self.wanted(&top.refs, always)?;
        let mut refs = Vec::with_capacity(cap);
        for (i, r) in top.refs.iter().enumerate().filter(|(i, _)| *i < always || wanted.contains(i)) {
            let below = self.interior(i, r)?;
            if refs.len() + below.len() > cap {
                let (blk, n) = (r.blk, below.len());
                return self.fail(format!(
                    "Directory interior page {blk} adds {n} references past the {cap} its root allows."
                ));
            }
            self.chain.inner.push(DirInner { r: *r, leaf0: refs.len() as u32, _pad: 0 });
            self.chain.blocks.push(r.blk);
            refs.extend(below);
        }
        Ok(refs)
    }

    fn check_order(&self, r: &ChainRef) -> Result<(), SiftError> {
        let (i, root, last) = (self.chain.leaves.len(), self.root, self.chain.leaves.last());
        let (n, nsegs) = (r.n, self.chain.nall);
        if n == 0 || usize::from(n) > SIFT_CHAIN_LEAF_CAP || self.chain.segs.len() + usize::from(n) > nsegs as usize {
            return self.fail(format!("Directory reference {i} of root {root} holds {n} of the {nsegs} entries."));
        }
        let after = last.is_none_or(|last| match (last.lineage, r.lineage) {
            (0, _) => true,
            (_, 0) => false,
            _ => last.lo <= r.lo,
        });
        if after && (r.lineage != 0 || r.starts_at_zero()) {
            return Ok(());
        }
        let lineage = r.lineage;
        self.fail(format!(
            "Directory reference {i} of root {root} breaks the order of its partitions (lineage {lineage})."
        ))
    }

    fn leaves(&mut self, refs: &[ChainRef]) -> Result<(), SiftError> {
        let (root, whole) = (self.root, self.keys.is_none());
        let always = refs.iter().take_while(|r| r.lineage == 0).count();
        let wanted = self.wanted(refs, always)?;
        let mut page = [0; SIFT_PAGE_PAYLOAD];
        let (mut blk, mut held, mut end) = (INVALID_BLOCK_NUMBER, 0, 0);
        for (i, r) in refs.iter().enumerate().filter(|(i, _)| *i < always || wanted.contains(i)) {
            self.check_order(r)?;
            let (at, n) = (usize::from(r.at), usize::from(r.n));
            if blk != r.blk {
                let used = self.pages.page(r.blk, SiftPageType::DirLeaf, r.generation, &mut page)?;
                (blk, held) = (r.blk, u32_at(&page, 0) as usize);
                if used != SIFT_CHAIN_LEAF_HDR_SIZE + held * SIFT_SEG_ENTRY_SIZE {
                    return self.fail(format!("Directory leaf {blk} holds {held} entries in {used} bytes."));
                }
                self.chain.blocks.push(blk);
                end = if whole { 0 } else { at };
            }
            if (whole && at != end) || at < end || at + n > held {
                return self.fail(format!(
                    "Directory leaf {blk} of root {root} holds {held} entries, a reference takes {n} from {at}."
                ));
            }
            self.chain.segs.extend(parse_seg_entries(&page[SIFT_CHAIN_LEAF_HDR_SIZE..], at, n));
            self.chain.leaves.push(*r);
            end = at + n;
            if whole && refs.get(i + 1).is_none_or(|next| next.blk != blk) && end != held {
                return self.fail(format!("Directory leaf {blk} holds {held} entries, its references take {end}."));
            }
        }
        Ok(())
    }

    fn check_partitions(&self) -> Result<(), SiftError> {
        let root = self.root;
        let mut ids: Vec<u64> = self.chain.leaves.iter().map(|r| r.lineage).filter(|&id| id != 0).collect();
        ids.sort_unstable();
        if let Some(twice) = ids.windows(2).find(|w| w[0] == w[1]) {
            return self.fail(format!("Directory root {root} lists the partition {} twice.", twice[0]));
        }
        let (nsegs, held) = (self.chain.nall, self.chain.segs.len());
        if self.keys.is_none() && held != nsegs as usize {
            return self.fail(format!("Directory root {root} says {nsegs} entries, its leaves hold {held}."));
        }
        Ok(())
    }
}

/// Reads the directory below `root`. `root_cap` is the number of references a page may hold, `keys` leaves
/// out the partitions outside a key range.
pub fn read_chain<P: ChainPages>(
    pages: &mut P,
    root: u32,
    version: u64,
    root_cap: u32,
    keys: Option<KeySpan<'_>>,
) -> Result<Chain, SiftError> {
    let mut reader = ChainReader { pages, root, root_cap, keys, chain: Chain::default() };
    let top = reader.ref_page(root, version, None)?;
    reader.chain = Chain { nall: top.nsegs, blocks: vec![root], ..Chain::default() };
    let refs = reader.leaf_refs(top)?;
    reader.chain.segs.reserve_exact(reader.chain.nall as usize);
    reader.chain.leaves.reserve_exact(refs.len());
    reader.leaves(&refs)?;
    reader.check_partitions()?;
    Ok(reader.chain)
}

/// The directory page itself.
#[derive(Copy, Clone, Debug)]
pub struct DirectoryPage<'a> {
    payload: &'a [u8],
}

impl<'a> DirectoryPage<'a> {
    /// `payload` is the bytes in use; `None` when they do not hold the entries the page counts.
    pub fn parse(payload: &'a [u8]) -> Option<Self> {
        let page = Self { payload };
        let body = match payload.len() {
            0..DIR_HDR_BYTES => return None,
            _ if page.chained() => size_of::<u32>(),
            _ => page.count() * SIFT_SEG_ENTRY_SIZE,
        };
        (payload.len() >= DIR_HDR_BYTES + body).then_some(page)
    }

    pub fn version(&self) -> u32 {
        u32_at(self.payload, 0)
    }

    fn count(&self) -> usize {
        usize::from(u16_at(self.payload, 4))
    }

    fn chained(&self) -> bool {
        u16_at(self.payload, 6) & SIFT_DIR_CHAINED != 0
    }

    pub fn root(&self) -> Option<u32> {
        self.chained().then(|| u32_at(self.payload, DIR_HDR_BYTES))
    }

    pub fn entries(&self) -> impl Iterator<Item = CSiftSegEntry> + use<'a> {
        let n = if self.chained() { 0 } else { self.count() };
        parse_seg_entries(&self.payload[DIR_HDR_BYTES..], 0, n)
    }
}

/// The segments of a relation at one version of its directory.
#[derive(Clone, Debug, Default)]
pub struct DirectorySnapshot {
    pub version: u32,
    pub segs: Vec<CSiftSegEntry>,
    /// Pages the entries came from, other than the directory page.
    pub blocks: Vec<u32>,
}

impl DirectorySnapshot {
    /// The caller keeps the directory page from changing until this returns.
    pub fn read<P: ChainPages>(payload: &[u8], pages: &mut P, root_cap: u32) -> Result<Self, SiftError> {
        let used = payload.len();
        let Some(page) = DirectoryPage::parse(payload) else {
            return Err(
                pages.corrupt(format!("The directory page holds fewer entries than it counts in {used} bytes."))
            );
        };
        let version = page.version();
        let Some(root) = page.root() else {
            return Ok(Self { version, segs: page.entries().collect(), blocks: Vec::new() });
        };
        let chain = read_chain(pages, root, u64::from(version), root_cap, None)?;
        Ok(Self { version, segs: chain.segs, blocks: chain.blocks })
    }
}
