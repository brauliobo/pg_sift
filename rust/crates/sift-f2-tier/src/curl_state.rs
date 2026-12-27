//! Safe Rust state machines for `src/col/f2/tier/{curl.c, policy.c}`:
//! - Multi-handle easy-handle pool and transfer table (`CurlMultiState`)
//! - Session tier-policy LRU cache and revalidation state (`TierPolicySession`).

pub const EASY_POOL_CAP: usize = 16;

// libcurl error codes mirrored from `src/col/f2/tier/ffi.h`
pub const SC_OK: i32 = 0;
pub(crate) const SC_COULDNT_RESOLVE_HOST: i32 = 6;
pub const SC_COULDNT_CONNECT: i32 = 7;
pub(crate) const SC_OPERATION_TIMEDOUT: i32 = 28;
pub const SC_ABORTED_BY_CALLBACK: i32 = 42;
pub(crate) const SC_GOT_NOTHING: i32 = 52;
pub(crate) const SC_SEND_ERROR: i32 = 55;
pub(crate) const SC_RECV_ERROR: i32 = 56;

/// Returns whether a libcurl error code is transient/retryable (`transient_error` in `curl.c`).
pub const fn curl_is_transient_error(rc: i32) -> bool {
    matches!(
        rc,
        SC_COULDNT_RESOLVE_HOST
            | SC_COULDNT_CONNECT
            | SC_OPERATION_TIMEDOUT
            | SC_GOT_NOTHING
            | SC_SEND_ERROR
            | SC_RECV_ERROR
    )
}

/// One active or completed async transfer slot in [`CurlMultiState`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CurlXferSlot {
    pub id: u64,
    pub owner: usize,
    pub ud: usize,
    pub req: usize,
    pub xfer_box: usize,
    pub easy: usize,
    pub headers: usize,
    pub result: i32,
    pub added: bool,
    pub done: bool,
}

/// Pure-Rust easy-handle pool and active transfer registry (`SiftCurl` in `curl.c`).
#[derive(Clone, Debug, Default)]
pub struct CurlMultiState {
    easy_pool: Vec<usize>,
    xfers: Vec<CurlXferSlot>,
    next_id: u64,
}

impl CurlMultiState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pop_pooled_easy(&mut self) -> Option<usize> {
        self.easy_pool.pop()
    }

    /// Returns `true` if `easy` was stored in the pool, `false` if caller should cleanup.
    pub fn release_easy(&mut self, easy: usize, reuse: bool) -> bool {
        if reuse && self.easy_pool.len() < EASY_POOL_CAP {
            self.easy_pool.push(easy);
            true
        } else {
            false
        }
    }

    pub fn drain_pool(&mut self) -> Vec<usize> {
        core::mem::take(&mut self.easy_pool)
    }

    pub fn add_xfer(
        &mut self,
        owner: usize,
        ud: usize,
        req: usize,
        xfer_box: usize,
        easy: usize,
        headers: usize,
    ) -> u64 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.xfers.push(CurlXferSlot {
            id,
            owner,
            ud,
            req,
            xfer_box,
            easy,
            headers,
            result: SC_OK,
            added: true,
            done: false,
        });
        id
    }

    /// Marks the transfer owning `easy` complete and returns `(req, added, headers)` for cleanup.
    pub fn complete_by_easy(&mut self, easy: usize, result: i32) -> Option<(usize, bool, usize)> {
        let slot = self.xfers.iter_mut().find(|x| x.easy == easy)?;
        slot.result = result;
        slot.done = true;
        let added = slot.added;
        slot.added = false;
        let headers = slot.headers;
        slot.headers = 0;
        slot.easy = 0;
        Some((slot.req, added, headers))
    }

    /// Returns `(owner_has_done, any_active)` across all tracked transfers.
    pub fn step_scan(&self, owner: usize) -> (bool, bool) {
        let mut owner_done = false;
        let mut any_active = false;
        for x in &self.xfers {
            if x.owner == owner && x.done {
                owner_done = true;
            }
            if !x.done {
                any_active = true;
            }
        }
        (owner_done, any_active)
    }

    pub fn count_owner_inflight(&self, owner: usize) -> usize {
        self.xfers
            .iter()
            .filter(|x| x.owner == owner && !x.done)
            .count()
    }

    /// Pops the first completed transfer belonging to `owner`.
    pub fn pop_done(&mut self, owner: usize) -> Option<CurlXferSlot> {
        let pos = self.xfers.iter().position(|x| x.owner == owner && x.done)?;
        Some(self.xfers.remove(pos))
    }

    /// Cancels and removes a transfer by `id`.
    pub fn remove_by_id(&mut self, id: u64) -> Option<CurlXferSlot> {
        let pos = self.xfers.iter().position(|x| x.id == id)?;
        Some(self.xfers.remove(pos))
    }

    /// Removes all remaining transfers (used on `sift_curl_close`).
    pub fn drain_all(&mut self) -> Vec<CurlXferSlot> {
        core::mem::take(&mut self.xfers)
    }
}

// ---------------------------------------------------------------------------
// Session tier-policy LRU cache (`src/col/f2/tier/policy.c`)
// ---------------------------------------------------------------------------

/// Policy metadata fields compared during revalidation (`same_policy` in `policy.c`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PolicySignature {
    pub uri: String,
    pub endpoint: Option<String>,
    pub move_after_us: i64,
    pub cache_mb: u32,
    pub scope_id: u64,
    pub db_oid: u32,
}

/// One session-opened policy entry (`Opened` in `policy.c`).
#[derive(Clone, Debug)]
pub(crate) struct OpenedPolicySlot {
    pub id: u64,
    pub policy_id: u32,
    pub loaded: bool,
    pub retired: bool,
    pub used: u64,
    pub handle: usize,
    pub sig: PolicySignature,
}

/// Ordered LRU session cache for opened tier policies (`opened` in `policy.c`).
/// Index 0 is the least-recently-used eligible policy; back is most-recently-used.
#[derive(Clone, Debug, Default)]
pub struct TierPolicySession {
    entries: Vec<OpenedPolicySlot>,
    next_id: u64,
    pub policies_changes: u64,
    pub policies_checked: u64,
}

impl TierPolicySession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn note_invalidation(&mut self) {
        self.policies_changes = self.policies_changes.wrapping_add(1);
    }

    pub fn needs_revalidate(&self) -> bool {
        self.policies_checked != self.policies_changes
    }

    pub fn mark_revalidated(&mut self, seen: u64) {
        self.policies_checked = seen;
    }

    /// Lists `(slot_id, policy_id)` for all loaded entries needing catalog revalidation.
    pub fn loaded_ids(&self) -> Vec<(u64, u32)> {
        self.entries
            .iter()
            .filter(|e| e.loaded)
            .map(|e| (e.id, e.policy_id))
            .collect()
    }

    /// Applies catalog revalidation result for `slot_id`.
    pub fn apply_revalidation(&mut self, slot_id: u64, current: Option<&PolicySignature>) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == slot_id) {
            match current {
                None => e.retired = true,
                Some(sig) => {
                    if &e.sig != sig {
                        e.retired = true;
                    }
                }
            }
        }
    }

    /// Removes retired entries not used in the current transaction (returning their handles),
    /// and finds an active (non-retired) entry for `policy_id`, touching it to MRU with `tick`.
    pub fn lookup_and_gc(
        &mut self,
        policy_id: u32,
        tick: u64,
        mut used_in_xact: impl FnMut(u64) -> bool,
    ) -> (Option<usize>, Vec<usize>) {
        let mut to_close = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].retired && !used_in_xact(self.entries[i].used) {
                let removed = self.entries.remove(i);
                to_close.push(removed.handle);
            } else {
                i += 1;
            }
        }
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.policy_id == policy_id && !e.retired)
        {
            let mut ent = self.entries.remove(pos);
            ent.used = tick;
            let h = ent.handle;
            self.entries.push(ent);
            (Some(h), to_close)
        } else {
            (None, to_close)
        }
    }

    pub fn insert(&mut self, policy_id: u32, handle: usize, tick: u64) -> u64 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.entries.push(OpenedPolicySlot {
            id,
            policy_id,
            loaded: false,
            retired: false,
            used: tick,
            handle,
            sig: PolicySignature::default(),
        });
        id
    }

    pub fn mark_loaded(&mut self, handle: usize, sig: PolicySignature) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.handle == handle) {
            e.loaded = true;
            e.sig = sig;
        }
    }

    /// Returns the oldest entry's `(used_tick, handle)` if eligible for eviction.
    pub fn oldest_evictable(&self, used_in_xact: impl FnOnce(u64) -> bool) -> Option<(u64, usize)> {
        let first = self.entries.first()?;
        (!used_in_xact(first.used)).then_some((first.used, first.handle))
    }

    /// Evicts the oldest entry if not used in the current transaction, returning its handle.
    pub fn evict_one(&mut self, used_in_xact: impl FnOnce(u64) -> bool) -> Option<usize> {
        let first = self.entries.first()?;
        if used_in_xact(first.used) {
            return None;
        }
        Some(self.entries.remove(0).handle)
    }

    /// Evicts and returns every opened entry handle (`policies_evict_all`).
    pub fn evict_all(&mut self) -> Vec<usize> {
        self.entries.drain(..).map(|e| e.handle).collect()
    }
}
