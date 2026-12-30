use sift_table_f2::pending_probe::{PD_TID_MASK, PD_TID_SUCC, PD_TID_UPDATED};
use sift_table_f2::row_index::{RowChains, link};

#[test]
fn chains_match_reverse_scan_across_collisions_and_skips() {
    let records: Vec<_> = (0..256u64)
        .map(|i| {
            i % 23
                | if i % 5 == 0 {
                    PD_TID_SUCC
                } else {
                    PD_TID_UPDATED
                }
        })
        .collect();
    for count in [1, 16, 256] {
        let mut heads = vec![-1; count];
        let mut prev = vec![42; records.len()];
        for (i, &tid) in records.iter().enumerate() {
            prev[i] = link(
                &mut heads,
                i as i32,
                (tid & PD_TID_SUCC == 0).then_some(tid),
            );
        }
        let chains = RowChains {
            heads: &heads,
            prev: &prev,
            records: &records,
            tid: |&tid| tid,
        };
        for key in 0..=23 {
            let expected = records
                .iter()
                .enumerate()
                .rev()
                .filter(|&(_, &tid)| tid & PD_TID_SUCC == 0 && tid & PD_TID_MASK == key);
            assert!(chains.matching(key | PD_TID_UPDATED).eq(expected));
        }
        for i in (0..256).step_by(5) {
            assert_eq!(prev[i], -1);
        }
    }
}

#[test]
fn probe_keeps_the_successor_of_the_selected_version() {
    use sift_table_f2::pending_probe::{PendDelRec, PendingProbe};
    use sift_table_f2::row_index::{Delete, probe_delete};
    let records = [
        PendDelRec {
            tid: 7 | PD_TID_UPDATED,
            xmax: 11,
            cmax: 1,
        },
        PendDelRec {
            tid: 8 | PD_TID_SUCC,
            ..Default::default()
        },
        PendDelRec {
            tid: 7 | PD_TID_UPDATED,
            xmax: 22,
            cmax: 2,
        },
        PendDelRec {
            tid: 9 | PD_TID_SUCC,
            ..Default::default()
        },
    ];
    let mut probe = PendingProbe::default();
    assert_eq!(probe.push_page(1, &records, 4), Ok(()));
    probe.seal(false);
    for (limit, xmax, cmax, successor) in [(30, 22, 2, 9), (15, 11, 1, 8)] {
        let found = probe_delete(
            &mut probe,
            7,
            |p, _, _| {
                p.load(&records);
                Ok(())
            },
            |x, _| Ok::<_, ()>(x < limit),
        );
        assert_eq!(
            found,
            Ok(Some(Delete {
                xmax,
                cmax,
                successor: Some(successor)
            }))
        );
    }
}

#[test]
fn probe_reports_a_page_that_cannot_be_read() {
    use sift_table_f2::pending_probe::{PendDelRec, PendingProbe};
    use sift_table_f2::row_index::probe_delete;
    let record = PendDelRec {
        tid: 7,
        xmax: 11,
        cmax: 1,
    };
    let mut probe = PendingProbe::default();
    assert_eq!(probe.push_page(1, &[record], 1), Ok(()));
    probe.seal(false);
    assert_eq!(
        probe_delete(&mut probe, 7, |_, _, _| Err("read"), |_, _| Ok(true)),
        Err("read")
    );
}
