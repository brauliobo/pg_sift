use super::{SiftScopeCubeAccC, SiftScopeDSetC};
use sift_f2_cube::abi_consts::SIFT_SCOPE_DSET_CAP;
use sift_f2_cube::extrema_sub::{dset_normalize_slice, dset_slice_contains_all};
use sift_host::SiftError;
use sift_pg_base::pg::{palloc0_checked, repalloc_checked};

impl Drop for SiftScopeDSetC {
    fn drop(&mut self) {
        if !self.ids.is_null() {
            unsafe { crate::c::sift_host_free(self.ids) };
        }
    }
}

impl SiftScopeDSetC {
    pub fn clear(&mut self) {
        self.n = 0;
        self.sorted = 0;
        self.overflow = false;
    }

    pub fn count(&self) -> u32 {
        self.n
    }

    pub fn bytes(&self) -> usize {
        size_of::<Self>() + self.cap as usize * size_of::<i64>()
    }

    fn overflow(&mut self) {
        *self = Self { overflow: true, ..Self::default() };
    }

    fn initialized(&mut self) -> &mut [i64] {
        // SAFETY: append publishes the count after copying the IDs.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.ids, self.n as usize) }
    }

    pub fn normalized(&mut self) -> &[i64] {
        if self.sorted != self.n {
            let prefix = self.sorted as usize;
            let ids = self.initialized();
            match dset_normalize_slice(ids, prefix, SIFT_SCOPE_DSET_CAP as usize) {
                Some(n) => {
                    self.n = n as u32;
                    self.sorted = self.n;
                }
                None => self.overflow(),
            }
        }
        self.initialized()
    }

    pub fn retain(&mut self, mut keep: impl FnMut(i64) -> Result<bool, SiftError>) -> Result<(), SiftError> {
        let prefix = self.sorted as usize;
        let ids = self.initialized();
        let mut kept = 0;
        let mut sorted = 0;
        for i in 0..ids.len() {
            if keep(ids[i])? {
                ids[kept] = ids[i];
                kept += 1;
                if i < prefix {
                    sorted += 1;
                }
            }
        }
        self.n = kept as u32;
        self.sorted = sorted;
        Ok(())
    }

    fn append(&mut self, mut ids: &[i64]) -> Result<(), SiftError> {
        while !ids.is_empty() && !self.overflow {
            if self.n == SIFT_SCOPE_DSET_CAP {
                let full = self.normalized();
                if full.len() == SIFT_SCOPE_DSET_CAP as usize {
                    if !dset_slice_contains_all(full, ids) {
                        self.overflow();
                    }
                    break;
                }
                if self.overflow {
                    break;
                }
            }
            let take = ids.len().min((SIFT_SCOPE_DSET_CAP - self.n) as usize);
            let next = self.n + take as u32;
            if next > self.cap {
                let cap = (self.cap * 2).max(16).max(next).min(SIFT_SCOPE_DSET_CAP);
                let bytes = cap as usize * size_of::<i64>();
                self.ids = unsafe { repalloc_checked(self.ids.cast(), bytes)? }.cast();
                self.cap = cap;
            }
            unsafe { sift_pg_base::guard::copy_opt(ids.as_ptr(), self.ids.add(self.n as usize), take) };
            self.n = next;
            ids = &ids[take..];
            if self.n - self.sorted > self.sorted.max(64) || self.n >= SIFT_SCOPE_DSET_CAP {
                self.normalized();
            }
        }
        Ok(())
    }
}

impl SiftScopeCubeAccC {
    /// # Safety
    /// The cube owns its sets in a live memory context. The input does not alias the destination.
    pub unsafe fn append_dset(&mut self, d: usize, ids: Option<&[i64]>) -> Result<(), SiftError> {
        if matches!(ids, Some([])) {
            return Ok(());
        }
        let slot = &mut self.dset[d];
        if slot.is_null() {
            *slot = palloc0_checked(size_of::<SiftScopeDSetC>())?.cast();
        }
        let set = unsafe { &mut **slot };
        match ids {
            Some(values) => set.append(values),
            None => {
                set.overflow();
                Ok(())
            }
        }
    }
}
