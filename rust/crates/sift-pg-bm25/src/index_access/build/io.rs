use crate::dispatch::io::{pg_spool_delete, spool_export, spool_open, spool_shared_named};
use crate::guard::opt_slice;
use crate::host::{pg_alloc_res, pg_spool_close, spool_read, spool_write, unwrap_or_raise};
use crate::index_access::build::progress::extract_buffile_read_at_rs;
use crate::index_access::guarded_call;
use crate::index_access::host::build::{Bm25aRunMeta, BuildStorage};
use crate::index_access::ranges_exec::{build_storage, rng_field};
use crate::index_access::requests;
use crate::index_access::requests::Request;
use crate::runs::entry::CRunHome as ApiRunHome;
use crate::runs::entry::{run_new_home, runs_run_note_term, sift_run_file};
use crate::runs::{
    CRunHome, CRunIO, CSiftRun, CSiftSpoolRef, io_put_attrs_rs, io_put_rs, io_varint_rs,
    sift_rs_r3_io_init_write, sift_rs_r3_run_finish, sift_rs_r3_run_sample,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;
use sift_host::SiftError;
#[repr(C)]
#[derive(Copy, Clone)]
struct KeyRow {
    key: u64,
    blk: u32,
    off: u16,
    _pad: u16,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct CBuildRun {
    storage: CSiftSpoolRef,
    id: c_int,
    nfields: c_int,
    ndocs: u64,
    sum_dl: u64,
    trailer: u64,
    maxdf: u64,
    maxblob: u64,
    dict: u64,
    sum_fdl: [u64; SIFT_MAX_FIELDS],
}
sift_pg_base::from_zeros!(CBuildRun);
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CBuildPart {
    nruns: c_int,
    runs: CSiftSpoolRef,
}
#[inline]
pub(crate) fn fmt_cstr_buf(buf: &mut [u8], args: core::fmt::Arguments<'_>) -> *const c_char {
    use core::fmt::Write;
    struct CStrWriter<'a>(&'a mut [u8], usize);
    impl Write for CStrWriter<'_> {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let b = s.as_bytes();
            let n = b.len().min(self.0.len().saturating_sub(self.1 + 1));
            self.0[self.1..self.1 + n].copy_from_slice(&b[..n]);
            self.1 += n;
            Ok(())
        }
    }
    let mut w = CStrWriter(buf, 0);
    let _ = w.write_fmt(args);
    let len = w.1;
    buf[len] = 0;
    buf.as_ptr().cast()
}
#[inline]
fn fmt_ufile(buf: &mut [u8; 40], s: c_int, p: c_int) -> *const c_char {
    fmt_cstr_buf(buf, format_args!("sift-unique-{s}-{p}"))
}
pub(crate) unsafe fn build_run_meta_rs(run: *const CSiftRun, out: &mut Bm25aRunMeta) {
    unsafe {
        let r = &*run;
        let m = &mut *out;
        *m = Bm25aRunMeta::default();
        m.ndocs = r.ndocs;
        m.sum_dl = r.sum_dl;
        m.trailer = r.trailer;
        m.maxdf = r.maxdf;
        m.maxblob = r.maxblob;
        m.dict = r.dict;
        m.level = r.level;
        m.id = r.id;
        m.worker = r.worker;
        m.nfields = r.nfields;
        m.is_spilled = r.storage.mem < r.storage.len;
        m.resident_bytes = sift_pg_core::sys::runtime::spool::sift_spool_resident(r.storage);
        let nf = (r.nfields.max(0) as usize).min(SIFT_MAX_FIELDS);
        if nf > 0 {
            let fdl = run.add(1).cast::<u64>();
            sift_pg_base::guard::copy_opt(fdl, m.sum_fdl.as_mut_ptr(), nf);
        }
    }
}
pub(crate) unsafe fn build_run_set_level_rs(run: *mut CSiftRun, level: i32) {
    unsafe { (*run).level = level };
}
pub(crate) unsafe fn build_home_merge_progress_rs(
    home: *mut CRunHome,
    set_cb: bool,
    cb: Option<unsafe extern "C" fn(u64, u64)>,
    done_out: &mut u64,
    total_out: &mut u64,
    add_total: u64,
) {
    unsafe {
        let h = &mut *home;
        if set_cb {
            h.merge_done = 0;
            h.merge_total = add_total;
            h.progress = cb;
        }
        *done_out = h.merge_done;
        *total_out = h.merge_total;
    }
}
pub(crate) unsafe fn build_forget_file_rs(index: *mut HostRel) {
    unsafe {
        let loc = crate::dispatch::live::pg_rel_locator(index);
        if !loc.is_null() {
            crate::entry::cache_api::sift_segcache_drop_file(loc);
            crate::prefix_cache::sift_prefix_drop_file(loc);
            crate::deadkeys::sift_deadkeys_drop_file(loc);
            crate::wmemo::sift_wide_memo_drop_file(loc);
            crate::entry::misc_api::sift_estimate_drop_file(loc);
        }
    }
}
pub(crate) unsafe fn build_par_hand_over_rs(
    shared: *mut c_void,
    part: *mut CBuildPart,
    worker: c_int,
    runs: *mut *mut c_void,
    nruns: c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let BuildStorage { fs, arena, .. } = build_storage(shared);
            let mf = unwrap_or_raise(spool_shared_named(arena, fs, sift_run_file(worker, -1)));
            let runs = runs.cast::<*mut CSiftRun>();
            for &run in opt_slice(runs, nruns.max(0) as usize) {
                let r = &*run;
                let mut m = CBuildRun {
                    storage: r.storage,
                    id: r.id,
                    nfields: r.nfields,
                    ndocs: r.ndocs,
                    sum_dl: r.sum_dl,
                    trailer: r.trailer,
                    maxdf: r.maxdf,
                    maxblob: r.maxblob,
                    dict: r.dict,
                    sum_fdl: [0; SIFT_MAX_FIELDS],
                };
                let nf = (r.nfields.max(0) as usize).min(SIFT_MAX_FIELDS);
                if nf > 0 {
                    let fdl = run.add(1).cast::<u64>();
                    sift_pg_base::guard::copy_opt(fdl, m.sum_fdl.as_mut_ptr(), nf);
                }
                unwrap_or_raise(spool_write(
                    mf,
                    (&raw const m).cast(),
                    size_of::<CBuildRun>(),
                ));
            }
            let href = unwrap_or_raise(spool_export(mf.cast()));
            *part = CBuildPart { nruns, runs: href };
        })
    }
}
pub(crate) unsafe fn build_par_adopt_runs_rs(
    ldr: *mut sift_abi::HostParallelLeader,
    cxt: *mut sift_abi::HostMemCtx,
    emit: unsafe extern "C" fn(*mut c_void, *mut c_void),
    emit_ctx: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let a = requests::AdoptRuns {
                leader: ldr.cast(),
                ..Default::default()
            }
            .invoke_checked();
            let sh = a.home;
            let parts = a.runs.cast::<CBuildPart>();
            let nw = a.workers as c_int;
            let BuildStorage { fs, arena, .. } = build_storage(sh);
            for (worker, &pt) in opt_slice(parts, nw.max(0) as usize).iter().enumerate() {
                let w = worker as c_int;
                let mf = unwrap_or_raise(spool_open(arena, fs, sift_run_file(w, -1), pt.runs));
                for _ in 0..pt.nruns {
                    let mut m = <CBuildRun as sift_pg_base::zero::FromZeros>::new_zeroed();
                    unwrap_or_raise(spool_read(mf, (&raw mut m).cast(), size_of::<CBuildRun>()));
                    let nf = (m.nfields.max(0) as usize).min(SIFT_MAX_FIELDS);
                    let r = unwrap_or_raise(pg_alloc_res::<CSiftRun>(
                        cxt,
                        size_of::<CSiftRun>() + nf * size_of::<u64>(),
                        true,
                        false,
                    ));
                    *r = CSiftRun {
                        spool: ptr::null_mut(),
                        arena,
                        storage: m.storage,
                        resident_limit: 0,
                        ndocs: m.ndocs,
                        maxdf: m.maxdf,
                        maxblob: m.maxblob,
                        dict: m.dict,
                        sum_dl: m.sum_dl,
                        trailer: m.trailer,
                        level: 0,
                        fileset: fs,
                        worker: w,
                        id: m.id,
                        nfields: m.nfields,
                    };
                    if nf > 0 {
                        sift_pg_base::guard::copy_opt(
                            m.sum_fdl.as_ptr(),
                            r.add(1).cast::<u64>(),
                            nf,
                        );
                    }
                    emit(emit_ctx, r.cast());
                }
                pg_spool_close(mf);
                pg_spool_delete(arena.cast(), fs.cast(), sift_run_file(w, -1), pt.runs);
            }
            let _ = rng_field(sh, 9, |c| c.index = 4);
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn build_unique_spool_write_rs(
    shared: *mut c_void,
    cxt: *mut sift_abi::HostMemCtx,
    worker: c_int,
    part: c_int,
    spool_slot: &mut *mut c_void,
    key: u64,
    blk: u32,
    off: u16,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            if (*spool_slot).is_null() {
                let BuildStorage { fs, arena, .. } = build_storage(shared);
                let mut name = [0u8; 40];
                let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cxt);
                let res = spool_shared_named(arena, fs, fmt_ufile(&mut name, worker, part));
                drop(_old_mcxt);
                *spool_slot = unwrap_or_raise(res);
            }
            let row = KeyRow {
                key,
                blk,
                off,
                _pad: 0,
            };
            unwrap_or_raise(spool_write(
                *spool_slot,
                (&raw const row).cast(),
                size_of::<KeyRow>(),
            ));
        })
    }
}
pub(crate) unsafe fn build_unique_spool_export_rs(
    shared: *mut c_void,
    worker: c_int,
    part: c_int,
    spool: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut r = unwrap_or_raise(spool_export(spool.cast()));
            let _ = rng_field(shared, 6, |a| {
                a.index = i64::from(worker);
                a.field = i64::from(part);
                a.data = (&raw mut r).cast();
                a.flag = true;
            });
        })
    }
}
pub(crate) unsafe fn build_unique_part_read_rs(
    shared: *mut c_void,
    source: c_int,
    part: c_int,
    cb: unsafe extern "C" fn(*mut c_void, u64, u32, u16) -> SiftStatus,
    cb_ctx: *mut c_void,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe {
        let BuildStorage { fs, arena, .. } = build_storage(shared);
        let mut href = CSiftSpoolRef::default();
        let _ = rng_field(shared, 6, |a| {
            a.index = i64::from(source);
            a.field = i64::from(part);
            a.data = (&raw mut href).cast();
            a.flag = false;
        });
        let mut name = [0u8; 40];
        let nm = fmt_ufile(&mut name, source, part);
        let sp = unwrap_or_raise(spool_open(arena, fs, nm, href));
        for _ in (0..href.len).step_by(size_of::<KeyRow>()) {
            let mut row = KeyRow {
                key: 0,
                blk: 0,
                off: 0,
                _pad: 0,
            };
            unwrap_or_raise(spool_read(sp, (&raw mut row).cast(), size_of::<KeyRow>()));
            let _ = cb(cb_ctx, row.key, row.blk, row.off);
        }
        pg_spool_close(sp);
        pg_spool_delete(arena.cast(), fs.cast(), nm, href);
    })
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn extract_doc_run_io_rs(
    op: c_int,
    cxt: *mut sift_abi::HostMemCtx,
    home: *mut ApiRunHome,
    budget: usize,
    fields: c_int,
    positions: bool,
    attr_layout: u16,
    key: u64,
    dl: u32,
    fdl: *const u16,
    attrs: *const i64,
    nulls: u8,
    term_hdr: *const u8,
    hdr_len: usize,
    term_name: *const u8,
    term_len: c_int,
    pos_file: *mut sift_abi::HostBufFile,
    pos_bytes: u64,
    pos_hdr: usize,
    io_slot: &mut *mut c_void,
    run_slot: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            if op == 0 {
                let io_raw = unwrap_or_raise(pg_alloc_res::<CRunIO>(
                    ptr::null_mut(),
                    size_of::<CRunIO>(),
                    true,
                    false,
                ));
                let io = &mut *io_raw;
                let run = run_new_home(cxt, home, fields);
                unwrap_or_raise((|| -> Result<(), SiftError> {
                    sift_rs_r3_io_init_write(io, run, budget)?;
                    let meta = &mut *run;
                    meta.ndocs = 1;
                    meta.sum_dl = u64::from(dl);
                    io_varint_rs(io, 1)?;
                    io_varint_rs(io, u64::from(positions))?;
                    io_varint_rs(io, fields as u64)?;
                    io_varint_rs(io, u64::from(attr_layout))?;
                    io_varint_rs(io, key)?;
                    io_varint_rs(io, u64::from(dl))?;
                    let run_fdl = run.add(1).cast::<u64>();
                    for (f, &value) in opt_slice(fdl, fields.max(0) as usize).iter().enumerate() {
                        let fv = u64::from(value);
                        run_fdl.add(f).write(fv);
                        io_varint_rs(io, fv)?;
                    }
                    if attr_layout != 0 {
                        io_put_attrs_rs(io, attr_layout, attrs, nulls)?;
                    }
                    Ok(())
                })());
                *io_slot = io_raw.cast();
                *run_slot = run.cast();
            } else if op == 2 {
                let io = &mut *(*io_slot).cast::<CRunIO>();
                let run = (*run_slot).cast::<CSiftRun>();
                crate::host::unwrap_or_raise((|| -> Result<(), SiftError> {
                    sift_rs_r3_run_sample(io, term_name, term_len)?;
                    io_put_rs(io, term_hdr, hdr_len)?;
                    if !pos_file.is_null() && pos_bytes > 0 {
                        let mut buf = [0u8; BLCKSZ];
                        let mut off = 0i64;
                        let mut left = pos_bytes;
                        while left > 0 {
                            let n = (left as usize).min(BLCKSZ);
                            crate::host::check_interrupts_err()?;
                            extract_buffile_read_at_rs(
                                pos_file,
                                off,
                                buf.as_mut_ptr(),
                                n as c_int,
                            )?;
                            io_put_rs(io, buf.as_ptr(), n)?;
                            off += n as i64;
                            left -= n as u64;
                        }
                        extract_buffile_read_at_rs(pos_file, 0, buf.as_mut_ptr(), 0)?;
                    }
                    Ok(())
                })());
                runs_run_note_term(run, term_len, 1, pos_hdr as u64 + pos_bytes);
            } else {
                let io = (*io_slot).cast::<CRunIO>();
                let run = (*run_slot).cast::<CSiftRun>();
                crate::host::unwrap_or_raise(sift_rs_r3_run_finish(run, io));
            }
        })
    }
}
