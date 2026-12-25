//! What a codec's JS thread and its worker thread hand each other: commands for the worker, and
//! for JS everything they lead to, in one order.
//!
//! JS takes one item per wakeup, so each callback has its own microtask checkpoint. A flush
//! settles after the outputs before it because it comes after them in this order.
//!
//! close(), reset(), an error and the end of the env start a new generation. That drops all
//! commands and items of the old one, and its worker ends at its next look at the queue.

use std::collections::VecDeque;
use std::time::Instant;

use napi::bindgen_prelude::{JsValuesTupleIntoVec, Result};
use napi::sys;
use parking_lot::{Condvar, Mutex};

/// The worker waits with its next command while JS has yet to take this much...
const MAX_WAITING_BYTES: usize = 32 << 20;
/// ...in at least so many outputs. The output whose callback runs counts as well.
const MIN_WAITING_OUTPUTS: usize = 4;

/// So many workers can have FFmpeg state: the one of the present and one that finishes its last call
const MAX_ENTERED: usize = 2;

/// The arguments of an output callback, made into JS values on the JS thread
pub(crate) struct Output {
  bytes: usize,
  args: Box<dyn FnOnce(sys::napi_env) -> Result<Vec<sys::napi_value>> + Send>,
}

impl Output {
  /// `bytes`: about the memory it holds
  pub(crate) fn new<Args: JsValuesTupleIntoVec + Send + 'static>(bytes: usize, args: Args) -> Self {
    Self {
      bytes,
      args: Box::new(move |env| args.into_vec(env)),
    }
  }

  pub(crate) fn bytes(&self) -> usize {
    self.bytes
  }

  /// JS thread only
  pub(crate) fn into_args(self, env: sys::napi_env) -> Result<Vec<sys::napi_value>> {
    (self.args)(env)
  }
}

/// One step for the JS thread
pub(crate) enum Item {
  Output(Output),
  /// The queue size went down. At most one is on its way at a time, as in Chrome.
  Dequeue,
  /// Everything before the oldest pending flush() is done
  Flushed,
  /// The codec failed, with the error message
  Error(String),
}

/// The next item, and what the queue was when JS took it
pub(crate) struct Next {
  pub(crate) item: Item,
  pub(crate) generation: u64,
  pub(crate) size: u32,
}

/// How many wakeups the JS thread needs to take what was added
#[must_use]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Wakeups(pub(crate) usize);

pub(crate) struct CodecQueue<C> {
  state: Mutex<State<C>>,
  /// For the worker: there may be a command for it, or its generation is over
  changed: Condvar,
}

struct State<C> {
  generation: u64,
  /// The generations whose workers have FFmpeg state (see `enter`), the oldest first
  entered: Vec<u64>,
  commands: VecDeque<C>,
  /// How many of the commands the worker may take (see `release`)
  released: usize,
  /// The worker has not finished the command it took last
  running: bool,
  /// encodeQueueSize or decodeQueueSize
  size: u32,
  items: VecDeque<Item>,
  /// `items` has the dequeue event
  dequeue_scheduled: bool,
  /// The command that failed has left the queue. Its dequeue event comes after the error.
  dequeue_after_error: bool,
  /// There are listeners for the dequeue event. Without any it needs no wakeup.
  listening: bool,
  /// The outputs that JS has not finished
  waiting_outputs: usize,
  waiting_bytes: usize,
}

impl<C> State<C> {
  fn new(generation: u64, listening: bool) -> Self {
    Self {
      generation,
      entered: Vec::new(),
      commands: VecDeque::new(),
      released: 0,
      running: false,
      size: 0,
      items: VecDeque::new(),
      dequeue_scheduled: false,
      dequeue_after_error: false,
      listening,
      waiting_outputs: 0,
      waiting_bytes: 0,
    }
  }

  fn is_dequeue_coming(&self) -> bool {
    self.size > 0 || self.dequeue_scheduled || self.dequeue_after_error
  }

  fn schedule_dequeue(&mut self) -> usize {
    if self.dequeue_scheduled {
      return 0;
    }
    self.dequeue_scheduled = true;
    self.items.push_back(Item::Dequeue);
    usize::from(self.listening)
  }

  /// Items that somebody waits for
  fn has_items(&self) -> bool {
    self.items.len() > usize::from(self.dequeue_scheduled && !self.listening)
  }

  fn is_js_behind(&self) -> bool {
    self.waiting_bytes >= MAX_WAITING_BYTES && self.waiting_outputs >= MIN_WAITING_OUTPUTS
  }
}

impl<C> Default for CodecQueue<C> {
  fn default() -> Self {
    Self {
      state: Mutex::new(State::new(0, false)),
      changed: Condvar::new(),
    }
  }
}

/// For the JS thread
impl<C> CodecQueue<C> {
  pub(crate) fn generation(&self) -> u64 {
    self.state.lock().generation
  }

  /// Add a command, which the worker takes after `release`. `counts`: into the queue size
  pub(crate) fn add(&self, command: C, counts: bool) {
    let mut state = self.state.lock();
    state.size += u32::from(counts);
    state.commands.push_back(command);
  }

  /// Let the worker take the commands so far.
  pub(crate) fn release(&self) {
    let mut state = self.state.lock();
    state.released = state.commands.len();
    self.changed.notify_all();
  }

  pub(crate) fn size(&self) -> u32 {
    self.state.lock().size
  }

  pub(crate) fn next(&self) -> Option<Next> {
    let mut state = self.state.lock();
    loop {
      let item = state.items.pop_front()?;
      if matches!(item, Item::Dequeue) {
        state.dequeue_scheduled = false;
        if !state.listening {
          continue;
        }
      }
      return Some(Next {
        item,
        generation: state.generation,
        size: state.size,
      });
    }
  }

  /// The callback of an output returned.
  pub(crate) fn output_done(&self, generation: u64, bytes: usize) {
    let mut state = self.state.lock();
    if state.generation != generation {
      return;
    }
    let was_behind = state.is_js_behind();
    state.waiting_outputs -= 1;
    state.waiting_bytes -= bytes;
    if was_behind && !state.is_js_behind() {
      self.changed.notify_all();
    }
  }

  /// The worker or the JS thread still has something to do.
  pub(crate) fn is_busy(&self) -> bool {
    let state = self.state.lock();
    state.running || !state.commands.is_empty() || state.has_items()
  }

  pub(crate) fn set_listening(&self, listening: bool) -> Wakeups {
    let mut state = self.state.lock();
    let first = listening && !state.listening;
    state.listening = listening;
    // The event that is on its way was not worth one
    Wakeups(usize::from(first && state.dequeue_scheduled))
  }

  /// Start a new generation. As in Chrome a dequeue event that is on its way still comes, and one
  /// comes for the queued work that is dropped.
  pub(crate) fn clear(&self) -> Wakeups {
    let mut state = self.state.lock();
    let cleared = State::new(state.generation + 1, state.listening);
    let mut old = std::mem::replace(&mut *state, cleared);
    state.entered = std::mem::take(&mut old.entered);
    let wakeups = if old.is_dequeue_coming() {
      state.schedule_dequeue()
    } else {
      0
    };
    self.changed.notify_all();
    // Before the frames in `old`, which can take a while to free
    drop(state);
    Wakeups(wakeups)
  }

  /// Wait until no worker has FFmpeg state, but not longer than until `deadline`.
  pub(crate) fn wait_until_left(&self, deadline: Instant) {
    let mut state = self.state.lock();
    while !state.entered.is_empty() && !self.changed.wait_until(&mut state, deadline).timed_out() {}
  }
}

/// Of the worker that has FFmpeg state. Drop it after that.
pub(crate) struct Entered<'a, C> {
  queue: &'a CodecQueue<C>,
  generation: u64,
}

impl<C> Drop for Entered<'_, C> {
  fn drop(&mut self) {
    let mut state = self.queue.state.lock();
    state.entered.retain(|&entered| entered != self.generation);
    self.queue.changed.notify_all();
  }
}

/// For the worker of a generation. Nothing it does has an effect once that is over.
impl<C> CodecQueue<C> {
  /// Workers call this before they make FFmpeg state, so that a codec which is reset often does not
  /// have many encoders that finish their last call. One of them holds nobody up: after a seek, the
  /// new picture should not wait for the old one. Waits until `deadline` at most, because the calls
  /// can hang. `None`: the generation is over.
  pub(crate) fn enter(&self, generation: u64, deadline: Instant) -> Option<Entered<'_, C>> {
    let mut state = self.state.lock();
    while state.generation == generation && state.entered.len() >= MAX_ENTERED {
      let late = self.changed.wait_until(&mut state, deadline).timed_out();
      // They can have left before this thread got the lock back.
      if late && state.entered.len() >= MAX_ENTERED {
        // The next worker does not wait for this one again.
        state.entered.remove(0);
        break;
      }
    }
    (state.generation == generation).then(|| {
      state.entered.push(generation);
      Entered {
        queue: self,
        generation,
      }
    })
  }

  /// Wait until the workers before this one have freed their FFmpeg state, but not longer than until
  /// `deadline`, or the end of the generation.
  pub(crate) fn wait_for_earlier(&self, generation: u64, deadline: Instant) {
    let mut state = self.state.lock();
    while state.generation == generation
      && state.entered.first() != Some(&generation)
      && !self.changed.wait_until(&mut state, deadline).timed_out()
    {}
  }

  /// Wait for the next command, and for JS if it is behind with the outputs. `None`: the generation
  /// is over.
  pub(crate) fn take(&self, generation: u64) -> Option<C> {
    let mut state = self.state.lock();
    while state.generation == generation && (state.released == 0 || state.is_js_behind()) {
      self.changed.wait(&mut state);
    }
    if state.generation != generation {
      return None;
    }
    state.released -= 1;
    state.running = true;
    state.commands.pop_front()
  }

  /// Hand an item to JS. `dequeued`: a command that counts left the queue before.
  pub(crate) fn send(&self, generation: u64, dequeued: bool, item: Option<Item>) -> Wakeups {
    let mut state = self.state.lock();
    if state.generation != generation {
      return Wakeups(0);
    }
    let mut wakeups = 0;
    if dequeued {
      state.size -= 1;
      if matches!(item, Some(Item::Error(_))) {
        state.dequeue_after_error = true;
      } else {
        wakeups += state.schedule_dequeue();
      }
    }
    if let Some(item) = item {
      if let Item::Output(output) = &item {
        state.waiting_outputs += 1;
        state.waiting_bytes += output.bytes;
      }
      state.items.push_back(item);
      wakeups += 1;
    }
    Wakeups(wakeups)
  }

  /// The command that `take` returned is done. When it was the last one and no item is left, JS
  /// needs a wakeup of its own to see that (see `is_busy`).
  pub(crate) fn finish(&self, generation: u64) -> Wakeups {
    let mut state = self.state.lock();
    if state.generation != generation {
      return Wakeups(0);
    }
    state.running = false;
    Wakeups(usize::from(state.commands.is_empty() && !state.has_items()))
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::sync::Arc;
  use std::thread::JoinHandle;
  use std::time::Duration;

  fn output(bytes: usize) -> Option<Item> {
    Some(Item::Output(Output::new(bytes, ())))
  }

  fn started(commands: u32) -> CodecQueue<u32> {
    let queue = CodecQueue::default();
    for command in 0..commands {
      queue.add(command, true);
    }
    queue.release();
    queue
  }

  /// What JS gets: o(utput), d(equeue), f(lushed), e(rror), each with the queue size then
  fn items(queue: &CodecQueue<u32>) -> String {
    let mut items = String::new();
    while let Some(next) = queue.next() {
      let kind = match next.item {
        Item::Output(_) => 'o',
        Item::Dequeue => 'd',
        Item::Flushed => 'f',
        Item::Error(_) => 'e',
      };
      items += &format!("{kind}{} ", next.size);
    }
    items
  }

  /// A thread in `take`, once it waits
  fn waiting(queue: &Arc<CodecQueue<u32>>) -> JoinHandle<Option<u32>> {
    waiting_in(queue, |queue| queue.take(0))
  }

  /// A thread in `call`, once it waits
  fn waiting_in<T: Send + 'static>(
    queue: &Arc<CodecQueue<u32>>,
    call: impl FnOnce(&CodecQueue<u32>) -> T + Send + 'static,
  ) -> JoinHandle<T> {
    let worker = queue.clone();
    let thread = std::thread::spawn(move || call(&worker));
    // It gives the lock up only to wait or to return.
    while !queue.changed.notify_one() {
      std::thread::yield_now();
    }
    thread
  }

  #[test]
  fn items_come_in_the_order_they_were_sent() {
    let queue = started(2);
    let _ = queue.set_listening(true);
    assert_eq!(queue.take(0), Some(0));
    assert_eq!(queue.send(0, true, output(1)), Wakeups(2));
    assert_eq!(queue.send(0, false, output(1)), Wakeups(1));
    assert_eq!(queue.finish(0), Wakeups(0));
    assert_eq!(queue.take(0), Some(1));
    // It shares the dequeue event that is on its way.
    assert_eq!(queue.send(0, true, Some(Item::Flushed)), Wakeups(1));
    assert_eq!(items(&queue), "d0 o0 o0 f0 ");
  }

  #[test]
  fn a_dequeue_event_nobody_hears_needs_no_wakeup_until_someone_listens() {
    let queue = started(1);
    assert_eq!(queue.take(0), Some(0));
    assert_eq!(queue.send(0, true, None), Wakeups(0));
    assert_eq!(queue.set_listening(true), Wakeups(1));
    assert_eq!(queue.set_listening(true), Wakeups(0));
    assert_eq!(items(&queue), "d0 ");
  }

  #[test]
  fn js_hears_of_the_end_of_the_last_command() {
    let queue = started(1);
    assert!(queue.is_busy());
    assert_eq!(queue.take(0), Some(0));
    assert!(queue.is_busy());
    // No dequeue listener and no output, so nothing else tells JS that the codec is idle.
    assert_eq!(queue.send(0, true, None), Wakeups(0));
    assert_eq!(queue.finish(0), Wakeups(1));
    assert!(!queue.is_busy());
  }

  #[test]
  fn the_worker_gets_no_command_before_the_release() {
    let queue = started(1);
    queue.add(1, true);
    assert_eq!(queue.take(0), Some(0));
    let queue = Arc::new(queue);
    let worker = waiting(&queue);
    queue.release();
    assert_eq!(worker.join().unwrap(), Some(1));
  }

  #[test]
  fn clear_drops_the_old_work_and_its_worker() {
    let queue = Arc::new(started(2));
    let _ = queue.set_listening(true);
    assert_eq!(queue.take(0), Some(0));
    let _ = queue.send(0, false, output(1));
    // One dequeue event for the two commands
    assert_eq!(queue.clear(), Wakeups(1));
    assert_eq!(queue.size(), 0);
    assert_eq!(queue.send(0, true, output(1)), Wakeups(0));
    assert_eq!(queue.finish(0), Wakeups(0));
    queue.output_done(0, 1);
    assert_eq!(queue.take(0), None);
    assert_eq!(items(&queue), "d0 ");
    // The new generation works.
    queue.add(2, true);
    queue.release();
    assert_eq!(queue.take(1), Some(2));
  }

  #[test]
  fn the_dequeue_event_of_a_failed_command_comes_after_the_error() {
    let queue = started(1);
    let _ = queue.set_listening(true);
    assert_eq!(queue.take(0), Some(0));
    assert_eq!(
      queue.send(0, true, Some(Item::Error(String::new()))),
      Wakeups(1)
    );
    assert_eq!(queue.size(), 0);
    assert_eq!(items(&queue), "e0 ");
    assert_eq!(queue.clear(), Wakeups(1));
    assert_eq!(items(&queue), "d0 ");
  }

  #[test]
  fn clear_wakes_a_waiting_worker() {
    let queue = Arc::new(started(0));
    let worker = waiting(&queue);
    let _ = queue.clear();
    assert_eq!(worker.join().unwrap(), None);
  }

  #[test]
  fn the_worker_waits_for_js_only_with_enough_outputs_and_bytes() {
    let queue = Arc::new(started(2));
    assert_eq!(queue.take(0), Some(0));
    // A few large outputs are fine...
    for _ in 1..MIN_WAITING_OUTPUTS {
      let _ = queue.send(0, false, output(MAX_WAITING_BYTES));
    }
    assert!(!queue.state.lock().is_js_behind());
    // ...and so are many small ones.
    let small = CodecQueue::<u32>::default();
    for _ in 0..10_000 {
      let _ = small.send(0, false, output(100));
    }
    assert!(!small.state.lock().is_js_behind());

    let _ = queue.send(0, false, output(1));
    let worker = waiting(&queue);
    // To take an item is not enough: its frame is alive as long as its callback runs.
    assert!(queue.next().is_some());
    assert!(!worker.is_finished());
    queue.output_done(0, MAX_WAITING_BYTES);
    assert_eq!(worker.join().unwrap(), Some(1));
  }

  #[test]
  fn clear_wakes_a_worker_that_waits_for_js() {
    let queue = Arc::new(started(2));
    assert_eq!(queue.take(0), Some(0));
    for _ in 0..MIN_WAITING_OUTPUTS {
      let _ = queue.send(0, false, output(MAX_WAITING_BYTES));
    }
    let worker = waiting(&queue);
    let _ = queue.clear();
    assert_eq!(worker.join().unwrap(), None);
    assert!(!queue.state.lock().is_js_behind());
  }

  #[test]
  fn two_workers_at_a_time_have_ffmpeg_state() {
    let queue = Arc::new(started(1));
    let never = Instant::now() + Duration::from_secs(600);
    let first = queue.enter(0, never).unwrap();
    let _ = queue.clear();
    assert!(queue.enter(0, never).is_none(), "its generation is over");
    let second = queue.enter(1, never).unwrap();
    let _ = queue.clear();

    // One that is reset while it waits does not come in.
    let third = waiting_in(&queue, move |queue| queue.enter(2, never).is_some());
    let _ = queue.clear();
    assert!(!third.join().unwrap());

    let fourth = waiting_in(&queue, move |queue| queue.enter(3, never).is_some());
    drop(first);
    assert!(fourth.join().unwrap());
    drop(second);
    queue.wait_until_left(never);
  }

  #[test]
  fn a_worker_can_wait_until_the_one_before_has_left() {
    let queue = Arc::new(started(1));
    let never = Instant::now() + Duration::from_secs(600);
    let first = queue.enter(0, never).unwrap();
    queue.wait_for_earlier(0, never);
    let _ = queue.clear();
    let second = queue.enter(1, never).unwrap();
    queue.wait_for_earlier(1, Instant::now());

    let waits = waiting_in(&queue, move |queue| queue.wait_for_earlier(1, never));
    drop(first);
    waits.join().unwrap();

    // Nobody waits for a generation that is over.
    let _ = queue.clear();
    let _third = queue.enter(2, never).unwrap();
    let waits = waiting_in(&queue, move |queue| queue.wait_for_earlier(2, never));
    let _ = queue.clear();
    waits.join().unwrap();
    drop(second);
  }

  #[test]
  fn workers_that_hang_hold_nobody_up() {
    let queue = started(1);
    let hangs: Vec<_> = (0..4)
      .map(|generation| {
        let entered = queue.enter(generation, Instant::now()).unwrap();
        let _ = queue.clear();
        entered
      })
      .collect();
    queue.wait_until_left(Instant::now());
    assert_eq!(queue.state.lock().entered, [2, 3]);
    // When they go on after all, only those that somebody waits for let others in.
    drop(hangs);
    assert!(queue.state.lock().entered.is_empty());
  }
}
