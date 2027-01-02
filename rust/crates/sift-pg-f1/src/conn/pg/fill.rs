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
use core::ptr::{self, NonNull};
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::{IndexRel, LockMode, McxtOps, OpenRel, RegisteredSnap, SnapFields, TableRel, guard};
use sift_pg_sys::pg::{GetActiveSnapshot, GetTransactionSnapshot, IsInParallelMode};
#[derive(Default)]
enum Lookup<'a> {
    #[default]
    Unavailable,
    Keys(&'a sift_f1_store::conn_keys_probe_records::KeySet),
    Probe(&'a mut SiftConnProbeC),
}
#[derive(Default)]
struct Connection<'a> {
    found: usize,
    fk_leaf: usize,
    stamp: SiftConnStampC,
    lookup: Lookup<'a>,
    orphans: bool,
}
#[repr(C)]
struct Fill<'a> {
    hook: SiftColFillC,
    snap: Option<RegisteredSnap>,
    connections: &'a mut [Connection<'a>],
}
unsafe extern "C" fn fill_batch(hook: *mut SiftColFillC, batch: *mut SiftColBatchC) {
    unsafe {
        sift_pg_base::pg::frame::global::result(|| {
            let fill = &mut *hook.cast::<Fill<'_>>();
            let view = &mut *batch.cast();
            fill_rows(fill.connections, view)
        });
    }
}
fn fill_rows(connections: &mut [Connection<'_>], view: &mut SiftColBatchC) -> Result<(), SiftError> {
    let nrows = view.nrows as usize;
    let mut answers = vec![false; nrows];
    for fc in connections {
        let batch = unsafe { crate::abi::views::F1BatchView::from_ref(view) };
        let nulls = &batch.cols()[fc.fk_leaf].nulls;
        match &mut fc.lookup {
            Lookup::Unavailable => answers.fill(false),
            Lookup::Keys(keys) => {
                let values = batch.column_keys(fc.fk_leaf);
                for (row, answer) in answers.iter_mut().enumerate() {
                    *answer = !nulls.get(row as u32) && keys.has_one(values[row]);
                }
            }
            Lookup::Probe(probe) => {
                probe_batch(
                    probe,
                    batch.column_keys(fc.fk_leaf),
                    nulls.words(view.nrows).unwrap_or_default(),
                    &mut answers,
                )?;
            }
        }
        if !matches!(fc.lookup, Lookup::Unavailable) {
            fc.orphans |= answers.iter().enumerate().any(|(r, &found)| !found && !nulls.get(r as u32));
        }
        for &found in &answers {
            let value =
                crate::table::col::dict::SiftColValueC { v: 1, isnull: !found, ..crate::core::rows::NULL_VALUE };
            crate::core::batch::put_value_inner(view, fc.found, &value)?;
        }
    }
    Ok(())
}
/// Sets `one` for each row to whether the parent has a row with its key.
///
/// # Safety
/// `probe` is live, and `keys` and `nulls`, when it is not null, have a value for each row.
fn probe_batch(probe: &mut SiftConnProbeC, keys: &[i64], nulls: &[u64], one: &mut [bool]) -> Result<(), SiftError> {
    {
        conn_probe_reads_rs(&mut *probe, 0, 0);
        let mut scan = conn_probe_open_rs(&*probe)?;
        let probed = crate::conn::keys_probe::probe_rows(probe, &mut scan, keys, nulls, one);
        probed.and(conn_probe_close_rs(&mut scan))
    }
}
unsafe extern "C" fn fill_stamp(hook: *const SiftColFillC, i: c_int) -> SiftConnStampC {
    sift_pg_base::ffi_catch_or!(SiftConnStampC { lineage: 0, xmin: 0, reserved: 0 }, {
        let fc = unsafe { &(*hook.cast::<Fill<'_>>()).connections[i as usize] };
        crate::conn::driver::finished_stamp(fc.stamp, fc.orphans)
    })
}
unsafe extern "C" fn fill_end(hook: *mut SiftColFillC) {
    unsafe { (*hook.cast::<Fill<'_>>()).snap = None };
}
fn conn_probe_oid(key: i16, parent: &HostRel) -> Result<u32, SiftError> {
    let c = unsafe {
        sift_pg_base::pg::pg_try_call(|| u64::from(crate::root::rowkey::sift_col_row_key_unique(parent, key)))
    }?;
    Ok(c as u32)
}
/// The table of an index and the snapshot of the statement to read its parents with. A parallel worker has to use the
/// one it was given.
///
/// # Safety
/// The backend is in a transaction.
fn open_child(indrelid: u32) -> Result<(OpenRel<TableRel>, RegisteredSnap), SiftError> {
    let heap = OpenRel::<TableRel>::open(indrelid, LockMode::ACCESS_SHARE)?.locked_to_commit();
    // SAFETY: the backend is in a transaction, and the body owns no value.
    let snapshot =
        guard(|| unsafe { if IsInParallelMode() { GetActiveSnapshot() } else { GetTransactionSnapshot() } })?;
    let snapshot =
        NonNull::<HostSnap>::new(snapshot.cast()).ok_or_else(|| SiftError::invariant("sift: no statement snapshot"))?;
    Ok((heap, unsafe { snapshot.as_ref() }.register()?))
}
pub(crate) fn conn_fill_begin_rs<'a>(
    index: &HostRel,
    mcxt: &'a HostMemCtx,
    rows: u64,
) -> Result<Option<&'a mut SiftColFillC>, SiftError> {
    let c = pg::run(|err| unsafe { pg::raw::col_is_index(index.as_ptr().cast(), mcxt.as_ptr(), err) })?;
    let nconn = c.0 as c_int;
    if nconn == 0 {
        return Ok(None);
    }
    let (rel_p, specs, indrelid) = (c.1, c.2, c.3 as u32);
    let (heap, snap) = open_child(indrelid)?;
    let entries = mcxt.alloc(core::array::from_fn::<_, { crate::abi::bm::SIFT_CONN_MAX_CONNECTIONS }, _>(|_| {
        Connection::default()
    }))?;
    let connections = &mut entries[..nconn as usize];
    for (i, fc) in connections.iter_mut().enumerate() {
        let rc = pg::run(|err| unsafe {
            pg::raw::conn_index_column(heap.as_ptr(), index.as_ptr(), rel_p, specs, i as i64, err)
        })?;
        let parent = unsafe { OpenRel::from_open(rc.1.cast()) };
        fc.found = rc.2 as usize;
        fc.fk_leaf = rc.3 as usize;
        let pidx = rc.0 as u32;
        if pidx == 0 {
            continue;
        }
        let parent = parent.as_deref().ok_or_else(|| SiftError::invariant("serving index has no parent"))?;
        let (key, parent_rows) = (rc.4 as i16, rc.5);
        let pindex = OpenRel::<IndexRel>::open(pidx, LockMode::ACCESS_SHARE)?.locked_to_commit();
        let no_hz = pg::run(|err| unsafe { pg::raw::col_test_inval(index.as_ptr(), err) })? != 0;
        let filled = fill_connection(mcxt, rows, parent, &pindex, Some(&snap), key, parent_rows, no_hz)?;
        let Some((stamp, keys)) = filled else { continue };
        fc.stamp = stamp;
        fc.lookup = if let Some(keys) = keys {
            Lookup::Keys(keys)
        } else {
            let u0 = conn_probe_oid(key, parent)?;
            Lookup::Probe(conn_probe_begin_on_rs(mcxt, parent, u0, key, &snap)?)
        };
    }
    let snap = connections.iter().any(|fc| matches!(fc.lookup, Lookup::Probe(_))).then_some(snap);
    let hook = SiftColFillC {
        batch: Some(fill_batch),
        stamp: Some(fill_stamp),
        scope_journals: None,
        scope_stamp: None,
        end: Some(fill_end),
    };
    let fill = sift_pg_base::pg::mem::alloc_typed_in::<Fill<'a>>(mcxt.as_ptr(), 1, false)?;
    unsafe {
        fill.write(Fill { hook, snap, connections });
        Ok(Some(&mut (*fill).hook))
    }
}
impl StaleParents {
    /// The parents of `index`, or none when it has no connection.
    pub(crate) fn open(index: &HostRel, mcxt: &HostMemCtx) -> Result<Option<Self>, SiftError> {
        let c = pg::run(|err| unsafe { pg::raw::col_is_index(index.as_ptr(), mcxt.as_ptr(), err) })?;
        if c.0 as c_int == 0 {
            return Ok(None);
        }
        let (heap, snap) = open_child(c.3 as u32)?;
        let parents = (0..c.0 as c_int)
            .map(|i| {
                let rc = pg::run(|err| unsafe {
                    pg::raw::conn_route_serving(index.as_ptr(), heap.as_ptr(), c.2, i64::from(i), snap.as_ptr(), err)
                })?;
                let heap = unsafe { OpenRel::from_open(rc.1.cast()) }
                    .ok_or_else(|| SiftError::invariant("missing parent relation"))?;
                let index = unsafe { OpenRel::from_open(rc.2.cast()) };
                let vouches = rc.0 != 0;
                Ok(StaleParent { heap, index, vouches, lineage: rc.3, horizon: rc.4 as u32, rows: rc.5 })
            })
            .collect::<Result<_, SiftError>>();
        drop(heap);
        Ok(Some(Self { snap, parents: parents? }))
    }
    /// Whether so many keys of a parent changed since `segment` was written that its found flags are worth a rewrite.
    pub(crate) fn outdate(&self, segment: &SiftColSegmentC) -> Result<bool, SiftError> {
        let stamps = segment.conn.get(..segment.nconn.max(0) as usize).unwrap_or(&segment.conn);
        for (i, parent) in self.parents.iter().enumerate().filter(|(_, parent)| parent.vouches) {
            let stamp = stamps.get(i).copied().unwrap_or_default();
            if parent_outdates(parent, Some(&self.snap), &stamp)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub extern "C" fn sift_conn_slot_word(slot: &mut sift_abi::HostSlot, att: i16, w: &mut i64) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), false, |ok| {
            if let Some(v) = conn_slot_word_rs(sift_pg_base::pg::TableRow::new(&mut *ptr::from_mut(slot).cast()), att)?
            {
                *w = v;
                *ok = true;
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_conn_probe_begin<'a>(
    cx: &'a HostMemCtx,
    parent: &HostRel,
    key: i16,
    snap: &HostSnap,
) -> Option<&'a mut SiftConnProbeC> {
    unsafe {
        pg_result_out(parent.as_ptr(), None, |out| {
            *out = Some(conn_probe_begin_on_rs(cx, parent, conn_probe_oid(key, parent)?, key, snap)?);
            Ok(())
        })
    }
}
pub extern "C" fn sift_conn_probe_begin_on(
    cx: &HostMemCtx,
    parent: &sift_abi::HostRel,
    btree: u32,
    key: i16,
    snap: &HostSnap,
) -> *mut SiftConnProbeC {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(parent.as_ptr(), ptr::null_mut(), |out| {
            *out = conn_probe_begin_on_rs(cx, parent, btree, key, snap)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_conn_probe_reads(p: Option<&mut SiftConnProbeC>, a: i16, b: i16) {
    if let Some(p) = p {
        conn_probe_reads_rs(p, a, b);
    }
}
pub extern "C" fn sift_conn_probe_codec(
    p: Option<&mut SiftConnProbeC>,
    km: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::abi::engine::CSiftKeyMap>>,
) {
    if let (Some(p), Some(km)) = (p, km) {
        conn_probe_codec_rs(p, km);
    }
}
pub extern "C" fn sift_conn_probe_open(p: Option<&SiftConnProbeC>, s: Option<&mut SiftConnProbeScanC>) {
    let (Some(p), Some(s)) = (p, s) else { return };
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            ptr::from_mut(s).write(conn_probe_open_rs(p)?);
            Ok(())
        })
    };
}
pub extern "C" fn sift_conn_probe_key(
    p: &SiftConnProbeC,
    s: &mut SiftConnProbeScanC,
    key: i64,
    each: SiftConnProbeFn,
    arg: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
) {
    unsafe {
        let arg = arg.map_or(ptr::null_mut(), |a| a.as_ptr());
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            conn_probe_key_rs(p, s, key, &mut |slot| Ok(each(arg, ptr::from_mut(slot).cast())))
        });
    }
}
pub extern "C" fn sift_conn_probe_close(s: Option<&mut SiftConnProbeScanC>) {
    if let Some(s) = s {
        unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || conn_probe_close_rs(s)) };
    }
}
pub unsafe fn sift_conn_probe_batch(p: &mut SiftConnProbeC, keys: &[i64], nulls: &[u64], one: &mut [bool]) {
    unsafe { pg_result(ptr::null_mut(), || probe_batch(p, keys, nulls, one)) }
}
pub extern "C" fn sift_conn_rows_of(rel: Option<&HostRel>) -> f64 {
    let Some(rel) = rel else { return 0.0 };
    unsafe {
        sift_pg_base::pg::frame::global::result_out(0.0f64, |out| {
            *out = sift_r3_scope_parent_rows(rel)?;
            Ok(())
        })
    }
}
pub fn sift_conn_fill_end(fill: Option<&mut SiftColFillC>) {
    if let Some(fill) = fill
        && let Some(end) = fill.end
    {
        unsafe { end(fill) }
    }
}
pub extern "C" fn sift_conn_probe_keys(
    p: &SiftConnProbeC,
    s: &mut SiftConnProbeScanC,
    keys: Option<&i64>,
    n: u32,
    each: SiftConnProbeFn,
    arg: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
) {
    unsafe {
        let (arg, keys) = (arg.map_or(ptr::null_mut(), |a| a.as_ptr()), keys.map_or(ptr::null(), ptr::from_ref));
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            conn_probe_keys_rs(p, s, sift_pg_base::guard::opt_slice(keys, n as usize), &mut |slot| {
                Ok(each(arg, ptr::from_mut(slot).cast()))
            })
        });
    }
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_21_pg_fill: sift_pg_base::FnTable<2> =
    sift_pg_base::FnTable([sift_conn_probe_codec as *const (), sift_conn_probe_keys as *const ()]);
