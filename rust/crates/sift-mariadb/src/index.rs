//! An index: its directory, what queries read of it, and how a writer publishes.
//!
//! Locks, in this order: `merging` (one merge, drop or rebuild at a time), `publishing` (one writer replaces the manifest),
//! `state` (what queries read: shared from the first look to the last read, exclusive only for the instant a writer swaps in
//! what it prepared), `numbers` and `live` (never held across another lock). Slow work, reading rows, writing and merging
//! segments, holds none of the last four.
use std::collections::BTreeSet;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::analyze::{AnalyzerConfig, Stemmer};
use sift_host::SiftError;

use crate::build::Recipe;
use crate::definition::Definition;
use crate::documents::{Documents, Event};
use crate::files;
use crate::live::Live;
use crate::manifest::{MAX_DOCS_PER_PAGE, Manifest, SLOTS, Segment, log_file, segment_file};
use crate::store::{Mapped, SegmentEntry};

const DEFAULT_DOCS_PER_PAGE: f64 = 256.0;
const DEFAULT_FAN_IN: f64 = 6.0;

/// What queries read.
#[derive(Debug)]
pub struct State {
    pub manifest: Manifest,
    /// In the order of `manifest.segments`.
    pub segments: Vec<Arc<Mapped>>,
    pub documents: Documents,
    /// Counts the rebuilds: the documents before one have nothing to do with those after it.
    pub epoch: u64,
    pub merges: u64,
    pub dropped: bool,
}

impl State {
    /// The size of the segment files.
    pub fn bytes(&self) -> i64 {
        self.segments.iter().map(|segment| segment.bytes()).sum()
    }
}

#[derive(Debug, Default)]
struct Numbers {
    next_generation: u64,
    reserved: BTreeSet<u32>,
}

#[derive(Debug)]
pub struct Index {
    pub name: String,
    pub dir: String,
    pub definition: Definition,
    pub recipe: Recipe,
    /// Queries read the queue, so they see rows that no drain has taken yet.
    pub fresh: bool,
    /// Queries ask the table whether the rows they found still exist.
    pub recheck: bool,
    pub fan_in: i32,
    merging: Mutex<()>,
    publishing: Mutex<()>,
    state: RwLock<State>,
    numbers: Mutex<Numbers>,
    live: Mutex<Option<Arc<Live>>>,
    feeding: AtomicBool,
    pub wants_merge: AtomicBool,
}

fn recipe(definition: &Definition, docs_per_page: u32) -> Result<Recipe, SiftError> {
    let k1 = definition.number("k1", 1.2);
    if !k1.is_finite() || !(0.0..=10.0).contains(&k1) {
        return Err(SiftError::invalid("sift: k1 must be between 0 and 10"));
    }
    let b = definition.number("b", 0.75);
    if !b.is_finite() || !(0.0..=1.0).contains(&b) {
        return Err(SiftError::invalid("sift: b must be between 0 and 1"));
    }
    let prefix_index = definition.number("prefix_index", 0.0) as i32;
    if !(0..=8).contains(&prefix_index) {
        return Err(SiftError::invalid("sift: prefix_index must be between 0 and 8"));
    }
    let stemmer_name = definition.value("stemmer").unwrap_or_default();
    let stemmer = Stemmer::builtin(stemmer_name.as_bytes())
        .ok_or_else(|| SiftError::invalid(format!("sift: no stemmer has the name \"{stemmer_name}\"")))?;
    let fields: Vec<String> = definition
        .value("fields")
        .unwrap_or_default()
        .split(',')
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    if fields.len() > SIFT_MAX_FIELDS {
        return Err(SiftError::invalid(format!("sift: at most {SIFT_MAX_FIELDS} fields are supported")));
    }
    let keyword = match definition.value("analyzer") {
        None | Some("" | "text") => false,
        Some("keyword") => true,
        Some(other) => return Err(SiftError::invalid(format!("sift: unknown analyzer \"{other}\""))),
    };
    let mut analyzer =
        AnalyzerConfig::new(definition.flag("case_folding", true), definition.flag("accent_folding", true), stemmer);
    analyzer.prefix_len = prefix_index as u8;
    analyzer.fields = fields;
    analyzer.keyword = keyword;
    analyzer.refresh_hash();
    Ok(Recipe { analyzer, docs_per_page, positions: definition.flag("positions", true), k1: k1 as f32, b: b as f32 })
}

/// A lock after a panic: what it guards is replaced as a whole or not at all, so it is as good as before.
fn locked<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Makes the directory of an index from its definition.
pub fn create(name: &str, dir: &str, text: String) -> Result<(), SiftError> {
    let definition = Definition::parse(name, text)?;
    let docs_per_page = definition.number("dpp", DEFAULT_DOCS_PER_PAGE) as i64;
    let Some(docs_per_page) = u32::try_from(docs_per_page).ok().filter(|count| (1..=MAX_DOCS_PER_PAGE).contains(count))
    else {
        let limit = format!("sift: documents per page must be between 1 and {MAX_DOCS_PER_PAGE}");
        return Err(SiftError::invalid(limit));
    };
    if definition.number("merge_fanin", DEFAULT_FAN_IN) < 2.0 {
        return Err(SiftError::invalid("sift: merge_fanin must be at least 2"));
    }
    recipe(&definition, docs_per_page)?;
    fs::create_dir_all(dir).map_err(files::failed("create", dir))?;
    if exists(dir) {
        return Err(SiftError::invalid(format!("sift: index \"{name}\" already exists")));
    }
    files::replace(dir, "MANIFEST", &Manifest::new(docs_per_page).encode(&definition))
}

pub fn exists(dir: &str) -> bool {
    files::exists(&format!("{dir}/MANIFEST"))
}

pub fn remove_dir(dir: &str) {
    // the registry has let go of the index; what stays is found by the next index of this name
    let _ = fs::remove_dir_all(dir);
}

impl Index {
    pub fn open(name: &str, dir: &str) -> Result<Self, SiftError> {
        let path = format!("{dir}/MANIFEST");
        let bytes = fs::read(&path)
            .map_err(|_| SiftError::invalid(format!("sift: index \"{name}\" does not exist ({path})")))?;
        let (manifest, definition) = Manifest::decode(name, &path, &bytes)?;
        remove_orphans(dir, &manifest)?;
        let map = |segment: &Segment| {
            let file = format!("{dir}/{}", segment.file());
            Mapped::open(&file, segment.entry, segment.slot).map(Arc::new)
        };
        let segments = manifest.segments.iter().map(map).collect::<Result<_, _>>()?;
        let events = files::read_events(&format!("{dir}/{}", log_file(manifest.log)), manifest.log_len)?;
        let documents = Documents::replay(events.into_iter())?;
        let numbers = Numbers { next_generation: manifest.next_generation, reserved: BTreeSet::new() };
        let has_rows = definition.rows().is_some();
        Ok(Self {
            name: name.to_owned(),
            dir: dir.to_owned(),
            fresh: has_rows && definition.flag("fresh", true),
            recheck: has_rows && definition.flag("recheck", true),
            fan_in: definition.number("merge_fanin", DEFAULT_FAN_IN) as i32,
            recipe: recipe(&definition, manifest.docs_per_page)?,
            definition,
            merging: Mutex::default(),
            publishing: Mutex::default(),
            state: RwLock::new(State { manifest, segments, documents, epoch: 0, merges: 0, dropped: false }),
            numbers: Mutex::new(numbers),
            live: Mutex::default(),
            feeding: AtomicBool::new(false),
            wants_merge: AtomicBool::new(false),
        })
    }

    pub fn path(&self, file: &str) -> String {
        format!("{}/{file}", self.dir)
    }

    pub fn read(&self) -> Result<RwLockReadGuard<'_, State>, SiftError> {
        let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
        if state.dropped { Err(self.gone()) } else { Ok(state) }
    }

    pub fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn gone(&self) -> SiftError {
        SiftError::invalid(format!("sift: index \"{}\" was dropped", self.name))
    }

    pub fn merging(&self) -> MutexGuard<'_, ()> {
        locked(&self.merging)
    }

    pub fn publishing(&self) -> MutexGuard<'_, ()> {
        locked(&self.publishing)
    }

    pub fn live(&self) -> MutexGuard<'_, Option<Arc<Live>>> {
        locked(&self.live)
    }

    pub fn close(&self) {
        let _merging = self.merging();
        let mut state = self.write();
        state.dropped = true;
        state.segments.clear();
        state.documents = Documents::default();
        *self.live() = None;
    }

    /// Admits one drain or rebuild at a time.
    pub fn start_feeding(self: &Arc<Self>) -> Result<Feeding, SiftError> {
        if self.feeding.swap(true, Ordering::AcqRel) {
            return Err(SiftError::invalid(format!("sift: another drain of index \"{}\" is running", self.name)));
        }
        Ok(Feeding(Arc::clone(self)))
    }

    /// A generation and a free slot for a new segment.
    pub fn new_segment(&self) -> Result<NewSegment<'_>, SiftError> {
        let state = self.read()?;
        let mut numbers = locked(&self.numbers);
        let used = |slot: &u32| {
            numbers.reserved.contains(slot) || state.segments.iter().any(|segment| segment.slot() == *slot)
        };
        let slot = (0..SLOTS).find(|slot| !used(slot)).ok_or_else(|| {
            SiftError::invalid(format!("sift: index \"{}\" has too many segments: merge it", self.name))
        })?;
        let generation = numbers.next_generation;
        numbers.next_generation += 1;
        numbers.reserved.insert(slot);
        Ok(NewSegment { index: self, generation, slot, file: None })
    }

    /// Makes `manifest` the state of the index on disk. The caller holds `publishing`.
    pub fn commit(&self, manifest: &mut Manifest) -> Result<(), SiftError> {
        manifest.version += 1;
        manifest.next_generation = locked(&self.numbers).next_generation;
        files::replace(&self.dir, "MANIFEST", &manifest.encode(&self.definition))
    }

    pub fn write_log(&self, number: u32, events: impl Iterator<Item = Event>) -> Result<u64, SiftError> {
        files::write_events(&self.path(&log_file(number)), events)
    }
}

/// Files the manifest does not name are left of a drain or a merge that did not finish.
fn remove_orphans(dir: &str, manifest: &Manifest) -> Result<(), SiftError> {
    let mut named: BTreeSet<String> = manifest.segments.iter().map(Segment::file).collect();
    named.extend(["MANIFEST".to_owned(), log_file(manifest.log)]);
    for entry in fs::read_dir(dir).map_err(files::failed("read", dir))? {
        let name = entry.map_err(files::failed("read", dir))?.file_name().to_string_lossy().into_owned();
        if !name.starts_with('.') && !named.contains(&name) {
            files::remove(&format!("{dir}/{name}"));
        }
    }
    Ok(())
}

#[derive(Debug)]
pub struct Feeding(Arc<Index>);

impl Feeding {
    pub const fn index(&self) -> &Arc<Index> {
        &self.0
    }
}

impl Drop for Feeding {
    fn drop(&mut self) {
        self.0.feeding.store(false, Ordering::Release);
    }
}

/// A segment that is not part of the index yet: when it is dropped before `published`, nothing of it stays.
#[derive(Debug)]
pub struct NewSegment<'i> {
    index: &'i Index,
    pub generation: u64,
    pub slot: u32,
    file: Option<String>,
}

impl NewSegment<'_> {
    /// The file to write.
    pub fn path(&self) -> String {
        self.index.path(&format!("new-{}.tmp", self.slot))
    }

    /// Gives the written file its name and maps it.
    pub fn finish(&mut self, entry: SegmentEntry) -> Result<Arc<Mapped>, SiftError> {
        let written = self.path();
        let path = self.index.path(&segment_file(self.generation));
        self.file = Some(written.clone());
        files::rename(&self.index.dir, &written, &path)?;
        self.file = Some(path.clone());
        Mapped::open(&path, entry, self.slot).map(Arc::new)
    }

    pub fn published(mut self) {
        self.file = None;
    }
}

impl Drop for NewSegment<'_> {
    fn drop(&mut self) {
        if let Some(file) = &self.file {
            files::remove(file);
        }
        locked(&self.index.numbers).reserved.remove(&self.slot);
    }
}
