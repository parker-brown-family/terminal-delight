//! The way a window's layout goes to its session host without the window
//! waiting for it.
//!
//! A save is asked for from about a hundred places, most of them a key or a
//! press, on the thread that draws. The host answers in a moment when it is
//! idle and after seconds when it is not, and until this existed the window
//! stood still for all of it, up to five seconds a save (issue 1623).
//!
//! The rules, each checked in any order of asks and answers by the tests below:
//!
//! 1. Asking never waits for the host.
//! 2. One save is with the host at a time, and they go in the order asked.
//! 3. The newest layout always goes. One still waiting when a newer is asked
//!    for is dropped, because the newer says everything it said.
//! 4. Leave to shrink is never dropped with it. A person who closed four tabs
//!    gave it once, and the layout that replaces theirs is still missing them;
//!    without the leave the host would refuse it as an accident.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use crate::hostproto::Persisted;
use crate::SlowSave;

/// A layout on its way to the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub body: String,
    /// Whether a person closed something, so a much smaller layout is meant.
    pub allow_shrink: bool,
    pub asked: SystemTime,
}

/// What is waiting, and whether somebody is sending.
#[derive(Debug, Default)]
struct Queue {
    waiting: Option<Ask>,
    sending: bool,
}

impl Queue {
    /// Take a layout in. `true` when nobody is sending, and the caller must
    /// start somebody who will.
    fn ask(&mut self, mut ask: Ask) -> bool {
        if let Some(older) = self.waiting.take() {
            ask.allow_shrink |= older.allow_shrink;
        }
        self.waiting = Some(ask);
        !std::mem::replace(&mut self.sending, true)
    }

    /// The next layout to send, for the one sender. `None` ends its turn.
    fn next(&mut self) -> Option<Ask> {
        let next = self.waiting.take();
        self.sending = next.is_some();
        next
    }

    fn idle(&self) -> bool {
        !self.sending && self.waiting.is_none()
    }
}

type Send = dyn Fn(&Ask) -> std::io::Result<Persisted> + std::marker::Send + Sync;

pub struct SaveLane {
    queue: Mutex<Queue>,
    /// Rung when a sender's turn ends.
    done: Condvar,
    /// A save the session host has not answered in time, until the session
    /// file says what became of it (`SlowSave`, issue 1579).
    slow: Mutex<Option<SlowSave>>,
    send: Box<Send>,
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl SaveLane {
    pub fn new(
        send: impl Fn(&Ask) -> std::io::Result<Persisted> + std::marker::Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::default(),
            done: Condvar::new(),
            slow: Mutex::new(None),
            send: Box::new(send),
        })
    }

    /// Hand over a layout and return at once.
    pub fn ask(self: &Arc<Self>, body: String, allow_shrink: bool) {
        let ask = Ask {
            body,
            allow_shrink,
            asked: SystemTime::now(),
        };
        if !held(&self.queue).ask(ask) {
            return;
        }
        let lane = self.clone();
        let sender = std::thread::Builder::new()
            .name("td-save".into())
            .spawn(move || lane.send_all());
        if let Err(err) = sender {
            // The layout stays waiting, and the next save takes it along.
            self.end_turn();
            eprintln!("terminal-delight: no thread to save the layout on: {err}");
        }
    }

    fn send_all(&self) {
        // A send that panics must not leave every later save waiting behind a
        // sender that is not there.
        struct Turn<'a>(&'a SaveLane);
        impl Drop for Turn<'_> {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    self.0.end_turn();
                }
            }
        }
        let _turn = Turn(self);
        loop {
            // Bound first: a guard in a `while let` would be held for the send.
            let next = held(&self.queue).next();
            let Some(ask) = next else {
                self.done.notify_all();
                return;
            };
            let answer = (self.send)(&ask);
            let now = SystemTime::now();
            let line = crate::save_answered(&mut held(&self.slow), &answer, ask.asked, now);
            if let Some(line) = line {
                eprintln!("{line}");
            }
        }
    }

    fn end_turn(&self) {
        held(&self.queue).sending = false;
        self.done.notify_all();
    }

    /// Wait until every layout asked for has been answered, for a window that
    /// is about to go and cannot save again. `false` when `budget` ran out.
    pub fn flush(&self, budget: Duration) -> bool {
        let deadline = Instant::now() + budget;
        let mut queue = held(&self.queue);
        while !queue.idle() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            queue = self
                .done
                .wait_timeout(queue, left)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
        true
    }

    pub fn slow(&self) -> Option<SlowSave> {
        *held(&self.slow)
    }

    pub fn set_slow(&self, slow: Option<SlowSave>) {
        *held(&self.slow) = slow;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fuzz::Rng;

    fn ask(n: usize, allow_shrink: bool) -> Ask {
        Ask {
            body: n.to_string(),
            allow_shrink,
            asked: SystemTime::UNIX_EPOCH,
        }
    }

    fn written() -> std::io::Result<Persisted> {
        Ok(Persisted::Written {
            leaves: 1,
            tabs: 1,
            merged: true,
        })
    }

    /// Every rule over 20,000 random runs of forty asks and answers, on the
    /// queue itself: no threads, so a failing seed fails every time.
    #[test]
    fn any_order_of_asks_and_answers_sends_the_newest_and_keeps_the_leave() {
        let mut dropped = 0;
        for seed in 1..=20_000 {
            let mut rng = Rng::new(seed);
            let (mut queue, mut with_host) = (Queue::default(), None::<Ask>);
            let (mut asked, mut sent) = (vec![], vec![]);
            for n in 0..40 {
                if rng.below(2) == 0 {
                    let shrink = rng.below(5) == 0;
                    asked.push(shrink);
                    let start = queue.ask(ask(asked.len() - 1, shrink));
                    assert_eq!(start, with_host.is_none(), "seed {seed} step {n}");
                    if start {
                        with_host = queue.next();
                    }
                } else if let Some(done) = with_host.take() {
                    sent.push(done);
                    with_host = queue.next();
                }
            }
            while let Some(done) = with_host.take() {
                sent.push(done);
                with_host = queue.next();
            }
            assert!(queue.idle(), "seed {seed}");
            let order: Vec<usize> = sent.iter().map(|a| a.body.parse().unwrap()).collect();
            assert!(order.is_sorted_by(|a, b| a < b), "seed {seed}: {order:?}");
            assert_eq!(
                order.last().copied(),
                asked.len().checked_sub(1),
                "seed {seed}"
            );
            // Each layout that went speaks for those dropped since the last.
            let mut from = 0;
            for (at, went) in order.iter().zip(&sent) {
                let leave = asked[from..=*at].contains(&true);
                assert_eq!(went.allow_shrink, leave, "seed {seed}: layout {at}");
                from = at + 1;
            }
            dropped += asked.len() - sent.len();
        }
        assert!(
            dropped > 50_000,
            "the runs must overtake: {dropped} dropped"
        );
    }

    /// A host that takes a second to answer: the caller has its thread back at
    /// once, a hundred saves cost two sends, and leaving waits for the last.
    #[test]
    fn a_save_to_a_host_that_answers_after_a_second_returns_at_once() {
        let sent = Arc::new(Mutex::new(vec![]));
        let (log, (first, begun)) = (sent.clone(), std::sync::mpsc::channel());
        let lane = SaveLane::new(move |ask: &Ask| {
            let _ = first.send(());
            std::thread::sleep(Duration::from_secs(1));
            held(&log).push((ask.body.clone(), ask.allow_shrink));
            written()
        });
        let began = Instant::now();
        lane.ask("first".into(), false);
        let one = began.elapsed();
        begun.recv().expect("it is with the host");
        let began = Instant::now();
        for n in 0..100 {
            lane.ask(n.to_string(), n == 3);
        }
        let hundred = began.elapsed();
        assert!(one < Duration::from_millis(100), "one save held {one:?}");
        assert!(hundred < Duration::from_millis(100), "held {hundred:?}");
        assert!(
            !lane.flush(Duration::from_millis(50)),
            "it is not there yet"
        );
        assert!(lane.flush(Duration::from_secs(20)), "leaving waits for it");
        assert_eq!(
            *held(&sent),
            [("first".to_string(), false), ("99".to_string(), true)]
        );
    }

    /// One send that panics costs that layout and no later one.
    #[test]
    fn a_send_that_panics_does_not_end_saving() {
        let sent = Arc::new(Mutex::new(vec![]));
        let log = sent.clone();
        let lane = SaveLane::new(move |ask: &Ask| {
            assert_ne!(ask.body, "bad", "drill");
            held(&log).push(ask.body.clone());
            written()
        });
        lane.ask("bad".into(), false);
        assert!(lane.flush(Duration::from_secs(10)));
        lane.ask("good".into(), false);
        assert!(lane.flush(Duration::from_secs(10)));
        assert_eq!(*held(&sent), ["good"]);
    }
}
