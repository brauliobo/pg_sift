use super::{MAX_ALLOC_SIZE, host_pfree};
use crate::c::{
    sift_host_alloc, sift_host_buffile_close, sift_host_buffile_create_temp,
    sift_host_buffile_read_exact, sift_host_buffile_write, sift_host_realloc,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::spill::{JoinStep, SpoolStream};
use sift_host::SiftError;
const FAN_IN: usize = 8;
const SIFT_PAIR_INIT_ROWS: u32 = (4 * 1024) / 16;
use crate::abi::consts::SIFT_MEM_EXACT_BLOCK;
pub use crate::f2::scope::store::common::CSiftScopeMemberKey;
const _: () = assert!(size_of::<CSiftScopeMemberKey>() == 16);
use super::dj_rt::sift_pg_mem_would_exceed as sift_f2b_hook_mem_would_exceed;
use super::pg_leaf::{
    sift_f2b_hook_log_pair_sort, sift_f2b_hook_mem_info,
    sift_pg_mem_sort_kb as sift_f2b_hook_mem_sort_kb, sift_pg_mem_used as sift_f2b_hook_mem_used,
    sift_pg_spool_new_file as sift_f2b_hook_spool_new_file,
};
use super::twohop_rt::sift_f2s_join_via_step;
#[derive(Debug)]
pub struct ScopeSpool {
    owner: *mut sift_abi::handles::SiftRsOwned,
    mem: *mut c_void,
    root_cx: *mut HostMemCtx,
    keys: Option<Box<ScopeSpool>>,
    file: *mut HostBufFile,
    total: u64,
    at: u64,
    n: u32,
    page_rows: u32,
    run_rows: u32,
    passes: u32,
    reads: u64,
    writes: u64,
    comparisons: u64,
    run_limit: usize,
    rows: *mut CSiftScopeMemberKey,
}
fn new_file(mem: *mut u8) -> Result<*mut HostBufFile, SiftError> {
    let f = {
        let mut __ho_val = ptr::null_mut();
        let output = &mut __ho_val;
        (unsafe { sift_f2b_hook_spool_new_file(mem.cast(), output) }).map(|()| __ho_val)
    }?;
    let _ = sift_host_buffile_create_temp;
    Ok(f)
}
fn seek_row(file: *mut HostBufFile, row: u64) -> Result<(), SiftError> {
    let byte_off = row * (size_of::<CSiftScopeMemberKey>() as u64);
    let fileno = (byte_off / (1u64 << 30)) as i32;
    let offset = (byte_off % (1u64 << 30)) as i64;
    unsafe { sift_pg_base::c::buffile_seek(file, fileno, offset, 0) }
}
fn rw_rows(
    file: *mut HostBufFile,
    ptr: *mut u8,
    bytes: usize,
    write: bool,
) -> Result<(), SiftError> {
    unsafe {
        if bytes == 0 {
            return Ok(());
        }
        super::call_eb(|eb| {
            if write {
                sift_host_buffile_write(file, ptr.cast_const(), bytes, eb)
            } else {
                sift_host_buffile_read_exact(file, ptr, bytes, eb)
            }
        })
    }
}
fn write_rows(file: *mut HostBufFile, rows: &[CSiftScopeMemberKey]) -> Result<(), SiftError> {
    rw_rows(
        file,
        rows.as_ptr().cast::<u8>().cast_mut(),
        core::mem::size_of_val(rows),
        true,
    )
}
fn read_rows(file: *mut HostBufFile, dst: &mut [CSiftScopeMemberKey]) -> Result<(), SiftError> {
    rw_rows(
        file,
        dst.as_mut_ptr().cast::<u8>(),
        core::mem::size_of_val(dst),
        false,
    )
}
fn write_run(s: &mut ScopeSpool, rows: &mut [CSiftScopeMemberKey]) -> Result<(), SiftError> {
    if s.file.is_null() {
        s.file = new_file(s.mem.cast())?;
    }
    let mut comps = 0u64;
    sift_host::sort::sort_unstable_by(&mut rows[..], &mut |a, b| {
        comps += 1;
        a.cmp(b)
    });
    s.comparisons += comps;
    write_rows(s.file, rows)?;
    s.writes += rows.len() as u64;
    Ok(())
}
fn spill(s: &mut ScopeSpool) -> Result<(), SiftError> {
    let n = s.n as usize;
    let rows = unsafe { sift_pg_base::guard::opt_slice_mut(s.rows, n) };
    write_run(s, rows)?;
    if let Some(ref mut keys) = s.keys {
        for r in rows.iter_mut() {
            *r = CSiftScopeMemberKey {
                member: r.key,
                key: 0,
            };
        }
        write_run(keys, rows)?;
        keys.total += n as u64;
    }
    s.n = 0;
    Ok(())
}
struct MergeRun {
    at: u64,
    end: u64,
    pos: usize,
    page: Vec<CSiftScopeMemberKey>,
}
fn load_page(s: &mut ScopeSpool, r: &mut MergeRun) -> Result<(), SiftError> {
    let count = u64::from(s.page_rows).min(r.end - r.at) as usize;
    crate::pg::check_interrupts()?;
    seek_row(s.file, r.at)?;
    read_rows(s.file, &mut r.page[..count])?;
    r.pos = 0;
    s.reads += count as u64;
    Ok(())
}
fn merge_runs(
    s: &mut ScopeSpool,
    runs: &mut [MergeRun],
    out: *mut HostBufFile,
    start: u64,
    width: u64,
) -> Result<(), SiftError> {
    let mut n = 0usize;
    for (idx, i) in (start..s.total)
        .step_by(width as usize)
        .take(FAN_IN)
        .enumerate()
    {
        runs[idx].at = i;
        runs[idx].end = (i + width).min(s.total);
        load_page(s, &mut runs[idx])?;
        n = idx + 1;
    }
    loop {
        let mut winner: Option<usize> = None;
        for (idx, r) in runs.iter().enumerate().take(n) {
            if r.at < r.end {
                let row = r.page[r.pos];
                if winner.is_none_or(|w| row < runs[w].page[runs[w].pos]) {
                    winner = Some(idx);
                }
            }
        }
        let Some(w) = winner else {
            break;
        };
        let row = runs[w].page[runs[w].pos];
        write_rows(out, &[row])?;
        s.writes += 1;
        runs[w].at += 1;
        runs[w].pos += 1;
        if runs[w].at < runs[w].end && runs[w].pos == s.page_rows as usize {
            load_page(s, &mut runs[w])?;
        }
    }
    Ok(())
}
fn merge_passes(s: &mut ScopeSpool, run_rows: u32) -> Result<(), SiftError> {
    unsafe {
        let sort_kb = sift_f2b_hook_mem_sort_kb(128).max(1) as usize;
        let mut bytes = sort_kb * 1024 / 2;
        if sift_f2b_hook_mem_would_exceed(s.mem.cast(), bytes) {
            bytes = FAN_IN * 32 * size_of::<CSiftScopeMemberKey>();
        }
        let page_rows = (bytes / FAN_IN / size_of::<CSiftScopeMemberKey>()).max(1);
        s.page_rows = page_rows as u32;
        let mut runs: Vec<MergeRun> = (0..FAN_IN)
            .map(|_| MergeRun {
                at: 0,
                end: 0,
                pos: 0,
                page: vec![CSiftScopeMemberKey::default(); page_rows],
            })
            .collect();
        let (start_w, total) = (u64::from(run_rows), s.total);
        for width in core::iter::successors((start_w < total).then_some(start_w), |&w| {
            let nw = w * (FAN_IN as u64);
            (nw < total).then_some(nw)
        }) {
            let out = new_file(s.mem.cast())?;
            for i in (0..total).step_by(FAN_IN * (width as usize)) {
                merge_runs(s, &mut runs, out, i, width)?;
            }
            sift_host_buffile_close(s.file);
            s.file = out;
            s.passes += 1;
        }
        if !s.file.is_null() {
            seek_row(s.file, 0)?;
        }
        s.at = 0;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_spool_new(
    mem: *mut u8,
    kind: i32,
    spool_out: &mut *mut ScopeSpool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut root_cx, mut budget) = (ptr::null_mut(), 0usize);
        sift_f2b_hook_mem_info(mem.cast(), &mut root_cx, &mut budget);
        let indexed = kind == 1 || kind == 3; // SIFT_RUN_READ_INDEXED or SIFT_RUN_INDEXED
        let mut rows = SIFT_PAIR_INIT_ROWS;
        let mut bytes = (rows as usize) * size_of::<CSiftScopeMemberKey>();
        if sift_f2b_hook_mem_would_exceed(mem, bytes) {
            rows = (SIFT_MEM_EXACT_BLOCK / size_of::<CSiftScopeMemberKey>()).max(1) as u32;
            bytes = (rows as usize) * size_of::<CSiftScopeMemberKey>();
        }
        let mut eb = SiftErrBuf::default();
        let rows_ptr = sift_host_alloc(root_cx, ptr::null_mut(), bytes, 8, false, &mut eb);
        if rows_ptr.is_null() {
            return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
        }
        let run_limit = bytes.max((budget / 4).min(MAX_ALLOC_SIZE));
        let keys = indexed.then(|| {
            Box::new(ScopeSpool {
                owner: ptr::null_mut(),
                mem: mem.cast(),
                root_cx,
                keys: None,
                file: ptr::null_mut(),
                total: 0,
                at: 0,
                n: 0,
                page_rows: 0,
                run_rows: 0,
                passes: 0,
                reads: 0,
                writes: 0,
                comparisons: 0,
                run_limit: 0,
                rows: ptr::null_mut(),
            })
        });
        sift_f2b_hook_mem_used(mem);
        let spool = ScopeSpool {
            owner: ptr::null_mut(),
            mem: mem.cast(),
            root_cx,
            keys,
            file: ptr::null_mut(),
            total: 0,
            at: 0,
            n: 0,
            page_rows: 0,
            run_rows: rows,
            passes: 0,
            reads: 0,
            writes: 0,
            comparisons: 0,
            run_limit,
            rows: rows_ptr.cast::<CSiftScopeMemberKey>(),
        };
        let (raw, owner) = sift_pg_base::pg::mcxt::pg_own_box(root_cx, spool)?;
        (*raw).owner = owner;
        *spool_out = raw;
        Ok(())
    }
}
pub(crate) fn sift_scope_spool_spilled(s: &ScopeSpool) -> bool {
    !s.file.is_null()
}
pub(crate) fn sift_scope_spool_rows(s: &ScopeSpool, n: &mut u32) -> *mut CSiftScopeMemberKey {
    *n = s.n;
    s.rows
}
pub(crate) unsafe fn sift_rs_f2b_spool_put(
    s_ptr: *mut ScopeSpool,
    a: i64,
    b: i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *s_ptr;
        if s.n == s.run_rows {
            let bytes = (s.run_rows as usize).saturating_mul(2 * size_of::<CSiftScopeMemberKey>());
            let can_grow = s.file.is_null()
                && bytes <= s.run_limit
                && !sift_f2b_hook_mem_would_exceed(s.mem.cast(), bytes);
            if can_grow {
                let mut eb = SiftErrBuf::default();
                let new_p = sift_host_realloc(s.rows.cast(), ptr::null_mut(), bytes, &mut eb);
                if new_p.is_null() {
                    return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
                }
                s.rows = new_p.cast::<CSiftScopeMemberKey>();
                s.run_rows *= 2;
                sift_f2b_hook_mem_used(s.mem.cast());
            } else {
                spill(s)?;
            }
        }
        *s.rows.add(s.n as usize) = CSiftScopeMemberKey { member: a, key: b };
        s.n += 1;
        s.total += 1;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_spool_sort(
    s_ptr: *mut ScopeSpool,
    keys_out: &mut *mut ScopeSpool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *s_ptr;
        if s.file.is_null() {
            let rows = sift_pg_base::guard::opt_slice_mut(s.rows, s.n as usize);
            let mut comps = 0u64;
            sift_host::sort::sort_unstable_by(&mut rows[..], &mut |a, b| {
                comps += 1;
                a.cmp(b)
            });
            s.comparisons += comps;
            s.at = 0;
            *keys_out = ptr::null_mut();
            return Ok(());
        }
        spill(s)?;
        if !s.rows.is_null() {
            host_pfree(s.rows);
            s.rows = ptr::null_mut();
        }
        let rr = s.run_rows;
        merge_passes(s, rr)?;
        if let Some(ref mut keys) = s.keys {
            merge_passes(keys, rr)?;
        }
        let kptr = match s.keys.as_mut() {
            Some(k) => (&raw mut **k),
            None => ptr::null_mut(),
        };
        *keys_out = kptr;
        Ok(())
    }
}
pub(crate) fn sift_rs_f2b_spool_seek(
    s_ptr: &mut ScopeSpool,
    row: u64,
) -> Result<(), sift_host::SiftError> {
    let s = &mut *s_ptr;
    if !s.file.is_null() {
        seek_row(s.file, row)?;
    }
    s.at = row;
    Ok(())
}
impl ScopeSpool {
    pub(super) fn next_pair(&mut self) -> Result<Option<(i64, i64)>, SiftError> {
        if self.at == self.total {
            return Ok(None);
        }
        let row = if self.file.is_null() {
            unsafe { *self.rows.add(self.at as usize) }
        } else {
            let mut row = CSiftScopeMemberKey::default();
            read_rows(self.file, slice::from_mut(&mut row))?;
            self.reads += 1;
            row
        };
        self.at += 1;
        Ok(Some((row.member, row.key)))
    }
}
pub(crate) unsafe fn sift_scope_spool_free(s_ptr: *mut ScopeSpool) {
    unsafe {
        if s_ptr.is_null() {
            return;
        }
        let s = &mut *s_ptr;
        sift_f2b_hook_log_pair_sort(
            s.total,
            s.passes,
            s.reads,
            s.writes,
            s.comparisons,
            s.keys.is_some(),
        );
        if let Some(mut k) = s.keys.take() {
            sift_f2b_hook_log_pair_sort(k.total, k.passes, k.reads, k.writes, k.comparisons, false);
            if !k.file.is_null() {
                sift_host_buffile_close(k.file);
                k.file = ptr::null_mut();
            }
            if !k.rows.is_null() {
                host_pfree(k.rows);
                k.rows = ptr::null_mut();
            }
        }
        if !s.file.is_null() {
            sift_host_buffile_close(s.file);
            s.file = ptr::null_mut();
        }
        if !s.rows.is_null() {
            host_pfree(s.rows);
            s.rows = ptr::null_mut();
        }
        let _ = s.root_cx;
        let owner = s.owner;
        if !owner.is_null() {
            sift_pg_base::pg::externs::sift_rs_owned_drop(owner);
        }
    }
}
struct SpoolRef(*mut ScopeSpool);
impl sift_f2_scope_store::spill::SpoolStream for SpoolRef {
    type Error = SiftError;
    fn sort(&mut self) -> Result<(), SiftError> {
        let mut keys_out = ptr::null_mut();
        unsafe { sift_rs_f2b_spool_sort(self.0, &mut keys_out) }
    }
    fn next_pair(&mut self) -> Result<Option<(i64, i64)>, SiftError> {
        unsafe { (*self.0).next_pair() }
    }
    fn seek(&mut self, pos: u64) -> Result<(), SiftError> {
        unsafe { sift_rs_f2b_spool_seek(&mut *self.0, pos) }
    }
    fn put_pair(&mut self, a: i64, b: i64) -> Result<(), SiftError> {
        unsafe { sift_rs_f2b_spool_put(self.0, a, b) }
    }
}
pub(crate) fn sift_rs_f2b_spool_join_via(
    groups: *mut ScopeSpool,
    hop: *mut ScopeSpool,
    out: *mut ScopeSpool,
) -> Result<(), sift_host::SiftError> {
    let mut g = SpoolRef(groups);
    let mut h = SpoolRef(hop);
    let mut o = SpoolRef(out);
    sift_f2_scope_store::spill::join_via_spools(
        &mut g,
        &mut h,
        &mut o,
        || crate::pg::check_interrupts(),
        |step| sift_f2s_join_via_step(step == JoinStep::EmitKeys),
    )
}
#[inline]
unsafe fn remap_raw_code(codes: *const u32, code: i64) -> i64 {
    if !codes.is_null() && code < 0 {
        i64::from(unsafe { *codes.add((-1 - code) as usize) })
    } else {
        code
    }
}
pub(crate) unsafe fn sift_rs_f2b_spool_remap_codes(
    pairs_io: &mut *mut ScopeSpool,
    mem: *mut u8,
    member_codes: *const u32,
    key_codes: *const u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pairs = *pairs_io;
        let spilled = sift_scope_spool_spilled(&*pairs);
        if spilled {
            let mut mapped = ptr::null_mut();
            sift_rs_f2b_spool_new(mem, 3, &mut mapped)?;
            let mut src = SpoolRef(pairs);
            let mut dst = SpoolRef(mapped);
            src.sort()?;
            while let Some((a, b)) = src.next_pair()? {
                crate::pg::check_interrupts()?;
                let (ra, rb) = (
                    remap_raw_code(member_codes, a),
                    remap_raw_code(key_codes, b),
                );
                dst.put_pair(ra, rb)?;
            }
            sift_scope_spool_free(pairs);
            *pairs_io = mapped;
        } else {
            let mut n = 0u32;
            let rows = sift_scope_spool_rows(&*pairs, &mut n);
            let sl = if n == 0 || rows.is_null() {
                &mut [][..]
            } else {
                sift_pg_base::guard::opt_slice_mut(rows, n as usize)
            };
            for row in sl.iter_mut() {
                crate::pg::check_interrupts()?;
                row.member = remap_raw_code(member_codes, row.member);
                row.key = remap_raw_code(key_codes, row.key);
            }
        }
        Ok(())
    }
}
