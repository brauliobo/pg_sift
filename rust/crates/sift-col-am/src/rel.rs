#![forbid(unsafe_code)]

//! `SiftColRel` metadata cache, `amcanreturn` / Index-Only Scan eligibility,
//! key attribute & key-order resolution, and build lock planning
//! (`src/col/am/{rel.c,key_attrs.c,key_order.c,ioss.c,lock.c}`).

use std::collections::{BTreeSet, HashMap};

use sift_col_api::{
    COL_ORDERED_MARK, COL_ORDERED_PAIR_MARK, ColDef, ColRelMeta, ColSchema, ColStore, ColType,
    HostAttrNum, HostRelId, KeyOrderItem, SIFT_COLD_DERIVED, SIFT_COLD_NOIMAGE,
};
use sift_host::SiftError;

use crate::dispatch::FormatMajor;
use crate::options::{SiftColOptions, validate_return_columns_syntax};

/// Presence-leaf mask modes tried when matching stored schema hash (`build_rel`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PresentLayout {
    Nullable,
    None,
    All,
}

/// Catalog description of one attribute on a `sift_col` index (`Form_pg_attribute` subset).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexAttrDesc {
    pub attno: i16,
    pub name: String,
    pub col_type: ColType,
    pub is_jsonb: bool,
    pub is_expression: bool,
    pub is_nullable: bool,
    pub heap_attno: i16,
    pub is_fk: bool,
    pub is_unique: bool,
    pub attlen: i16,
    pub attbyval: bool,
}

/// Cached relation-level state for a `sift_col` index (`SiftColRel` in `rel.c`).
#[derive(Clone, Debug, PartialEq)]
pub struct SiftColRel {
    pub meta: ColRelMeta,
    pub format_major: FormatMajor,
    pub options: SiftColOptions,
    pub attrs: Vec<IndexAttrDesc>,
    pub att_first_leaf: Vec<usize>,
    pub att_nleaves: Vec<usize>,
    pub att_returnable: Vec<bool>,
    pub present_layout: PresentLayout,
}

impl SiftColRel {
    /// Builds a validated [`SiftColRel`] from catalog attributes, leaf definitions,
    /// parsed reloptions, and optional stored Block 0 schema hash + quarantine flag.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        index_oid: HostRelId,
        heap_oid: HostRelId,
        format_major: FormatMajor,
        options: SiftColOptions,
        attrs: Vec<IndexAttrDesc>,
        defs: Vec<ColDef>,
        stored_hash: Option<u32>,
        stored_quarantined: bool,
    ) -> Result<Self, SiftError> {
        let max_leaves = format_major.max_leaves();
        if defs.is_empty() {
            return Err(SiftError::InvalidParam {
                msg: "sift_col index has no leaves; jsonb columns require paths".to_owned(),
            });
        }
        if defs.len() > max_leaves {
            return Err(SiftError::limit(
                format!("a sift_col index holds at most {max_leaves} columns"),
                "Leave out columns queries do not read, or create several indexes.",
            ));
        }
        let schema = ColSchema::create(defs)?;
        let natts = attrs.len();
        let mut att_first_leaf = vec![0usize; natts + 1];
        let mut att_nleaves = vec![0usize; natts + 1];
        for (idx, d) in schema.cols.iter().enumerate() {
            if d.attno > 0 && (d.attno as usize) <= natts {
                let a = d.attno as usize;
                if att_nleaves[a] == 0 {
                    att_first_leaf[a] = idx;
                }
                att_nleaves[a] += 1;
            }
        }

        let mut att_returnable = vec![false; natts + 1];
        let ret_names = validate_return_columns_syntax(&options.return_columns)?;
        for name in &ret_names {
            let Some(attr) = attrs.iter().find(|a| &a.name == name) else {
                return Err(SiftError::InvalidParam {
                    msg: format!(
                        "invalid return_columns option \"{}\": \"{name}\" is not a column of the index",
                        options.return_columns
                    ),
                });
            };
            if attr.is_expression {
                return Err(SiftError::InvalidParam {
                    msg: format!(
                        "invalid return_columns option \"{}\": \"{name}\" is an expression, not a column",
                        options.return_columns
                    ),
                });
            }
            let a = attr.attno as usize;
            let nleaves = att_nleaves.get(a).copied().unwrap_or(0);
            let str_returnable = !attr.is_jsonb
                && nleaves == 1
                && matches!(
                    attr.col_type,
                    ColType::Text | ColType::Uuid | ColType::Other
                );
            if !str_returnable {
                return Err(SiftError::InvalidParam {
                    msg: format!(
                        "invalid return_columns option \"{}\": \"{name}\" is not a text, varchar, uuid or opaque-type column",
                        options.return_columns
                    ),
                });
            }
            att_returnable[a] = true;
        }

        let mut meta = ColRelMeta::new(index_oid, heap_oid, format_major.as_u16(), schema);
        meta.natts = natts;
        meta.nkeyatts = natts;
        meta.stale = stored_hash.is_some_and(|h| h != meta.schema.hash);
        meta.quarantined = stored_quarantined;

        // Resolve `track_changes` explicit row key column.
        let rk = options.track_changes.as_str();
        if rk != "off" && rk != "auto" && rk != "ctid" {
            let found_att = attrs.iter().find(|a| a.name == rk).map(|a| a.attno);
            let Some(attno) = found_att else {
                return Err(SiftError::InvalidParam {
                    msg: format!(
                        "invalid track_changes option \"{rk}\": \"{rk}\" is not a column of the index"
                    ),
                });
            };
            meta.rowkey = true;
            meta.rowkey_attno = HostAttrNum(attno);
        }
        meta.track = meta.rowkey || options.tracks_ctid(format_major);

        Ok(Self {
            meta,
            format_major,
            options,
            attrs,
            att_first_leaf,
            att_nleaves,
            att_returnable,
            present_layout: PresentLayout::Nullable,
        })
    }

    /// Evaluates `amcanreturn` / Index-Only Scan eligibility for 1-based attribute `attno`.
    pub fn can_return_att(&self, attno: i16) -> bool {
        if self.meta.quarantined || self.meta.stale || attno <= 0 {
            return false;
        }
        let a = attno as usize;
        if a > self.attrs.len() {
            return false;
        }
        let attr = &self.attrs[a - 1];
        if attr.is_jsonb || self.att_nleaves[a] == 0 {
            return false;
        }
        let leaf = self.att_first_leaf[a];
        let def = &self.meta.schema.cols[leaf];
        if (def.flags & (SIFT_COLD_DERIVED | SIFT_COLD_NOIMAGE)) != 0 {
            return false;
        }
        match self.format_major {
            FormatMajor::F2 => {
                // Format 2 supports IOS for all non-JSONB scalar stored attributes.
                !attr.is_expression
                    && matches!(
                        def.store,
                        ColStore::Int | ColStore::F4 | ColStore::F8 | ColStore::Str
                    )
            }
            FormatMajor::F1 => {
                // Format 1 returns fixed numeric/int/date/ts/bool directly, and strings
                // only when explicitly opted into `return_columns`.
                match def.store {
                    ColStore::Int | ColStore::F4 | ColStore::F8 => !def.is_wide(),
                    ColStore::Str => self.att_returnable[a],
                    ColStore::Var => false,
                }
            }
        }
    }

    /// Resolves `key_order` items against the index schema into `(leaf_id, flags)` pairs.
    pub fn resolve_key_order_leaves(&self) -> Result<Vec<(usize, u8)>, SiftError> {
        let mut out = Vec::with_capacity(self.options.key_order_expanded.items.len());
        for item in &self.options.key_order_expanded.items {
            let leaf =
                self.find_leaf_by_name(&item.name)
                    .ok_or_else(|| SiftError::InvalidParam {
                        msg: format!(
                            "key_order column \"{}\" is not a column of the index",
                            item.name
                        ),
                    })?;
            out.push((leaf, item.flags));
        }
        Ok(out)
    }

    /// Finds a leaf ID by column name or JSONB path.
    pub fn find_leaf_by_name(&self, name: &str) -> Option<usize> {
        for (idx, def) in self.meta.schema.cols.iter().enumerate() {
            if !def.path.is_empty() && def.path == name {
                return Some(idx);
            }
            if def.name.as_deref() == Some(name) && def.path.is_empty() {
                return Some(idx);
            }
        }
        None
    }

    /// Returns candidate key attributes for auto `key_columns` / `key_order` selection
    /// (`key_attrs.c`): integer/date columns that are foreign keys or named `*_id` and not unique.
    pub fn auto_key_candidates(&self) -> Vec<i16> {
        self.attrs
            .iter()
            .filter(|a| {
                !a.is_expression
                    && !a.is_unique
                    && matches!(
                        a.col_type,
                        ColType::Int2 | ColType::Int4 | ColType::Int8 | ColType::Date
                    )
                    && (a.is_fk || a.name.ends_with("_id"))
            })
            .map(|a| a.attno)
            .collect()
    }
}

/// Checks whether two schemas have identical leaves across a column rename
/// (`sift_cschema_same_leaves` in `src/col/am/rel.c`).
pub fn same_leaves_across_rename(old: &ColSchema, cur: &ColSchema, cur_att_names: &[&str]) -> bool {
    if old.ncols() != cur.ncols() {
        return false;
    }
    for (a, b) in old.cols.iter().zip(cur.cols.iter()) {
        if a.id != b.id
            || a.parent != b.parent
            || a.kind != b.kind
            || a.store != b.store
            || a.flags != b.flags
            || a.attno != b.attno
            || a.col_type != b.col_type
            || a.scale != b.scale
            || a.lanes != b.lanes
            || a.lane != b.lane
        {
            return false;
        }
        if a.path != b.path {
            let cur_name = if b.attno > 0 {
                cur_att_names
                    .get((b.attno - 1) as usize)
                    .copied()
                    .unwrap_or("")
            } else {
                ""
            };
            let Some(tail) = b.path.strip_prefix(cur_name) else {
                return false;
            };
            if a.path.len() <= tail.len() || !a.path.ends_with(tail) {
                return false;
            }
        }
    }
    true
}

/// Index-Only Scan projection & ordered-scan demand (`IossWant` in `src/col/am/ioss.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IossWant {
    pub index_oid: HostRelId,
    pub want_attrs: BTreeSet<i16>,
    pub project: bool,
    pub ordered: bool,
    pub ordpair: bool,
    pub taken: bool,
}

impl IossWant {
    /// Constructs an [`IossWant`] from plan target/qual referenced attribute numbers
    /// and the first `indextlist` resname (`ioss_walk` in `ioss.c`).
    pub fn from_plan(
        index_oid: HostRelId,
        referenced_attnos: &[i16],
        first_resname: Option<&str>,
    ) -> Self {
        let ordpair = first_resname == Some(COL_ORDERED_PAIR_MARK);
        let ordered = ordpair || first_resname == Some(COL_ORDERED_MARK);
        if ordered {
            let mut want_attrs = BTreeSet::new();
            want_attrs.insert(1);
            if ordpair {
                want_attrs.insert(2);
            }
            return Self {
                index_oid,
                want_attrs,
                project: true,
                ordered,
                ordpair,
                taken: false,
            };
        }
        let mut project = true;
        let mut want_attrs = BTreeSet::new();
        for &a in referenced_attnos {
            if a <= 0 {
                // Whole-row or system attribute reference disables column projection.
                project = false;
            } else {
                want_attrs.insert(a);
            }
        }
        Self {
            index_oid,
            want_attrs,
            project,
            ordered: false,
            ordpair: false,
            taken: false,
        }
    }
}

/// Per-backend Index-Only Scan handoff queue (`ioss_pending` / `ioss_cur` in `ioss.c`).
#[derive(Clone, Debug, Default)]
pub struct IossHandoff {
    pending: Vec<IossWant>,
    current: Option<IossWant>,
}

impl IossHandoff {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pend(&mut self, want: IossWant) {
        self.pending.push(want);
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Activates the queued entry for `index_oid` on the first `ExecIndexOnlyScan` call.
    pub fn activate(&mut self, index_oid: HostRelId) -> bool {
        if let Some(pos) = self.pending.iter().position(|w| w.index_oid == index_oid) {
            self.current = Some(self.pending.remove(pos));
            true
        } else {
            false
        }
    }

    /// Consumes the active entry once during `ambeginscan` (`sift_col_ioss_take`).
    pub fn take(&mut self, index_oid: HostRelId) -> Option<IossWant> {
        let cur = self.current.as_mut()?;
        if cur.taken || cur.index_oid != index_oid {
            return None;
        }
        cur.taken = true;
        Some(cur.clone())
    }

    /// Clears the active entry after the first call finishes.
    pub fn clear_current(&mut self) {
        self.current = None;
    }
}

/// Planning-cycle relcache memo keyed by `(inval_counter, command_id)` (`sift_col_plan_rel`).
#[derive(Clone, Debug, Default)]
pub struct PlanRelCache {
    plan_epoch: u64,
    inval_counter: u64,
    command_id: u32,
    entries: HashMap<HostRelId, SiftColRel>,
}

impl PlanRelCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_plan(&mut self, inval_counter: u64, command_id: u32) -> u64 {
        self.plan_epoch += 1;
        self.inval_counter = inval_counter;
        self.command_id = command_id;
        self.entries.clear();
        self.plan_epoch
    }

    pub fn get(
        &self,
        index_oid: HostRelId,
        inval_counter: u64,
        command_id: u32,
    ) -> Option<&SiftColRel> {
        if self.inval_counter != inval_counter || self.command_id != command_id {
            return None;
        }
        self.entries.get(&index_oid)
    }

    pub fn insert(&mut self, rel: SiftColRel, inval_counter: u64, command_id: u32) {
        if self.inval_counter != inval_counter || self.command_id != command_id {
            self.entries.clear();
            self.inval_counter = inval_counter;
            self.command_id = command_id;
        }
        self.entries.insert(rel.meta.index_oid, rel);
    }

    pub fn invalidate(&mut self) {
        self.entries.clear();
    }
}

/// Lock strength required on the target heap table for `CREATE INDEX ... USING sift_col` (`lock.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BuildHeapLock {
    ShareLock,
    ShareRowExclusiveLock,
}

/// Pure-Rust decision for `sift_col_build_lock` (`lock.c`):
/// Plain Format 2 builds without tracking/connect/scope/list_lookup on a non-partitioned
/// plain heap table can take `ShareLock`; everything else reserves `ShareRowExclusiveLock`
/// upfront to avoid lock-upgrade deadlocks.
pub fn plan_build_heap_lock(
    build_major: FormatMajor,
    opts: &SiftColOptions,
    is_repack_replacement: bool,
    is_plain_nonpartitioned_heap: bool,
) -> BuildHeapLock {
    let plain_build = !is_repack_replacement
        && build_major.tracks_addresses()
        && opts.track_changes == "off"
        && (opts.connect.is_empty() || opts.connect == "off" || opts.connect == "auto:")
        && (opts.scope.is_empty() || opts.scope == "off")
        && opts.list_lookup.as_deref().unwrap_or("").is_empty();
    if plain_build && is_plain_nonpartitioned_heap {
        BuildHeapLock::ShareLock
    } else {
        BuildHeapLock::ShareRowExclusiveLock
    }
}

/// Orders parent tables to prelock before locking `child_oid` (`prepare_connect` in `lock.c`):
/// only parents with `table_oid < child_oid` are prelocked in ascending OID order to prevent cycles.
pub fn order_parent_prelocks(child_oid: HostRelId, parent_oids: &[HostRelId]) -> Vec<HostRelId> {
    let mut out: Vec<HostRelId> = parent_oids
        .iter()
        .copied()
        .filter(|&p| p.is_valid() && p < child_oid)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Formats `KeyOrderItem` list back into canonical `key_order` text.
pub fn format_key_order(items: &[KeyOrderItem], table: bool) -> String {
    items
        .iter()
        .map(|it| {
            let mut s = sift_col_api::format_ident(&it.name);
            if it.is_desc() {
                s.push_str(" DESC");
                if !table && !it.is_nulls_first() {
                    s.push_str(" NULLS LAST");
                } else if table && it.is_nulls_first() {
                    s.push_str(" NULLS FIRST");
                }
            } else if it.is_nulls_first() {
                s.push_str(" NULLS FIRST");
            }
            s
        })
        .collect::<Vec<_>>()
        .join(", ")
}
