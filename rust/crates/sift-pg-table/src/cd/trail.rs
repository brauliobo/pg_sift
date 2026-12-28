use crate::cd::bridge::CSiftColDeltaAnchor;
use crate::cd::dir_cov_pg::CSiftColDeltaDirEntry as DirEntry;
pub use crate::cd::dir_cov_pg::CSiftExtent;
use crate::common::{host_call, sift_col_delta_check_link};
use crate::host_helpers::host_alloc;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_table_f2::col_delta::trail::{TrailHost, TrailState};
use sift_table_f2::col_delta::watch_exec::WalkAnchor;
pub type TrailReadBlkTryFn = unsafe fn(
    ctx: *mut c_void,
    blk: u32,
    dst: *mut c_char,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus;
struct PgTrailHost {
    read_fn: TrailReadBlkTryFn,
    read_ctx: *mut c_void,
}
impl TrailHost for PgTrailHost {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        crate::pg::check_interrupts()
    }
    fn read_and_check_page(
        &mut self,
        blk: u32,
        dst: &mut [u8],
    ) -> Result<Option<&'static CStr>, SiftError> {
        let mut why = ptr::null();
        host_call(|eb| unsafe {
            (self.read_fn)(
                self.read_ctx,
                blk,
                dst.as_mut_ptr().cast::<c_char>(),
                &mut why,
                eb,
            )
        })?;
        Ok(unsafe { crate::common::finish_page_check(dst, why) })
    }
    fn check_link(&self, page: &[u8], depth: i32, prev_blk: u32) -> Option<&'static CStr> {
        unsafe {
            let why = sift_col_delta_check_link(page.as_ptr(), depth, prev_blk);
            if why.is_null() {
                None
            } else {
                Some(CStr::from_ptr(why))
            }
        }
    }
}
#[derive(Debug)]
pub struct SiftRsTrailOpenArgs<'a0, 'a1, 'a2> {
    pub part_id: u64,
    pub anchor: &'a0 CSiftColDeltaAnchor,
    pub entries: *const DirEntry,
    pub dir_blks: *const u32,
    pub ndir: c_int,
    pub pre: *const TrailState,
    pub read_fn: TrailReadBlkTryFn,
    pub read_ctx: *mut c_void,
    pub out_handle: &'a1 mut *mut c_void,
    pub why_out: &'a2 mut *const c_char,
}
pub unsafe fn sift_rs_trail_open(
    SiftRsTrailOpenArgs {
        part_id,
        anchor,
        entries,
        dir_blks,
        ndir,
        pre,
        read_fn,
        read_ctx,
        out_handle,
        why_out,
    }: SiftRsTrailOpenArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    let (anc, ent_blks_opt, d_blks, pre_ref) = unsafe {
        *out_handle = ptr::null_mut();
        *why_out = ptr::null();
        let a = *anchor;
        let walk_a = WalkAnchor {
            magic: a.magic,
            version: a.version,
            npages: a.npages,
            delta_head_blkno: a.delta_head_blkno,
            flags: a.flags,
            pad: a.pad,
        };
        let eb_opt = if !entries.is_null() {
            Some(
                opt_slice(entries, usize::from(a.npages))
                    .iter()
                    .map(|e| e.blkno)
                    .collect::<Vec<u32>>(),
            )
        } else {
            None
        };
        let db = opt_slice(dir_blks, ndir.max(0) as usize).to_vec();
        let pr = pre.cast::<TrailState>().as_ref();
        (walk_a, eb_opt, db, pr)
    };
    let mut trail = Box::new(TrailState::new(part_id));
    let mut host = PgTrailHost { read_fn, read_ctx };
    if let Some(why) =
        trail.finish_open(&mut host, anc, ent_blks_opt.as_deref(), d_blks, pre_ref)?
    {
        *why_out = why.as_ptr();
        return Ok(());
    }
    *out_handle = Box::into_raw(trail).cast();
    Ok(())
}
pub unsafe fn sift_rs_trail_free(ptr: *mut TrailState) {
    if !ptr.is_null() {
        let _ = unsafe { Box::from_raw(ptr.cast::<TrailState>()) };
    }
}
#[derive(Debug)]
pub struct SiftRsTrailReadPageArgs<'a0, 'a1> {
    pub ptr: *mut TrailState,
    pub idx: c_int,
    pub read_fn: TrailReadBlkTryFn,
    pub read_ctx: *mut c_void,
    pub page_out: &'a0 mut *const c_char,
    pub nrec_out: *mut u32,
    pub first_seq_out: *mut u32,
    pub why_out: &'a1 mut *const c_char,
}
pub unsafe fn sift_rs_trail_read_page(
    SiftRsTrailReadPageArgs {
        ptr,
        idx,
        read_fn,
        read_ctx,
        page_out,
        nrec_out,
        first_seq_out,
        why_out,
    }: SiftRsTrailReadPageArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(trail) = ptr.cast::<TrailState>().as_mut() else {
            return Ok(());
        };
        let mut host = PgTrailHost { read_fn, read_ctx };
        let i = idx.max(0) as usize;
        match trail.read_page_at(&mut host, i)? {
            Ok(nrec) => {
                let meta = trail.meta_at(i);
                *why_out = ptr::null();
                *page_out = trail.page_buf.as_ptr().cast::<c_char>();
                sift_pg_base::guard::write_opt(nrec_out, nrec);
                sift_pg_base::guard::write_opt(first_seq_out, meta.first_seq);
            }
            Err(why) => {
                *why_out = why.as_ptr();
            }
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsTrailInfoArgs {
    pub ptr: *const TrailState,
    pub npages_out: *mut c_int,
    pub ndir_out: *mut c_int,
    pub from_out: *mut c_int,
    pub nrecords_out: *mut u32,
    pub head_gen_out: *mut u64,
    pub min_xid_out: *mut u64,
    pub prefix_held_out: *mut bool,
}
pub unsafe fn sift_rs_trail_info(
    SiftRsTrailInfoArgs {
        ptr,
        npages_out,
        ndir_out,
        from_out,
        nrecords_out,
        head_gen_out,
        min_xid_out,
        prefix_held_out,
    }: SiftRsTrailInfoArgs,
) {
    unsafe {
        let Some(t) = ptr.cast::<TrailState>().as_ref() else {
            sift_pg_base::guard::write_opt(npages_out, 0);
            return;
        };
        if !npages_out.is_null() {
            *npages_out = t.pages.len() as c_int;
        }
        if !ndir_out.is_null() {
            *ndir_out = t.dir_blks.len() as c_int;
        }
        sift_pg_base::guard::write_opt(from_out, t.from as c_int);
        sift_pg_base::guard::write_opt(nrecords_out, t.nrecords);
        sift_pg_base::guard::write_opt(head_gen_out, t.head_gen);
        sift_pg_base::guard::write_opt(min_xid_out, t.min_xid);
        sift_pg_base::guard::write_opt(prefix_held_out, t.prefix_held);
    }
}
pub unsafe fn sift_rs_trail_set_from(ptr: *mut TrailState, from: c_int) {
    if let Some(t) = unsafe { ptr.cast::<TrailState>().as_mut() } {
        t.from = from.max(0) as usize;
    }
}
pub unsafe fn sift_rs_trail_page_meta(
    ptr: *const TrailState,
    idx: c_int,
    nrec_out: &mut u32,
) -> u32 {
    let Some(t) = (unsafe { ptr.cast::<TrailState>().as_ref() }) else {
        return u32::MAX;
    };
    let Some(m) = t.pages.get(idx.max(0) as usize) else {
        return u32::MAX;
    };
    *nrec_out = m.nrecords;
    m.blk
}
pub unsafe fn sift_rs_trail_dir_blk_at(ptr: *const TrailState, idx: c_int) -> u32 {
    unsafe { ptr.cast::<TrailState>().as_ref() }
        .and_then(|t| t.dir_blks.get(idx.max(0) as usize).copied())
        .unwrap_or(u32::MAX)
}
pub unsafe fn sift_rs_trail_extents(
    ptr: *const TrailState,
    from: c_int,
    count: c_int,
    n_out: &mut c_int,
) -> *mut CSiftExtent {
    unsafe {
        let Some(t) = ptr.cast::<TrailState>().as_ref() else {
            *n_out = 0;
            return ptr::null_mut();
        };
        let start = from.max(0) as usize;
        let len = if count > 0 {
            (count as usize).min(t.pages.len().saturating_sub(start))
        } else {
            t.pages.len().saturating_sub(start)
        };
        let alloc_n = len.max(1);
        let buf = host_alloc(
            ptr::null_mut(),
            alloc_n * size_of::<CSiftExtent>(),
            4,
            false,
        )
        .cast::<CSiftExtent>();
        if buf.is_null() {
            return ptr::null_mut();
        }
        for i in 0..len {
            *buf.add(i) = CSiftExtent {
                start: t.pages[start + i].blk,
                nblocks: 1,
            };
        }
        *n_out = len as c_int;
        buf
    }
}
pub unsafe fn sift_rs_trail_copy_dir_blks(
    ptr: *const TrailState,
    ndir_out: &mut c_int,
) -> *mut u32 {
    unsafe {
        let Some(t) = ptr.cast::<TrailState>().as_ref() else {
            *ndir_out = 0;
            return ptr::null_mut();
        };
        *ndir_out = t.dir_blks.len() as c_int;
        if t.dir_blks.is_empty() {
            return ptr::null_mut();
        }
        let buf = host_alloc(
            ptr::null_mut(),
            t.dir_blks.len() * size_of::<u32>(),
            4,
            false,
        )
        .cast::<u32>();
        if !buf.is_null() {
            ptr::copy_nonoverlapping(t.dir_blks.as_ptr(), buf, t.dir_blks.len());
        }
        buf
    }
}
