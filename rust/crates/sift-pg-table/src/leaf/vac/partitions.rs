//! The partitions of a table at one time. A table can have many more than fit in memory.

use super::maintenance_memory;
use super::spool::{Spool, SpoolPool};
use crate::leaf::visit_partitions;
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::pg::vacuum::VacuumRel;
use sift_pg_base::pg::{PgError, guard};

#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
struct Partition(SiftPartitionEntry);

sift_pg_base::from_zeros!(Partition);

/// The partitions in key order.
#[derive(Debug)]
pub struct Partitions {
    list: Spool<Partition>,
    parts: i32,
}

impl Partitions {
    pub fn read(rel: VacuumRel<'_>) -> Result<Self, PgError> {
        let mut list = SpoolPool::new(maintenance_memory(1) as usize).spool()?;
        let mut parts = 0;
        guard(|| {
            visit_partitions(rel.handle(), None, None, &mut |entry| {
                parts += entry.nparts as i32;
                Ok(list.push(&Partition(*entry))?)
            })
        })??;
        list.rewind()?;
        Ok(Self { list, parts })
    }

    pub const fn len(&self) -> i32 {
        self.list.len() as i32
    }

    /// How many parts the partitions have together.
    pub const fn parts(&self) -> i32 {
        self.parts
    }

    pub fn get(&mut self, at: i32) -> Result<SiftPartitionEntry, PgError> {
        self.list.seek(at as u64)?;
        Ok(self.next()?.ok_or_else(|| SiftError::invariant("VACUUM asks for a partition that it did not list"))?)
    }

    pub fn next(&mut self) -> Result<Option<SiftPartitionEntry>, PgError> {
        Ok(self.list.read()?.map(|partition| partition.0))
    }

    pub fn close(self) -> Result<(), PgError> {
        self.list.close()
    }
}
