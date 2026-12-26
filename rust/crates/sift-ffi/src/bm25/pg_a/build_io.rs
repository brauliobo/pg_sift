//! Rust build run/unique-spool/extract RunIO orchestration (split from `ranges_exec.rs`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;

use crate::bm25::host::{
    check_interrupts, r3_host_alloc, r3_host_mcxt_switch, r3_host_spool_close, r3_host_spool_read,
    r3_host_spool_write,
};
use crate::bm25::host_ops::io_ops::{
    r3_host_spool_delete, r3_host_spool_open, r3_host_spool_resident, r3_host_spool_shared_named,
    r3_runs_spool_export,
};
use crate::bm25::pg_a::guarded_status;
use crate::bm25::pg_a::host_a::Bm25aCall;
use crate::bm25::pg_a::host_b::{
    Bm25aRunMeta, bm25a_extract_buffile_read_at_try, bm25a_leaf_build,
};
use crate::bm25::pg_a::ranges_exec::{check_st, rng_field, sh_ptrs};
use crate::bm25::runs::runs_api::{
    CRunHome as ApiRunHome, run_new_home, runs_run_note_term, sift_run_file,
};
use crate::bm25::runs::{
    CRunHome, CRunIO, CSiftRun, CSiftSpoolRef, io_put_attrs_rs, io_put_rs, io_varint_rs,
    sift_rs_r3_io_init_write, sift_rs_r3_run_finish, sift_rs_r3_run_sample,
};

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

#[repr(C)]
#[derive(Copy, Clone)]
struct CBuildPart {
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

pub(crate) unsafe fn build_run_meta_rs(run: *const c_void, out: *mut Bm25aRunMeta) {
    // SAFETY: `run` is a valid `CSiftRun` with `nfields` flexible `sum_fdl` entries.
    unsafe {
        let r = &*run.cast::<CSiftRun>();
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
        m.resident_bytes = r3_host_spool_resident(r.storage);
        let nf = (r.nfields.max(0) as usize).min(SIFT_MAX_FIELDS);
        if nf > 0 {
            let fdl = run.cast::<CSiftRun>().add(1).cast::<u64>();
            ptr::copy_nonoverlapping(fdl, m.sum_fdl.as_mut_ptr(), nf);
        }
    }
}

pub(crate) unsafe fn build_run_set_level_rs(run: *mut c_void, level: i32) {
    // SAFETY: `run` is a valid `CSiftRun`.
    unsafe { (*run.cast::<CSiftRun>()).level = level };
}

pub(crate) unsafe fn build_home_merge_progress_rs(
    home: *mut c_void,
    set_cb: bool,
    cb: Option<unsafe extern "C" fn(u64, u64)>,
    done_out: *mut u64,
    total_out: *mut u64,
    add_total: u64,
) {
    // SAFETY: `home` is a valid `CRunHome`.
    unsafe {
        let h = &mut *home.cast::<CRunHome>();
        if set_cb {
            h.merge_done = 0;
            h.merge_total = add_total;
            h.progress = cb;
        }
        *done_out = h.merge_done;
        *total_out = h.merge_total;
    }
}

pub(crate) unsafe fn build_forget_file_rs(index: *mut c_void) {
    // SAFETY: `r3_host_rel_locator` returns `&index->rd_locator`.
    unsafe {
        let loc = crate::bm25::host_ops::live_ops::r3_host_rel_locator(index);
        if !loc.is_null() {
            crate::bm25::pg_cache_api::sift_segcache_drop_file(loc);
            crate::flip1_bm25::prefix_cache::sift_prefix_drop_file(loc);
            crate::flip1_bm25::deadkeys::sift_deadkeys_drop_file(loc);
            crate::flip1_bm25::wmemo::sift_wide_memo_drop_file(loc);
            crate::bm25::pg_misc_api::sift_estimate_drop_file(loc);
        }
    }
}

pub(crate) unsafe fn build_par_hand_over_rs(
    shared: *mut c_void,
    part: *mut c_void,
    worker: c_int,
    runs: *mut *mut c_void,
    nruns: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `SIFT_HOST_TRY` with zero live `Drop` locals.
    unsafe {
        guarded_status(err, || {
            let (fs, arena, _, _, _, _, _, _) = sh_ptrs(shared);
            let mut mf = ptr::null_mut();
            let mut eb = SiftErrBuf::zeroed();
            check_st(
                r3_host_spool_shared_named(arena, fs, sift_run_file(worker, -1), &mut mf, &mut eb),
                &eb,
            );
            for i in 0..(nruns.max(0) as usize) {
                let r = &*(*runs.add(i)).cast::<CSiftRun>();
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
                    let fdl = (*runs.add(i)).cast::<CSiftRun>().add(1).cast::<u64>();
                    ptr::copy_nonoverlapping(fdl, m.sum_fdl.as_mut_ptr(), nf);
                }
                check_st(
                    r3_host_spool_write(mf, (&raw const m).cast(), size_of::<CBuildRun>(), &mut eb),
                    &eb,
                );
            }
            let mut href = CSiftSpoolRef::default();
            check_st(r3_runs_spool_export(mf, &mut href, &mut eb), &eb);
            *part.cast::<CBuildPart>() = CBuildPart { nruns, runs: href };
        })
    }
}

pub(crate) unsafe fn build_par_adopt_runs_rs(
    ldr: *mut c_void,
    cxt: *mut c_void,
    emit: unsafe extern "C" fn(*mut c_void, *mut c_void),
    emit_ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: waits for workers in C leaf op 38, then reads run manifests from spools in Rust.
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.p[0] = ldr;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_build(38, &mut a, &mut eb), &eb);
            let sh = a.p[1];
            let parts = a.p[2].cast::<CBuildPart>();
            let nw = a.i[0] as c_int;
            let (fs, arena, _, _, _, _, _, _) = sh_ptrs(sh);
            for w in 0..nw {
                let pt = *parts.add(w as usize);
                let mut mf = ptr::null_mut();
                check_st(
                    r3_host_spool_open(arena, fs, sift_run_file(w, -1), pt.runs, &mut mf, &mut eb),
                    &eb,
                );
                for _ in 0..pt.nruns {
                    let mut m = MaybeUninit::<CBuildRun>::zeroed().assume_init();
                    check_st(
                        r3_host_spool_read(
                            mf,
                            (&raw mut m).cast(),
                            size_of::<CBuildRun>(),
                            &mut eb,
                        ),
                        &eb,
                    );
                    let nf = (m.nfields.max(0) as usize).min(SIFT_MAX_FIELDS);
                    let mut raw = ptr::null_mut();
                    check_st(
                        r3_host_alloc(
                            cxt,
                            size_of::<CSiftRun>() + nf * size_of::<u64>(),
                            true,
                            false,
                            &mut raw,
                            &mut eb,
                        ),
                        &eb,
                    );
                    let r = raw.cast::<CSiftRun>();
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
                        ptr::copy_nonoverlapping(m.sum_fdl.as_ptr(), r.add(1).cast::<u64>(), nf);
                    }
                    emit(emit_ctx, raw);
                }
                r3_host_spool_close(mf);
                r3_host_spool_delete(arena, fs, sift_run_file(w, -1), pt.runs);
            }
            let _ = rng_field(sh, 9, |c| c.i[1] = 4);
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn build_unique_spool_write_rs(
    shared: *mut c_void,
    cxt: *mut c_void,
    worker: c_int,
    part: c_int,
    spool_slot: *mut *mut c_void,
    key: u64,
    blk: u32,
    off: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `SIFT_HOST_TRY` with zero live `Drop` locals.
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
            if (*spool_slot).is_null() {
                let (fs, arena, _, _, _, _, _, _) = sh_ptrs(shared);
                let mut name = [0u8; 40];
                let old = r3_host_mcxt_switch(cxt);
                let st = r3_host_spool_shared_named(
                    arena,
                    fs,
                    fmt_ufile(&mut name, worker, part),
                    spool_slot,
                    &mut eb,
                );
                r3_host_mcxt_switch(old);
                check_st(st, &eb);
            }
            let row = KeyRow {
                key,
                blk,
                off,
                _pad: 0,
            };
            check_st(
                r3_host_spool_write(
                    *spool_slot,
                    (&raw const row).cast(),
                    size_of::<KeyRow>(),
                    &mut eb,
                ),
                &eb,
            );
        })
    }
}

pub(crate) unsafe fn build_unique_spool_export_rs(
    shared: *mut c_void,
    worker: c_int,
    part: c_int,
    spool: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: exports spool ref into `pk_slot(shared, worker, part)`.
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
            let mut r = CSiftSpoolRef::default();
            check_st(r3_runs_spool_export(spool, &mut r, &mut eb), &eb);
            let _ = rng_field(shared, 6, |a| {
                a.i[1] = i64::from(worker);
                a.i[2] = i64::from(part);
                a.p[1] = (&raw mut r).cast();
                a.b[0] = true;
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads all `KeyRow`s from shared spool and deletes it.
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
            let (fs, arena, _, _, _, _, _, _) = sh_ptrs(shared);
            let mut href = CSiftSpoolRef::default();
            let _ = rng_field(shared, 6, |a| {
                a.i[1] = i64::from(source);
                a.i[2] = i64::from(part);
                a.p[1] = (&raw mut href).cast();
                a.b[0] = false;
            });
            let mut name = [0u8; 40];
            let nm = fmt_ufile(&mut name, source, part);
            let mut sp = ptr::null_mut();
            check_st(
                r3_host_spool_open(arena, fs, nm, href, &mut sp, &mut eb),
                &eb,
            );
            let mut pos = 0u64;
            while pos < href.len {
                let mut row = KeyRow {
                    key: 0,
                    blk: 0,
                    off: 0,
                    _pad: 0,
                };
                check_st(
                    r3_host_spool_read(sp, (&raw mut row).cast(), size_of::<KeyRow>(), &mut eb),
                    &eb,
                );
                let _ = cb(cb_ctx, row.key, row.blk, row.off);
                pos += size_of::<KeyRow>() as u64;
            }
            r3_host_spool_close(sp);
            r3_host_spool_delete(arena, fs, nm, href);
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn extract_doc_run_io_rs(
    op: c_int,
    cxt: *mut c_void,
    home: *mut c_void,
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
    pos_file: *mut c_void,
    pos_bytes: u64,
    pos_hdr: usize,
    io_slot: *mut *mut c_void,
    run_slot: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: executes run creation/emission/finish inside `SIFT_HOST_TRY` with zero `Drop` locals.
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
            if op == 0 {
                let mut io_raw = ptr::null_mut();
                check_st(
                    r3_host_alloc(
                        ptr::null_mut(),
                        size_of::<CRunIO>(),
                        true,
                        false,
                        &mut io_raw,
                        &mut eb,
                    ),
                    &eb,
                );
                let io = &mut *io_raw.cast::<CRunIO>();
                let run = run_new_home(cxt, home.cast::<ApiRunHome>(), fields);
                check_st(sift_rs_r3_io_init_write(io, run, budget, &mut eb), &eb);
                (*run).ndocs = 1;
                (*run).sum_dl = u64::from(dl);
                let mut st = io_varint_rs(io, 1, &mut eb);
                if st.is_ok() {
                    st = io_varint_rs(io, u64::from(positions), &mut eb);
                }
                if st.is_ok() {
                    st = io_varint_rs(io, fields as u64, &mut eb);
                }
                if st.is_ok() {
                    st = io_varint_rs(io, u64::from(attr_layout), &mut eb);
                }
                if st.is_ok() {
                    st = io_varint_rs(io, key, &mut eb);
                }
                if st.is_ok() {
                    st = io_varint_rs(io, u64::from(dl), &mut eb);
                }
                let run_fdl = run.add(1).cast::<u64>();
                for f in 0..(fields.max(0) as usize) {
                    if st.is_err() {
                        break;
                    }
                    let fv = u64::from(*fdl.add(f));
                    *run_fdl.add(f) = fv;
                    st = io_varint_rs(io, fv, &mut eb);
                }
                if st.is_ok() && attr_layout != 0 {
                    st = io_put_attrs_rs(io, attr_layout, attrs, nulls, &mut eb);
                }
                if let Err(s) = st {
                    check_st(s, &eb);
                }
                *io_slot = io_raw;
                *run_slot = run.cast();
            } else if op == 2 {
                let io = &mut *(*io_slot).cast::<CRunIO>();
                let run = (*run_slot).cast::<CSiftRun>();
                check_st(sift_rs_r3_run_sample(io, term_name, term_len, &mut eb), &eb);
                if let Err(s) = io_put_rs(io, term_hdr, hdr_len, &mut eb) {
                    check_st(s, &eb);
                }
                if !pos_file.is_null() && pos_bytes > 0 {
                    let mut buf = [0u8; BLCKSZ];
                    let mut off = 0i64;
                    let mut left = pos_bytes;
                    while left > 0 {
                        let n = (left as usize).min(BLCKSZ);
                        if let Err(s) = check_interrupts(&mut eb) {
                            check_st(s, &eb);
                        }
                        check_st(
                            bm25a_extract_buffile_read_at_try(
                                pos_file,
                                off,
                                buf.as_mut_ptr(),
                                n as c_int,
                                &mut eb,
                            ),
                            &eb,
                        );
                        if let Err(s) = io_put_rs(io, buf.as_ptr(), n, &mut eb) {
                            check_st(s, &eb);
                        }
                        off += n as i64;
                        left -= n as u64;
                    }
                    check_st(
                        bm25a_extract_buffile_read_at_try(
                            pos_file,
                            0,
                            buf.as_mut_ptr(),
                            0,
                            &mut eb,
                        ),
                        &eb,
                    );
                }
                runs_run_note_term(run, term_len, 1, pos_hdr as u64 + pos_bytes);
            } else {
                let io = (*io_slot).cast::<CRunIO>();
                let run = (*run_slot).cast::<CSiftRun>();
                check_st(sift_rs_r3_run_finish(run, io, &mut eb), &eb);
            }
        })
    }
}
