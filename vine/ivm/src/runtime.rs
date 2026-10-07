#![warn(clippy::std_instead_of_core)]

use core::mem;
use std::{collections::VecDeque, debug_assert, time::Instant};

mod parallel;

pub mod addr;
pub mod channel;
pub mod ext;
pub mod flags;
pub mod graft;
pub mod heap;
pub mod port;
pub mod stats;
pub mod task;
pub mod wire;
pub mod word;

pub(crate) mod allocator;
mod interact;

use ivy::name::Table;

use crate::{
  handle::{GraftHandle, ProgramHandle},
  host::Host,
  runtime::{
    allocator::Allocator,
    ext::{ExtVal, Extrinsics},
    flags::Flags,
    port::Port,
    stats::Stats,
    task::{SingleThreadedTaskHandler, TaskHandler, TaskId, TaskToken, Tasks},
  },
};

//pub(crate) type Encoder<'ivm, T> = Box<dyn Fn(&mut Runtime<'ivm, '_>, T) ->
// ExtVal<'ivm> + Send + Sync + 'ivm>;

pub(crate) type ParseResult<'ivm> = Result<ProgramHandle<'ivm>, String>;
pub(crate) type ResolveResult<'ivm> = Result<GraftHandle<'ivm>, String>;

/// Side effects that can't be handled within an ExtFn but must be completed
/// before the next interaction.
pub enum Trap<'ivm> {
  Host(Box<ExternalHostTrapFn<'ivm>>),
  //SpawnTask { spawn_output: Wire<'ivm>, task_output: Wire<'ivm> },
}

pub(crate) type ExternalHostTrapFn<'ivm> = dyn FnOnce(&mut Table, &Host<'ivm>, &mut dyn TaskHandler<'ivm>) -> Box<InternalHostTrapFn<'ivm>>
  + Send
  + Sync
  + 'ivm;
pub(crate) type InternalHostTrapFn<'ivm> = dyn FnOnce(&mut Runtime<'ivm, '_>) + Send + Sync + 'ivm;

/// Queue of side effects that can't be handled within an ExtFn but must be
/// completed before the next interaction through deferring calculations to the
/// main thread.
pub struct Traps<'ivm> {
  trap_queue: Vec<Trap<'ivm>>,
}

impl<'ivm> Traps<'ivm> {
  pub fn new() -> Self {
    Self { trap_queue: Vec::new() }
  }

  pub fn host_fn<
    E: FnOnce(&mut Table, &Host<'ivm>, &mut dyn TaskHandler<'ivm>) -> I + Send + Sync + 'ivm,
    I: FnOnce(&mut Runtime<'ivm, '_>) + Send + Sync + 'ivm,
  >(
    &mut self,
    f: E,
  ) {
    self
      .trap_queue
      .push(Trap::Host(Box::new(|table, host, handler| Box::new(f(table, host, handler)))));
  }

  pub fn trap_queue_mut(&mut self) -> &mut Vec<Trap<'ivm>> {
    &mut self.trap_queue
  }

  pub fn trap_queue(&self) -> &[Trap<'ivm>] {
    &self.trap_queue
  }

  pub fn is_empty(&self) -> bool {
    self.trap_queue.is_empty()
  }
}

pub(crate) struct PairQueue<'ivm> {
  pairs: VecDeque<(Port<'ivm>, Port<'ivm>)>,
}

impl<'ivm> PairQueue<'ivm> {
  pub fn new() -> Self {
    Self { pairs: VecDeque::new() }
  }

  pub fn push(&mut self, pair: (Port<'ivm>, Port<'ivm>)) {
    self.pairs.push_back(pair);
  }

  pub fn pop(&mut self) -> Option<(Port<'ivm>, Port<'ivm>)> {
    self.pairs.pop_front()
  }

  pub fn len(&self) -> usize {
    self.pairs.len()
  }

  pub fn is_empty(&self) -> bool {
    self.pairs.is_empty()
  }

  pub fn append(&mut self, other: &mut Self) {
    self.pairs.append(&mut other.pairs);
  }

  pub fn split_of_into(&mut self, dst: &mut Self, at: usize) {
    dst.pairs.extend(self.pairs.split_off(at));
  }
}

impl<'ivm> Default for PairQueue<'ivm> {
  fn default() -> Self {
    Self::new()
  }
}

pub struct Runtime<'ivm, 'ext> {
  /// Execution statistics of this runtime.
  pub stats: Stats,

  /// Error flags set during interactions.
  pub flags: Flags,

  pub(crate) extrinsics: &'ext Extrinsics<'ivm>,

  pub(crate) alloc: Allocator<'ivm>,
  pub(crate) alloc_pool: Vec<Allocator<'ivm>>,

  /// Active pairs that should be "fast" to process (generally, those which do
  /// not allocate memory).
  pub(crate) active_fast: PairQueue<'ivm>,
  /// Active pairs that may be "slow" to process (generally, those which may
  /// allocate memory).
  pub(crate) active_slow: PairQueue<'ivm>,

  pub(crate) tasks: Tasks<'ivm>,
  pub(crate) current_task: TaskId,

  /// Used by [`IVM::execute`].
  pub(crate) registers: Vec<Option<Port<'ivm>>>,

  pub(crate) traps: Traps<'ivm>,
}

impl<'ivm, 'ext> Runtime<'ivm, 'ext> {
  fn handle_traps(
    &mut self,
    table: &mut Table,
    host: &Host<'ivm>,
    task_handler: &mut SingleThreadedTaskHandler<'ivm>,
  ) -> usize {
    if self.traps.is_empty() {
      return 0;
    }

    let mut count = 0;

    while !self.traps.is_empty() {
      let mut queue = mem::take(&mut self.traps.trap_queue);

      for trap in queue.drain(..) {
        match trap {
          Trap::Host(external) => {
            let internal = (external)(table, host, task_handler);
            internal(self)
          }
        }

        count += 1;
      }

      queue.append(&mut self.traps.trap_queue);
      self.traps.trap_queue = queue;
    }

    count
  }
}

struct TaskExeState {
  budget: Option<usize>,
  polling: bool,
}

impl<'ivm, 'ext> Runtime<'ivm, 'ext> {
  pub(crate) fn new(alloc: Allocator<'ivm>, extrinsics: &'ext Extrinsics<'ivm>) -> Self {
    Self {
      alloc,
      extrinsics,
      alloc_pool: Vec::new(),
      registers: Vec::new(),
      active_fast: PairQueue::new(),
      active_slow: PairQueue::new(),

      tasks: Tasks::default(),
      current_task: TaskId::MAIN,

      stats: Stats::default(),
      flags: Flags::default(),

      traps: Traps::new(),
    }
  }

  pub(crate) fn set_task(&mut self, task: TaskId) -> TaskId {
    debug_assert!(
      self.tasks.task_mut(self.current_task).active_fast.is_empty()
        && self.tasks.task_mut(self.current_task).active_slow.is_empty()
    );
    self.tasks.task_mut(self.current_task).active_fast = mem::take(&mut self.active_fast);
    self.tasks.task_mut(self.current_task).active_slow = mem::take(&mut self.active_slow);

    let old_task = self.current_task;

    self.current_task = task;
    self.active_fast = mem::take(&mut self.tasks.task_mut(self.current_task).active_fast);
    self.active_slow = mem::take(&mut self.tasks.task_mut(self.current_task).active_slow);

    old_task
  }

  pub(crate) fn in_task<R, F: FnOnce(&mut Self) -> R>(&mut self, task: TaskId, f: F) -> R {
    let old_task = self.set_task(task);
    let r = f(self);
    self.set_task(old_task);
    r
  }

  /// Normalize all nets in this IVM.
  pub fn normalize(
    &mut self,
    mut hooks: impl Hooks,
    table: &mut Table,
    host: &Host<'ivm>,
    task_handler: &mut SingleThreadedTaskHandler<'ivm>,
  ) {
    let start = hooks.now();

    let mut task_stack: Vec<(TaskId, TaskExeState)> = Vec::new();
    let mut task_state = TaskExeState { budget: None, polling: false };

    'main: loop {
      hooks.tick(&start, &mut self.stats);

      if task_state.polling {
        if task_state.budget == Some(0) {
          out_of_budget(self.current_task, task_handler, self, &mut task_stack, &mut task_state);
        } else {
          let resumed =
            new_poll(self.current_task, task_handler, &mut task_stack, &mut task_state, |t| {
              self.set_task(t);
            });
          debug_assert!(resumed);
        }
        continue 'main;
      }

      while !self.active_fast.is_empty() {
        if let Some(current_budget) = &mut task_state.budget {
          if *current_budget == 0 {
            out_of_budget(self.current_task, task_handler, self, &mut task_stack, &mut task_state);
            continue 'main;
          }
          *current_budget -= 1;
        }

        let (a, b) = self.active_fast.pop().unwrap();
        self.interact(a, b);
        let trap_count = self.handle_traps(table, host, task_handler);

        let should_check_poll = trap_count > 0;

        if should_check_poll
          && new_poll(self.current_task, task_handler, &mut task_stack, &mut task_state, |t| {
            self.set_task(t);
          })
        {
          continue 'main;
        };
      }

      if !self.active_slow.is_empty() {
        if let Some(current_budget) = &mut task_state.budget {
          if *current_budget == 0 {
            out_of_budget(self.current_task, task_handler, self, &mut task_stack, &mut task_state);
            continue 'main;
          }
          *current_budget -= 1;
        }

        let (a, b) = self.active_slow.pop().unwrap();
        self.interact(a, b);
        let trap_count = self.handle_traps(table, host, task_handler);

        let should_check_poll = trap_count > 0;

        if should_check_poll
          && new_poll(self.current_task, task_handler, &mut task_stack, &mut task_state, |t| {
            self.set_task(t);
          })
        {
          continue 'main;
        };
      } else {
        let returning_task = self.current_task;

        let Some((parent_task, mut parent_state)) = task_stack.pop() else {
          break 'main;
        };

        // reset task before writing output
        self.set_task(parent_task);

        let task_output = task_handler.finish_task(returning_task, self).unwrap();

        // return task output (done) to TaskControl.poll
        return_poll(task_handler, self, parent_task, &mut parent_state, Ok(task_output));

        if let (Some(left), Some(parent)) = (task_state.budget, &mut parent_state.budget) {
          *parent += left;
        }

        task_state = parent_state;
        continue 'main;
      }
    }

    hooks.end(&start, &mut self.stats);
  }

  /// Normalize all nets in breadth-first traversal.
  ///
  /// This is useful to get the depth (longest critical path) of the computation
  /// to understand the parallelism of the program.
  pub fn normalize_breadth_first(
    &mut self,
    mut hooks: impl Hooks,
    table: &mut Table,
    host: &Host<'ivm>,
    task_handler: &mut SingleThreadedTaskHandler<'ivm>,
  ) {
    let start = hooks.now();
    let mut work = PairQueue::new();

    let mut task_stack: Vec<(TaskId, TaskExeState)> = Vec::new();
    let mut task_state = TaskExeState { budget: None, polling: false };

    'main: loop {
      hooks.tick(&start, &mut self.stats);

      if task_state.polling {
        if task_state.budget == Some(0) {
          out_of_budget(self.current_task, task_handler, self, &mut task_stack, &mut task_state);
        } else {
          let resumed =
            new_poll(self.current_task, task_handler, &mut task_stack, &mut task_state, |t| {
              self.set_task(t);
            });
          debug_assert!(resumed);
        }
        continue 'main;
      }

      mem::swap(&mut work, &mut self.active_fast);
      work.append(&mut self.active_slow);
      if work.is_empty() {
        let returning_task = self.current_task;

        let Some((parent_task, mut parent_state)) = task_stack.pop() else {
          break 'main;
        };

        // reset task before writing output
        self.set_task(parent_task);

        let task_output = task_handler.finish_task(returning_task, self).unwrap();
        return_poll(task_handler, self, parent_task, &mut parent_state, Ok(task_output));

        if let (Some(left), Some(parent)) = (task_state.budget, &mut parent_state.budget) {
          *parent += left;
        }

        task_state = parent_state;
        continue 'main;
      }
      while !work.is_empty() {
        if let Some(current_budget) = &mut task_state.budget {
          if *current_budget == 0 {
            self.active_slow.append(&mut work);

            out_of_budget(self.current_task, task_handler, self, &mut task_stack, &mut task_state);
            continue 'main;
          }
          *current_budget -= 1;
        }

        let (a, b) = work.pop().unwrap();
        self.interact(a, b);
        let trap_count = self.handle_traps(table, host, task_handler);

        let should_check_poll = trap_count > 0;

        if should_check_poll
          && new_poll(self.current_task, task_handler, &mut task_stack, &mut task_state, |t| {
            self.active_slow.append(&mut work);
            self.set_task(t);
          })
        {
          continue 'main;
        }
      }
      self.stats.depth += 1;
    }

    hooks.end(&start, &mut self.stats);
  }
}

fn new_poll<'ivm>(
  current_task: TaskId,
  task_handler: &mut SingleThreadedTaskHandler<'ivm>,
  task_stack: &mut Vec<(TaskId, TaskExeState)>,
  task_state: &mut TaskExeState,
  set_task: impl FnOnce(TaskId),
) -> bool {
  let task = task_handler.task_state_mut(current_task).unwrap();
  let poll = &mut task.poll;
  if let Some((poll_task, poll_budget, _)) = poll {
    let poll_task = *poll_task;
    let poll_budget = if let Some(parent_budget) = &mut task_state.budget {
      if parent_budget > poll_budget {
        *parent_budget -= *poll_budget;
        let full_budget = *poll_budget;
        *poll_budget = 0;
        full_budget
      } else {
        let limited_budget = *parent_budget;
        *poll_budget -= limited_budget;
        *parent_budget = 0;
        limited_budget
      }
    } else {
      let full_budget = *poll_budget;
      *poll_budget = 0;
      full_budget
    };

    task_stack.push((current_task, {
      let child_polling =
        task_handler.task_state_mut(poll_task).map_or(false, |s| s.poll.is_some());
      let mut s = mem::replace(
        task_state,
        TaskExeState { budget: Some(poll_budget), polling: child_polling },
      );
      s.polling = true;
      s
    }));
    set_task(poll_task);

    return true;
  }

  false
}

fn return_poll<'ivm>(
  task_handler: &mut SingleThreadedTaskHandler<'ivm>,
  rt: &mut Runtime<'ivm, '_>,
  parent_task: TaskId,
  parent_state: &mut TaskExeState,
  result: Result<ExtVal<'ivm>, TaskToken>,
) {
  let parent_task_state = task_handler.task_state_mut(parent_task).unwrap();

  let answered = result.is_ok() || {
    let (_, remaining_budget, _) = parent_task_state.poll.as_ref().unwrap();
    *remaining_budget == 0
  };

  if answered {
    let (_, _, output_wire) = parent_task_state.poll.take().unwrap();

    // return TaskToken (not done) to TaskControl.poll
    task_handler.return_poll(result, output_wire, rt);

    debug_assert!(parent_state.polling);
    parent_state.polling = false;
  }
}

fn out_of_budget<'ivm>(
  returning_task: TaskId,
  task_handler: &mut SingleThreadedTaskHandler<'ivm>,
  rt: &mut Runtime<'ivm, '_>,
  task_stack: &mut Vec<(TaskId, TaskExeState)>,
  task_state: &mut TaskExeState,
) {
  // reset task before writing output
  let (parent_task, mut parent_state) = task_stack.pop().unwrap();
  rt.set_task(parent_task);

  return_poll(
    task_handler,
    rt,
    parent_task,
    &mut parent_state,
    Err(task::TaskToken { id: returning_task }),
  );

  *task_state = parent_state;
}

pub trait Hooks {
  type Instant;

  fn now(&mut self) -> Self::Instant;
  fn tick(&mut self, _start: &Self::Instant, _stats: &mut Stats);
  fn end(&mut self, _start: &Self::Instant, _stats: &mut Stats);
}

impl Hooks for () {
  type Instant = Instant;

  fn now(&mut self) -> Self::Instant {
    Instant::now()
  }

  fn tick(&mut self, _start: &Self::Instant, _stats: &mut Stats) {}

  fn end(&mut self, start: &Self::Instant, stats: &mut Stats) {
    stats.time_clock += start.elapsed();
  }
}
