//! `LIMIT K` without `ORDER BY` / `HAVING` / `DISTINCT` group-lock fast path (`LockSet`).
//!
//! Mirrors `src/agg/group/lock.{h,c}`: once the group table reaches `K` groups,
//! new groups are rejected and rows whose first integer key is outside the locked
//! key set are pruned before probing or reading aggregate inputs.

/// Maximum distinct first-key values held in `LockSet` (`SIFT_LOCK_SET_MAX`).
pub const LOCK_SET_MAX: usize = 255;

/// Locked first-key pre-filter built once a `LIMIT K` table fills to `K` groups.
#[derive(Clone, Debug, Default)]
pub struct LockSet {
    built: bool,
    usable: bool,
    vals: Vec<i64>,
}

impl LockSet {
    pub const fn new() -> Self {
        Self {
            built: false,
            usable: false,
            vals: Vec::new(),
        }
    }

    #[inline]
    pub const fn is_built(&self) -> bool {
        self.built
    }

    #[inline]
    pub const fn is_usable(&self) -> bool {
        self.usable
    }

    #[inline]
    pub fn values(&self) -> &[i64] {
        &self.vals
    }

    fn push_unique(&mut self, v: i64) -> bool {
        if self.vals.contains(&v) {
            return true;
        }
        if self.vals.len() >= LOCK_SET_MAX {
            self.vals.clear();
            return false;
        }
        self.vals.push(v);
        true
    }

    fn finish_build(&mut self) {
        self.vals.sort_unstable();
        self.usable = !self.vals.is_empty();
    }

    /// Builds `LockSet` directly from a slice of locked first-key values.
    pub fn build_from_values(&mut self, keys: &[Option<i64>]) {
        self.built = true;
        self.usable = false;
        self.vals.clear();
        for &k in keys {
            let Some(v) = k else {
                self.vals.clear();
                return;
            };
            if !self.push_unique(v) {
                return;
            }
        }
        self.finish_build();
    }
}
