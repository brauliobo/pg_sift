use sift_vec::VEC_LEN;

pub const SMALL_N: usize = 128;
const SMALL_LINEAR: usize = 8;

pub fn map_slots<T>(
    slots: &[*mut T],
    rows: &[u16],
    gid_by_row: &mut [u32],
    unique: &mut [*mut T],
    counts: &mut [i64],
) -> usize {
    if slots.len() <= SMALL_N {
        map_with_capacity::<_, { 2 * SMALL_N }>(slots, rows, gid_by_row, unique, counts)
    } else {
        map_with_capacity::<_, { 2 * VEC_LEN }>(slots, rows, gid_by_row, unique, counts)
    }
}

fn map_with_capacity<T, const CAP: usize>(
    slots: &[*mut T],
    rows: &[u16],
    gid_by_row: &mut [u32],
    unique: &mut [*mut T],
    counts: &mut [i64],
) -> usize {
    let mut ng = 0;
    let mut start = 0;
    if slots.len() <= SMALL_N {
        for (&slot, &row) in slots.iter().zip(rows) {
            let group = match unique[..ng].iter().position(|&s| s == slot) {
                Some(id) => id,
                None if ng < SMALL_LINEAR => {
                    unique[ng] = slot;
                    counts[ng] = 0;
                    ng += 1;
                    ng - 1
                }
                None => break,
            };
            gid_by_row[usize::from(row)] = group as u32;
            counts[group] += 1;
            start += 1;
        }
        if start == slots.len() {
            return ng;
        }
    }
    let capacity = (2 * slots.len()).next_power_of_two().max(32);
    let shift = 64 - capacity.ilog2();
    let hash = |slot: *mut T| (((slot.addr() >> 4) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> shift) as usize;
    let mut table = [u16::MAX; CAP];
    let table = &mut table[..capacity];
    for (id, &slot) in unique[..ng].iter().enumerate() {
        let mut h = hash(slot);
        while table[h] != u16::MAX {
            h = (h + 1) & (capacity - 1);
        }
        table[h] = id as u16;
    }
    for (&slot, &row) in slots[start..].iter().zip(&rows[start..]) {
        let mut h = hash(slot);
        while table[h] != u16::MAX && unique[usize::from(table[h])] != slot {
            h = (h + 1) & (capacity - 1);
        }
        if table[h] == u16::MAX {
            table[h] = ng as u16;
            unique[ng] = slot;
            counts[ng] = 0;
            ng += 1;
        }
        let id = table[h];
        gid_by_row[usize::from(row)] = u32::from(id);
        counts[usize::from(id)] += 1;
    }
    ng
}
