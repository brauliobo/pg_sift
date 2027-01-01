//! "Sift Scope Scan": aggregates the rows of the members that the scope keys of a query have.
mod index_rows;
use super::*;
use crate::pg::node_ptr;
use crate::plan::fuse::show::{sift_agg_scope_show, sift_agg_scope_show_scan};
use crate::plan::group::driver::lifecycle::{group_finish_run, group_free_run, group_new_run, group_next_run};
use crate::plan::host::invoke;
use crate::plan::node::misc::exec_reset_res;
use crate::plan::node::misc::sift_agg_exec_begin;
use crate::plan::qual::exports::sift_agg_qual_scankeys;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::store::{self, MemberRead};
use crate::plan::scope::pg::{cat, exec};
use crate::plan::scope::plan_path::emit::parts_kept;
use core::ffi::CStr;
use core::ptr::NonNull;
use index_rows::GroupInput;
use sift_abi::{HostMemCtx, HostSlot, PgCustomScanState, PgExplainState, PgNode};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::borrow::{PgRef, PgSet};
use sift_pg_base::pg::custom_scan::{CustomNode, NodeScanMethods};
use sift_pg_base::pg::executor::{Child, Executor, ExprScope, ScanNode, Slot};
use sift_pg_base::pg::explain::Explain;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, guard};
use sift_pg_sys::pg::{self, TupleTableSlot};
use std::ffi::CString;

#[unsafe(no_mangle)]
pub static sift_agg_scope_scan_methods: NodeScanMethods = NodeScanMethods::new::<ScopeScan>();

const MULTI_PARTITION: &CStr = c"a scope scan of more than one partition runs in one process";
const NO_WORKERS: &CStr =
    c"PostgreSQL plans no workers for the statement or its table, or an expression it computes is not parallel safe";

/// The prices that the planner packed for one source.
#[derive(Clone, Copy, Debug)]
struct Prices {
    open: f64,
    body: f64,
    out: f64,
    pairs: f64,
    join: f64,
    parts: f64,
    part: f64,
}

impl Prices {
    fn read(prices: u64) -> Result<Self, SiftError> {
        let [open, body, out, pairs, join, parts, part] = [0, 1, 2, 3, 4, 5, 6].map(|at| price(prices, at));
        Ok(Self { open: open?, body: body?, out: out?, pairs: pairs?, join: join?, parts: parts?, part: part? })
    }
}

fn price(prices: u64, at: i32) -> Result<f64, SiftError> {
    let text = nodes::string_value(list_nth(prices, at)?)?;
    // SAFETY: the plan keeps the strings of its private data.
    let text = unsafe { crate::guard::cstr_or_empty(text.cast::<c_char>()) };
    Ok(text.parse().unwrap_or(0.0))
}

unsafe extern "C" {
    safe fn sift_ap_member_pairs_visit(err: &mut SiftErrBuf) -> SiftStatus;
}

/// What the plan says of a scope for `EXPLAIN`: `ScopeShow` of the C side.
#[repr(C)]
#[derive(Debug)]
struct ScopeShow {
    rel: *mut PgNode,
    spec: *const CScopeSpec,
    key: *mut PgNode,
    nkeys: i64,
    fallback: *const c_char,
}

/// What the plan says about one table or index with a scope, before it is opened.
#[derive(Clone, Copy, Debug)]
struct SourcePlan {
    spec: NonNull<CScopeSpec>,
    scan: NonNull<CSiftAggSpec>,
    prices: Prices,
    ops: *mut PgNode,
}

impl SourcePlan {
    fn read(node: &PgCustomScanState, scope: u64, scan: u64, prices: u64) -> Result<Self, SiftError> {
        let state = node.as_ptr().cast::<PgNode>();
        let missing = || SiftError::invariant("a scope scan has no source");
        let spec: *mut CScopeSpec =
            crate::plan::pb::range_win::scope_spec_unpack_rs(crate::pg::node_ptr(scope).cast_const().cast())?
                .cast::<PgNode>()
                .cast();
        let params = crate::pg::node_ptr(exec::parameters(state)?);
        let scan: *mut CSiftAggSpec =
            crate::ile::host_spec::spec_unpack_impl(crate::pg::node_ptr(scan).cast(), params)?.cast();
        // SAFETY: the plan was just unpacked for the node of `state`.
        unsafe { pg_try_call(|| sift_agg_exec_begin(scan, state.cast())) }?;
        let prices = Prices::read(prices)?;
        let spec = NonNull::new(spec).ok_or_else(missing)?;
        let mut plan = Self { spec, scan: NonNull::new(scan).ok_or_else(missing)?, prices, ops: ptr::null_mut() };
        plan.ops = crate::plan::host::pg::store_ops(plan.spec().relid.into(), plan.spec().is_table)?;
        Ok(plan)
    }

    fn spec(&self) -> &CScopeSpec {
        // SAFETY: `read` unpacked it into the memory of the query, which outlives the node.
        unsafe { self.spec.as_ref() }
    }

    fn unnests(&self) -> Result<bool, SiftError> {
        Ok(exec::spec_unnest(self.scan.as_ptr().cast())? != 0)
    }

    /// The parts that a router keeps, all its parts, and the parts it reads.
    fn router_counts(&self, router: u64) -> Result<store::RouterCounts, SiftError> {
        store::router_counts(self.ops, crate::pg::node_ptr(router))
    }
}

#[cfg(test)]
fn router_counts([kept, total, parts, _]: [u64; 4]) -> (i64, i64, u32) {
    (kept as i64, total as i64, parts as u32)
}

#[test]
fn routed_scan_charges_each_partition() {
    let (kept, total, parts) = router_counts([4, 8, 3, 0]);
    let price = source_scan_price(
        1, true, kept, total, parts, 12.0, 0.0, 1.0, 20.0, 5.0, 0.0, false, 0, false, false, false, 0.0,
    );
    assert_eq!(price, 26.0);
}

/// A source with its relations open and the conditions of the query on it.
#[derive(Clone, Copy, Debug)]
struct ScopeScanSource {
    plan: SourcePlan,
    rel: *mut PgNode,
    heap: *mut PgNode,
    table_quals: *mut PgNode,
    keys: *mut pg::ScanKeyData,
    nkeys: c_int,
    runtime_keys: *mut pg::IndexRuntimeKeyInfo,
    nruntime: c_int,
}

impl ScopeScanSource {
    fn open(node: &PgCustomScanState, plan: SourcePlan) -> Result<Self, SiftError> {
        let (spec, none) = (plan.spec(), ptr::null_mut::<PgNode>());
        let rel = node_ptr(invoke::source_open(spec.relid.into(), spec.is_table.into())?);
        let mut source = Self {
            plan,
            rel,
            heap: rel,
            table_quals: none,
            keys: ptr::null_mut(),
            nkeys: 0,
            runtime_keys: ptr::null_mut(),
            nruntime: 0,
        };
        let scan = plan.scan.as_ptr();
        if spec.is_table {
            let index_quals = exec::spec_index_qual(scan.cast())?;
            // SAFETY: `SourcePlan::read` unpacked it into the memory of the query.
            let json_quals = unsafe { (*scan).jsonqual };
            let memory = node.executor()?.memory().as_ptr().cast();
            source.table_quals = store::compile_quals_in(plan.ops, rel, index_quals, json_quals.cast(), memory)?;
            return Ok(source);
        }
        source.heap = cat::table_open(tail::relation_attr(rel, 1)?.3)?;
        // SAFETY: `SourcePlan::read` unpacked it into the memory of the query.
        let (json_quals, index_quals) = unsafe { ((*scan).jsonqual, (*scan).indexqual) };
        // SAFETY: the node and the index are open, and the keys are written into the source.
        unsafe {
            pg_try_call(|| {
                sift_agg_qual_scankeys(
                    node.as_ptr().cast(),
                    json_quals.cast(),
                    rel.cast(),
                    index_quals.cast(),
                    1,
                    (&raw mut source.keys).cast(),
                    &mut source.nkeys,
                    (&raw mut source.runtime_keys).cast(),
                    &mut source.nruntime,
                )
            })
        }?;
        Ok(source)
    }

    /// Reads the snapshot of the query and gives the conditions the values of its parameters.
    fn enter(&self, node: &PgCustomScanState) -> Result<(), SiftError> {
        let is_table = self.plan.spec().is_table;
        let expressions = node.expressions()?.as_ptr().cast::<PgNode>();
        cat::source_enter(unsafe { PgRef::from_raw(self.rel) }, is_table.into(), unsafe {
            PgRef::from_raw(snapshot(node)?)
        })?;
        if is_table {
            store::bind_quals(self.plan.ops, self.rel, self.table_quals, expressions)?;
        } else if self.nruntime > 0 {
            exec::runtime_keys(expressions, self.runtime_keys.cast(), self.nruntime as u64)?;
        }
        Ok(())
    }

    fn close(&self) -> Result<(), SiftError> {
        let is_table = self.plan.spec().is_table;
        if !is_table {
            cat::table_close(self.heap, PG_LOCK_NO_LOCK)?;
        }
        invoke::source_close(self.rel, is_table.into()).map(drop)
    }

    fn member_type(&self) -> Result<MemberType, SiftError> {
        let (oid, len, flags, _) = tail::relation_attr(self.rel, self.plan.spec().member_col as u64)?;
        Ok(MemberType { oid: oid as u32, len: len as i16, by_value: flags & 1 != 0, align: (flags >> 8) as u8 })
    }

    /// The number of distinct members in the table, or zero when nothing tells it.
    fn distinct_members(&self, heap_column: i16) -> Result<f64, SiftError> {
        let spec = self.plan.spec();
        let [found, _, rows, distinct] =
            crate::plan::scope::pg::cat_ops::rel_card_view(spec.relid.into(), false, spec.member_col as u64, true)?;
        let distinct = f64::from_bits(distinct);
        if found != 0 && distinct > 0.0 {
            return Ok(distinct);
        }
        let heap = tail::relation_info(self.heap)?[0];
        let (known, distinct, table_rows) =
            tail::column_statistics(heap, heap_column as u64, unsafe { PgRef::from_raw(self.heap) })?;
        if known == 0 {
            return Ok(0.0);
        }
        let distinct = f64::from_bits(distinct);
        let rows = if found != 0 && rows > 0 { rows as f64 } else { f64::from_bits(table_rows) };
        Ok(if distinct < 0.0 { -distinct * rows.max(1.0) } else { distinct })
    }
}

#[derive(Clone, Copy, Debug)]
struct MemberType {
    oid: u32,
    len: i16,
    by_value: bool,
    align: u8,
}

/// The members of one key in one source, in the memory of the run.
#[derive(Clone, Copy, Debug)]
struct Members {
    arrays: CSiftScopeMembers,
    router: u64,
}

impl Members {
    fn len(&self) -> usize {
        self.arrays.n as usize
    }

    /// Whether the members took more memory than a query may use, so only their number is known.
    const fn dropped(&self) -> bool {
        self.arrays.n > 0 && self.arrays.member.is_null()
    }

    fn values(&self) -> &[usize] {
        // SAFETY: the store filled both arrays with `n` values, in the memory of the run.
        unsafe { crate::guard::opt_slice(self.arrays.member, self.len()) }
    }

    /// How many keys each member has, or `None` when each has one.
    fn weights(&self) -> Option<&[u32]> {
        // SAFETY: as in `values`.
        (!self.arrays.nkeys.is_null()).then(|| unsafe { crate::guard::opt_slice(self.arrays.nkeys, self.len()) })
    }

    fn pairs(&self) -> i64 {
        member_pairs_count(self.arrays.n, self.weights())
    }

    fn array_bytes(&self, source: &ScopeScanSource) -> Result<usize, SiftError> {
        if self.arrays.member.is_null() {
            return Ok(0);
        }
        let column = source.plan.spec().member_col as u64;
        Ok(tail::member_array_bytes(source.rel, self.arrays.member.cast(), self.arrays.n.into(), column)? as usize)
    }

    fn hash_filter(&self, source: &ScopeScanSource) -> Result<bool, SiftError> {
        let (is_table, held) = (source.plan.spec().is_table, !self.arrays.member.is_null());
        let max_bytes = exec::setup_costs()?.2 as usize;
        Ok(scan_use_hash_filter(is_table, source.plan.unnests()?, held, self.array_bytes(source)?, max_bytes))
    }

    /// The slots of the hash table that weighs the rows, or zero when every row counts once.
    fn weight_slots(&self, source: &ScopeScanSource) -> Result<usize, SiftError> {
        let (spec, unnests) = (source.plan.spec(), source.plan.unnests()?);
        let slots =
            scan_weight_cap(self.arrays.n, spec.is_table, unnests, spec.once, self.hash_filter(source)?, self.pairs());
        Ok(slots as usize)
    }

    fn bytes(&self, source: &ScopeScanSource) -> Result<usize, SiftError> {
        let pairs = self.len() * (size_of::<u64>() + size_of::<u32>());
        if self.dropped() {
            return Ok(pairs);
        }
        let array = if source.member_type()?.by_value { 0 } else { self.array_bytes(source)? };
        Ok(pairs + array + self.weight_slots(source)? * size_of::<CSiftScopeMemberWeight>())
    }

    fn scan_price(&self, source: &ScopeScanSource, workers: i32, with_out: bool) -> Result<f64, SiftError> {
        let (plan, spec) = (&source.plan, source.plan.spec());
        let (mut kept, mut total, mut routed_parts, mut distinct) = (0, 0, 0, 0.0);
        if self.router != 0 {
            let counts = plan.router_counts(self.router)?;
            (kept, total, routed_parts) = (counts.kept, counts.total, counts.parts);
            if total > 0
                && !spec.is_table
                && store::lead_att(plan.ops, spec.relid.into(), false)? as i32 == spec.member_col
            {
                let columns = u2p::<i16>(tail::relation_shape(source.rel)?.3);
                // SAFETY: the open index keeps the numbers of its columns, and the member column is one of them.
                let column = if columns.is_null() { 0 } else { unsafe { *columns.add(spec.member_col as usize - 1) } };
                distinct = source.distinct_members(column)?;
            }
        }
        let flags = guc_snapshot()?.0;
        let Prices { open, body, out, parts, part, .. } = plan.prices;
        Ok(source_scan_price(
            self.arrays.n,
            self.router != 0,
            kept,
            total,
            routed_parts,
            parts,
            distinct,
            open,
            body,
            part,
            out,
            with_out,
            workers,
            spec.is_table,
            flags & 32 != 0,
            flags & 64 != 0,
            cost_snapshot()?.5,
        ))
    }
}

/// What the executions since the last rescan did.
#[derive(Debug)]
struct ScopeScanRun {
    memory: *mut HostMemCtx,
    keys: Vec<u64>,
    /// One group per key, or a single one when the keys are counted together.
    groups: Vec<*mut CSiftAggGroup>,
    at: usize,
    /// Why the join of the plan answers instead.
    join: Option<CString>,
    members: i64,
    /// The router of the first source, for the last key.
    router: u64,
    workers: i32,
    serial_because: *const c_char,
    stats: CSiftAggScanStats,
}

#[derive(Debug)]
pub(crate) struct ScopeScan {
    /// The partitions that the start of the query kept.
    sources: Vec<ScopeScanSource>,
    first: SourcePlan,
    key: *mut PgNode,
    key_type: u32,
    child: Child,
    workers: i32,
    serial_why: Option<&'static CStr>,
    run: Option<ScopeScanRun>,
}

fn snapshot(node: &PgCustomScanState) -> Result<*mut PgNode, SiftError> {
    Ok(node.executor()?.snapshot().map_or(ptr::null_mut(), |snapshot| snapshot.as_ptr().cast()))
}

impl ScopeScan {
    /// The distinct scope keys of the query, in order when they come from an array.
    fn keys(&self, node: &PgCustomScanState) -> Result<Vec<u64>, SiftError> {
        let (value, is_null, _) = exec::evaluate(self.key, node.expressions()?.as_ptr().cast())?;
        if is_null != 0 {
            return Ok(Vec::new());
        }
        if !self.first.spec().key_array {
            return Ok(vec![value]);
        }
        let key_type = u64::from(self.key_type);
        let data = unsafe { sift_pg_base::pg::planner::array_values(value as usize)? };
        let (values, nulls) = unsafe {
            (
                crate::guard::opt_slice(data.values, data.count as usize),
                crate::guard::opt_slice(data.nulls, data.count as usize),
            )
        };
        let mut keys: Vec<u64> =
            values.iter().zip(nulls).filter(|(_, null)| !**null).map(|(value, _)| *value as u64).collect();
        let compare = tail::type_operators(key_type, 0x40)?.2;
        let mut failed = None;
        sift_host::sort::sort_by(&mut keys[..], &mut |&a, &b| {
            if failed.is_some() {
                return core::cmp::Ordering::Equal;
            }
            scope_cmp(compare, a, b).map_or_else(
                |error| {
                    failed = Some(error);
                    core::cmp::Ordering::Equal
                },
                |order| order.cmp(&0),
            )
        });
        if let Some(error) = failed {
            return Err(error);
        }
        let mut distinct = Vec::with_capacity(keys.len());
        for key in keys {
            let repeats = match distinct.last() {
                Some(&last) => scope_cmp(compare, last, key)? == 0,
                None => false,
            };
            if !repeats {
                distinct.push(key);
            }
        }
        Ok(distinct)
    }

    fn start(&self, node: &PgCustomScanState) -> Result<ScopeScanRun, SiftError> {
        let query = node.executor()?.memory();
        query.switch(|| {
            let memory = query.child(c"sift agg scope groups")?;
            let mut run = ScopeScanRun {
                memory: memory.as_ptr(),
                keys: self.keys(node)?,
                groups: Vec::new(),
                at: 0,
                join: None,
                members: 0,
                router: 0,
                workers: 0,
                serial_because: ptr::null(),
                stats: FromZeros::new_zeroed(),
            };
            memory.switch(|| {
                self.sources.iter().try_for_each(|source| source.enter(node))?;
                let by_key = self.first.spec().by_key;
                if by_key && run.keys.len() > SCOPE_TOPK_MAX_KEYS as usize {
                    run.join = Some(c"the statement names too many scope keys".to_owned());
                } else if !by_key || !run.keys.is_empty() {
                    self.aggregate(node, &mut run, memory)?;
                }
                Ok(run)
            })
        })
    }

    /// The members of every key: all keys of the first source, then those of the next.
    fn members(&self, node: &PgCustomScanState, run: &ScopeScanRun, ngroups: usize) -> Result<Vec<Members>, SiftError> {
        let (cells, by_key) = (ngroups * self.sources.len(), self.first.spec().by_key);
        let mut arrays = vec![EMPTY_MEMBERS; cells];
        let mut routers = vec![0u64; cells];
        if !run.keys.is_empty() {
            let outputs = arrays.chunks_mut(ngroups).zip(routers.chunks_mut(ngroups));
            for (source, (arrays, routers)) in self.sources.iter().zip(outputs) {
                let read = MemberRead {
                    heap: source.heap,
                    index: source.rel,
                    ord: source.plan.spec().ord,
                    snapshot: snapshot(node)?,
                    key_type: self.key_type,
                    keys: &run.keys,
                    member_type: source.member_type()?.oid,
                    scan_keys: source.keys.cast(),
                    nscan_keys: source.nkeys,
                    memory: run.memory.cast(),
                    by_key,
                    arrays,
                    routers,
                };
                store::key_members(source.plan.ops, read)?;
            }
        }
        Ok(arrays.into_iter().zip(routers).map(|(arrays, router)| Members { arrays, router }).collect())
    }

    /// Reads the members of the keys, then their rows, unless the join of the plan is cheaper.
    fn aggregate(
        &self,
        node: &PgCustomScanState,
        run: &mut ScopeScanRun,
        memory: McxtRef<'_>,
    ) -> Result<(), SiftError> {
        let by_key = self.first.spec().by_key;
        let (nkeys, ngroups) = (run.keys.len(), if by_key { run.keys.len() } else { 1 });
        let members = self.members(node, run, ngroups)?;
        let cell = |(at, members): (usize, &Members)| {
            let source = &self.sources[at / ngroups];
            call_host(|err| sift_ap_member_pairs_visit(err))?;
            Ok(ScanGroupCell {
                pairs: members.pairs(),
                bytes: members.bytes(source)?,
                price: members.scan_price(source, self.workers, !by_key)?,
                members_n: members.arrays.n,
                over_mem: members.dropped(),
            })
        };
        let cells = members.iter().enumerate().map(cell).collect::<Result<Vec<_>, SiftError>>()?;
        let work_mem = guc_snapshot()?.1.max(0) as usize * 1024;
        let Prices { join, pairs, out, .. } = self.first.prices;
        let (total, verdict) =
            eval_scan_groups(by_key, nkeys as i32, SCOPE_TOPK_MAX_KEYS, work_mem, join, pairs, out, &cells);
        run.members = total;
        run.router = members.get(ngroups - 1).map_or(0, |members| members.router);
        run.join = match verdict {
            ScanRunVerdict::ExceedsWorkMem => Some(c"the members of the scope keys exceed work_mem".to_owned()),
            ScanRunVerdict::JoinCheaper => {
                let plural = if nkeys == 1 { "" } else { "s" };
                CString::new(format!("join is cheaper for {nkeys} key{plural}")).ok()
            }
            ScanRunVerdict::RunScan | ScanRunVerdict::TooManyKeys => None,
        };
        if run.join.is_some() {
            return Ok(());
        }
        let columns = exec::slot_desc(node.slot()?.as_ptr().cast())?;
        for at in 0..ngroups {
            // SAFETY: the plan of the first source lives in the memory of the query, and the group in that of the run.
            let group = unsafe {
                group_new_run(self.first.scan.as_ptr().cast(), memory.as_ptr(), PgRef::from_raw(columns), 0, true)
            }?;
            run.groups.push(group);
            for (source, members) in self.sources.iter().zip(members.iter().skip(at).step_by(ngroups)) {
                if members.arrays.n > 0 {
                    self.fold(node, source, members, group, run)?;
                }
            }
            // SAFETY: the group was just made.
            node.executor()?.memory().switch(|| unsafe { group_finish_run(group) })?;
        }
        Ok(())
    }

    /// Adds the rows of `members` in one source to `group`.
    fn fold(
        &self,
        node: &PgCustomScanState,
        source: &ScopeScanSource,
        members: &Members,
        group: *mut CSiftAggGroup,
        run: &mut ScopeScanRun,
    ) -> Result<(), SiftError> {
        let (plan, spec, member) = (&source.plan, source.plan.spec(), source.member_type()?);
        let scale = if nodes::type_native(member.oid.into())? == 0 { SIFT_AGG_SCALE_DATUM } else { 0 };
        let mut weights = CSiftScopeWeights {
            col: plain_agg_col(spec.member_col, member.oid, scale),
            cmp: ptr::null_mut(),
            hash: ptr::null_mut(),
            entries: ptr::null_mut(),
            mask: 0,
            typlen: member.len,
            byval: member.by_value,
            sorted: ptr::null(),
            nsorted: 0,
        };
        let mut scan = plan.scan.as_ptr();
        let (slots, unnests) = (members.weight_slots(source)?, plan.unnests()?);
        if slots > 0 {
            if !member.by_value {
                let operators = tail::type_operators(member.oid.into(), 0xC0)?;
                (weights.cmp, weights.hash) = (u2p(operators.2), u2p(operators.3));
            }
            let bytes = slots * size_of::<CSiftScopeMemberWeight>();
            weights.entries =
                exec::huge_zero(unsafe { PgRef::from_raw(exec::current_context()?) }, bytes as u64)?.cast();
            weights.mask = (slots - 1) as u32;
            let counts = members.weights().filter(|_| !spec.once);
            for (at, &value) in members.values().iter().enumerate() {
                let count = counts.map_or(1, |counts| counts[at]);
                let entry = CSiftScopeMemberWeight { member: value as u64, count, _pad: 0 };
                let slot = weight_entry(&weights, value as u64)?;
                // SAFETY: the table has more slots than members, so `slot` is one of them.
                unsafe { *slot = entry };
            }
            let weighted = pg_alloc_typed::<CSiftAggSpec>(1, false)?;
            // SAFETY: the copy has room for one plan.
            unsafe { sift_pg_base::guard::copy_opt(scan, weighted, 1) };
            exec::set_aggspec_scope_weights(weighted.cast(), (&raw const weights) as *mut PgNode)?;
            scan = weighted;
        }
        let (snapshot, scan) = (snapshot(node)?, scan.cast::<PgNode>());
        if !spec.is_table {
            let group = NonNull::new(group).ok_or_else(|| SiftError::invariant("a scope scan has no group"))?;
            let input = GroupInput { spec: scan, group, snapshot, unnests };
            return source.add_index_rows(input, members, self.serial_why, run);
        }
        let (group, stats) = (group.cast::<PgNode>(), (&raw mut run.stats).cast());
        if unnests {
            let read = store::IndexRun {
                spec: scan,
                group,
                heap: source.rel,
                index: ptr::null_mut(),
                keys: ptr::null_mut(),
                nkeys: 0,
                snapshot,
                router: crate::pg::node_ptr(members.router),
                stats,
            };
            return store::unnest_run(plan.ops, read);
        }
        store::scan_table(plan.ops, scan, group, source.rel, source.table_quals, snapshot, stats)
    }

    fn stop(&mut self) -> Result<(), SiftError> {
        if let Some(run) = self.run.take() {
            for group in run.groups {
                // SAFETY: the run made the group, and only it holds it.
                unsafe { group_free_run(group) }?;
            }
            // SAFETY: the run was the only user of its memory.
            unsafe { host_mcxt_delete(run.memory) }?;
        }
        self.sources.iter().try_for_each(|source| exec_reset_res(Some(unsafe { source.plan.scan.as_ref() })))
    }

    /// The next row of the join.
    fn next_of_join<'n>(&self, node: &'n PgCustomScanState) -> Result<Option<&'n HostSlot>, SiftError> {
        let Some(row) = self.child.next()? else {
            return Ok(None);
        };
        let slot = node.slot()?;
        slot.copy_from(row)?;
        Ok(Some(slot))
    }
}

impl ScopeScanRun {
    /// The next row of the groups, with its scope key in the last column when the query groups by it.
    fn next<'n>(&mut self, node: &'n PgCustomScanState, by_key: bool) -> Result<Option<&'n HostSlot>, SiftError> {
        let slot = node.slot()?;
        slot.clear()?;
        node.expressions()?.row_memory().switch(|| {
            while let Some(&group) = self.groups.get(self.at) {
                let row = slot.as_ptr().cast::<TupleTableSlot>();
                // SAFETY: the slot has a cell for every column of the group, and the scope key is one more.
                let found = unsafe {
                    let (values, nulls) = ((*row).tts_values, (*row).tts_isnull);
                    let found = group_next_run(group, values.cast(), nulls)?;
                    if found && by_key {
                        let last = slot.column_count() - 1;
                        *values.add(last) = self.keys[self.at] as _;
                        *nulls.add(last) = false;
                    }
                    found
                };
                if found {
                    // SAFETY: every cell of the slot is filled, and the guard catches an error.
                    guard(|| unsafe { pg::ExecStoreVirtualTuple(row) })?;
                    return Ok(Some(slot));
                }
                self.at += 1;
            }
            Ok(None)
        })
    }
}

impl CustomNode for ScopeScan {
    const NODE_NAME: &'static CStr = c"Sift Scope Scan";

    fn begin(node: &PgCustomScanState, flags: i32) -> Result<Self, PgError> {
        let state = node.as_ptr().cast::<PgNode>();
        let private = p2u(node.plan().custom_private);
        let (scopes, scans, prices) = (list_first(private)?, list_nth(private, 1)?, list_nth(private, 2)?);
        let first_price = list_first(prices)?;
        let kept = unsafe { PgSet::from_raw(parts_kept(node.plan(), PgRef::from_raw(state.cast()), flags)?.cast()) };
        let mut sources = Vec::new();
        for at in 0..list_len(scopes)? {
            if !kept.contains(at as u32) {
                continue;
            }
            let plan = SourcePlan::read(node, list_nth(scopes, at)?, list_nth(scans, at)?, list_nth(prices, at)?)?;
            sources.push(ScopeScanSource::open(node, plan)?);
        }
        let first = match sources.first() {
            Some(source) => source.plan,
            None => SourcePlan::read(node, list_first(scopes)?, list_first(scans)?, first_price)?,
        };
        let parallel_safe = nodes::integer_value(list_nth(first_price, 7)?)? != 0;
        let planned =
            if list_len(first_price)? > 8 { nodes::integer_value(list_nth(first_price, 8)?)? as i32 } else { 0 };
        let (reason, workers) = scan_begin_parallel_cfg(list_len(scopes)?, parallel_safe, planned);
        let serial_why = match reason {
            ScanSerialReason::ParallelOk => None,
            ScanSerialReason::MultiPartition => Some(MULTI_PARTITION),
            ScanSerialReason::NoWorkersPlanned => Some(NO_WORKERS),
        };
        let child = node.start_child(0, flags)?;
        (1..list_len(p2u(node.plan().custom_plans))? as usize)
            .try_for_each(|at| node.start_child(at, flags).map(drop))?;
        let key = list_first(p2u(node.plan().custom_exprs))?;
        let key_type = expr_type_mod_coll(key)?.0;
        let array = first.spec().key_array;
        Ok(Self {
            first,
            sources,
            key: crate::pg::node_ptr(exec::init_expression(crate::pg::node_ptr(key), state)?),
            key_type: if array { nodes::type_element(key_type.into())? as u32 } else { key_type },
            child,
            workers,
            serial_why,
            run: None,
        })
    }

    fn next<'n>(&'n mut self, node: &'n PgCustomScanState) -> Result<Option<&'n HostSlot>, PgError> {
        if self.run.is_none() {
            self.run = Some(self.start(node)?);
        }
        let by_key = self.first.spec().by_key;
        Ok(match &mut self.run {
            Some(run) if run.join.is_none() => run.next(node, by_key)?,
            _ => self.next_of_join(node)?,
        })
    }

    fn rescan(&mut self, _node: &PgCustomScanState) -> Result<(), PgError> {
        Ok(self.stop()?)
    }

    fn end(mut self, _node: &PgCustomScanState) -> Result<(), PgError> {
        self.stop()?;
        Ok(self.sources.iter().try_for_each(ScopeScanSource::close)?)
    }

    fn explain(
        &mut self,
        node: &PgCustomScanState,
        ancestors: Option<&pg::List>,
        out: &PgExplainState,
    ) -> Result<(), PgError> {
        let (spec, run) = (self.first.spec(), self.run.as_ref());
        let name = tail::relation_name(spec.relid.into())?.cast::<c_char>();
        // SAFETY: PostgreSQL returned null or the name as a string in the current memory.
        let name = if name.is_null() { c"" } else { unsafe { CStr::from_ptr(name) } };
        out.text(if spec.is_table { c"Table" } else { c"Index" }, name)?;
        if self.sources.len() != 1 {
            out.integer(c"Partitions Considered", self.sources.len() as i64)?;
        }
        let join = run.and_then(|run| run.join.as_deref());
        if let Some(source) = self.sources.first() {
            let show = ScopeShow {
                rel: source.rel,
                spec: self.first.spec.as_ptr(),
                key: crate::pg::node_ptr(list_first(p2u(node.plan().custom_exprs))?),
                nkeys: run.map_or(-1, |run| run.keys.len() as i64),
                fallback: join.map_or(ptr::null(), CStr::as_ptr),
            };
            let ancestors = ancestors.map_or(ptr::null(), ptr::from_ref);
            // SAFETY: the node, its ancestors and the state belong to the running EXPLAIN.
            unsafe {
                pg_try_call(|| {
                    sift_agg_scope_show(
                        (&raw const show).cast(),
                        node.as_ptr().cast(),
                        ancestors.cast_mut().cast(),
                        out.as_ptr().cast(),
                    )
                })
            }?;
        }
        out.text(c"Scope Source", if join.is_some() { c"Join" } else { c"Member scan" })?;
        let Some(run) = run.filter(|_| join.is_none()) else {
            return Ok(());
        };
        out.integer(c"Scope Members", run.members)?;
        if self.sources.len() == 1 && run.router != 0 {
            let counts = self.first.router_counts(run.router)?;
            out.integer(c"Scope Granules Kept", counts.kept)?;
            out.integer(c"Scope Granules Total", counts.total)?;
        }
        invoke::void_ptr_int_ptr_bool_ptr(
            sift_agg_scope_show_scan as *mut PgNode,
            (&raw const run.stats).cast_mut().cast(),
            run.workers as u64,
            run.serial_because.cast_mut().cast(),
            self.first.unnests()?.into(),
            out.as_ptr().cast(),
        )?;
        Ok(())
    }
}
