//! Reads the groups of the wanted key from an open scope into a stage of bounded memory.
use super::plan::{CollectPlan, Measures};
use crate::f2::consts::{SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN, SIFT_PREAGG_VQUAL_MAX_SPANS};
use crate::f2::scope::common::ci128_to_i128;
use crate::f2::scope::exec::cube::{KeyCube, LevelGroup, OpenKey, ScopeCube};
use crate::f2::scope::exec::run::pg::{
    PV_TWO_DIM, PV_TWO_FLAT, PV_TWO_PERIOD, PV_TWO_SPAN, PV_TWO_STAGE, f2s_pg_phase_visit,
};
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::pg::USECS_PER_DAY;
use sift_f2_agg::two_scope::{
    DaySpan, DimGroupRecord, SIFT_SCOPE_LIST_ENUM_MAX, ScopeMonthWindowC, TwoScopeCollectedGroup, TwoScopeDimCollector,
    TwoScopeGrouping, intersect_day_spans, month_bounds_for_ent_month,
};
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_BINS, SIFT_SLA_SKIP, scope_month_first};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtRef, PgMemCtx, TempFile};

const KEY_WORDS: usize = 2 + SIFT_SCOPE_DIMS_CAP;
const SUM_WORDS: usize = 11 + 2 * SIFT_SCOPE_LIST_ENUM_MAX;
const KEY_WORD_BYTES: usize = size_of::<u64>();
const MAX_WINDOW_MONTHS: i64 = 600;
const MAX_GROUP_BYTES: usize = 0x3fff_ffff;

/// The groups found, each followed by its members, in memory up to a budget and then in a file.
pub(super) struct CollectStage<'m> {
    owner: McxtRef<'m>,
    budget: usize,
    bytes: Vec<u8>,
    file: Option<TempFile<'m>>,
    records: usize,
}

impl<'m> CollectStage<'m> {
    pub(super) fn new(owner: McxtRef<'m>, budget: usize) -> Self {
        Self { owner, budget, bytes: Vec::new(), file: None, records: 0 }
    }
    pub(super) const fn is_empty(&self) -> bool {
        self.records == 0
    }
    fn put(&mut self, words: impl IntoIterator<Item = u64>) -> Result<(), SiftError> {
        self.bytes.extend(words.into_iter().flat_map(u64::to_ne_bytes));
        if self.file.is_none() {
            if self.bytes.len() <= self.budget {
                return Ok(());
            }
            self.file.insert(TempFile::create(self.owner)?).write(&self.bytes)?;
            self.bytes = Vec::new();
        } else if let Some(file) = &mut self.file {
            file.write(&self.bytes)?;
            self.bytes.clear();
        }
        Ok(())
    }
    fn put_key(&mut self, g: &TwoScopeCollectedGroup, members: usize) -> Result<(), SiftError> {
        self.records += 1;
        let place = u64::from(g.period_row) | u64::from(g.month_bucket as u32) << 32;
        self.put([members as u64, place].into_iter().chain(g.dim_keys.map(|key| key as u64)))
    }
    fn put_group(&mut self, g: &TwoScopeCollectedGroup) -> Result<(), SiftError> {
        self.put_key(g, 0)?;
        let (min, max) = g.minmax.unwrap_or_default();
        let halves = |sum: i128| [sum as u64, (sum >> 64) as u64];
        self.put(
            [g.cnt, g.avg_sum_f.to_bits(), min as u64, max as u64]
                .into_iter()
                .chain(g.bin_n)
                .chain(halves(g.cnt_sum))
                .chain(g.enum_sums.into_iter().flat_map(halves)),
        )
    }
    fn put_members(&mut self, g: &TwoScopeCollectedGroup, members: &[i64]) -> Result<(), SiftError> {
        f2s_pg_phase_visit(PV_TWO_STAGE);
        members.chunks(SIFT_VEC_LEN).try_for_each(|part| {
            self.put_key(g, part.len())?;
            self.put(part.iter().map(|member| *member as u64))
        })
    }
    /// Gives every group to `each`: first with its sums and no members, then with members in batches and no sums.
    pub(super) fn drain(
        mut self,
        mut each: impl FnMut(&TwoScopeCollectedGroup, &[i64]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        if let Some(file) = &mut self.file {
            file.rewind()?;
        }
        let (mut at, mut words, mut members) = (0, Vec::new(), Vec::new());
        for _ in 0..self.records {
            self.take(&mut at, KEY_WORDS, &mut words)?;
            let n = words[0] as usize;
            let mut g = TwoScopeCollectedGroup {
                period_row: words[1] as u32,
                month_bucket: (words[1] >> 32) as i32,
                dim_keys: core::array::from_fn(|d| words[2 + d] as i64),
                ..Default::default()
            };
            self.take(&mut at, if n == 0 { SUM_WORDS } else { n }, &mut words)?;
            members.clear();
            if n == 0 {
                let sum = |at: usize| (i128::from(words[at + 1] as i64) << 64) | i128::from(words[at]);
                g.cnt = words[0];
                g.avg_sum_f = f64::from_bits(words[1]);
                g.minmax = Some((words[2] as i64, words[3] as i64));
                g.bin_n = core::array::from_fn(|bin| words[4 + bin]);
                g.cnt_sum = sum(9);
                g.enum_sums = core::array::from_fn(|e| sum(11 + 2 * e));
            } else {
                members.extend(words.iter().map(|member| *member as i64));
            }
            each(&g, &members)?;
        }
        Ok(())
    }
    fn take(&mut self, at: &mut usize, n: usize, words: &mut Vec<u64>) -> Result<(), SiftError> {
        let start = *at;
        let bytes = match &mut self.file {
            None => &self.bytes[start..start + n * KEY_WORD_BYTES],
            Some(file) => {
                self.bytes.resize(n * KEY_WORD_BYTES, 0);
                file.read_exact(&mut self.bytes)?;
                &self.bytes[..]
            }
        };
        *at += n * KEY_WORD_BYTES;
        words.clear();
        words.extend(bytes.as_chunks().0.iter().map(|word| u64::from_ne_bytes(*word)));
        Ok(())
    }
}

impl Measures {
    /// Whether every measure asked for has an exact sum in the cube.
    fn exact_in(&self, cube: &ScopeCube<'_>) -> bool {
        let exact = |slot: usize| cube.leaves().get(slot).is_some_and(|leaf| leaf.zflags & SIFT_SLA_SKIP == 0);
        exact(self.value) && self.count.is_none_or(exact) && self.enums.iter().all(|(_, slot)| exact(*slot))
    }
    fn sums(&self, sum: impl Fn(usize) -> i128) -> (i128, [i128; SIFT_SCOPE_LIST_ENUM_MAX]) {
        let mut enums = [0; SIFT_SCOPE_LIST_ENUM_MAX];
        self.enums.iter().for_each(|(e, slot)| enums[*e] = sum(*slot));
        (self.count.map_or(0, &sum), enums)
    }
    /// The measures of a stored group; `None` when it lacks one of them.
    fn of_group<'c>(&self, group: &LevelGroup<'c>) -> Option<DimGroupRecord<'c>> {
        let value = group.measure(self.value);
        let (cnt_sum, enum_sums) = self.sums(|slot| group.measure(slot).sum);
        Some(DimGroupRecord {
            keys: group.keys,
            cnt: group.rows(),
            avg_nn: value.nonnull,
            avg_sum_f: value.sum_f,
            cnt_sum,
            enum_sums,
            bins: if self.bins { Some(group.bins(self.value)?) } else { None },
            minmax: if self.minmax { Some(value.minmax?) } else { None },
        })
    }
}

/// Reads one key of an open scope. Every method returns `false` when the summary cannot answer exactly.
pub(super) struct Collector<'c, 'm> {
    pub(super) plan: &'c CollectPlan,
    pub(super) key: OpenKey<'c>,
    pub(super) needs: CSiftScopeQueryNeeds,
    pub(super) months: Vec<i32>,
    pub(super) stage: CollectStage<'m>,
}

impl Collector<'_, '_> {
    /// The days of `spans`, once for each stored month when the month is a key.
    pub(super) fn period(
        &mut self,
        scratch: &mut PgMemCtx<'_>,
        spans: &[DaySpan],
        period_row: u32,
    ) -> Result<bool, SiftError> {
        f2s_pg_phase_visit(PV_TWO_PERIOD);
        if !self.plan.by_month {
            return self.span(scratch, spans, period_row, 0);
        }
        let mut next = 0;
        for &span in spans {
            let w = self.plan.window(span);
            if w.has_lo {
                next += self.months[next..].partition_point(|&month| month < w.first);
            }
            let bounded = w.ranged && !w.hi_max;
            while let Some(&month) = self.months.get(next).filter(|&&month| !bounded || month <= w.last) {
                next += 1;
                let days = DaySpan { lo: month_day(month), hi: scope_month_first(month + 1) / USECS_PER_DAY - 1 };
                let mut valid = days.lo >= SIFT_PAG_MONTH_DAY_MIN && days.hi <= SIFT_PAG_MONTH_DAY_MAX;
                if valid {
                    // SAFETY: the flag is borrowed for the call.
                    unsafe { crate::host::sift_agg_preagg_month_start_date(month, &mut valid) };
                }
                let Some(days) = intersect_day_spans(spans, &[days], SIFT_PREAGG_VQUAL_MAX_SPANS).filter(|_| valid)
                else {
                    return Ok(false);
                };
                if !self.span(scratch, &days, period_row, month)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    fn span(
        &mut self,
        scratch: &mut PgMemCtx<'_>,
        spans: &[DaySpan],
        period_row: u32,
        month_bucket: i32,
    ) -> Result<bool, SiftError> {
        f2s_pg_phase_visit(PV_TWO_SPAN);
        scratch.reset()?;
        let cx = scratch.mcxt();
        let mut all: Option<ScopeCube<'_>> = None;
        for &span in spans {
            let w = self.plan.window(span);
            if w.empty {
                continue;
            }
            if w.ranged && w.has_lo && !w.hi_max && i64::from(w.last) - i64::from(w.first) >= MAX_WINDOW_MONTHS {
                return Ok(false);
            }
            let cube = match self.key.cube(cx, &self.needs, &w)? {
                KeyCube::Empty => continue,
                KeyCube::Cube(cube) if self.plan.measures.exact_in(&cube) => cube,
                _ => return Ok(false),
            };
            match &mut all {
                Some(all) => all.merge(&cube)?,
                None => all = Some(cube),
            }
        }
        let Some(cube) = all else {
            return Ok(true);
        };
        if !self.plan.measures.exact_in(&cube) {
            return Ok(false);
        }
        if self.plan.dims == 0 {
            self.flat(cx, cube, spans, period_row, month_bucket)
        } else {
            self.groups(cx, cube, spans, period_row, month_bucket)
        }
    }
    fn member_months(&self, cube: &ScopeCube<'_>, spans: &[DaySpan]) -> Option<(i32, i32)> {
        month_bounds_for_ent_month(spans).filter(|_| self.key.has_member_months(cube))
    }
    fn groups(
        &mut self,
        cx: McxtRef<'_>,
        mut cube: ScopeCube<'_>,
        spans: &[DaySpan],
        period_row: u32,
        month_bucket: i32,
    ) -> Result<bool, SiftError> {
        f2s_pg_phase_visit(PV_TWO_DIM);
        let plan = self.plan;
        let value = plan.measures.value;
        let has_bins = !plan.measures.bins || cube.leaves()[value].zflags & SIFT_SLA_BINS != 0;
        let Some(level) = cube.level(plan.dims).filter(|_| has_bins) else {
            return Ok(false);
        };
        let budget = (crate::host::sift_mem_raw_bytes(0) / 2).min(MAX_GROUP_BYTES);
        if level.len() > budget / TwoScopeDimCollector::GROUP_BYTES {
            return Ok(false);
        }
        let CollectPlan { out_dims, text_dims, ref filters, .. } = *plan;
        let grouping = TwoScopeGrouping { out_dims, text_dims, filters, period_row, month_bucket };
        let mut found = TwoScopeDimCollector::new(grouping, level.len());
        for group in level.groups() {
            let folded = plan.measures.of_group(&group).map(|rec| found.add_record(&rec, level.slots()));
            if folded != Some(Ok(())) {
                return Ok(false);
            }
        }
        found.groups.iter().try_for_each(|group| self.stage.put_group(group))?;
        if !plan.members || found.groups.is_empty() {
            return Ok(true);
        }
        let Some(months) = self.member_months(&cube, spans) else {
            return Ok(false);
        };
        let shape = *cube.shape();
        for (i, &member) in cube.members(0).iter().enumerate() {
            let Some(part) = self.key.member_cube(cx, member, months, plan.all_rows, &shape)? else {
                continue;
            };
            let exact = part.leaves().get(value).is_some_and(|leaf| leaf.zflags & SIFT_SLA_SKIP == 0);
            let Some(level) = part.level(plan.dims).filter(|_| exact) else {
                return Ok(false);
            };
            for group in level.groups().filter(|group| group.rows() != 0 && group.measure(value).nonnull != 0) {
                match found.probe_entity_group(group.keys, level.slots(), i + 1) {
                    Ok(Some(at)) => self.stage.put_members(&found.groups[at], &[member])?,
                    Ok(None) => {}
                    Err(_) => return Ok(false),
                }
            }
        }
        Ok(true)
    }
    /// The whole cube as one group.
    fn flat(
        &mut self,
        cx: McxtRef<'_>,
        mut cube: ScopeCube<'_>,
        spans: &[DaySpan],
        period_row: u32,
        month_bucket: i32,
    ) -> Result<bool, SiftError> {
        f2s_pg_phase_visit(PV_TWO_FLAT);
        let measures = &self.plan.measures;
        let value = cube.leaves()[measures.value];
        let cnt = cube.rows().saturating_sub(value.nnull);
        if cnt == 0 {
            return Ok(true);
        }
        if measures.bins && value.zflags & SIFT_SLA_BINS == 0 {
            return Ok(false);
        }
        let (cnt_sum, enum_sums) = measures.sums(|slot| ci128_to_i128(cube.leaves()[slot].sum));
        let group = TwoScopeCollectedGroup {
            period_row,
            month_bucket,
            cnt,
            avg_sum_f: value.sum_f,
            cnt_sum,
            enum_sums,
            bin_n: value.bin_n,
            minmax: Some((value.min, value.max)),
            ..Default::default()
        };
        self.stage.put_group(&group)?;
        if !self.plan.members {
            return Ok(true);
        }
        let set = if value.nnull == 0 && cube.member_count(0).is_some() {
            Some(0)
        } else {
            let filtered = self.key.filtered_measure() == Some(measures.value) && cube.member_count(1).is_some();
            filtered.then_some(1)
        };
        if let Some(set) = set {
            self.stage.put_members(&group, cube.members(set))?;
            return Ok(true);
        }
        let Some(months) = self.member_months(&cube, spans) else {
            return Ok(false);
        };
        let shape = *cube.shape();
        for &member in cube.members(0) {
            let Some(part) = self.key.member_cube(cx, member, months, self.plan.all_rows, &shape)? else {
                continue;
            };
            let leaf = part.leaves().get(measures.value).filter(|leaf| leaf.zflags & SIFT_SLA_SKIP == 0);
            let Some(leaf) = leaf else {
                return Ok(false);
            };
            if part.rows() > leaf.nnull {
                self.stage.put_members(&group, &[member])?;
            }
        }
        Ok(true)
    }
}

/// The first day of a month.
pub(super) const fn month_day(month: i32) -> i64 {
    scope_month_first(month) / USECS_PER_DAY
}

impl CollectPlan {
    fn window(&self, span: DaySpan) -> ScopeMonthWindowC {
        self.day_unit
            .map_or_else(ScopeMonthWindowC::default, |unit| sift_f2_agg::two_scope::window_from_days(span, unit))
    }
}
