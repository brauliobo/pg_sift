//! The row locks of one stripe: a table of fixed size and, when it is full, chunks in pages of their own.
//! One chunk stands alone; more of them hang off a root, which finds a key through a hash.

use super::ovf::{
    OVF_DIR_CAP, OVF_HPAGE_CAP, OVF_HPAGE_MASK, OVF_HPAGE_SHIFT, OVF_ROOT_DIR_PAGES, OVF_ROOT_HASH_PAGES,
    OVF_ROOT_INLINE_CHUNKS, OVF_ROOT_MAGIC, OVF_SLOT_EMPTY, OVF_SLOT_TOMB, find_tagged_index, ovf_hash,
    root_can_drop_dir, root_chunk_cap, root_dir_coords, root_max_entries, root_needs_dir_spare, root_needs_hash_spare,
    root_needs_rehash, root_should_shrink_hash, slot_pack, slot_unpack,
};
use super::tier1::{
    RowLockEntry, RowLockKey, SIFT_ROWLOCK_BUCKETS, SIFT_ROWLOCK_CHUNK_ENTRIES, SIFT_ROWLOCK_COMMITTED_UPD, rowlock_tag,
};
use core::fmt::Debug;
use core::mem::{offset_of, size_of};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Entries of a chunk that stands alone; the next one gives it a root.
const LONE_CHUNK_ENTRIES: u32 = SIFT_ROWLOCK_CHUNK_ENTRIES as u32 - 2;
const CHUNK_ENTRIES: u32 = SIFT_ROWLOCK_CHUNK_ENTRIES as u32;

/// Where an entry of a stripe is. Removing an entry moves the last one of the stripe into its place.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Slot {
    Table(usize),
    Chunk { cid: u32, idx: u32 },
}

#[repr(C, align(128))]
#[derive(Debug)]
pub struct RowLockChunk {
    pub next: u64,
    pub n: u32,
    pub tags: [u8; SIFT_ROWLOCK_CHUNK_ENTRIES + 1],
    pub pad: [u8; 52],
    pub entries: [RowLockEntry; SIFT_ROWLOCK_CHUNK_ENTRIES],
}

#[repr(C)]
#[derive(Debug)]
pub struct OvfHashPage {
    pub slots: [u32; OVF_HPAGE_CAP as usize],
}

#[repr(C)]
#[derive(Debug)]
pub struct OvfChunkDir {
    pub chunks: [u64; OVF_DIR_CAP as usize],
}

#[repr(C)]
#[derive(Debug)]
pub struct OvfRoot {
    pub next: u64,
    pub magic: u32,
    pub nchunks: u32,
    pub nentries: u32,
    pub nhash_pages: u32,
    pub nalloc_hash: u32,
    pub nused: u32,
    pub ntomb: u32,
    pub ndir_pages: u32,
    pub pad: [u32; 6],
    pub hash_pages: [u64; OVF_ROOT_HASH_PAGES],
    pub chunks: [u64; OVF_ROOT_INLINE_CHUNKS],
    pub chunk_dirs: [u64; OVF_ROOT_DIR_PAGES],
}

const _: () = {
    assert!(size_of::<RowLockChunk>() == 8192);
    assert!(size_of::<OvfHashPage>() == 8192);
    assert!(size_of::<OvfChunkDir>() == 8192);
    assert!(size_of::<OvfRoot>() == 8192);
    assert!(offset_of!(RowLockChunk, entries) == 128);
    assert!(offset_of!(OvfRoot, hash_pages) == 64);
    // A page is a root when it has the magic number where a chunk has its count.
    assert!(offset_of!(OvfRoot, magic) == offset_of!(RowLockChunk, n));
    assert!(OVF_ROOT_MAGIC > CHUNK_ENTRIES);
};

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::RowLockChunk {}
    impl Sealed for super::OvfHashPage {}
    impl Sealed for super::OvfChunkDir {}
    impl Sealed for super::OvfRoot {}
}

/// What a page of 8192 bytes may hold: numbers only, so any bytes are a value of the type.
pub trait PageKind: sealed::Sealed + Debug + 'static {}
impl PageKind for RowLockChunk {}
impl PageKind for OvfHashPage {}
impl PageKind for OvfChunkDir {}
impl PageKind for OvfRoot {}

/// The pages of the entries past the table of a stripe. A page has a number other than 0.
pub trait Pages {
    /// Whether this process can reach the pages; the entries in them are not seen before.
    fn is_mapped(&self) -> bool;
    fn page<T: PageKind>(&self, at: u64) -> &T;
    fn page_mut<T: PageKind>(&mut self, at: u64) -> &mut T;
    /// The page that the caller of [`StripeMut::add`] provided, with any bytes in it.
    fn take_spare(&mut self) -> u64;
    fn give_back(&mut self, at: u64);
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RowLockCount {
    pub in_table: u64,
    pub in_chunks: u64,
    pub chunks: u64,
}

/// Whether removing an entry may hash the remaining ones again at once, or the caller removes more and then
/// calls [`StripeMut::finish_rehash`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Rehash {
    Now,
    Later,
}

/// What the stripe has past its table.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Past {
    Nothing,
    Chunk,
    Root,
}

/// A stripe that nobody changes meanwhile.
#[derive(Debug)]
pub struct StripeRef<'a, P> {
    pub entries: &'a [RowLockEntry; SIFT_ROWLOCK_BUCKETS],
    pub tags: &'a [u8; SIFT_ROWLOCK_BUCKETS],
    pub table_n: u16,
    pub overflow: u64,
    pub pages: &'a P,
}

/// A stripe that nobody else uses meanwhile.
#[derive(Debug)]
pub struct StripeMut<'a, P> {
    pub entries: &'a mut [RowLockEntry; SIFT_ROWLOCK_BUCKETS],
    pub tags: &'a mut [u8; SIFT_ROWLOCK_BUCKETS],
    pub table_n: &'a mut u16,
    pub overflow: &'a mut u64,
    /// All entries of the stripe: other processes read it without the lock.
    pub total_n: &'a AtomicU32,
    /// The oldest committed update that a stripe with chunks keeps, or 0.
    pub kept: &'a AtomicU64,
    pub pages: &'a mut P,
}

fn find_in(tags: &[u8], entries: &[RowLockEntry], n: usize, key: &RowLockKey) -> Option<usize> {
    find_tagged_index(tags, n, rowlock_tag(key), |i| entries[i].key == *key)
}

fn find_in_chunk(chunk: &RowLockChunk, cid: u32, key: &RowLockKey) -> Option<Slot> {
    find_in(&chunk.tags, &chunk.entries, chunk.n as usize, key).map(|idx| Slot::Chunk { cid, idx: idx as u32 })
}

fn root_chunk_page<P: Pages>(pages: &P, root: &OvfRoot, cid: u32) -> u64 {
    match root_dir_coords(cid) {
        None => root.chunks[cid as usize],
        Some((dir, slot)) => pages.page::<OvfChunkDir>(root.chunk_dirs[dir]).chunks[slot],
    }
}

fn root_chunk<'a, P: Pages>(pages: &'a P, root: &OvfRoot, cid: u32) -> &'a RowLockChunk {
    pages.page(root_chunk_page(pages, root, cid))
}

/// The places of the hash where `key` may be, with what they hold, from the first on.
fn probe<'a, P: Pages>(pages: &'a P, root: &'a OvfRoot, key: &RowLockKey) -> impl Iterator<Item = (u32, u32)> + 'a {
    let mask = (root.nhash_pages << OVF_HPAGE_SHIFT) - 1;
    let start = ovf_hash(key) & mask;
    let page_at = |nth: u32| pages.page::<OvfHashPage>(root.hash_pages[nth as usize]);
    let mut nth = start >> OVF_HPAGE_SHIFT;
    let mut page = page_at(nth);
    (0..=mask).map(move |step| {
        let pos = (start + step) & mask;
        if pos >> OVF_HPAGE_SHIFT != nth {
            nth = pos >> OVF_HPAGE_SHIFT;
            page = page_at(nth);
        }
        (pos, page.slots[(pos & OVF_HPAGE_MASK) as usize])
    })
}

/// The place of `key` in the hash, and its entry.
fn hash_find<P: Pages>(pages: &P, root: &OvfRoot, key: &RowLockKey) -> Option<(u32, Slot)> {
    let tag = rowlock_tag(key);
    probe(pages, root, key).take_while(|&(_, slot)| slot != OVF_SLOT_EMPTY).find_map(|(pos, slot)| {
        if slot == OVF_SLOT_TOMB {
            return None;
        }
        let (cid, slot_tag, idx) = slot_unpack(slot);
        (slot_tag == tag && root_chunk(pages, root, cid).entries[idx as usize].key == *key)
            .then_some((pos, Slot::Chunk { cid, idx }))
    })
}

fn root_at_cap<P: Pages>(pages: &P, root: &OvfRoot) -> bool {
    let full = root.nchunks == 0 || root_chunk(pages, root, root.nchunks - 1).n >= CHUNK_ENTRIES;
    root.nentries >= root_max_entries() || (full && root.nchunks >= root_chunk_cap(root.ndir_pages))
}

impl<'a, P: Pages> StripeRef<'a, P> {
    fn past(&self) -> Past {
        if self.overflow == 0 || !self.pages.is_mapped() {
            Past::Nothing
        } else if self.root().magic == OVF_ROOT_MAGIC {
            Past::Root
        } else {
            Past::Chunk
        }
    }

    fn root(&self) -> &'a OvfRoot {
        self.pages.page(self.overflow)
    }

    fn lone_chunk(&self) -> &'a RowLockChunk {
        self.pages.page(self.overflow)
    }

    fn chunk_page(&self, cid: u32) -> u64 {
        if self.past() == Past::Root { root_chunk_page(self.pages, self.root(), cid) } else { self.overflow }
    }

    /// The entries of the table, without those past it.
    pub fn table(&self) -> &'a [RowLockEntry] {
        &self.entries[..usize::from(self.table_n)]
    }

    pub fn entry(&self, at: Slot) -> &'a RowLockEntry {
        match at {
            Slot::Table(i) => &self.entries[i],
            Slot::Chunk { cid, idx } => &self.pages.page::<RowLockChunk>(self.chunk_page(cid)).entries[idx as usize],
        }
    }

    pub fn find(&self, key: &RowLockKey) -> Option<Slot> {
        if let Some(i) = find_in(self.tags, self.entries, usize::from(self.table_n), key) {
            return Some(Slot::Table(i));
        }
        match self.past() {
            Past::Nothing => None,
            Past::Chunk => find_in_chunk(self.lone_chunk(), 0, key),
            Past::Root => {
                let root = self.root();
                if root.nhash_pages > 0 {
                    return hash_find(self.pages, root, key).map(|(_, slot)| slot);
                }
                (0..root.nchunks).find_map(|cid| find_in_chunk(root_chunk(self.pages, root, cid), cid, key))
            }
        }
    }

    /// Whether an entry fits without a new page.
    pub fn has_room(&self) -> bool {
        if usize::from(self.table_n) < SIFT_ROWLOCK_BUCKETS {
            return true;
        }
        match self.past() {
            Past::Nothing => false,
            Past::Chunk => self.lone_chunk().n < LONE_CHUNK_ENTRIES,
            Past::Root => {
                let root = self.root();
                root.nentries < root_max_entries()
                    && root_chunk(self.pages, root, root.nchunks - 1).n < CHUNK_ENTRIES
                    && !root_needs_dir_spare(root.nchunks, root.ndir_pages)
                    && !root_needs_hash_spare(root.nentries, root.nhash_pages, root.nalloc_hash)
            }
        }
    }

    /// Whether the stripe is as large as it can get.
    pub fn at_cap(&self) -> bool {
        usize::from(self.table_n) == SIFT_ROWLOCK_BUCKETS
            && self.past() == Past::Root
            && root_at_cap(self.pages, self.root())
    }

    pub fn count(&self) -> RowLockCount {
        let (in_chunks, chunks) = match self.past() {
            Past::Nothing => (0, 0),
            Past::Chunk => (self.lone_chunk().n, 1),
            Past::Root => (self.root().nentries, self.root().nchunks),
        };
        RowLockCount { in_table: self.table_n.into(), in_chunks: in_chunks.into(), chunks: chunks.into() }
    }
}

impl<'a, P: Pages> StripeMut<'a, P> {
    pub fn view(&self) -> StripeRef<'_, P> {
        StripeRef {
            entries: self.entries,
            tags: self.tags,
            table_n: *self.table_n,
            overflow: *self.overflow,
            pages: self.pages,
        }
    }

    fn reborrow(&mut self) -> StripeMut<'_, P> {
        StripeMut {
            entries: self.entries,
            tags: self.tags,
            table_n: self.table_n,
            overflow: self.overflow,
            total_n: self.total_n,
            kept: self.kept,
            pages: self.pages,
        }
    }

    pub fn entry_mut(&mut self, at: Slot) -> &mut RowLockEntry {
        self.reborrow().into_entry(at)
    }

    pub fn into_entry(self, at: Slot) -> &'a mut RowLockEntry {
        self.into_place(at).0
    }

    /// The entry and its tag.
    fn into_place(self, at: Slot) -> (&'a mut RowLockEntry, &'a mut u8) {
        match at {
            Slot::Table(i) => (&mut self.entries[i], &mut self.tags[i]),
            Slot::Chunk { cid, idx } => {
                let page = self.view().chunk_page(cid);
                let chunk = self.pages.page_mut::<RowLockChunk>(page);
                (&mut chunk.entries[idx as usize], &mut chunk.tags[idx as usize])
            }
        }
    }

    fn put(&mut self, at: Slot, new: RowLockEntry) {
        let (entry, tag) = self.reborrow().into_place(at);
        (*entry, *tag) = (new, rowlock_tag(&new.key));
    }

    fn root_mut(&mut self) -> &mut OvfRoot {
        self.pages.page_mut(*self.overflow)
    }

    fn note_total(&self, change: i32) {
        self.total_n.store(self.total_n.load(Ordering::Relaxed).wrapping_add_signed(change), Ordering::Relaxed);
    }

    fn is_hashed(&self) -> bool {
        let view = self.view();
        view.past() == Past::Root && view.root().nhash_pages > 0
    }

    fn hash_set(&mut self, pos: u32, slot: u32) {
        let page = self.view().root().hash_pages[(pos >> OVF_HPAGE_SHIFT) as usize];
        self.pages.page_mut::<OvfHashPage>(page).slots[(pos & OVF_HPAGE_MASK) as usize] = slot;
    }

    fn hash_insert(&mut self, key: &RowLockKey, cid: u32, idx: u32) {
        let free = {
            let view = self.view();
            probe(view.pages, view.root(), key).find(|&(_, slot)| slot == OVF_SLOT_EMPTY || slot == OVF_SLOT_TOMB)
        };
        assert!(free.is_some(), "the hash of the row locks is full");
        if let Some((pos, was)) = free {
            self.hash_set(pos, slot_pack(cid, rowlock_tag(key), idx));
            let root = self.root_mut();
            root.nused += 1;
            root.ntomb -= u32::from(was == OVF_SLOT_TOMB);
        }
    }

    fn hash_delete(&mut self, key: &RowLockKey) {
        let view = self.view();
        if let Some((pos, _)) = hash_find(view.pages, view.root(), key) {
            self.hash_set(pos, OVF_SLOT_TOMB);
            let root = self.root_mut();
            root.nused -= 1;
            root.ntomb += 1;
        }
    }

    /// The entry of `key` moves to another place.
    fn hash_move(&mut self, key: &RowLockKey, cid: u32, idx: u32) {
        let view = self.view();
        if let Some((pos, _)) = hash_find(view.pages, view.root(), key) {
            self.hash_set(pos, slot_pack(cid, rowlock_tag(key), idx));
        }
    }

    fn hash_rebuild(&mut self, npages: u32) {
        let root = self.root_mut();
        (root.nhash_pages, root.nused, root.ntomb) = (npages, 0, 0);
        let nchunks = root.nchunks;
        for nth in 0..npages as usize {
            let page = self.view().root().hash_pages[nth];
            self.pages.page_mut::<OvfHashPage>(page).slots.fill(OVF_SLOT_EMPTY);
        }
        for cid in 0..nchunks {
            let page = self.view().chunk_page(cid);
            for idx in 0..self.pages.page::<RowLockChunk>(page).n {
                let key = self.pages.page::<RowLockChunk>(page).entries[idx as usize].key;
                self.hash_insert(&key, cid, idx);
            }
        }
    }

    fn rehash_if_needed(&mut self) {
        let root = self.view().root();
        if root_needs_rehash(root.nhash_pages, root.nused, root.ntomb) {
            let npages = root.nhash_pages;
            self.hash_rebuild(npages);
        }
    }

    /// Gives the place to an entry of `key` that nobody holds.
    pub fn reset(&mut self, at: Slot, key: &RowLockKey) {
        let hashed = match at {
            Slot::Chunk { cid, idx } if self.is_hashed() => Some((cid, idx)),
            _ => None,
        };
        if hashed.is_some() {
            let old = self.view().entry(at).key;
            self.hash_delete(&old);
        }
        self.put(at, RowLockEntry::for_key(*key));
        if let Some((cid, idx)) = hashed {
            self.hash_insert(key, cid, idx);
            self.rehash_if_needed();
        }
    }

    /// Adds an entry for a key that the stripe does not have. The caller has a spare page, or
    /// [`StripeRef::has_room`]; `None` when the stripe is as large as it can get.
    pub fn add(&mut self, key: &RowLockKey) -> Option<Slot> {
        let n = usize::from(*self.table_n);
        let past = self.view().past();
        let at = if n < SIFT_ROWLOCK_BUCKETS {
            *self.table_n += 1;
            Slot::Table(n)
        } else if past == Past::Nothing {
            self.start_chunk()
        } else if past == Past::Chunk {
            self.grow_lone_chunk()
        } else {
            self.grow_root()?
        };
        self.put(at, RowLockEntry::for_key(*key));
        if let Slot::Chunk { cid, idx } = at
            && self.is_hashed()
        {
            self.hash_insert(key, cid, idx);
        }
        self.note_total(1);
        Some(at)
    }

    fn start_chunk(&mut self) -> Slot {
        let page = self.pages.take_spare();
        let chunk = self.pages.page_mut::<RowLockChunk>(page);
        (chunk.next, chunk.n) = (0, 1);
        *self.overflow = page;
        Slot::Chunk { cid: 0, idx: 0 }
    }

    fn grow_lone_chunk(&mut self) -> Slot {
        let page = *self.overflow;
        let chunk = self.pages.page_mut::<RowLockChunk>(page);
        let idx = chunk.n;
        chunk.n += 1;
        if idx >= LONE_CHUNK_ENTRIES {
            let root_page = self.pages.take_spare();
            let root = self.pages.page_mut::<OvfRoot>(root_page);
            (root.next, root.magic, root.nchunks, root.nentries) = (0, OVF_ROOT_MAGIC, 1, idx + 1);
            (root.nhash_pages, root.nalloc_hash, root.nused, root.ntomb, root.ndir_pages) = (0, 0, 0, 0, 0);
            root.chunks[0] = page;
            *self.overflow = root_page;
        }
        Slot::Chunk { cid: 0, idx }
    }

    /// Uses the spare page for what the root needs first.
    fn grow_root(&mut self) -> Option<Slot> {
        let view = self.view();
        let root = view.root();
        if root_at_cap(view.pages, root) {
            return None;
        }
        let (nchunks, nentries) = (root.nchunks, root.nentries);
        let (nhash, nalloc, ndirs) = (root.nhash_pages, root.nalloc_hash, root.ndir_pages);
        if root_chunk(view.pages, root, nchunks - 1).n >= CHUNK_ENTRIES {
            self.append_chunk(nchunks);
        } else if nhash == 0 {
            let page = self.pages.take_spare();
            let root = self.root_mut();
            (root.hash_pages[0], root.nalloc_hash) = (page, 1);
            self.hash_rebuild(1);
        } else if root_needs_dir_spare(nchunks, ndirs) {
            let page = self.pages.take_spare();
            let root = self.root_mut();
            root.chunk_dirs[ndirs as usize] = page;
            root.ndir_pages += 1;
        } else if root_needs_hash_spare(nentries, nhash, nalloc) {
            let page = self.pages.take_spare();
            let root = self.root_mut();
            root.hash_pages[nalloc as usize] = page;
            root.nalloc_hash += 1;
            if nalloc + 1 == 2 * nhash {
                self.hash_rebuild(nalloc + 1);
            }
        }
        self.rehash_if_needed();
        let root = self.root_mut();
        root.nentries += 1;
        let cid = root.nchunks - 1;
        let page = self.view().chunk_page(cid);
        let chunk = self.pages.page_mut::<RowLockChunk>(page);
        chunk.n += 1;
        Some(Slot::Chunk { cid, idx: chunk.n - 1 })
    }

    fn append_chunk(&mut self, cid: u32) {
        let page = self.pages.take_spare();
        let chunk = self.pages.page_mut::<RowLockChunk>(page);
        (chunk.next, chunk.n) = (0, 0);
        let root = self.root_mut();
        root.nchunks += 1;
        match root_dir_coords(cid) {
            None => root.chunks[cid as usize] = page,
            Some((dir, slot)) => {
                let dir_page = root.chunk_dirs[dir];
                self.pages.page_mut::<OvfChunkDir>(dir_page).chunks[slot] = page;
            }
        }
    }

    /// Takes the entry out and moves the last one of the stripe into its place.
    pub fn remove(&mut self, at: Slot, rehash: Rehash) {
        self.note_total(-1);
        match self.view().past() {
            Past::Nothing => {
                *self.table_n -= 1;
                self.fill_from(at, Slot::Table(usize::from(*self.table_n)));
            }
            Past::Chunk => {
                let page = *self.overflow;
                let chunk = self.pages.page_mut::<RowLockChunk>(page);
                chunk.n -= 1;
                let left = chunk.n;
                self.fill_from(at, Slot::Chunk { cid: 0, idx: left });
                if left == 0 {
                    *self.overflow = 0;
                    self.pages.give_back(page);
                }
            }
            Past::Root => self.remove_from_root(at, rehash),
        }
    }

    fn fill_from(&mut self, at: Slot, last: Slot) {
        if at != last {
            let moved = *self.view().entry(last);
            self.put(at, moved);
        }
    }

    fn remove_from_root(&mut self, at: Slot, rehash: Rehash) {
        let cid = self.view().root().nchunks - 1;
        let page = self.view().chunk_page(cid);
        let last = Slot::Chunk { cid, idx: self.pages.page::<RowLockChunk>(page).n - 1 };
        if self.is_hashed() {
            let (removed, moved) = (self.view().entry(at).key, self.view().entry(last).key);
            match at {
                Slot::Table(_) => self.hash_delete(&moved),
                Slot::Chunk { cid, idx } => {
                    self.hash_delete(&removed);
                    if at != last {
                        self.hash_move(&moved, cid, idx);
                    }
                }
            }
        }
        self.fill_from(at, last);
        self.root_mut().nentries -= 1;
        let chunk = self.pages.page_mut::<RowLockChunk>(page);
        chunk.n -= 1;
        if chunk.n == 0 {
            self.root_mut().nchunks -= 1;
            self.pages.give_back(page);
            if cid == 0 {
                self.drop_root();
                return;
            }
        }
        while root_can_drop_dir(self.view().root().nchunks, self.view().root().ndir_pages) {
            let root = self.root_mut();
            root.ndir_pages -= 1;
            let dir = root.chunk_dirs[root.ndir_pages as usize];
            self.pages.give_back(dir);
        }
        let root = self.view().root();
        let (npages, taken) = (root.nhash_pages, root.nused + root.ntomb);
        if rehash == Rehash::Now {
            self.finish_rehash();
        } else if npages > 0 && taken + 1 >= npages << OVF_HPAGE_SHIFT {
            self.hash_rebuild(npages);
        }
    }

    fn drop_root(&mut self) {
        let page = *self.overflow;
        for nth in 0..self.view().root().nalloc_hash as usize {
            let hash = self.view().root().hash_pages[nth];
            self.pages.give_back(hash);
        }
        for nth in 0..self.view().root().ndir_pages as usize {
            let dir = self.view().root().chunk_dirs[nth];
            self.pages.give_back(dir);
        }
        *self.overflow = 0;
        self.pages.give_back(page);
    }

    /// Makes the hash fit the entries that are left.
    pub fn finish_rehash(&mut self) {
        if self.view().past() != Past::Root {
            return;
        }
        let root = self.view().root();
        let (nhash, nalloc, nentries) = (root.nhash_pages, root.nalloc_hash, root.nentries);
        if !root_should_shrink_hash(nhash, nalloc, nentries) {
            self.rehash_if_needed();
            return;
        }
        let mut target = nhash / 2;
        while root_should_shrink_hash(target, target, nentries) {
            target /= 2;
        }
        for nth in target..nalloc {
            let page = self.view().root().hash_pages[nth as usize];
            self.pages.give_back(page);
        }
        self.root_mut().nalloc_hash = target;
        self.hash_rebuild(target);
    }

    /// Notes a committed update that the stripe keeps.
    pub fn keep(&self, updater: u64) {
        let kept = self.kept.load(Ordering::Relaxed);
        if *self.overflow != 0 && (kept == 0 || updater < kept) {
            self.kept.store(updater, Ordering::Relaxed);
        }
    }

    /// Takes out the entries for which `drop_entry` says so; it may change those that stay.
    pub fn sweep(&mut self, drop_entry: &mut dyn FnMut(&mut RowLockEntry) -> bool) {
        let (mut oldest, mut dropped) = (0, false);
        let count = self.view().count();
        let mut kept = 0;
        for _ in 0..count.in_table + count.in_chunks {
            let at = if kept < count.in_table {
                Slot::Table(kept as usize)
            } else {
                let pos = (kept - count.in_table) as u32;
                Slot::Chunk { cid: pos / CHUNK_ENTRIES, idx: pos % CHUNK_ENTRIES }
            };
            let entry = self.entry_mut(at);
            if drop_entry(entry) {
                dropped = true;
                self.remove(at, Rehash::Later);
            } else {
                note_kept(entry, &mut oldest);
                kept += 1;
            }
        }
        if dropped {
            self.finish_rehash();
        }
        if self.pages.is_mapped() || *self.overflow == 0 {
            self.kept.store(if *self.overflow == 0 { 0 } else { oldest }, Ordering::Relaxed);
        }
    }
}

fn note_kept(entry: &RowLockEntry, oldest: &mut u64) {
    if (entry.flags & SIFT_ROWLOCK_COMMITTED_UPD) != 0
        && entry.unheld()
        && (*oldest == 0 || entry.updater_fxid < *oldest)
    {
        *oldest = entry.updater_fxid;
    }
}
