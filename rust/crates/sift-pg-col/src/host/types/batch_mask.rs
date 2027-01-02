use core::ptr::{self, NonNull};
use sift_abi::bits::{RowMask, bit_test, mask_words, words_for};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::c::{sift_host_alloc, sift_host_realloc};
use sift_pg_base::guard::err_from_buf;

#[derive(Debug)]
pub struct BatchMask {
    data: Option<NonNull<u64>>,
    len: usize,
}

impl BatchMask {
    pub fn is_absent(&self) -> bool {
        self.data.is_none()
    }

    pub fn bytes(&self) -> usize {
        self.len * size_of::<u64>()
    }

    fn storage(&self) -> Option<&[u64]> {
        // SAFETY: the owning batch keeps the initialized allocation live while borrowed.
        self.data.map(|p| unsafe { NonNull::slice_from_raw_parts(p, self.len).as_ref() })
    }

    fn storage_mut(&mut self) -> Option<&mut [u64]> {
        // SAFETY: only the batch writing this column has mutable access to its allocation.
        self.data.map(|p| unsafe { NonNull::slice_from_raw_parts(p, self.len).as_mut() })
    }

    pub fn words(&self, rows: u32) -> Option<&[u64]> {
        self.storage().map(|words| &words[..words_for(rows as usize)])
    }

    pub fn get(&self, row: u32) -> bool {
        self.storage().is_some_and(|words| bit_test(words, row as usize))
    }

    pub fn clear(&mut self, rows: u32) {
        if let Some(words) = self.storage_mut() {
            words[..words_for(rows as usize)].fill(0);
        }
    }

    fn allocate(&mut self, cx: Option<&HostMemCtx>, len: usize) -> Result<(), SiftError> {
        let mut err = SiftErrBuf::default();
        let bytes = len * size_of::<u64>();
        // SAFETY: the batch owns this allocation in its context. Initialize the tail before publishing the length.
        unsafe {
            let data = match self.data {
                Some(old) => sift_host_realloc(old.as_ptr().cast(), ptr::null_mut(), bytes, &mut err),
                None => sift_host_alloc(
                    cx.map_or(ptr::null_mut(), HostMemCtx::as_ptr),
                    ptr::null_mut(),
                    bytes,
                    align_of::<u64>(),
                    false,
                    &mut err,
                ),
            };
            let data = NonNull::new(data.cast::<u64>()).ok_or_else(|| err_from_buf(SiftStatus::ErrOom, &err))?;
            if len > self.len {
                let dst = sift_pg_base::view::counted_mut(data.as_ptr().cast::<core::mem::MaybeUninit<u64>>(), len);
                dst[self.len..].fill(core::mem::MaybeUninit::new(0));
            }
            self.data = Some(data);
            self.len = len;
        }
        Ok(())
    }

    pub fn resize(&mut self, rows: u32) -> Result<(), SiftError> {
        let len = mask_words(rows as usize);
        if self.data.is_some() && len != self.len {
            self.allocate(None, len)?;
        }
        Ok(())
    }

    pub fn ensure(&mut self, cx: Option<&HostMemCtx>, rows: u32) -> Result<RowMask<'_>, SiftError> {
        if self.data.is_none() {
            self.allocate(cx, mask_words(rows as usize))?;
        }
        self.storage_mut()
            .and_then(|words| RowMask::new(words, rows as usize))
            .ok_or_else(|| SiftError::invariant("short batch mask"))
    }
}
