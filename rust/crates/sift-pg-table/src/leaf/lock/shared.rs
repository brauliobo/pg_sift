use super::*;
use sift_pg_base::pg::borrow::PgRef;
use sift_table_f2::lock::directory::{DirOutcome, Directory};
use sift_table_f2::lock::esc::PartEscEntry;
use sift_table_f2::lock::esc_state::{DirArg, DirOp};
use sift_table_f2::lock::fast_intent::{FastBitmap, FastIntents, FastProc, active_words};
/// The shared table of the row locks as this backend uses it.
#[derive(Copy, Clone, Debug)]
pub struct RowLockShm {
    layout: &'static CSiftRowLockShmLayout,
    intents: FastIntents<'static>,
    entries: &'static [UnsafeCell<PartEscEntry>],
}
fn backends() -> usize {
    (crate::leaf::lock_rowlock_gucs().backends as i32).max(0) as usize
}
fn configured_buckets() -> u32 {
    crate::leaf::lock_rowlock_gucs().buckets as u32
}
fn table_bytes() -> usize {
    let n = backends();
    size_of::<CSiftRowLockShmLayout>()
        + n * size_of::<FastProc>()
        + active_words(n) * size_of::<FastBitmap>()
        + SIFT_ESC_STRIPES * configured_buckets() as usize * size_of::<PartEscEntry>()
}
/// Room to start the table at a cache line.
const SLACK: usize = 128;
unsafe extern "C" fn esc_shm_init_cb(raw: *mut c_void, _arg: *mut c_void) {
    sift_pg_base::ffi_catch_keep!((), {
        let at = raw.map_addr(|a| a.next_multiple_of(SLACK)).cast::<CSiftRowLockShmLayout>();
        // SAFETY: the memory is new, has `table_bytes` after `at`, and only this process knows it. Zeros are a valid
        // table: no entry, no intent, no page.
        unsafe {
            let rtr = sift_f2_pg_tranche(-1, c"sift_rowlock".as_ptr());
            let etr = sift_f2_pg_tranche(-1, c"sift_lock_esc".as_ptr());
            at.cast::<u8>().write_bytes(0, table_bytes());
            (*at).buckets = configured_buckets();
            let rows = &raw mut (*at).rows;
            for i in 0..SIFT_ROWLOCK_PARTITIONS {
                ShmLock::init(&raw mut (*rows).hdr[i].state, rtr, |_| {});
                ShmLock::init(&raw mut (*rows).grow_lock[i], rtr, |_| {});
            }
            ShmLock::init(&raw mut (*rows).area_lock.0, rtr, |_| {});
            for i in 0..SIFT_ESC_STRIPES {
                ShmLock::init(&raw mut (*at).directory[i].n, etr, |_| {});
            }
        }
    })
}
/// The shared table; `None` when it does not exist and `create` is false, or the server has no room for it.
pub fn esc_attach_shm(create: bool) -> Result<Option<RowLockShm>, SiftError> {
    unsafe {
        let name = c"sift_rowlock";
        let raw = if create {
            dsm_try(name, table_bytes() + SLACK, esc_shm_init_cb)?
        } else {
            dsm_find(name)?.map_or(ptr::null_mut(), |(at, _)| at)
        };
        let at = raw.map_addr(|a| a.next_multiple_of(SLACK)).cast::<CSiftRowLockShmLayout>();
        if let Some(at) = PgRef::from_raw(at) {
            // SAFETY: `esc_shm_init_cb` of this build made the table, and it stays mapped for the life of the backend.
            return Ok(Some(RowLockShm::mapped(at)));
        }
        if create {
            let why = sift_dsm_why();
            if sift_shm_first(name.as_ptr(), why) {
                let why = sift_pg_base::guard::cstr_or_empty(why);
                log_warning(format!("sift_table row locks use the lock manager of the server: {why}"));
            }
        }
        Ok(None)
    }
}
fn intent_stripe(loc: &RelFileLocator, key: u64) -> usize {
    crate::lock::esc::sift_esc_stripe_of(loc, key)
}
fn wait_briefly() -> impl FnMut() {
    let mut spins = 0;
    move || unsafe { sift_shm_host_backoff_no_cfi(&mut spins) }
}
impl RowLockShm {
    /// # Safety
    /// `at` is the table that `esc_shm_init_cb` made, and stays mapped.
    fn mapped(at: PgRef<'static, CSiftRowLockShmLayout>) -> Self {
        unsafe {
            let at = at.as_ptr();
            let n = backends();
            // SAFETY: the parts follow the table in this order, as `table_bytes` counts them. What several processes write
            // is atomic or in a cell.
            let shm = {
                let layout = &*at;
                let procs = at.add(1).cast::<FastProc>();
                let active = procs.add(n).cast::<FastBitmap>();
                let entries = active.add(active_words(n)).cast::<UnsafeCell<PartEscEntry>>();
                let intents = FastIntents {
                    procs: sift_pg_base::guard::opt_slice(procs, n),
                    active: sift_pg_base::guard::opt_slice(active, active_words(n)),
                    counts: &layout.fast,
                    me: crate::leaf::lock_rowlock_gucs().proc as usize,
                    stripe_of: intent_stripe,
                };
                let entries = sift_pg_base::guard::opt_slice(entries, SIFT_ESC_STRIPES * layout.buckets as usize);
                Self { layout, intents, entries }
            };

            sift_f2_pg_tranche(shm.layout.rows.area_lock.tranche(), c"sift_rowlock".as_ptr());
            sift_f2_pg_tranche(shm.layout.directory[0].n.tranche(), c"sift_lock_esc".as_ptr());

            shm
        }
    }
    pub fn rows(self) -> &'static CSiftRowLockTable {
        &self.layout.rows
    }
    fn entries(&self, stripe: usize) -> &[UnsafeCell<PartEscEntry>] {
        let n = self.layout.buckets as usize;
        &self.entries[stripe * n..][..n]
    }
    fn change<R>(self, stripe: usize, change: impl FnOnce(&mut Directory<'_>) -> R) -> R {
        let mut n = self.layout.directory[stripe].n.lock();
        let cells = self.entries(stripe);
        // SAFETY: the stripe is locked exclusively until `n` goes, after the entries.
        change(&mut Directory {
            n: &mut n,
            entries: unsafe { sift_pg_base::guard::opt_slice_mut(cells.as_ptr().cast_mut().cast(), cells.len()) },
        })
    }
    fn holders(self, stripe: usize, holds: impl Fn(&PartEscEntry) -> bool) -> Vec<u32> {
        let n = self.layout.directory[stripe].n.read();
        let cells = &self.entries(stripe)[..*n as usize];
        // SAFETY: the stripe is locked against changes until `n` goes, after the entries.
        let entries = cells.iter().map(|cell| unsafe { &*cell.get() });
        entries.filter(|e| holds(e)).map(|e| e.top_xid).collect()
    }
    fn directory_cap(self) -> u32 {
        let test_cap = (crate::leaf::lock_rowlock_gucs().buckets >> 32) as i32;
        if test_cap > 0 { self.layout.buckets.min(test_cap as u32) } else { self.layout.buckets }
    }
    /// Changes the entry of this transaction in the directory; false when it has none, or no new one fits.
    pub fn note_in_directory(self, op: DirOp, a: &DirArg) -> bool {
        let stripe = intent_stripe(&a.loc, a.part_id);
        let mut outcome = self.change(stripe, |dir| dir.apply(op, a, self.directory_cap()));
        if outcome == DirOutcome::Full {
            self.drop_ended(stripe);
            outcome = self.change(stripe, |dir| dir.apply(op, a, self.directory_cap()));
        }
        outcome == DirOutcome::Done
    }
    /// Takes out the entries of transactions that ended without doing so.
    fn drop_ended(self, stripe: usize) {
        let ended: Vec<u32> =
            self.holders(stripe, |_| true).into_iter().filter(|&xid| !fi_xid_in_progress(xid)).collect();
        if !ended.is_empty() {
            self.change(stripe, |dir| dir.drop_if(|e| ended.contains(&e.top_xid)));
        }
    }
    /// Takes out the entries of dropped tables.
    pub fn drop_from_directory(self, goes: impl Fn(&RelFileLocator) -> bool) {
        for stripe in 0..SIFT_ESC_STRIPES {
            self.change(stripe, |dir| dir.drop_if(|e| goes(&e.locator)));
        }
    }
    pub fn warn_directory_full(self, loc: &RelFileLocator, part_id: u64) {
        self.layout.dir_overflows.fetch_add(1, Ordering::SeqCst);
        let (stripe, cap) = (intent_stripe(loc, part_id), self.directory_cap());
        let text = format!(
            "sift: row-lock directory stripe {stripe} is full ({cap} buckets); coarse lock held via lock manager fallback"
        );
        if let Ok(text) = std::ffi::CString::new(text) {
            unsafe { sift_tbl_f2_pg_log(15, text.as_ptr()) };
        }
    }
    fn coarse_count(self, loc: &RelFileLocator, part_id: u64) -> &'static AtomicU32 {
        &self.layout.directory[self.intents.stripe(loc, part_id)].coarse_active
    }
    /// From here on a new intent on this lock goes to the lock manager.
    pub fn coarse_enter(self, loc: &RelFileLocator, part_id: u64) {
        self.coarse_count(loc, part_id).fetch_add(1, Ordering::AcqRel);
    }
    pub fn coarse_leave(self, loc: &RelFileLocator, part_id: u64) {
        self.coarse_count(loc, part_id).fetch_sub(1, Ordering::AcqRel);
    }
    /// Writes an intent where nobody locks the whole and nobody prepared a transaction since `epoch`.
    pub fn set_intent(
        self,
        lock: (&RelFileLocator, u64),
        slot: Option<usize>,
        mode: u32,
        epoch: u32,
        xid: u32,
    ) -> Option<usize> {
        self.intents.set(lock, slot, mode, xid, |stripe| {
            let clear = self.layout.directory[stripe].coarse_active.load(Ordering::Relaxed) == 0;
            fence(Ordering::Acquire);
            clear && self.layout.prepared_epoch.load(Ordering::Relaxed) == epoch
        })
    }
    pub fn restore_intent(self, slot: usize, mode: Option<u32>) {
        self.intents.restore(slot, mode);
    }
    pub fn release_intents(self) {
        self.intents.release_all();
    }
    /// A running transaction of another backend whose intent does not go with `want`.
    pub fn intent_in_the_way(self, loc: &RelFileLocator, part_id: u64, want: CEscModes) -> Option<u32> {
        let blocks = |xid, mode| !fi_xid_is_current(xid) && fi_intent_conflicts(want, mode) && fi_xid_in_progress(xid);
        self.intents.conflict(loc, part_id, blocks, wait_briefly())
    }
    fn holder_in_the_way(self, loc: &RelFileLocator, part_id: u64, want: CEscModes) -> Option<u32> {
        let holds = |e: &PartEscEntry| {
            e.part_id == part_id && e.locator == *loc && fi_coarse_conflicts(want, u32::from(e.mode))
        };
        let holders = self.holders(intent_stripe(loc, part_id), holds);
        holders.into_iter().find(|&xid| !fi_xid_is_current(xid) && fi_xid_in_progress(xid))
    }
    /// A running transaction of another backend that holds, or means to take, a lock that does not go with `want`.
    pub fn in_the_way(self, loc: &RelFileLocator, part_id: u64, want: CEscModes) -> Option<u32> {
        self.holder_in_the_way(loc, part_id, want).or_else(|| self.intent_in_the_way(loc, part_id, want)).or_else(
            || {
                if part_id == SIFT_ESC_PART_ALL { None } else { self.holder_in_the_way(loc, SIFT_ESC_PART_ALL, want) }
            },
        )
    }
    /// Moves when a transaction with row locks is prepared.
    pub fn prepared_epoch(self) -> u32 {
        let epoch = self.layout.prepared_epoch.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        epoch
    }
    pub fn note_prepared(self) {
        self.layout.prepared_epoch.fetch_add(1, Ordering::SeqCst);
    }
}
