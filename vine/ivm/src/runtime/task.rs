use std::{collections::HashMap, debug_assert, println};

use crate::{
  host::ext::ExtTyRegister,
  runtime::{ext::ExtTyCastStatic, port::Port, wire::Wire, word::Word},
};

#[derive(Default)]
pub struct Task<'ivm> {
  /// Active pairs that should be "fast" to process (generally, those which do
  /// not allocate memory).
  pub(crate) active_fast: Vec<(Port<'ivm>, Port<'ivm>)>,
  /// Active pairs that may be "slow" to process (generally, those which may
  /// allocate memory).
  pub(crate) active_slow: Vec<(Port<'ivm>, Port<'ivm>)>,
}

impl<'ivm> Task<'ivm> {
  pub fn new() -> Self {
    Self { active_fast: Vec::new(), active_slow: Vec::new() }
  }
}

#[derive(Default)]
pub struct Tasks<'ivm>(Vec<Task<'ivm>>);

impl<'ivm> Tasks<'ivm> {
  pub fn task(&self, id: TaskId) -> Option<&Task<'ivm>> {
    self.0.get(id.0)
  }

  pub fn task_mut(&mut self, id: TaskId) -> &mut Task<'ivm> {
    if id.0 >= self.0.len() {
      self.0.resize_with(id.0 + 1, Default::default);
    }

    self.0.get_mut(id.0).unwrap()
  }
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct TaskId(usize);

impl TaskId {
  pub const MAIN: Self = Self(0);
}

#[derive(Debug, Clone, Copy)]
pub struct TaskToken {
  pub id: TaskId,
}

impl<'ivm> ExtTyCastStatic<'ivm> for TaskToken {
  const COPY: bool = true;

  fn into_payload_static(value: Self) -> super::word::Word {
    Word::from_bits((value.id.0 << 3) as u64)
  }

  unsafe fn from_payload_static(payload: super::word::Word) -> Self {
    Self { id: TaskId((payload.bits() as usize) >> 3) }
  }
}

impl ExtTyRegister<'_> for TaskToken {
  type With<'x> = TaskToken;
}

pub trait TaskHandler<'ivm> {
  fn new_task(&mut self, output_wire: Wire<'ivm>) -> TaskId;
  fn poll(&mut self, task: TaskId, budget: usize);
  fn finish_task(&mut self, id: TaskId) -> Option<Wire<'ivm>>;
}

struct SingleThrededTaskState<'ivm> {
  output_wire: Option<Wire<'ivm>>,
}

pub struct SingleThreadedTaskHandler<'ivm> {
  // only incrementing, doesn't decrese when a task finishes
  task_count: usize,

  tasks: HashMap<TaskId, SingleThrededTaskState<'ivm>>,
}

impl<'ivm> SingleThreadedTaskHandler<'ivm> {
  pub fn new(task_count: usize) -> Self {
    Self { task_count, tasks: HashMap::new() }
  }
}

impl<'ivm> TaskHandler<'ivm> for SingleThreadedTaskHandler<'ivm> {
  fn new_task(&mut self, output_wire: Wire<'ivm>) -> TaskId {
    let index = self.task_count;
    let id = TaskId(index);

    self.task_count += 1;

    let no_prev_same_id =
      self.tasks.insert(id, SingleThrededTaskState { output_wire: Some(output_wire) }).is_none();
    debug_assert!(no_prev_same_id);

    id
  }

  fn poll(&mut self, task: TaskId, budget: usize) {}

  fn finish_task(&mut self, id: TaskId) -> Option<Wire<'ivm>> {
    let state = self.tasks.remove(&id)?;

    Some(state.output_wire.expect("You can only finish a task which has an associated output wire"))
  }
}
