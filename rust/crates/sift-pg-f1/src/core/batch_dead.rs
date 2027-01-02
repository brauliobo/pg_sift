use crate::core::{SiftColBatchC, words_of};
use crate::table::host_helpers::{host_alloc, host_free};
use core::ffi::c_int;
use core::mem::size_of;
pub extern "C" fn sift_cbatch_mark_dead(b: Option<&mut SiftColBatchC>, keys: Option<&u64>, n: c_int) {
    let (Some(br), Some(keys)) = (b, keys) else {
        return;
    };
    if n <= 0 || br.nrows == 0 || br.keys.is_null() {
        return;
    }
    unsafe {
        if br.deadrows < br.nrows {
            let words = words_of(br.nrows);
            let dead = host_alloc(br.mcxt, words * size_of::<u64>(), 8, true).cast::<u64>();
            if dead.is_null() {
                return;
            }
            if br.ndead > 0 && !br.dead.is_null() {
                sift_pg_base::guard::copy_opt(br.dead, dead, (br.deadrows / 64) as usize);
            }
            if !br.dead.is_null() {
                host_free(br.dead);
            }
            br.dead = dead;
            br.deadrows = (words as u32) * 64;
        }
        let (bkeys, kslice, dead) = (
            crate::guard::opt_slice(br.keys, br.nrows as usize),
            crate::guard::opt_slice(core::ptr::from_ref(keys), n.max(0) as usize),
            crate::guard::opt_slice_mut(br.dead, (br.deadrows / 64) as usize),
        );
        let mut r = 0usize;
        for &key in kslice {
            r += bkeys[r..].partition_point(|&k| k < key);
            if r < bkeys.len() && bkeys[r] == key {
                let w = r >> 6;
                let bit = 1u64 << (r & 63);
                if (dead[w] & bit) == 0 {
                    dead[w] |= bit;
                    br.ndead += 1;
                }
            }
        }
    }
}
#[cfg(feature = "host-pg")]
#[derive(Debug)]
pub(crate) struct FoundColumns {
    range: core::ops::Range<usize>,
    batch: core::ptr::NonNull<SiftColBatchC>,
}
#[cfg(feature = "host-pg")]
impl FoundColumns {
    pub(crate) fn new(
        cx: &sift_abi::HostMemCtx,
        schema: &crate::table::col::api::SiftColSchema,
    ) -> Result<Option<Self>, sift_host::SiftError> {
        let mut found = schema
            .cols()
            .iter()
            .enumerate()
            .filter(|(_, col)| col.flags & sift_col_api::schema::SIFT_COLD_FOUND != 0)
            .map(|(i, _)| i);
        let Some(first) = found.next() else { return Ok(None) };
        let end = found.next_back().unwrap_or(first) + 1;
        let batch = { crate::leaf::arena_sort::cbatch_create_try(cx, schema)? };
        Ok(Some(Self { range: first..end, batch: batch.into() }))
    }
    pub(crate) fn with_view<R>(&mut self, src: &SiftColBatchC, apply: impl FnOnce(&mut SiftColBatchC) -> R) -> R {
        unsafe {
            let own = self.batch.as_mut();
            let ncols = (*src.schema).ncols();
            let (src_cols, src_dicts) =
                (crate::guard::opt_slice(src.col, ncols), crate::guard::opt_slice(src.dict, ncols));
            let (cols, dicts) =
                (crate::guard::opt_slice_mut(own.col, ncols), crate::guard::opt_slice_mut(own.dict, ncols));
            for range in [0..self.range.start, self.range.end..ncols] {
                sift_pg_base::guard::copy_opt(
                    src_cols[range.clone()].as_ptr(),
                    cols[range.clone()].as_mut_ptr(),
                    range.len(),
                );
                dicts[range.clone()].copy_from_slice(&src_dicts[range.clone()]);
            }
            for i in self.range.clone() {
                let col = &mut cols[i];
                super::reset_cvals_bitmaps(col, col.cap, false, true);
                if let Some(dict) = dicts[i].as_mut() {
                    crate::table::col::dict::cdict_reset(dict);
                }
            }
            let mut view = SiftColBatchC {
                mcxt: own.mcxt,
                col: own.col,
                dict: own.dict,
                image: Default::default(),
                ..src.clone()
            };
            apply(&mut view)
        }
    }
}
