use sift_f2_manifest::edit::{EditedList, EditedPartsOutcome, PartListEdit};
use sift_f2_manifest::fold_entry;
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftPartDesc, SiftPartitionEntry};
use sift_host::SiftError;

fn part(part_gen: u64, nrows: u64) -> SiftPartDesc {
    SiftPartDesc { part_gen, nrows, header_blk: 1, ..SiftPartDesc::default() }
}

fn entry(nparts: u32) -> SiftPartitionEntry {
    let mut entry = SiftPartitionEntry { part_id: 7, manifest_blk: 9, nparts, ..SiftPartitionEntry::default() };
    entry.key_hi.fill(0xff);
    entry
}

fn run(
    parts: &[SiftPartDesc],
    drops: &[u64],
    updates: &[SiftPartDesc],
    expects: Option<&[SiftPartDesc]>,
    adds: &[SiftPartDesc],
) -> Result<(EditedPartsOutcome, Vec<SiftPartDesc>), SiftError> {
    let entry = entry(parts.len() as u32);
    let edit = PartListEdit::new(&entry, drops, updates, expects, adds)?;
    let mut edited = EditedList::new(&edit, &entry);
    parts.iter().try_for_each(|part| edited.take(part))?;
    let outcome = edited.finish(true, None, SiftColDeltaAnchor::none(), 0)?;
    let kept = parts.iter().filter_map(|part| edit.next_version(part, |_, _| {}).unwrap());
    Ok((outcome, kept.chain(adds.iter().copied()).collect()))
}

#[test]
fn an_edit_reports_its_changes_in_its_own_order() {
    let parts: Vec<_> = (1..=40).map(|g| part(g, g)).collect();
    let updates = [part(30, 1), part(12, 2), part(30, 3)];
    let (outcome, list) = run(&parts, &[20, 5], &updates, None, &[part(50, 9)]).unwrap();
    assert_eq!(outcome.dropped, [part(20, 20), part(5, 5)]);
    let applied: Vec<_> = outcome.applied_updates.iter().map(|u| (u.prev.nrows, u.updated.nrows)).collect();
    assert_eq!(applied, [(30, 1), (12, 2), (1, 3)]);
    let expected: Vec<_> = (1..=40)
        .filter(|g| ![5, 20].contains(g))
        .map(|g| {
            part(
                g,
                if g == 30 {
                    3
                } else if g == 12 {
                    2
                } else {
                    g
                },
            )
        })
        .chain([part(50, 9)])
        .collect();
    assert_eq!(list, expected);
    let mut folded = entry(0);
    fold_entry(&mut folded, &expected);
    assert_eq!((outcome.entry, outcome.least_gen, outcome.use_delta), (folded, 1, true));
}

#[test]
fn a_short_list_is_written_anew() {
    let (outcome, _) = run(&[part(3, 1), part(2, 1)], &[3], &[], None, &[]).unwrap();
    assert_eq!((outcome.use_delta, outcome.least_gen, outcome.entry.nparts), (false, 2, 1));
}

#[test]
fn an_edit_that_does_not_match_the_list_is_refused() {
    let parts = [part(1, 1), part(2, 1)];
    let refused = |drops: &[u64], updates: &[SiftPartDesc], expects: Option<&[SiftPartDesc]>, adds: &[SiftPartDesc]| {
        run(&parts, drops, updates, expects, adds).unwrap_err().to_string()
    };
    for drops in [&[1, 4][..], &[1, 1]] {
        assert!(refused(drops, &[], None, &[]).contains("has no part of generation"));
    }
    assert!(refused(&[], &[part(4, 1)], None, &[]).contains("no part of generation 4 to update"));
    assert!(refused(&[1], &[part(1, 5)], None, &[]).contains("no part of generation 1 to update"));
    for adds in [&[part(2, 1)][..], &[part(8, 1), part(8, 1)]] {
        assert!(refused(&[], &[], None, adds).contains("already has a part of generation"));
    }
    let stale = SiftPartDesc { dv_gen: 6, ..part(1, 1) };
    assert!(refused(&[], &[part(1, 5)], Some(&[stale]), &[]).contains("is not the manifest's"));
}
