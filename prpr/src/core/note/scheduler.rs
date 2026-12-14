//! A primary worker owns the front. Helpers may atomically request only the
//! unclaimed tail. Claimed work is moved, never copied or speculatively redone.
use std::{
    ops::Range,
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct NoteWorkers {
    #[cfg(any(windows, all(target_os = "linux", not(target_env = "ohos"))))]
    backend: Option<(miniquad::graphics::vulkan::IdleRecordingWorkers, miniquad::graphics::vulkan::CpuSubmission)>,
    #[cfg(any(windows, all(target_os = "linux", not(target_env = "ohos"))))]
    limit: usize,
}

impl NoteWorkers {
    pub fn capture(primary_threads: usize) -> Self {
        #[cfg(any(windows, all(target_os = "linux", not(target_env = "ohos"))))]
        {
            let limit = num_cpus::get().saturating_sub(primary_threads);
            if limit == 0 {
                return Self::default();
            }
            let backend = unsafe { macroquad::prelude::get_internal_gl() }
                .quad_context
                .vulkan_context()
                .and_then(|context| context.cpu_note_workers());
            Self { backend, limit }
        }
        #[cfg(not(any(windows, all(target_os = "linux", not(target_env = "ohos")))))]
        {
            let _ = primary_threads;
            Self::default()
        }
    }

    pub fn available(&self) -> bool {
        #[cfg(any(windows, all(target_os = "linux", not(target_env = "ohos"))))]
        {
            self.backend.is_some()
        }
        #[cfg(not(any(windows, all(target_os = "linux", not(target_env = "ohos")))))]
        {
            false
        }
    }

    pub fn assist<R>(&self, chunks: usize, work: impl Fn() -> bool + Sync, owner: impl FnOnce() -> R) -> R {
        #[cfg(any(windows, all(target_os = "linux", not(target_env = "ohos"))))]
        if let Some((workers, _)) = &self.backend {
            return workers.assist(self.limit.min(chunks / 8), work, owner);
        }
        let _ = (chunks, work);
        owner()
    }

    pub fn submit(&self, result: impl FnOnce() + Send + 'static) {
        #[cfg(any(windows, all(target_os = "linux", not(target_env = "ohos"))))]
        if let Some((_, submission)) = &self.backend {
            return submission.submit(result);
        }
        result();
    }
}

pub(crate) struct Work<T> {
    frame: u64,
    sequence: usize,
    class: usize,
    pub data: T,
}

#[derive(Clone, Copy, Default)]
struct Cost {
    samples: u32,
    fast: u64,
    average: u64,
    slow: u64,
}

impl Cost {
    fn observe(&mut self, ns: u64) {
        let ns = ns.max(1);
        if self.samples == 0 {
            self.fast = ns;
            self.average = ns;
            self.slow = ns;
        } else {
            self.fast = ns.min(self.fast.saturating_add(self.fast / 64 + 1));
            self.average = self.average.saturating_mul(7).saturating_add(ns) / 8;
            self.slow = ns.max(self.slow.saturating_sub(self.slow / 32));
        }
        self.samples = self.samples.saturating_add(1);
    }

    fn estimate(&self) -> u64 {
        self.average.saturating_add(self.slow.saturating_sub(self.average) / 4)
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct History {
    primary: [Cost; 2],
    sample_tick: u32,
    helper: [Cost; 2],
    delivery: Cost,
}

impl History {
    pub fn observe_primary(&mut self, class: usize, elapsed: Duration) {
        self.primary[class].observe(nanos(elapsed));
    }

    pub fn needs_sample(&self, class: usize) -> bool {
        self.primary[class].samples < 8 || self.sample_tick.is_multiple_of(256)
    }

    pub fn next_sample(&mut self) {
        self.sample_tick = self.sample_tick.wrapping_add(1);
    }

    pub fn allows(&self, mut classes: impl DoubleEndedIterator<Item = usize>) -> bool {
        let Some(tail) = classes.next_back() else { return false };
        let mut arrival = 0u64;
        for class in classes {
            if self.primary[class].samples < 2 {
                return false;
            }
            arrival = arrival.saturating_add(self.primary[class].fast);
        }
        self.primary[tail].samples >= 2 && arrival > self.transfer_cost(tail)
    }

    fn transfer_cost(&self, class: usize) -> u64 {
        let helper = self.helper[class];
        let processing = if helper.samples > 0 {
            helper.estimate()
        } else {
            self.primary[class].estimate()
        };
        let delivery = if self.delivery.samples > 0 {
            self.delivery.estimate().max(1_000)
        } else {
            5_000
        };
        let cost = processing.saturating_add(delivery);
        cost.saturating_add(cost / 4)
    }
}

struct Active {
    sequence: usize,
    expected: Instant,
    deadline: Instant,
}

struct State<T> {
    frame: u64,
    // Claiming empties a slot. Delivery refills it, but cannot put it back in
    // the shrinking pending range. Slot order is the transparent draw order.
    slots: Vec<Option<Work<T>>>,
    pending: Range<usize>,
    counts: [u64; 2],
    active: Vec<Active>,
    stop: bool,
    history: History,
    owner: Option<(usize, Instant)>,
}

impl<T> State<T> {
    fn claim(&mut self, sequence: usize) -> Work<T> {
        let work = self.slots[sequence].take().expect("chunk already claimed");
        self.counts[work.class] -= 1;
        work
    }

    fn publish(&mut self, work: Work<T>) {
        assert_eq!(self.frame, work.frame, "result belongs to another frame");
        let slot = &mut self.slots[work.sequence];
        assert!(slot.replace(work).is_none(), "chunk processed twice");
    }

    // Every active tail is beyond all pending work. Count by class so a
    // primary speed change reprices the whole prefix without scanning it.
    fn arrival(&self, now: Instant, counts: [u64; 2]) -> u64 {
        let cost = &self.history.primary;
        let current = self
            .owner
            .map_or(0, |(class, started)| cost[class].fast.saturating_sub(nanos(now - started)));
        current
            .saturating_add(counts[0].saturating_mul(cost[0].fast))
            .saturating_add(counts[1].saturating_mul(cost[1].fast))
    }

    fn update_safety(&mut self, now: Instant) {
        if !self.stop && !self.active.is_empty() {
            let arrival = now + Duration::from_nanos(self.arrival(now, self.counts));
            self.stop = self.active.iter().any(|active| now >= active.deadline || arrival <= active.expected);
        }
    }
}

pub(crate) struct TailQueue<T>(Mutex<State<T>>, Condvar);

impl<T> TailQueue<T> {
    pub fn new(frame: u64, items: impl Iterator<Item = (usize, T)>, history: History) -> Self {
        let mut counts = [0; 2];
        let slots: Vec<_> = items
            .enumerate()
            .map(|(sequence, (class, data))| {
                counts[class] += 1;
                Some(Work {
                    frame,
                    sequence,
                    class,
                    data,
                })
            })
            .collect();
        Self(
            Mutex::new(State {
                frame,
                pending: 0..slots.len(),
                slots,
                counts,
                active: Vec::new(),
                stop: false,
                history,
                owner: None,
            }),
            Condvar::new(),
        )
    }

    pub fn front(&self) -> Option<Work<T>> {
        let mut state = self.0.lock().unwrap();
        let now = Instant::now();
        state.update_safety(now);
        let index = state.pending.next()?;
        let work = state.claim(index);
        state.owner = Some((work.class, now));
        Some(work)
    }

    pub fn primary_done(&self, work: Work<T>, elapsed: Duration) {
        let mut state = self.0.lock().unwrap();
        state.owner = None;
        state.history.observe_primary(work.class, elapsed);
        state.publish(work);
        state.update_safety(Instant::now());
    }

    /// The lock covers both the safety check and the exclusive transfer.
    pub fn request_tail(&self) -> Option<Work<T>> {
        let mut state = self.0.lock().unwrap();
        let now = Instant::now();
        state.update_safety(now);
        if state.stop || state.pending.is_empty() {
            return None;
        }
        let sequence = state.pending.end - 1;
        let class = state.slots[sequence].as_ref().unwrap().class;
        let mut before = state.counts;
        before[class] -= 1;
        let arrival = state.arrival(now, before);
        let total = state.history.transfer_cost(class);
        if state.history.primary[class].samples < 2 || arrival <= total {
            return None;
        }
        // A cheap transfer can shorten the prefix enough to overtake an
        // earlier, more expensive helper even when its own deadline is safe.
        let deadline = now + Duration::from_nanos(arrival);
        if state.active.iter().any(|active| deadline <= active.expected) {
            return None;
        }
        state.pending.end = sequence;
        state.active.push(Active {
            sequence,
            expected: now + Duration::from_nanos(total),
            deadline,
        });
        Some(state.claim(sequence))
    }

    pub fn helper_done(&self, work: &Work<T>, processing: Duration) {
        let mut state = self.0.lock().unwrap();
        state.history.helper[work.class].observe(nanos(processing));
        // Keep the lease active until Submission Thread has published it.
        if state
            .active
            .iter()
            .any(|active| active.sequence == work.sequence && Instant::now() >= active.deadline)
        {
            state.stop = true;
        }
    }

    pub fn delivered(&self, work: Work<T>, sent: Instant) {
        let mut state = self.0.lock().unwrap();
        let index = state
            .active
            .iter()
            .position(|active| active.sequence == work.sequence)
            .expect("unclaimed tail");
        state.publish(work);
        state.history.delivery.observe(nanos(sent.elapsed()));
        let active = state.active.swap_remove(index);
        state.stop |= Instant::now() >= active.deadline;
        if state.active.is_empty() {
            self.1.notify_one();
        }
    }

    // assist has joined all producers. Only asynchronous deliveries may remain.
    pub fn finish(&self, chunks: &mut [T]) -> History {
        let state = self.0.lock().unwrap();
        let mut state = self.1.wait_while(state, |state| !state.active.is_empty()).unwrap();
        assert!(state.pending.is_empty() && state.owner.is_none());
        assert_eq!(chunks.len(), state.slots.len());
        for (chunk, slot) in chunks.iter_mut().zip(&mut state.slots) {
            *chunk = slot.take().expect("missing Note chunk").data;
        }
        state.history
    }
}

fn nanos(duration: Duration) -> u64 {
    duration.as_nanos().min(u64::MAX as u128) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work(count: usize) -> impl Iterator<Item = (usize, usize)> {
        (0..count).map(|sequence| (0, sequence))
    }

    fn history() -> History {
        let mut history = History::default();
        history.primary[0].observe(1_000_000);
        history.primary[0].observe(1_000_000);
        history
    }

    #[test]
    fn only_unclaimed_tail_is_transferred() {
        let queue = TailQueue::new(1, work(32), history());
        assert_eq!(queue.front().unwrap().data, 0);
        assert_eq!(queue.request_tail().unwrap().data, 31);
        let remaining: Vec<_> = std::iter::from_fn(|| queue.front()).map(|work| work.data).collect();
        assert_eq!(remaining, (1..31).collect::<Vec<_>>());
    }

    #[test]
    fn unsafe_or_uncalibrated_requests_are_rejected() {
        assert!(TailQueue::new(1, work(32), History::default()).request_tail().is_none());
        assert!(TailQueue::new(1, work(2), history()).request_tail().is_none());
        assert!(TailQueue::new(1, work(3), history()).request_tail().is_some());
    }

    #[test]
    fn late_delivery_stops_following_steals() {
        let queue = TailQueue::new(1, work(32), history());
        let stolen = queue.request_tail().unwrap();
        queue.0.lock().unwrap().active[0].deadline = Instant::now() - Duration::from_millis(1);
        queue.delivered(stolen, Instant::now() - Duration::from_millis(2));
        assert!(queue.0.lock().unwrap().active.is_empty());
        assert!(queue.request_tail().is_none());
    }

    #[test]
    fn primary_speedup_closes_the_safety_window() {
        let queue = TailQueue::new(1, work(32), history());
        let first = queue.front().unwrap();
        queue.request_tail().unwrap();
        {
            let mut state = queue.0.lock().unwrap();
            state.history.primary[0].fast = 1;
            state.active[0].expected = Instant::now() + Duration::from_secs(1);
        }
        queue.primary_done(first, Duration::from_nanos(1));
        assert!(queue.request_tail().is_none());
    }

    #[test]
    fn cheaper_tail_cannot_consume_an_active_helpers_margin() {
        let mut history = History::default();
        for _ in 0..2 {
            history.observe_primary(0, Duration::from_secs(1));
            history.observe_primary(1, Duration::from_secs(2));
        }
        // Three seconds cover a 2.5s transfer. Removing another 1s chunk
        // would leave only 2s, even though that transfer itself fits.
        let queue = TailQueue::new(1, work(3).chain([(1, 3)]), history);
        let expensive = queue.request_tail().unwrap();
        assert_eq!(expensive.data, 3);
        assert!(queue.request_tail().is_none());
        queue.delivered(expensive, Instant::now());
        assert_eq!(queue.request_tail().unwrap().data, 2);
    }

    #[test]
    fn cold_queue_is_bypassed_until_a_safe_window_is_measured() {
        let mut history = History::default();
        assert!(!history.allows(std::iter::repeat_n(0, 32)));
        history.observe_primary(0, Duration::from_millis(1));
        history.observe_primary(0, Duration::from_millis(1));
        assert!(history.allows(std::iter::repeat_n(0, 32)));
        assert!(!history.allows(std::iter::repeat_n(0, 2)));
        assert!(history.allows(std::iter::repeat_n(0, 3)));
    }

    #[test]
    fn concurrent_claims_and_out_of_order_delivery_are_exactly_once() {
        let queue = TailQueue::new(1, work(1024), history());
        let last = queue.request_tail().unwrap();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    while let Some(work) = queue.request_tail() {
                        queue.delivered(work, Instant::now());
                    }
                });
            }
            while let Some(work) = queue.front() {
                queue.primary_done(work, Duration::from_millis(1));
            }
        });
        let mut output = vec![usize::MAX; 1024];
        std::thread::scope(|scope| {
            scope.spawn(|| queue.delivered(last, Instant::now()));
            queue.finish(&mut output);
        });
        assert_eq!(output, (0..1024).collect::<Vec<_>>());
    }
}
