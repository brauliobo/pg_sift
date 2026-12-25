#![allow(clippy::unwrap_used, clippy::expect_used)]
#![forbid(unsafe_code)]

use sift_f2_wire::tail_pass::relocate::{
    self, Cursor, Holders, Host, Item, PiecesMove, Policy, Rewrite,
};
use sift_f2_wire::tail_plan::{Extent, Part, Pick, Span};

/// One part of 100 blocks ending a 1000-block file that has 600 free blocks.
struct Fake {
    hw: u32,
    free: u64,
    stream: Vec<Extent>,
    generation: u64,
    log: Vec<String>,
    open: i32,
}

impl Fake {
    fn new(stream: &'static [Extent], generation: u64) -> Self {
        Self {
            hw: 1000,
            free: 600,
            stream: stream.to_vec(),
            generation,
            log: Vec::new(),
            open: 0,
        }
    }
}

const ONE: &[Extent] = &[Extent {
    start: 900,
    nblocks: 100,
}];

impl<'t> Host<'t> for Fake {
    type Error = ();

    fn step_active(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn step_spent(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn check_interrupts(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn pace(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn standby_blocks_tail(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn standby_streams(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn xid_unassignable(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn paced_keeps_dead(&mut self) -> Result<bool, ()> {
        Ok(false)
    }
    fn high_water(&mut self) -> Result<u32, ()> {
        Ok(self.hw)
    }
    fn gen_floor(&mut self) -> Result<u64, ()> {
        Ok(50)
    }
    fn nblocks(&mut self) -> Result<u32, ()> {
        Ok(self.hw)
    }
    fn reusable_blocks(&mut self) -> Result<u64, ()> {
        Ok(self.free)
    }
    fn slab_rehome_start(&mut self, _: u32) -> Result<u32, ()> {
        Ok(u32::MAX)
    }
    fn meta_used_from(&mut self, _: u32) -> Result<u32, ()> {
        Ok(0)
    }
    fn tail_shrink(&mut self, relocated: bool) -> Result<(), ()> {
        self.log.push(format!("shrink {relocated}"));
        Ok(())
    }
    fn reclaim(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn rehome(&mut self) -> Result<(bool, bool), ()> {
        Ok((true, false))
    }
    fn open_pass(&mut self) -> Result<(), ()> {
        self.open += 1;
        Ok(())
    }
    fn reset_pass(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn close_pass(&mut self, _: bool) -> Result<(), ()> {
        self.open -= 1;
        Ok(())
    }
    fn open_run(&mut self) -> Result<(), ()> {
        self.open += 1;
        Ok(())
    }
    fn close_run(&mut self) -> Result<(), ()> {
        self.open -= 1;
        Ok(())
    }
    fn collect(&mut self, key: &mut [u8; 40]) -> Result<Holders<'t>, ()> {
        key.fill(0);
        let holds = self.hw == 1000;
        let stream: &'static [Extent] = self.stream.clone().leak();
        Ok(Holders {
            high_water: self.hw,
            span: vec![Span {
                kind: 0,
                lo: 900,
                hi: if holds { 1000 } else { 0 },
                blocks: 100,
            }],
            part: vec![Part {
                stream: if holds { stream } else { &[] },
                ..Part::default()
            }],
            item: vec![Item {
                generation: self.generation,
                level: 1,
                packed: false,
            }],
            slab_pins: false,
            complete: true,
        })
    }
    fn reset_move(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn move_pieces(&mut self, at: usize, cut: u32, _: Option<&Pick>) -> Result<PiecesMove, ()> {
        self.log.push(format!("pieces {at} below {cut}"));
        self.hw = cut;
        self.free = 0;
        Ok(PiecesMove::Moved)
    }
    fn move_below(&mut self, at: usize, _: &Pick, _: bool) -> Result<Rewrite, ()> {
        self.log.push(format!("rewrite {at}"));
        self.hw = 500;
        self.free = 0;
        Ok(Rewrite {
            moved: true,
            rewritten: true,
        })
    }
    fn refresh_scopes(&mut self) -> Result<(), ()> {
        self.log.push("scopes".into());
        Ok(())
    }
}

fn relocate_once(mut host: Fake, policy: Policy) -> Vec<String> {
    let mut lock_skipped = false;
    relocate::relocate(&mut host, policy, &mut Cursor::default(), &mut lock_skipped)
        .expect("the fake never fails");
    assert_eq!(host.open, 0, "every pass and run is closed");
    host.log
}

fn moves(log: &[String]) -> Vec<&str> {
    log.iter()
        .filter(|l| !l.starts_with("shrink"))
        .map(String::as_str)
        .collect()
}

#[test]
fn a_part_with_a_stream_moves_in_pieces() {
    let log = relocate_once(Fake::new(ONE, 1), Policy::default());
    assert_eq!(moves(&log).len(), 1);
    assert!(moves(&log)[0].starts_with("pieces 0 below "));
}

#[test]
fn a_holder_without_a_stream_is_rewritten_and_its_scopes_refreshed() {
    let log = relocate_once(Fake::new(&[], 1), Policy::default());
    assert_eq!(moves(&log), ["rewrite 0", "scopes"]);
}

#[test]
fn parts_of_the_running_pass_stay_where_they_are() {
    let log = relocate_once(Fake::new(ONE, 60), Policy::default());
    assert!(moves(&log).is_empty(), "{log:?}");
}
