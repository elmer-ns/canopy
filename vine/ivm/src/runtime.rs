#![warn(clippy::std_instead_of_core)]

use core::mem;
use std::{debug_assert, time::Instant};

mod parallel;

pub mod addr;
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
    wire::Wire,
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

  fn drain(&mut self) -> impl Iterator<Item = Trap<'ivm>> {
    self.trap_queue.drain(..)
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
  pub(crate) active_fast: Vec<(Port<'ivm>, Port<'ivm>)>,
  /// Active pairs that may be "slow" to process (generally, those which may
  /// allocate memory).
  pub(crate) active_slow: Vec<(Port<'ivm>, Port<'ivm>)>,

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
  ) {
    let mut queue = mem::take(&mut self.traps.trap_queue);

    for trap in queue.drain(..) {
      match trap {
        Trap::Host(external) => {
          let internal = (external)(table, host, task_handler);
          internal(self)
        }
      }
    }

    self.traps.trap_queue = queue;
  }
}

struct TaskExeState<'ivm> {
  budget: Option<usize>,
  output: Option<Wire<'ivm>>,
}

impl<'ivm, 'ext> Runtime<'ivm, 'ext> {
  pub(crate) fn new(alloc: Allocator<'ivm>, extrinsics: &'ext Extrinsics<'ivm>) -> Self {
    Self {
      alloc,
      extrinsics,
      alloc_pool: Vec::new(),
      registers: Vec::new(),
      active_fast: Vec::new(),
      active_slow: Vec::new(),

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

  fn finish_task(
    &mut self,
    task_handler: &mut impl TaskHandler<'ivm>,
    id: TaskId,
  ) -> Option<ExtVal<'ivm>> {
    let out_val = task_handler.finish_task(id, self)?;

    Some(out_val)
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
    let mut task_state = TaskExeState { budget: None, output: None };

    'main: loop {
      hooks.tick(&start, &mut self.stats);

      while !self.active_fast.is_empty() {
        if let Some(current_budget) = &mut task_state.budget {
          if *current_budget == 0 {
            let returning_task = self.current_task;

            // reset task before writing output
            let (old_task, old_state) = task_stack.pop().unwrap();
            self.set_task(old_task);

            if let Some(task_poll_output) = task_state.output {
              // return TaskToken (not done) to TaskControl.poll

              task_handler.return_poll(
                Err(task::TaskToken { id: returning_task }),
                task_poll_output,
                self,
              );
            }

            task_state = old_state;
            continue 'main;
          }
          *current_budget -= 1;
        }

        let (a, b) = self.active_fast.pop().unwrap();
        self.interact(a, b);

        self.handle_traps(table, host, task_handler);

        if let Some((next_task, next_budget, next_output)) =
          task_handler.task_state_mut(self.current_task).unwrap().next_poll()
        {
          task_stack.push((self.current_task, task_state));
          self.set_task(next_task);
          task_state = TaskExeState { budget: Some(next_budget), output: Some(next_output) };
          continue 'main;
        }
      }

      if !self.active_slow.is_empty() {
        if let Some(current_budget) = &mut task_state.budget {
          if *current_budget == 0 {
            let returning_task = self.current_task;

            // reset task before writing output
            let (old_task, old_state) = task_stack.pop().unwrap();
            self.set_task(old_task);

            if let Some(task_poll_output) = task_state.output {
              // return TaskToken (not done) to TaskControl.poll
              task_handler.return_poll(
                Err(task::TaskToken { id: returning_task }),
                task_poll_output,
                self,
              );
            }

            task_state = old_state;
            continue 'main;
          }
          *current_budget -= 1;
        }

        let (a, b) = self.active_slow.pop().unwrap();

        self.interact(a, b);

        self.handle_traps(table, host, task_handler);

        if let Some((next_task, next_budget, next_output)) =
          task_handler.task_state_mut(self.current_task).unwrap().next_poll()
        {
          task_stack.push((self.current_task, task_state));
          self.set_task(next_task);
          task_state = TaskExeState { budget: Some(next_budget), output: Some(next_output) };
          continue 'main;
        }
      } else {
        let Some((old_task, old_state)) = task_stack.pop() else {
          break 'main;
        };

        let child_task = self.current_task;

        // reset task before writing output
        self.set_task(old_task);

        if let Some(task_poll_output) = task_state.output {
          // return task output (done) to TaskControl.poll
          let task_output = self.finish_task(task_handler, child_task).unwrap();
          task_handler.return_poll(Ok(task_output), task_poll_output, self);
        }

        task_state = old_state;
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
    let mut work = vec![];

    let mut task_stack: Vec<(TaskId, TaskExeState<'ivm>)> = Vec::new();
    let mut task_state = TaskExeState { budget: None, output: None };

    'main: loop {
      hooks.tick(&start, &mut self.stats);

      mem::swap(&mut work, &mut self.active_fast);
      work.append(&mut self.active_slow);
      if work.is_empty() {
        let Some((old_task, old_state)) = task_stack.pop() else {
          break 'main;
        };

        let child_task = self.current_task;

        // reset task before writing output
        self.set_task(old_task);

        if let Some(task_poll_output) = task_state.output {
          // return task output (done) to TaskControl.poll
          let task_output = self.finish_task(task_handler, child_task).unwrap();
          task_handler.return_poll(Ok(task_output), task_poll_output, self);
        }

        task_state = old_state;
        continue 'main;
      }
      while !work.is_empty() {
        if let Some(current_budget) = &mut task_state.budget {
          if *current_budget == 0 {
            let returning_task = self.current_task;

            self.active_slow.append(&mut work);
            let (old_task, old_state) = task_stack.pop().unwrap();
            self.set_task(old_task);

            if let Some(task_poll_output) = task_state.output {
              // return TaskToken (not done) to TaskControl.poll
              task_handler.return_poll(
                Err(TaskToken { id: returning_task }),
                task_poll_output,
                self,
              );
            }

            task_state = old_state;
            continue 'main;
          }
          *current_budget -= 1;
        }

        let (a, b) = work.pop().unwrap();

        self.interact(a, b);

        self.handle_traps(table, host, task_handler);

        if let Some((next_task, next_budget, next_output)) =
          task_handler.task_state_mut(self.current_task).unwrap().next_poll()
        {
          task_stack.push((self.current_task, task_state));
          mem::swap(&mut work, &mut self.active_slow);
          self.set_task(next_task);
          task_state = TaskExeState { budget: Some(next_budget), output: Some(next_output) };
          continue 'main;
        }
      }
      self.stats.depth += 1;
    }

    hooks.end(&start, &mut self.stats);
  }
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
