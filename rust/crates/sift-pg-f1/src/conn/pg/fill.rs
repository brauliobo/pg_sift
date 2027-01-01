use crate::abi::bm::{SiftColFillC, SiftConnStampC};
use crate::conn::driver::fill_connection;
use crate::conn::fill_found::parent_outdates;
use crate::conn::pg::dispatch::*;
use crate::conn::pg::probe::{
    SiftConnProbeFn, conn_probe_begin_on_rs, conn_probe_close_rs, conn_probe_codec_rs, conn_probe_key_rs,
    conn_probe_keys_rs, conn_probe_open_rs, conn_probe_reads_rs, conn_slot_word_rs,
};
use crate::core::SiftColBatchC;
use crate::leaf::pg;
use crate::seg::SiftColSegmentC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftConnPred;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::{LockMode, OpenRel, TableRel, guard};
use sift_pg_sys::pg::{GetActiveSnapshot, GetTransactionSnapshot, IsInParallelMode, RegisterSnapshot};
pub(crate) unsafe fn conn_fill_batch_rs(hook: *mut SiftColFillC, view: *mut SiftColBatchC) -> Result<(), SiftError> {
    let (f, nrows) = unsafe { (&mut *hook.cast::<SiftConnFillC>(), (*view).nrows as usize) };
    let connections = &mut f.c[..f.nconn.max(0) as usize];
    let mut answers = Vec::with_capacity(connections.len());
    for fc in connections.iter() {
        let mut one = Vec::new();
        if !fc.probe.is_null() {
            one.resize(nrows, false);
            let kv = unsafe { &*(*view).col.add(fc.fk_leaf as usize) };
            unsafe { probe_batch(fc.probe, kv.key, kv.nulls, &mut one)? };
        }
        answers.push(one);
    }
    for row in 0..nrows {
        for (fc, answers) in connections.iter_mut().zip(&answers) {
            let kv = unsafe { &*(*view).col.add(fc.fk_leaf as usize) };
            let null = !kv.nulls.is_null() && unsafe { (*kv.nulls.add(row / 64) >> (row % 64)) & 1 != 0 };
            let mut one = false;
            if !null && !fc.keys.is_null() {
                one = unsafe {
                    sift_pg_base::pg::pg_try_call(|| {
                        u64::from(crate::conn::keys_probe::sift_conn_keyset_has_one(fc.keys.cast(), *kv.key.add(row)))
                    })
                }? != 0;
                fc.orphans |= !one;
            } else if !null && !fc.probe.is_null() {
                one = answers[row];
                fc.orphans |= !one;
            }
            pg::run(|err| unsafe { pg::raw::cfound_put(view.cast(), i64::from(fc.found), !one, err) })?;
        }
    }
    Ok(())
}
/// Sets `one` for each row to whether the parent has a row with its key.
///
/// # Safety
/// `probe` is live, and `keys` and `nulls`, when it is not null, have a value for each row.
unsafe fn probe_batch(
    probe: *mut SiftConnProbeC,
    keys: *const i64,
    nulls: *const u64,
    one: &mut [bool],
) -> Result<(), SiftError> {
    unsafe {
        conn_probe_reads_rs(&mut *probe, 0, 0);
        let mut scan = conn_probe_open_rs(&*probe)?;
        let probed = crate::conn::keys_probe::probe_rows(&*probe, &mut scan, keys, nulls, one);
        let _ = conn_probe_close_rs(&mut scan);
        probed
    }
}
pub unsafe extern "C" fn sift_rs_conn_fill_stamp_cb(hook: *const SiftColFillC, i: c_int) -> SiftConnStampC {
    sift_pg_base::ffi_catch_or!(SiftConnStampC { lineage: 0, xmin: 0, reserved: 0 }, {
        let fc = unsafe { &(*hook.cast::<SiftConnFillC>()).c[i as usize] };
        crate::conn::driver::finished_stamp(fc.stamp, fc.orphans)
    })
}
pub(crate) unsafe fn conn_fill_end_rs(hook: *mut SiftColFillC) -> Result<(), SiftError> {
    unsafe {
        let f = &mut *hook.cast::<SiftConnFillC>();
        let snap = f.snap;
        f.snap = ptr::null_mut();
        if !snap.is_null() {
            return sift_r3_scope_snap_end(&*snap);
        }
        Ok(())
    }
}
unsafe fn conn_probe_oid(key: i16, parent: *mut c_void) -> Result<u32, SiftError> {
    let c = unsafe {
        sift_pg_base::pg::pg_try_call(|| u64::from(crate::root::rowkey::sift_col_row_key_unique(parent.cast(), key)))
    }?;
    Ok(c as u32)
}
/// The table of an index and the snapshot to read its parents with. `register` keeps the snapshot after the statement; the second value says that a parallel worker has to use the one it was given.
///
/// # Safety
/// The backend is in a transaction.
unsafe fn open_child(indrelid: u32, register: bool) -> Result<(OpenRel<TableRel>, *mut HostSnap, bool), SiftError> {
    let heap = OpenRel::<TableRel>::open(indrelid, LockMode::ACCESS_SHARE)?.locked_to_commit();
    // SAFETY: the backend is in a transaction, and the body owns no value.
    let (snapshot, given) = guard(|| unsafe {
        let parallel = IsInParallelMode();
        let snapshot = if parallel { GetActiveSnapshot() } else { GetTransactionSnapshot() };
        let snapshot = if register && !parallel { RegisterSnapshot(snapshot) } else { snapshot };
        (snapshot.cast(), register && parallel)
    })?;
    Ok((heap, snapshot, given))
}
pub(crate) unsafe fn conn_fill_begin_rs(
    index: &HostRel,
    mcxt: &HostMemCtx,
    rows: u64,
) -> Result<*mut SiftColFillC, SiftError> {
    let c = pg::run(|err| unsafe { pg::raw::col_is_index(index.as_ptr().cast(), mcxt.as_ptr(), err) })?;
    let nconn = c.0 as c_int;
    if nconn == 0 {
        return Ok(ptr::null_mut());
    }
    let (rel_p, specs, indrelid) = (c.1, c.2, c.3 as u32);
    let f = unsafe { crate::leaf::helpers::cpg_palloc_typed::<SiftConnFillC>(mcxt, 1, true)? };
    let (heap, snap, is_par) = unsafe { open_child(indrelid, true)? };
    unsafe {
        pg::conn_fill_begin_rs(f.cast());
        (*f).cx = mcxt.as_ptr();
        (*f).nconn = nconn;
    }
    let mut probing = false;
    let res = (|| -> Result<(), SiftError> {
        for i in 0..(nconn as usize) {
            let rc = pg::run(|err| unsafe {
                pg::raw::conn_index_column(heap.as_ptr(), index.as_ptr().cast(), rel_p, specs, i as i64, err)
            })?;
            let pidx = rc.0 as u32;
            let parent = unsafe { OpenRel::from_open(rc.1.cast()) };
            let fc = unsafe { &mut (*f).c[i] };
            fc.found = rc.2 as c_int;
            fc.fk_leaf = rc.3 as c_int;
            let step = (|| -> Result<(), SiftError> {
                if pidx == 0 {
                    return Ok(());
                }
                let parent = parent.as_deref().ok_or_else(|| SiftError::invariant("serving index has no parent"))?;
                let (key, parent_rows) = (rc.4 as i16, rc.5);
                let pindex = unsafe {
                    sift_pg_base::pg::pg_try_call(|| {
                        sift_pg_base::pg::server::index_open(pidx, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw())
                    })
                }?;
                let inner = (|| -> Result<(), SiftError> {
                    let no_hz = pg::run(|err| unsafe { pg::raw::col_test_inval(index.as_ptr().cast(), err) })? != 0;
                    let filled = unsafe {
                        fill_connection(
                            mcxt,
                            rows,
                            sift_pg_base::pg::held(parent.as_ptr().cast::<sift_abi::HostRel>()),
                            &*pindex.cast::<sift_abi::HostRel>(),
                            {
                                let _h: *const sift_abi::HostSnap = snap;
                                _h.as_ref()
                            },
                            key,
                            parent_rows,
                            no_hz,
                        )?
                    };
                    let Some((stamp, keys)) = filled else { return Ok(()) };
                    (fc.stamp, fc.keys) = (stamp, keys);
                    if keys.is_null() {
                        let u0 = unsafe { conn_probe_oid(key, parent.as_ptr().cast())? };
                        fc.probe = unsafe { conn_probe_begin_on_rs(mcxt, parent.as_ptr().cast(), u0, key, &*snap)? };
                        probing = true;
                    }
                    Ok(())
                })();
                let mut eb2 = SiftErrBuf::default();
                unsafe { pg::raw::index_close(pindex.cast(), &mut eb2) };
                inner
            })();
            drop(parent);
            step?;
        }
        Ok(())
    })();
    if is_par {
        unsafe { (*f).snap = ptr::null_mut() };
    } else if probing && res.is_ok() {
        unsafe { (*f).snap = snap };
    } else {
        let _ = unsafe { sift_r3_scope_snap_end(&*snap) };
    }
    drop(heap);
    res?;
    Ok(f.cast())
}
impl StaleParents {
    /// The parents of `index`, or none when it has no connection.
    ///
    /// # Safety
    /// `index` is open, and `mcxt` a live context.
    pub(crate) unsafe fn open(index: *mut HostRel, mcxt: *mut HostMemCtx) -> Result<Option<Box<Self>>, SiftError> {
        let c = pg::run(|err| unsafe { pg::raw::col_is_index(index.cast(), mcxt, err) })?;
        if c.0 as c_int == 0 {
            return Ok(None);
        }
        let (heap, snap, _) = unsafe { open_child(c.3 as u32, false)? };
        let parents = (0..c.0 as c_int)
            .map(|i| {
                let rc = pg::run(|err| unsafe {
                    pg::raw::conn_route_serving(index, heap.as_ptr(), c.2, i64::from(i), snap, err)
                })?;
                let (heap, index, vouches) = (rc.1.cast(), rc.2.cast(), rc.0 != 0);
                Ok(StaleParent { heap, index, vouches, lineage: rc.3, horizon: rc.4 as u32, rows: rc.5 })
            })
            .collect::<Result<_, SiftError>>();
        drop(heap);
        Ok(Some(Box::new(Self { snap, parents: parents? })))
    }
    /// Whether so many keys of a parent changed since `segment` was written that its found flags are worth a rewrite.
    pub(crate) fn outdate(&self, segment: &SiftColSegmentC) -> Result<bool, SiftError> {
        let stamps = segment.conn.get(..segment.nconn.max(0) as usize).unwrap_or(&segment.conn);
        for (i, parent) in self.parents.iter().enumerate().filter(|(_, parent)| parent.vouches) {
            let stamp = stamps.get(i).copied().unwrap_or_default();
            if unsafe {
                parent_outdates(
                    parent,
                    {
                        let _h: *const sift_abi::HostSnap = self.snap;
                        _h.as_ref()
                    },
                    &stamp,
                )?
            } {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(crate) fn close(self) -> Result<(), SiftError> {
        for parent in self.parents {
            if !parent.index.is_null() {
                pg::run(|err| unsafe { pg::raw::index_close(parent.index.cast(), err) })?;
            }
            pg::run(|err| unsafe { pg::raw::table_close(parent.heap, err) })?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_conn_slot_word(slot: *mut sift_abi::HostSlot, att: i16, w: *mut i64) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), false, |ok| {
            if let Some(v) = conn_slot_word_rs(sift_pg_base::pg::TableRow::new(&mut *slot.cast()), att)? {
                *w = v;
                *ok = true;
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_conn_probe_begin(
    cx: *mut HostMemCtx,
    parent: *mut sift_abi::HostRel,
    key: i16,
    snap: *mut HostSnap,
) -> *mut SiftConnProbeC {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(parent, ptr::null_mut(), |out| {
            let uc = sift_pg_base::pg::pg_try_call(|| {
                u64::from(crate::root::rowkey::sift_col_row_key_unique(parent.cast(), key))
            })?;
            *out = conn_probe_begin_on_rs(sift_pg_base::pg::context(cx), parent.cast(), uc as u32, key, &*snap)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_conn_probe_begin_on(
    cx: *mut HostMemCtx,
    parent: *mut sift_abi::HostRel,
    btree: u32,
    key: i16,
    snap: *mut HostSnap,
) -> *mut SiftConnProbeC {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(parent, ptr::null_mut(), |out| {
            *out = conn_probe_begin_on_rs(sift_pg_base::pg::context(cx), parent.cast(), btree, key, &*snap)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_conn_probe_reads(p: *mut SiftConnProbeC, a: i16, b: i16) {
    unsafe { conn_probe_reads_rs(&mut *p, a, b) };
}
pub unsafe extern "C" fn sift_conn_probe_codec(
    p: *mut SiftConnProbeC,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
) {
    unsafe { conn_probe_codec_rs(&mut *p, km) };
}
pub unsafe extern "C" fn sift_conn_probe_open(p: *mut SiftConnProbeC, s: *mut SiftConnProbeScanC) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            s.write(conn_probe_open_rs(&*p)?);
            Ok(())
        })
    };
}
pub unsafe extern "C" fn sift_conn_probe_key(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    key: i64,
    each: SiftConnProbeFn,
    arg: *mut c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            conn_probe_key_rs(&*p, &mut *s, key, &mut |slot| Ok(each(arg, slot)))
        });
    }
}
pub unsafe extern "C" fn sift_conn_probe_close(s: *mut SiftConnProbeScanC) {
    unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || conn_probe_close_rs(&mut *s)) };
}
pub unsafe fn sift_conn_probe_batch(
    p: *mut SiftConnProbeC,
    keys: *const i64,
    nulls: *const u64,
    nrows: u32,
    one: *mut bool,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            probe_batch(p, keys, nulls, sift_pg_base::guard::opt_slice_mut(one, nrows as usize))
        });
    }
}
pub unsafe extern "C" fn sift_conn_rows_of(rel: *mut HostRel) -> f64 {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(0.0f64, |out| {
            *out = sift_r3_scope_parent_rows(&*rel)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_conn_fill_begin(index: &HostRel, mcxt: &HostMemCtx, rows: u64) -> *mut SiftColFillC {
    unsafe {
        pg_result_out(index.as_ptr(), ptr::null_mut(), |out| {
            *out = conn_fill_begin_rs(index, mcxt, rows)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_conn_fill_end(fill: *mut SiftColFillC) {
    unsafe {
        if !fill.is_null() {
            if let Some(end) = (*fill).end {
                end(fill);
            }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_pred_begin(pr: *mut SiftConnPred, btree: u32) {
    unsafe {
        pg_result(ptr::null_mut(), || pg::run(|eb| pg::raw::expression_index_open(pr, u64::from(btree), eb)));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_pred_test(pr: *const SiftConnPred, slot: *mut sift_abi::HostSlot) -> bool {
    unsafe {
        pg_result_out(ptr::null_mut(), false, |ok| {
            *ok = pg::run(|eb| pg::raw::get_per_tuple_expr_context(pr.cast_mut(), slot, eb))? != 0;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_pred_end(pr: *mut SiftConnPred) {
    unsafe {
        pg_result(ptr::null_mut(), || pg::run(|eb| pg::raw::free_executor_state(pr, eb)));
    }
}
pub unsafe extern "C" fn sift_conn_probe_keys(
    p: *mut SiftConnProbeC,
    s: *mut SiftConnProbeScanC,
    keys: *const i64,
    n: u32,
    each: SiftConnProbeFn,
    arg: *mut c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            conn_probe_keys_rs(&*p, &mut *s, sift_pg_base::guard::opt_slice(keys, n as usize), &mut |slot| {
                Ok(each(arg, slot))
            })
        });
    }
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_21_pg_fill: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    sift_conn_probe_codec as *const (),
    sift_conn_pred_begin as *const (),
    sift_conn_pred_test as *const (),
    sift_conn_pred_end as *const (),
    sift_conn_probe_keys as *const (),
]);
