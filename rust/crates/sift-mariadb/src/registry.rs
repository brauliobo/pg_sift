//! The open indexes of the process, and the thread that merges them.
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::thread::{self, JoinHandle};

use sift_host::SiftError;
use sift_simd::cpu::{SimdMode, rebind_mode};

use crate::index::{self, Index};
use crate::store::TEMPORARY_DIR;
use crate::{files, merge, server};

const MAX_OPEN: usize = 256;

static OPEN: RwLock<Vec<Arc<Index>>> = RwLock::new(Vec::new());

static BASE: OnceLock<Result<String, SiftError>> = OnceLock::new();

fn set_up(base: String, temporary: &str) -> Result<String, SiftError> {
    let mode = std::env::var("SIFT_SIMD").ok().and_then(|s| SimdMode::parse(&s)).unwrap_or(SimdMode::Auto);
    let _ = rebind_mode(mode);
    std::fs::create_dir_all(&base).map_err(files::failed("create", &base))?;
    TEMPORARY_DIR.get_or_init(|| temporary.to_owned());
    Ok(base)
}

/// The directory of the indexes: `$SIFT_DIR`, else `.sift` in the data directory. Temporary files go there too.
fn base_dir() -> Result<&'static str, SiftError> {
    let base = BASE.get_or_init(|| {
        let base = std::env::var("SIFT_DIR").unwrap_or_else(|_| format!("{}.sift", server::data_home()));
        set_up(base.clone(), &base)
    });
    base.as_deref().map_err(SiftError::clone)
}

/// Names the directories before the first use of an index, for a program that is not a server.
#[cfg(feature = "plugin")]
pub fn use_dirs(base: &str, temporary: &str) -> Result<(), SiftError> {
    BASE.get_or_init(|| set_up(base.to_owned(), temporary)).as_ref().map(|_| ()).map_err(SiftError::clone)
}

fn dir_of(name: &str) -> Result<String, SiftError> {
    Ok(format!("{}/{name}", base_dir()?))
}

pub fn create(name: &str, definition: String) -> Result<(), SiftError> {
    let dir = dir_of(name)?;
    let _open = OPEN.write().unwrap_or_else(PoisonError::into_inner);
    index::create(name, &dir, definition)
}

pub fn exists(name: &str) -> Result<bool, SiftError> {
    Ok(index::exists(&dir_of(name)?))
}

pub fn open(name: &str) -> Result<Arc<Index>, SiftError> {
    let dir = dir_of(name)?;
    let find = |open: &[Arc<Index>]| open.iter().find(|index| index.name == name).cloned();
    if let Some(index) = find(&OPEN.read().unwrap_or_else(PoisonError::into_inner)) {
        return Ok(index);
    }
    let mut open = OPEN.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(index) = find(&open) {
        return Ok(index);
    }
    if open.len() == MAX_OPEN {
        return Err(SiftError::invalid("sift: too many indexes open"));
    }
    let index = Arc::new(Index::open(name, &dir)?);
    open.push(Arc::clone(&index));
    Ok(index)
}

/// Queries that still hold the index end with an error or with what they have; its memory goes with the last of them.
pub fn drop_index(name: &str) -> Result<(), SiftError> {
    let dir = dir_of(name)?;
    let mut open = OPEN.write().unwrap_or_else(PoisonError::into_inner);
    if !index::exists(&dir) {
        return Err(SiftError::invalid(format!("sift: index \"{name}\" does not exist")));
    }
    if let Some(at) = open.iter().position(|index| index.name == name) {
        open.swap_remove(at).close();
    }
    index::remove_dir(&dir);
    Ok(())
}

#[derive(Debug, Default)]
struct Merger {
    thread: Option<JoinHandle<()>>,
    called: bool,
    stop: bool,
}

static MERGER: Mutex<Merger> = Mutex::new(Merger { thread: None, called: false, stop: false });
static CALL: Condvar = Condvar::new();

fn merger() -> MutexGuard<'static, Merger> {
    MERGER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A drain has published: the index may have segments to merge now.
pub fn merge_soon(index: &Index) {
    index.wants_merge.store(true, Ordering::Release);
    let mut merger = merger();
    if merger.thread.is_none() && !merger.stop {
        // without the thread the segments wait for sift_merge
        merger.thread = thread::Builder::new().name("sift merge".into()).spawn(merge_when_called).ok();
    }
    merger.called = true;
    CALL.notify_one();
}

fn merge_when_called() {
    loop {
        let mut merger = merger();
        while !merger.called && !merger.stop {
            merger = CALL.wait(merger).unwrap_or_else(PoisonError::into_inner);
        }
        if merger.stop {
            return;
        }
        merger.called = false;
        drop(merger);
        let open = OPEN.read().unwrap_or_else(PoisonError::into_inner).clone();
        for index in open.iter().filter(|index| index.wants_merge.swap(false, Ordering::AcqRel)) {
            if let Err(why) = merge::merge(index, false) {
                eprintln!("sift: the background merge of index \"{}\" failed: {why}", index.name);
            }
        }
    }
}

/// Before the library is unloaded: no thread may run its code any more.
#[cfg(feature = "plugin")]
pub fn stop() {
    let thread = {
        let mut merger = merger();
        merger.stop = true;
        CALL.notify_one();
        merger.thread.take()
    };
    if let Some(thread) = thread {
        // a panic of the thread was reported when it happened
        let _ = thread.join();
    }
}
