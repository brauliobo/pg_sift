use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::f2::scope::common::{Datum, Oid};
use crate::host::{pg_mcxt_alloc, pg_pfree, pg_slot_getattr};
use crate::scope::exec::run::pg::{cmp2_c_coll, datum_copy};
use crate::scope::leaf::call_host_init;
use crate::shared::INT4_LESS_OP;
use core::ffi::{CStr, c_void};
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::pg::{BYTEAOID, INT4OID};
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::C_COLLATION_OID;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard, PgMemCtx};
use sift_pg_f2_storage::storage::leaf::{custom_scan as scan, primitives as prim};

/// The sort that rows go to once they do not fit in memory.
#[derive(Debug)]
struct RowSort {
    state: *mut c_void,
    desc: *mut c_void,
    put: *mut c_void,
    get: *mut c_void,
}

/// What a merge of scope rows needs of the server: memory for the keys, their order, and a sort by key and month.
#[derive(Debug)]
pub(crate) struct MergeHost {
    memory: PgMemCtx<'static>,
    row_keys: PgMemCtx<'static>,
    group_key: PgMemCtx<'static>,
    key_type: Option<Oid>,
    key_len: i16,
    key_byval: bool,
    key_lt: u32,
    key_cmp: *mut c_void,
    sort: Option<RowSort>,
    pub(crate) budget: usize,
}

impl MergeHost {
    /// `key_type` is the type of the keys, when the rows have one.
    pub(crate) fn new(key_type: Option<Oid>) -> Result<Self, SiftError> {
        // SAFETY: asks for the memory budget of a query.
        let budget = unsafe { prim::MemBudgetBytes::new(SIFT_BUDGET_WORK_MEM, 1, 2).query() }.value0 as usize;
        // SAFETY: a merge is made and dropped within the run of its scope, whose context is current here.
        let run = unsafe { McxtRef::from_raw(ptr::null_mut()) };
        let mut host = Self {
            memory: PgMemCtx::growing(run, c"sift scope merge")?,
            row_keys: PgMemCtx::growing(run, c"sift scope buffered rows")?,
            group_key: PgMemCtx::growing(run, c"sift scope merge grp")?,
            key_type,
            key_len: 0,
            key_byval: true,
            key_lt: INT4_LESS_OP,
            key_cmp: ptr::null_mut(),
            sort: None,
            budget,
        };
        if let Some(oid) = key_type {
            // SAFETY: both look up a type of the catalog by its id.
            let order = call_host_init(prim::LookupTypeCache306::new(6, oid), |r, e| unsafe { r.call(e) })?;
            // SAFETY: as above.
            let layout = call_host_init(prim::GetTyplenbyval::new(oid), |r, e| unsafe { r.call(e) })?;
            (host.key_cmp, host.key_lt) = (order.arg0.cast(), order.oid0);
            (host.key_len, host.key_byval) = (layout.index0 as i16, layout.flag0);
        }
        Ok(host)
    }

    pub(crate) fn has_key(&self) -> bool {
        self.key_type.is_some()
    }

    pub(crate) fn is_sorting(&self) -> bool {
        self.sort.is_some()
    }

    unsafe fn copy_key(&self, cx: McxtRef<'_>, key: Datum) -> Result<(Datum, usize), SiftError> {
        if self.key_byval {
            return Ok((key, 0));
        }
        // SAFETY: the caller passes a key of this type.
        cx.switch(|| unsafe { datum_copy(key, false, self.key_len) })
    }

    /// A copy of `key` that lives until [`Self::start_sort`], and its size.
    ///
    /// # Safety
    /// `key` is a value of the key type.
    pub(crate) unsafe fn keep_row_key(&self, key: Datum) -> Result<(Datum, usize), SiftError> {
        // SAFETY: the caller's promise about `key` is passed on.
        unsafe { self.copy_key(self.row_keys.mcxt(), key) }
    }

    /// A copy of `key` that lives until [`Self::end_group`].
    ///
    /// # Safety
    /// `key` is a value of the key type.
    pub(crate) unsafe fn keep_group_key(&self, key: Datum) -> Result<Datum, SiftError> {
        // SAFETY: the caller's promise about `key` is passed on.
        unsafe { self.copy_key(self.group_key.mcxt(), key) }.map(|(key, _)| key)
    }

    pub(crate) fn end_group(&mut self) -> Result<(), SiftError> {
        self.group_key.reset()
    }

    /// The order of two keys; rows without a key are equal.
    ///
    /// # Safety
    /// `a` and `b` are values of the key type.
    pub(crate) unsafe fn compare(&self, a: Datum, b: Datum) -> Result<i32, SiftError> {
        let Some(key_cmp) = (unsafe { self.key_cmp.cast::<sift_pg_sys::pg::FmgrInfo>().as_mut() }) else {
            return Ok(0);
        };
        // SAFETY: the function compares keys of this type.
        unsafe { cmp2_c_coll(key_cmp, a, b) }
    }

    /// Starts the sort that takes rows from now on.
    pub(crate) fn start_sort(&mut self) -> Result<(), SiftError> {
        let columns: Vec<(&CStr, Oid)> = self
            .key_type
            .map(|oid| (c"key", oid))
            .into_iter()
            .chain([(c"month", INT4OID), (c"state", BYTEAOID)])
            .collect();
        let order = columns.len() - 1;
        let (attnos, collations) = ([1i16, 2], [if self.has_key() { C_COLLATION_OID } else { 0 }, 0]);
        let (operators, nulls_first) = ([self.key_lt, INT4_LESS_OP], [false; 2]);
        // SAFETY: the descriptor is made here with its columns, and the arrays hold one entry for each of the at most two sort columns.
        unsafe {
            let _cx = PgMcxtGuard::switch(self.memory.mcxt().as_ptr());
            let desc = call_host_init(scan::CreateTemplateTupleDesc::new(columns.len() as i32), |r, e| r.call(e))?.arg0;
            for (i, (name, oid)) in (1..).zip(&columns) {
                let arg1 = name.as_ptr().cast_mut().cast();
                scan::TupleDescInitEntry { oid1: *oid, index1: i, index2: -1, arg0: desc.cast(), arg1 }.query();
            }
            scan::TupdescFinalize::new(desc.cast()).query();
            let begin = scan::TuplesortBeginHeap {
                index1: order as i32,
                index2: (prim::Catalog230::default().query().index0 / 2).max(64),
                arg0: desc.cast(),
                arg1: attnos.as_ptr().cast_mut().cast(),
                arg2: operators.as_ptr().cast_mut().cast(),
                arg3: collations.as_ptr().cast_mut().cast(),
                arg4: nulls_first.as_ptr().cast_mut().cast(),
            };
            let state = call_host_init(begin, |r, e| r.call(e))?.arg0.cast();
            let slot = |flag0| scan::MakeSingleTupleTableSlot { flag0, arg0: desc.cast() }.query().arg0.cast();
            self.sort = Some(RowSort { state, desc: desc.cast(), put: slot(false), get: slot(true) });
        }
        Ok(())
    }

    /// Forgets the keys that [`Self::keep_row_key`] copied.
    pub(crate) fn drop_row_keys(&mut self) -> Result<(), SiftError> {
        self.row_keys.reset()
    }

    fn sort(&self) -> Result<&RowSort, SiftError> {
        self.sort.as_ref().ok_or_else(|| SiftError::invariant("sift: a scope merge has no sort"))
    }

    /// Gives a row to the sort.
    ///
    /// # Safety
    /// `key` is a value of the key type.
    pub(crate) unsafe fn put(&self, key: Datum, month: i32, payload: &[u8]) -> Result<(), SiftError> {
        let (sort, bytes) = (self.sort()?, 4 + payload.len());
        // SAFETY: the varlena is allocated with its header, and the slot has a column for each value.
        unsafe {
            let varlena = call_host_init(ptr::null_mut(), |out: &mut *mut u8, err| {
                *out = pg_mcxt_alloc(Some(self.memory.mcxt()), bytes, 0, false, Some(err)).cast();
                if out.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
            })?;
            varlena.cast::<u32>().write_unaligned((bytes as u32) << 2);
            sift_pg_base::guard::write_slice(varlena.add(4), payload);
            scan::ExecClearTuple::new(sort.put.cast()).query();
            let slot = scan::TtsValues::new(21, sort.put.cast()).query();
            let (values, nulls) = (slot.arg0.cast::<usize>(), slot.arg1.cast::<bool>());
            let row = [key, sift_abi::datum::from_i32(month), varlena as usize];
            for (i, &value) in row[usize::from(!self.has_key())..].iter().enumerate() {
                *values.add(i) = value;
                *nulls.add(i) = false;
            }
            scan::ExecStoreVirtualTuple::new(sort.put.cast()).query();
            let put = scan::TuplesortPuttupleslot::new(sort.state.cast(), sort.put.cast());
            let done = call_host_init(put, |r, e| r.call(e));
            pg_pfree(varlena.cast());
            done.map(drop)
        }
    }

    pub(crate) fn finish_input(&mut self) -> Result<(), SiftError> {
        let sort = self.sort()?;
        // SAFETY: the sort is open.
        call_host_init(scan::TuplesortPerformsort::new(sort.state.cast()), |r, e| unsafe { r.call(e) }).map(drop)
    }

    /// The next row in the order of key and month. The key lives until the next call.
    pub(crate) fn next(&mut self) -> Result<Option<(Datum, i32, &[u8])>, SiftError> {
        let (sort, has_key) = (self.sort()?, self.has_key());
        let column = |i: i32| {
            call_host_init(0u64, |out, err| {
                // SAFETY: the slot holds a row with the columns of the sort.
                let (status, value, _) = unsafe { pg_slot_getattr(&*sort.get.cast(), i, err) };
                *out = value;
                status
            })
        };
        // SAFETY: the sort is open, and the last column is a value that `put` stored; its bytes stay until the slot is filled again.
        unsafe {
            let get = scan::TuplesortGettupleslot::new(sort.state.cast(), sort.get.cast());
            if !call_host_init(get, |r, e| r.call(e))?.flag0 {
                return Ok(None);
            }
            let first = i32::from(has_key);
            let key = if has_key { column(1)? as Datum } else { 0 };
            let month = column(first + 1)? as i32;
            let state = prim::PgDetoastDatumPacked::new(3, column(first + 2)?);
            let state = call_host_init(state, |r, e| r.call(e))?;
            Ok(Some((key, month, opt_slice(state.arg0.cast_const().cast(), state.oid0 as usize))))
        }
    }
}

impl Drop for MergeHost {
    fn drop(&mut self) {
        let Some(sort) = self.sort.take() else { return };
        // SAFETY: the sort and its slots belong to this merge alone, and their memory is still there.
        unsafe {
            scan::EndSort::new(sort.state.cast()).query();
            for slot in [sort.put, sort.get] {
                scan::ExecDropSingleTupleTableSlot::new(slot.cast()).query();
            }
            scan::FreeTupleDesc::new(sort.desc.cast()).query();
        }
    }
}
