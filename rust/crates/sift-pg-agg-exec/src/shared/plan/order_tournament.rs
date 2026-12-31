use core::ops::{Deref, DerefMut};
use sift_host::SiftError;
use sift_pg_base::pg::SpillFile;
use sift_planner::tourn_sched::{SiftTopNSchedTok, SiftTopNWinRow, SiftTournSpec, TournamentCore};
#[derive(Debug)]
pub struct SiftRsTournament {
    pub core: TournamentCore,
    pub tie_spill: Option<SpillFile>,
    pub tie_spilled: u64,
    pub result_at: u64,
}
impl Deref for SiftRsTournament {
    type Target = TournamentCore;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.core
    }
}
impl DerefMut for SiftRsTournament {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.core
    }
}
impl SiftRsTournament {
    pub fn new(spec: SiftTournSpec, k: u64, max_tie_rows: u64) -> Self {
        Self {
            core: sift_planner::tourn_sched::TournamentCore::new(spec, k, max_tie_rows),
            tie_spill: None,
            tie_spilled: 0,
            result_at: 0,
        }
    }
    pub fn sched_add(&mut self, tok: SiftTopNSchedTok) -> Result<(), SiftError> {
        if self.core.sched_add(tok) {
            Ok(())
        } else {
            Err(sift_host::SiftError::new(sift_host::SiftErrorKind::Invariant {
                msg: "Top-N frontier exceeded its token limit".to_owned(),
            }))
        }
    }
    pub fn spill_tie_row(&mut self, row: SiftTopNWinRow) -> Result<(), SiftError> {
        let file = match &mut self.tie_spill {
            Some(file) => file,
            none => none.insert(SpillFile::for_query()?),
        };
        file.write_all(&[row])?;
        self.tie_spilled += 1;
        Ok(())
    }
    pub fn reset_tie_spill(&mut self) {
        self.tie_spilled = 0;
        self.tie_spill = None;
    }
    pub fn offer(&mut self, row: SiftTopNWinRow) -> Result<(bool, Option<u64>), SiftError> {
        let (acc, pub_th, eff) = self.core.offer(row);
        match eff {
            sift_planner::tourn_sched::TieEffect::None => {}
            sift_planner::tourn_sched::TieEffect::Spill(r) => self.spill_tie_row(r)?,
            sift_planner::tourn_sched::TieEffect::ResetSpill => self.reset_tie_spill(),
        }
        Ok((acc, pub_th))
    }
}
