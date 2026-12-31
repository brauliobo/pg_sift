use core::cell::{Cell, RefCell, RefMut};
use sift_maint::maint_shm_types::CMaintTicket;
use sift_maint::sched::pick::candidates;
use sift_maint::sched::request::{CMaintClaim, CMaintReq};
use sift_maint::sched::state::Slot;
use sift_maint::sched::{MaintHost, MaintShared, MaintState, MaintTable, StateLock, Worker};

pub const PID: i32 = 4242;
pub const DEFAULT_TIER: i32 = -1;

fn zeroed<T>() -> Box<T> {
    let layout = std::alloc::Layout::new::<T>();
    // SAFETY: only used for the parts of the table, for which zero bytes are a valid value.
    unsafe { Box::from_raw(std::alloc::alloc_zeroed(layout).cast()) }
}

/// A lock that fails when the thread already holds it, where the server would wait for ever.
#[derive(Debug)]
pub struct TestLock(RefCell<Box<MaintState>>);

impl StateLock for TestLock {
    type Write<'a> = RefMut<'a, MaintState>;
    type Read<'a> = RefMut<'a, MaintState>;

    fn write(&self) -> RefMut<'_, MaintState> {
        RefMut::map(self.0.borrow_mut(), |state| &mut **state)
    }

    fn read(&self) -> RefMut<'_, MaintState> {
        self.write()
    }
}

#[derive(Debug)]
pub struct Server {
    pub now: Cell<i64>,
    pub pid: Cell<i32>,
    pub all_dead: Cell<bool>,
    pub no_room: Cell<bool>,
    pub max_derived: Cell<i32>,
    /// The first and the last database whose users are busy.
    pub busy_dbs: Cell<(u32, u32)>,
    pub asked: RefCell<Vec<u32>>,
    pub spawned: RefCell<Vec<u32>>,
    pub starved: Cell<[u32; 4]>,
    pub cleared: Cell<[u32; 4]>,
}

fn count(cell: &Cell<[u32; 4]>, tier: u32) {
    let mut counts = cell.get();
    counts[tier as usize] += 1;
    cell.set(counts);
}

impl MaintHost for &Server {
    fn now(&self) -> i64 {
        self.now.get()
    }
    fn pid(&self) -> i32 {
        self.pid.get()
    }
    fn procno(&self) -> i32 {
        0
    }
    fn is_alive(&self, _pid: i32) -> bool {
        !self.all_dead.get()
    }
    fn spawn(&self, db: u32, _ticket: CMaintTicket) -> bool {
        self.spawned.borrow_mut().push(db);
        !self.no_room.get()
    }
    fn wake(&self, _procno: i32) {}
    fn defers_cold(&self, db: u32) -> bool {
        self.asked.borrow_mut().push(db);
        let (first, last) = self.busy_dbs.get();
        db != 0 && (first..=last).contains(&db)
    }
    fn note_starved(&self, tier: u32, _db: u32, _now: i64) {
        count(&self.starved, tier);
    }
    fn clear_starved(&self, tier: u32, _db: u32, _now: i64) {
        count(&self.cleared, tier);
    }
    fn other_workers(&self) -> i32 {
        0
    }
    fn effective_max(&self, configured: i32) -> i32 {
        configured
    }
    fn max_derived_workers(&self) -> i32 {
        self.max_derived.get()
    }
}

#[derive(Debug)]
pub struct Queue {
    pub shared: MaintShared<TestLock>,
    pub server: Server,
}

pub fn req(db: u32, rel: u32, kind: u32) -> CMaintReq {
    CMaintReq { db, rel, kind, tier: DEFAULT_TIER, ..CMaintReq::default() }
}

impl Queue {
    pub fn new(max_workers: u32) -> Self {
        let mut state = zeroed::<MaintState>();
        state.init();
        let queue = Self {
            shared: MaintShared { counters: *zeroed(), lock: TestLock(RefCell::new(state)) },
            server: Server {
                now: Cell::new(1_000_000),
                pid: Cell::new(PID),
                all_dead: Cell::new(false),
                no_room: Cell::new(false),
                max_derived: Cell::new(1),
                busy_dbs: Cell::new((0, 0)),
                asked: RefCell::default(),
                spawned: RefCell::default(),
                starved: Cell::default(),
                cleared: Cell::default(),
            },
        };
        queue.set_limits(max_workers, 1000);
        queue
    }

    pub fn set_limits(&self, max_workers: u32, naptime_ms: u32) {
        self.shared.write().set_limits(max_workers, naptime_ms);
    }

    pub fn table(&self) -> MaintTable<'_, TestLock, &Server> {
        MaintTable::new(&self.shared, &self.server)
    }

    pub fn wait(&self, us: i64) {
        self.server.now.set(self.server.now.get() + us);
    }

    pub fn enq(&self, db: u32, rel: u32, kind: u32) -> u32 {
        self.table().enqueue(&req(db, rel, kind))
    }

    /// Any request of the database, without the limits of the pacer.
    pub fn claim(&self, db: u32) -> Option<CMaintClaim> {
        self.table().claim(db, true, false)
    }

    pub fn must_claim(&self, db: u32) -> CMaintClaim {
        self.claim(db).expect("a request can be claimed")
    }

    /// A claim, and how many slots were looked at for it.
    pub fn counted_claim(&self, db: u32) -> (CMaintClaim, u64) {
        let before = candidates();
        let claim = self.must_claim(db);
        (claim, candidates() - before)
    }

    pub fn end(&self, claim: &CMaintClaim, outcome: u32) {
        assert!(self.table().complete(claim, outcome));
    }

    /// How many requests are queued, how many of them for one partition, and how many are claimed.
    pub fn counts(&self) -> (u32, u32, u32) {
        let queue = self.shared.read();
        (queue.nqueued, queue.npart_queued, queue.nclaimed)
    }

    pub fn workers(&self, db: u32) -> i32 {
        self.shared.read().db_workers(db)
    }

    pub fn slot(&self, claim: &CMaintClaim) -> Slot {
        self.shared.read().slot[claim.slot as usize]
    }

    /// Starts a worker of `db` in a place reserved for this tier.
    pub fn start_worker(&self, db: u32, tier: u32, pid: i32) -> CMaintTicket {
        let ticket = self.table().reserve(db, tier);
        assert!(ticket.worker >= 0);
        assert!(self.table().worker_started(ticket, Worker { db, pid, procno: pid }));
        ticket
    }

    pub fn spawns(&self) -> usize {
        self.server.spawned.borrow().len()
    }

    pub fn starved(&self, tier: u32) -> u32 {
        self.server.starved.get()[tier as usize]
    }
}
