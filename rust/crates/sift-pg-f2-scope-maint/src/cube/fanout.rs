use super::abi::{RustScopeBuild, SiftEmitC, SiftScopeL0SliceEntryC, SiftScopePoolC, record_bytes};
use super::emit::scope_l0_entry_bytes;
use super::evict::{ST_IMPURE, ST_ROW_DECODES, ST_RUNS};
use sift_pg_base::abi::engine::PG_ELEVEL_DEBUG1;
use sift_pg_base::hash::hash_bytes_seeded;
use sift_pg_base::pg::externs::MyProcPid;
use sift_pg_sys::pg::GetMemoryChunkSpace;

fn report(kind: &str, fields: core::fmt::Arguments<'_>) {
    let pid = unsafe { MyProcPid };
    let msg = format!("scope {kind} pid={pid} {fields}");
    crate::preagg::pdl::pg_call(|| crate::preagg::pdl::ereport_pg(PG_ELEVEL_DEBUG1, 0, &msg, None, None));
}

pub(crate) fn hash_entry(hash: &mut u64, entry: &SiftScopeL0SliceEntryC) {
    *hash = hash_bytes_seeded(record_bytes(core::slice::from_ref(entry)), *hash);
}

fn pool_bytes(pool: &SiftScopePoolC) -> usize {
    let data = pool.bytes.data;
    // SAFETY: when non-null, `pool.bytes.data` is a live palloc'd buffer owned by the pool.
    let inline = if data.is_null() { 0 } else { unsafe { GetMemoryChunkSpace(data.cast()) } };
    size_of::<SiftScopePoolC>() + inline + pool.spill.file_bytes()
}

pub(crate) fn transition(pool: &SiftScopePoolC) {
    report("directory transition", format_args!("bytes={}", pool_bytes(pool)));
}

#[derive(Debug)]
pub(crate) struct Fanout {
    pub(crate) memberships: u64,
    pub(crate) spills: u64,
    pub(crate) hash: u64,
}

pub(crate) fn producer(b: &RustScopeBuild, em: &mut SiftEmitC) {
    em.directory_bytes = pool_bytes(&b.entries_pool) as u32;
    let stats = &b.stats_core;
    report(
        "fanout",
        format_args!(
            "granules={} decodes={} runs={} slices={} memberships={} spills={} scratch={} hash={}",
            stats[ST_IMPURE],
            stats[ST_ROW_DECODES],
            stats[ST_RUNS],
            em.l0_nentries,
            b.fanout.memberships,
            b.fanout.spills,
            b.gran_peak,
            b.fanout.hash
        ),
    );
}

#[derive(Default)]
pub(crate) struct Visits {
    visited: u32,
    memberships: u64,
    hash: u64,
}

impl Visits {
    pub(crate) fn note(&mut self, entry: &SiftScopeL0SliceEntryC) {
        self.visited += 1;
        self.memberships += u64::from(entry.row_count);
        hash_entry(&mut self.hash, entry);
    }

    pub(crate) fn report(self, em: &SiftEmitC, batch: usize) {
        let section = em.l0_entries_sec.get();
        let spilled = section.reader::<SiftScopePoolC>().is_some();
        let merged = section.is_stream() && !spilled;
        let written = if merged { 0 } else { section.len() };
        let read = u64::from(self.visited) * scope_l0_entry_bytes(em.l0_entries_untimed) as u64;
        report(
            "directory",
            format_args!(
                "visited={} memberships={} bytes={} written={written} read={read} spill={} merge={} hash={}",
                self.visited,
                self.memberships,
                batch + em.directory_bytes as usize,
                u8::from(spilled),
                u8::from(merged),
                self.hash
            ),
        );
    }
}
