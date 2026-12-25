//! The keys of a joined table that a ranked scan tests an INCLUDE column against (`bm25/cscan/exec.c`).

use sift_host::SiftError;

use crate::planner_math::{semi_set_insert, semi_set_rehash_insert, semi_set_sort};

const INITIAL_ROOM: usize = 1024;

/// The sorted distinct values `next` yields, or `None` when they are more than `max_set`.
pub fn collect_semi_set(
    max_set: usize,
    mut next: impl FnMut() -> Result<Option<i64>, SiftError>,
) -> Result<Option<Vec<i64>>, SiftError> {
    let mut set = vec![0; max_set.clamp(1, INITIAL_ROOM)];
    let mut slots = vec![0u32; (2 * set.len()).max(2048).next_power_of_two()];
    let mut n = 0;
    while let Some(v) = next()? {
        let mask = slots.len() as u32 - 1;
        match semi_set_insert(&mut set, &mut n, max_set, &mut slots, mask, v) {
            2 => return Ok(None),
            1 => {
                set.resize((2 * set.len()).min(max_set), 0);
                slots = vec![0; 2 * slots.len()];
                let mask = slots.len() as u32 - 1;
                semi_set_rehash_insert(&mut set, &mut n, &mut slots, mask, v);
            }
            _ => {}
        }
    }
    set.truncate(n);
    semi_set_sort(&mut set);
    Ok(Some(set))
}
