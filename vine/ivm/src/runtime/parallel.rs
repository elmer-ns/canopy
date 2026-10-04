use core::{mem, ptr};
use std::{
  debug_assert,
  sync::{Condvar, Mutex, OnceLock},
  thread::{self, Thread},
  time::Instant,
  todo,
};

use ivy::name::Table;

use crate::{
  host::Host,
  runtime::{InternalHostTrapFn, Runtime, Trap, Traps, port::Port},
};

impl<'ivm> Runtime<'ivm, '_> {
  pub fn normalize_parallel(&mut self, threads: usize, table: &mut Table, host: &Host<'ivm>) {
    let mut traps = Traps::new();

    while let Some((a, b)) = self.active_fast.pop() {
      self.interact(a, b);
      self.handle_traps(&mut traps, table, host, todo!());
    }

    debug_assert!(traps.is_empty());
    drop(traps);

    let shared = Vec::from_iter((0..threads).map(|_| Shared::default()));
    let start = Instant::now();
    thread::scope(|s| {
      let workers = Vec::from_iter((0..threads).map(|i| {
        let dispatch = thread::current();
        let alloc = self.alloc_pool.pop().unwrap_or(self.alloc.fork(i, threads));
        let shared = &shared[i];
        let mut ivm = Runtime::new(alloc, self.extrinsics);
        if i == 0 {
          ivm.active_slow = mem::take(&mut self.active_slow);
        }
        s.spawn(move || Worker { ivm, shared, dispatch }.execute());
        WorkerHandle { shared }
      }));
      Dispatch { active: workers, idle: vec![] }.execute(table, host);
    });

    self.stats.time_clock += start.elapsed();
    if self.stats.worker_min == 0 {
      self.stats.worker_min = u64::MAX;
    }
    for mut shared in shared {
      let ivm = shared.ivm_return.take().unwrap();
      self.stats.workers_spawned += 1;
      if ivm.stats.interactions() != 0 {
        self.alloc_pool.push(ivm.alloc);
        self.stats.workers_used += 1;
        self.stats.worker_max = self.stats.worker_max.max(ivm.stats.interactions());
        self.stats.worker_min = self.stats.worker_min.min(ivm.stats.interactions());
        self.stats += ivm.stats;
      }
    }
  }
}

pub enum TrapReturn<'ivm> {
  Host(Box<InternalHostTrapFn<'ivm>>),
}

#[derive(Default)]
struct Msg<'ivm> {
  kind: MsgKind,
  pairs: Pairs<'ivm>,
  traps: Vec<Trap<'ivm>>,
  trap_returns: Vec<TrapReturn<'ivm>>,
}

#[derive(Default)]
#[repr(align(256))]
struct Shared<'ivm, 'ext> {
  ivm_return: OnceLock<Runtime<'ivm, 'ext>>,
  msg: Mutex<Msg<'ivm>>,
  condvar: Condvar,
}

type Pairs<'ivm> = Vec<(Port<'ivm>, Port<'ivm>)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum MsgKind {
  #[default]
  None,
  Dispatch,
  WorkerShare,
  WorkerIdle,
  Exit,
  Trap,
  TrapReturn,
}

struct Worker<'ivm, 'ext, 'w> {
  ivm: Runtime<'ivm, 'ext>,
  shared: &'w Shared<'ivm, 'ext>,
  dispatch: Thread,
}

const ERA_LENGTH: u32 = 512;

impl<'ivm, 'ext> Worker<'ivm, 'ext, '_> {
  fn execute(mut self) {
    self.work();
    self.shared.ivm_return.set(self.ivm).ok().unwrap();
  }

  fn interact(&mut self, a: Port<'ivm>, b: Port<'ivm>, traps: &mut Traps<'ivm>) {
    debug_assert!(traps.trap_queue().is_empty());
    self.ivm.interact(a, b);
    self.handle_traps(traps);
  }

  fn handle_traps(&mut self, traps: &mut Traps<'ivm>) {
    if traps.trap_queue().is_empty() {
      return;
    }

    let mut msg = self.shared.msg.lock().unwrap();

    debug_assert!(msg.traps.is_empty());

    msg.kind = MsgKind::Trap;
    mem::swap(&mut msg.traps, &mut traps.trap_queue_mut());

    self.dispatch.unpark();
    let mut msg =
      self.shared.condvar.wait_while(msg, |msg| msg.kind != MsgKind::TrapReturn).unwrap();
    debug_assert!(msg.traps.is_empty());

    for t_return in msg.trap_returns.drain(..) {
      match t_return {
        TrapReturn::Host(internal) => (internal)(&mut self.ivm),
      }
    }
  }

  fn work(&mut self) {
    let mut traps = Traps::new();

    'work: loop {
      let mut watermark = self.ivm.active_slow.len();
      let start = Instant::now();
      for _ in 0..ERA_LENGTH {
        while let Some((a, b)) = self.ivm.active_fast.pop() {
          self.interact(a, b, &mut traps);
        }
        if let Some((a, b)) = self.ivm.active_slow.pop() {
          watermark = watermark.min(self.ivm.active_slow.len());
          self.interact(a, b, &mut traps);
        } else {
          self.ivm.stats.time_total += start.elapsed();

          let mut msg = self.shared.msg.lock().unwrap();
          while msg.pairs.is_empty() {
            msg.kind = MsgKind::WorkerIdle;
            self.dispatch.unpark();
            msg = self.shared.condvar.wait(msg).unwrap();
            if msg.kind == MsgKind::Exit {
              return;
            }
          }
          msg.kind = MsgKind::None;
          mem::swap(&mut self.ivm.active_slow, &mut msg.pairs);

          continue 'work;
        }
      }
      self.ivm.stats.time_total += start.elapsed();

      if watermark != 0 && watermark != self.ivm.active_slow.len() {
        let mut msg = self.shared.msg.lock().unwrap();
        if msg.kind == MsgKind::None {
          debug_assert!(msg.pairs.is_empty());
          let move_count = self.ivm.active_slow.len() - watermark;
          self.ivm.stats.work_move += move_count as u64;
          debug_assert!(move_count != 0);
          msg.pairs.reserve(move_count);
          unsafe {
            ptr::copy_nonoverlapping(
              self.ivm.active_slow.as_mut_ptr().add(watermark),
              msg.pairs.as_mut_ptr(),
              move_count,
            );
            self.ivm.active_slow.set_len(watermark);
            msg.pairs.set_len(move_count);
          }
          debug_assert!(!msg.pairs.is_empty());
          mem::swap(&mut msg.pairs, &mut self.ivm.active_slow);
          msg.kind = MsgKind::WorkerShare;
          self.dispatch.unpark();
        }
      }
      debug_assert!(traps.is_empty());
    }
  }
}

struct WorkerHandle<'ivm, 'ext, 'w> {
  shared: &'w Shared<'ivm, 'ext>,
}

struct Dispatch<'ivm, 'ext, 'w> {
  active: Vec<WorkerHandle<'ivm, 'ext, 'w>>,
  idle: Vec<WorkerHandle<'ivm, 'ext, 'w>>,
}

impl<'ivm, 'ext> Dispatch<'ivm, 'ext, '_> {
  fn execute(mut self, table: &mut Table, host: &Host<'ivm>) {
    loop {
      let mut i = 0;
      let mut share_ready = false;
      while i < self.active.len() {
        let worker = &self.active[i];
        let mut msg = worker.shared.msg.lock().unwrap();
        if msg.kind == MsgKind::WorkerIdle {
          debug_assert!(msg.pairs.is_empty());
          drop(msg);
          self.idle.push(self.active.remove(i));
          continue;
        } else if msg.kind == MsgKind::WorkerShare {
          if self.idle.is_empty() {
            share_ready = true;
          } else {
            debug_assert!(!msg.pairs.is_empty());
            let waiting = self.idle.pop().unwrap();
            let mut idle_msg = waiting.shared.msg.lock().unwrap();
            debug_assert!(idle_msg.kind == MsgKind::WorkerIdle && idle_msg.pairs.is_empty());
            idle_msg.kind = MsgKind::Dispatch;
            mem::swap(&mut msg.pairs, &mut idle_msg.pairs);
            waiting.shared.condvar.notify_one();
            msg.kind = MsgKind::None;
            self.active.insert(i + 1, waiting);
            i += 1;
          }
        } else if msg.kind == MsgKind::Trap {
          // execute all external trap effects, and send the internal trap effects back to
          // the worker runtime

          debug_assert!(msg.trap_returns.is_empty());

          let mut traps = mem::take(&mut msg.traps);
          for trap in traps.drain(..) {
            match trap {
              Trap::Host(external) => {
                let internal = (external)(table, host, todo!());
                msg.trap_returns.push(TrapReturn::Host(internal));
              }
              _ => {
                todo!()
              }
            }
          }
          msg.traps = traps;

          msg.kind = MsgKind::TrapReturn;
          worker.shared.condvar.notify_one();
        }
        i += 1;
      }

      if self.active.is_empty() {
        break;
      }

      if !self.idle.is_empty() && share_ready {
        continue;
      }

      thread::park()
    }

    for thread in self.idle {
      thread.shared.msg.lock().unwrap().kind = MsgKind::Exit;
      thread.shared.condvar.notify_one();
    }
  }
}
