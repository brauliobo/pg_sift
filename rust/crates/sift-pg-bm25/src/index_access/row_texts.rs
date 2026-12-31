use crate::analyze::RsAnalyzer;
use crate::entry::misc_api::index_analyzer_config;
use crate::index_access::document::Document;
use crate::index_access::host::system::{Bm25aIndexInfo, bm25a_budget_bytes, bm25a_index_info, bm25a_testing_knob};
use crate::index_access::key_values::KeyValues;
use crate::index_access::requests::{LockConflicts, Request};
use crate::index_access::sorted_docs::SortedDocs;
use crate::index_access::visible_rows::item_pointer;
use crate::index_access::{check_interrupts, unpack_tid};
use crate::{SiftAnalyzerConfig, SiftTermFreq};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
use sift_pg_base::pg::server::sift_vis_nblocks;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, PgSlice, guard};
use sift_pg_base::sys::pg::{self, IndexFetchTableData, ItemPointerData, Relation, TupleTableSlot};

const SNAPSHOT_DOCS: u32 = 256;
const WINDOW_SMALLEST: usize = 64;
const WINDOW_FIRST: usize = 256;
const WINDOW_LARGEST: usize = 16384;
const KNOB_NO_HEAP_POSITIONS: i32 = 1;

unsafe extern "C-unwind" {
    fn sift_bm25_stages_rows(table: Relation) -> bool;
    fn sift_bm25_fetches_in_order(table: Relation) -> bool;
    fn sift_bm25_fetch_order(fetch: *mut IndexFetchTableData, tid: *mut ItemPointerData) -> u64;
    #[cfg(feature = "testing")]
    fn sift_test_wait(gate: i32);
    #[cfg(feature = "testing")]
    static sift_test_worker_gate: bool;
}

/// What reads one row of the indexed table.
#[derive(Clone, Copy)]
struct Source {
    table: Relation,
    slot: *mut TupleTableSlot,
    fetch: *mut IndexFetchTableData,
}

enum WindowText<'a> {
    Gone,
    Unread,
    Read { text: PgSlice<'a, u8>, unique_key: Option<u64> },
}

/// Texts read ahead, because the table reads rows faster in its own order than in that of the index.
struct TextWindow<'a> {
    texts: Vec<WindowText<'a>>,
    next: usize,
    limit: usize,
}

impl TextWindow<'_> {
    /// Moves to the next row, and tells if it was read ahead.
    fn advance(&mut self) -> bool {
        self.next += 1;
        !matches!(self.texts.get(self.next - 1), None | Some(WindowText::Unread))
    }

    fn current(&self) -> Option<(&[u8], Option<u64>)> {
        match self.texts.get(self.next - 1)? {
            WindowText::Read { text, unique_key } => Some((text, *unique_key)),
            WindowText::Gone | WindowText::Unread => None,
        }
    }
}

/// Reads the rows of the indexed table again.
struct Rows<'a> {
    source: Source,
    keys: KeyValues<'a>,
    blocks: u32,
    waits_for_writers: bool,
    snapshot_left: Option<u32>,
}

/// Reads the rows of the indexed table again and analyzes their documents.
pub(crate) struct RowTexts<'a> {
    cx: McxtRef<'a>,
    rows: Rows<'a>,
    analyzer: RsAnalyzer,
    window: Option<TextWindow<'a>>,
}

/// The terms of one row, which live until the next row or the reset of the analyzer.
pub(crate) struct RowTerms<'t> {
    pub terms: &'t mut [SiftTermFreq<'t>],
    pub dl: u32,
    pub text_len: usize,
}

/// The analyzer options of an index whose positions come from the table, else `None`.
///
/// # Safety
/// `index` must be open.
unsafe fn row_analyzer(index: *mut HostRel) -> Result<Option<(SiftAnalyzerConfig, u32)>, SiftError> {
    let mut info = Bm25aIndexInfo::default();
    // SAFETY: the caller holds the index open.
    let config = unsafe {
        bm25a_index_info(index, &mut info);
        index_analyzer_config(index)
    }?;
    let reads = bm25a_testing_knob(KNOB_NO_HEAP_POSITIONS) == 0 && info.positions && !config.keyword;
    Ok(reads.then_some((config, info.heap_relid)))
}

fn has_transaction_id() -> bool {
    // SAFETY: a read of the state of this backend.
    unsafe { pg::GetTopTransactionIdIfAny() != 0 }
}

fn other_writers(table: u32, wait: bool) -> Result<bool, SiftError> {
    // SAFETY: the request holds no pointers.
    Ok(unsafe { LockConflicts { wait, relation: u64::from(table), ..Default::default() }.invoke() }?.conflict)
}

/// Tells if another transaction writes the table of `index` whose rows this one could not read yet.
///
/// # Safety
/// `index` must be open.
pub(crate) unsafe fn writers_busy(index: *mut HostRel) -> Result<bool, SiftError> {
    if !has_transaction_id() {
        return Ok(false);
    }
    // SAFETY: the caller holds the index open.
    let Some((_, table)) = unsafe { row_analyzer(index) }? else {
        return Ok(false);
    };
    // SAFETY: the table is open for the question.
    let stages = guard(|| unsafe {
        let relation = pg::table_open(table, pg::AccessShareLock);
        let stages = sift_bm25_stages_rows(relation);
        pg::table_close(relation, pg::AccessShareLock);
        stages
    })?;
    Ok(stages && other_writers(table, false)?)
}

#[cfg(feature = "testing")]
fn wait_at_test_gate() -> Result<(), PgError> {
    // SAFETY: reads two flags of this backend, and the guard catches a canceled wait.
    guard(|| unsafe {
        if sift_test_worker_gate && pg::MyBackendType == pg::BackendType::B_BG_WORKER {
            sift_test_wait(7);
        }
    })
}

impl Source {
    /// Reads the version of the row at `key`, whoever sees it, and forms its key values in `keys`.
    fn read(&self, key: u64, keys: Option<&mut KeyValues<'_>>) -> Result<bool, PgError> {
        let (mut tid, mut again, mut all_dead) = (item_pointer(key), false, false);
        // SAFETY: the parts of `self` belong together, and the slot keeps the row until the next one is read.
        guard(|| unsafe {
            let any = &raw mut pg::SnapshotAnyData;
            let found = pg::table_index_fetch_tuple(
                self.fetch,
                &raw mut tid,
                any,
                self.slot,
                &raw mut again,
                &raw mut all_dead,
            );
            if let Some(keys) = keys.filter(|_| found) {
                keys.form();
            }
            found
        })
    }
}

/// The terms of `text`, and of its unique key. What the dictionaries allocate goes to `scratch`.
fn analyze<'t>(
    analyzer: &'t mut RsAnalyzer,
    text: &[u8],
    unique_key: Option<u64>,
    scratch: McxtRef<'_>,
) -> Result<Option<RowTerms<'t>>, PgError> {
    let document = scratch.switch(|| analyzer.document(text, unique_key))?;
    Ok(document.map(|document| RowTerms { terms: document.terms, dl: document.length, text_len: text.len() }))
}

impl<'a> RowTexts<'a> {
    /// Opens the table of `index` when its positions come from there. With `waits_for_writers`, the first
    /// row that is missing waits for the transactions that write the table. A window reads ahead.
    ///
    /// # Safety
    /// `index` must be an index that stays open for `'a`.
    pub(crate) unsafe fn open(
        index: *mut HostRel,
        waits_for_writers: bool,
        windowed: bool,
        cx: McxtRef<'a>,
    ) -> Result<Option<Self>, PgError> {
        // SAFETY: the caller holds the index open.
        let Some((config, table)) = unsafe { row_analyzer(index) }? else {
            return Ok(None);
        };
        #[cfg(feature = "testing")]
        wait_at_test_gate()?;
        // SAFETY: as above, and every part is made in `cx`.
        let (source, blocks, stages, ordered) = cx.switch(|| {
            guard(|| unsafe {
                let table = pg::table_open(table, pg::AccessShareLock);
                let slot = pg::table_slot_create(table, ptr::null_mut());
                let source = Source { table, slot, fetch: pg::table_index_fetch_begin(table) };
                let blocks = sift_vis_nblocks(source.table.cast());
                let stages = waits_for_writers && sift_bm25_stages_rows(source.table);
                let ordered = windowed && sift_bm25_fetches_in_order(source.table);
                (source, blocks, stages, ordered)
            })
        })?;
        // SAFETY: the slot is one of the table of the index, and is dropped after the values.
        let keys = unsafe { KeyValues::open(index, source.slot, cx) }?;
        let mut analyzer = RsAnalyzer::open(config)?;
        analyzer.set_positions(true);
        let one_key = keys.keys().len() == 1;
        Ok(Some(Self {
            cx,
            rows: Rows {
                source,
                keys,
                blocks,
                waits_for_writers: stages && !has_transaction_id(),
                snapshot_left: None,
            },
            analyzer,
            window: (ordered && one_key).then(|| TextWindow { texts: Vec::new(), next: 0, limit: WINDOW_FIRST }),
        }))
    }
}

impl Rows<'_> {
    /// A text of a row may be out of line, and a worker has no snapshot to read it with.
    fn renew_snapshot(&mut self) -> Result<(), PgError> {
        if let Some(left) = self.snapshot_left.filter(|left| *left > 0) {
            self.snapshot_left = Some(left - 1);
            return Ok(());
        }
        let pushed = self.snapshot_left.is_some();
        // SAFETY: the snapshot on top is the one of the last documents.
        guard(|| unsafe {
            if pushed {
                pg::PopActiveSnapshot();
            }
            pg::PushActiveSnapshot(pg::GetTransactionSnapshot());
        })?;
        self.snapshot_left = Some(SNAPSHOT_DOCS - 1);
        Ok(())
    }

    fn read(&mut self, key: u64, form: bool) -> Result<bool, PgError> {
        let block = unpack_tid(key).0;
        if block < self.blocks && self.source.read(key, form.then_some(&mut self.keys))? {
            return Ok(true);
        }
        if !core::mem::take(&mut self.waits_for_writers) {
            return Ok(false);
        }
        let table = self.source.table;
        // SAFETY: the table is open.
        other_writers(unsafe { pg::RelationGetRelid(table) }, true)?;
        // SAFETY: as above.
        self.blocks = guard(|| unsafe { sift_vis_nblocks(table.cast()) })?;
        Ok(block < self.blocks && self.source.read(key, form.then_some(&mut self.keys))?)
    }

    /// The document of the row at `key` and its unique key, or `None` when the row is gone or has none.
    fn document(&mut self, key: u64) -> Result<Option<(Document<'_>, Option<u64>)>, PgError> {
        self.renew_snapshot()?;
        if !self.read(key, true)? {
            return Ok(None);
        }
        let unique_key = self.keys.context().switch(|| self.keys.row().unique_key())?;
        Ok(self.keys.document()?.map(|document| (document, unique_key)))
    }
}

impl RowTexts<'_> {
    pub(crate) fn exists(&mut self, key: u64) -> Result<bool, PgError> {
        self.rows.read(key, false)
    }

    /// Reads the next documents of `docs` ahead when the ones read before are used up.
    pub(crate) fn prime(&mut self, docs: &mut SortedDocs<'_>) -> Result<(), PgError> {
        let Some(mut window) = self.window.take_if(|window| window.next == window.texts.len()) else {
            return Ok(());
        };
        let budget = bm25a_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 4;
        window.texts.clear();
        window.next = 0;
        let keys = docs.peek_keys(window.limit)?;
        window.texts.extend(keys.iter().map(|_| WindowText::Unread));
        let mut order: Vec<_> = keys.iter().enumerate().map(|(i, &key)| (0, i, key)).collect();
        let (cx, fetch) = (self.cx, self.rows.source.fetch);
        // SAFETY: only a table that fetches in an order has a window.
        guard(|| {
            order
                .iter_mut()
                .for_each(|(at, _, key)| *at = unsafe { sift_bm25_fetch_order(fetch, &mut item_pointer(*key)) })
        })?;
        order.sort_unstable();
        let mut bytes = 0;
        for (_, i, key) in order {
            check_interrupts()?;
            if bytes >= budget {
                break;
            }
            window.texts[i] = match self.rows.document(key)? {
                None => WindowText::Gone,
                Some((document, unique_key)) => {
                    let text = cx.copy_slice(document.bytes())?;
                    bytes += text.len();
                    WindowText::Read { text, unique_key }
                }
            };
        }
        if bytes >= budget {
            window.limit = (window.limit / 2).max(WINDOW_SMALLEST);
        } else if bytes < budget / 2 {
            window.limit = (window.limit * 2).min(WINDOW_LARGEST);
        }
        self.window = Some(window);
        Ok(())
    }

    /// The terms of the row at `key`, or `None` when it is gone. With a window, the rows come in the order
    /// in which [`Self::prime`] saw them.
    pub(crate) fn terms(&mut self, key: u64) -> Result<Option<RowTerms<'_>>, PgError> {
        if self.window.as_mut().is_some_and(TextWindow::advance) {
            return match self.window.as_ref().and_then(TextWindow::current) {
                Some((text, unique_key)) => analyze(&mut self.analyzer, text, unique_key, self.rows.keys.context()),
                None => Ok(None),
            };
        }
        let Some((document, unique_key)) = self.rows.document(key)? else {
            return Ok(None);
        };
        analyze(&mut self.analyzer, document.bytes(), unique_key, document.context())
    }

    pub(crate) fn reset_analyzer(&mut self) {
        self.analyzer.reset();
    }

    pub(crate) fn close(self) -> Result<(), PgError> {
        let (source, pushed) = (self.rows.source, self.rows.snapshot_left.is_some());
        drop(self.window);
        self.rows.keys.close()?;
        // SAFETY: nothing uses the parts any more.
        guard(|| unsafe {
            pg::table_index_fetch_end(source.fetch);
            if pushed {
                pg::PopActiveSnapshot();
            }
            pg::ExecDropSingleTupleTableSlot(source.slot);
            pg::table_close(source.table, pg::AccessShareLock);
        })
    }
}
