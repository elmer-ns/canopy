use std::{
  collections::HashMap,
  io::{self, Write},
  sync::{Mutex, MutexGuard},
};

use ivy::{
  name::{NameId, Table},
  net::FlatNet,
};
use vine_util::register::Register;

use crate::{
  host::{
    Host,
    ext::{
      ExtOutput, FromRegister,
      common::{self, IO},
    },
  },
  program::Program,
  runtime::{
    Hooks, Runtime,
    channel::Channels,
    ext::{ExtTy, ExtVal},
    flags::Flags,
    heap::Heap,
    port::{Port, Tag},
    stats::Stats,
    task::{SingleThreadedTaskHandler, TaskToken},
    wire::Wire,
  },
};

pub struct RegisterFunctions<'ivm> {
  pub register_poll_output:
    Box<dyn Fn(&mut Runtime<'ivm, '_>, Result<ExtVal<'ivm>, TaskToken>) -> ExtVal<'ivm> + 'ivm>,
}

impl<'ivm> RegisterFunctions<'ivm> {
  pub fn new(host: &mut Host<'ivm>, table: &mut Table) -> Self {
    Self {
      register_poll_output: Box::new(<Result<ExtVal<'ivm>, TaskToken> as ExtOutput<
        'ivm,
        Result<(), FromRegister>,
      >>::register(host, table)),
    }
  }
}

pub struct Runner<'ivm, 'ext, 'tab> {
  io: ExtTy<'ivm, IO>,
  runtime: Runtime<'ivm, 'ext>,
  root: Wire<'ivm>,

  table: &'tab mut Table,
  host: &'ext Host<'ivm>,

  register_functions: RegisterFunctions<'ivm>,

  channels: Channels<'ivm>,
}

impl<'ivm, 'ext, 'tab> Runner<'ivm, 'ext, 'tab> {
  pub fn new(
    heap: &'ivm mut Heap,
    host: &'ext mut Host<'ivm>,
    extrinsics: impl Register<Host<'ivm>>,
    table: &'tab mut Table,
    nets: &HashMap<NameId, FlatNet>,
  ) -> Self {
    let channels = Channels::new();

    let io = host.register_ext_ty::<IO>();

    let register_functions = RegisterFunctions::new(host, table);

    host.register(table, extrinsics);

    let program = Program::new(host, table, nets);
    let main = table.add_path_name("iv:main");
    let main = program.graft(main).expect("missing main");

    let mut runtime = host.init(heap);

    let node = unsafe { runtime.new_node(Tag::Comb, 0) };
    runtime.link_wire(node.1, Port::new_ext_val(io.wrap_static(IO)));
    runtime.link(Port::new_graft(main), node.0);

    Self { io, root: node.2, runtime, table, host, register_functions, channels }
  }

  pub fn normalize(
    mut self,
    breadth_first: bool,
    workers: usize,
    hooks: impl Hooks,
  ) -> (Stats, Flags) {
    if breadth_first {
      let mut task_handler =
        SingleThreadedTaskHandler::new(1, self.register_functions.register_poll_output);
      self.runtime.normalize_breadth_first(
        hooks,
        self.table,
        self.host,
        &mut task_handler,
        &mut self.channels,
      );
    } else if workers > 0 {
      self.runtime.normalize_parallel(workers, self.table, self.host, &mut self.channels)
    } else {
      let mut task_handler =
        SingleThreadedTaskHandler::new(1, self.register_functions.register_poll_output);
      self.runtime.normalize(hooks, self.table, self.host, &mut task_handler, &mut self.channels);
    }

    let out = self.runtime.follow(Port::new_wire(self.root));

    self.runtime.flags.no_io =
      out.tag() != Tag::ExtVal || unsafe { out.as_ext_val() }.ty_id() != self.io.id();
    self.runtime.flags.vicious = self.runtime.stats.mem_free < self.runtime.stats.mem_alloc;

    (self.runtime.stats, self.runtime.flags)
  }
}

#[derive(Default)]
pub struct CaptureOutput {
  pub output: Mutex<Vec<u8>>,
}

impl CaptureOutput {
  pub fn extrinsics<'a: 'ivm, 'b: 'ivm, 'ivm>(
    &'a self,
    args: &'b [String],
  ) -> impl Register<Host<'ivm>> where {
    common::all(args, || &[][..], || SharedWriter(self.output.lock().unwrap()))
  }

  pub fn into_output(self) -> Vec<u8> {
    self.output.into_inner().unwrap()
  }
}

struct SharedWriter<'a>(MutexGuard<'a, Vec<u8>>);

impl Write for SharedWriter<'_> {
  fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
    self.0.extend_from_slice(buf);
    Ok(buf.len())
  }

  fn flush(&mut self) -> io::Result<()> {
    Ok(())
  }
}
