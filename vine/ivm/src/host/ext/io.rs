use libc::{ECHO, ICANON, STDIN_FILENO, TCSANOW, VMIN, VTIME, tcgetattr, tcsetattr, termios};
use std::{io, mem, sync::Once};

static INIT_PANIC_HOOK: Once = Once::new();

pub struct TermConfigGuard {
  orig_termios: termios,
}

impl TermConfigGuard {
  pub fn new() -> io::Result<Self> {
    let mut orig_termios: termios = unsafe { mem::zeroed() };

    if unsafe { tcgetattr(STDIN_FILENO, &mut orig_termios) != 0 } {
      return Err(io::Error::last_os_error());
    }

    let saved_termios = orig_termios;
    INIT_PANIC_HOOK.call_once(|| {
      let default_hook = std::panic::take_hook();
      std::panic::set_hook(Box::new(move |panic_hook_info| {
        unsafe { tcsetattr(STDIN_FILENO, TCSANOW, &saved_termios) };
        default_hook(panic_hook_info)
      }));
    });

    let mut cbreak = orig_termios;

    cbreak.c_lflag &= !(ICANON | ECHO);

    cbreak.c_cc[VMIN] = 0;
    cbreak.c_cc[VTIME] = 1;

    if unsafe { tcsetattr(STDIN_FILENO, TCSANOW, &cbreak) != 0 } {
      return Err(io::Error::last_os_error());
    }

    Ok(TermConfigGuard { orig_termios })
  }
}

impl Drop for TermConfigGuard {
  fn drop(&mut self) {
    unsafe {
      let _ = tcsetattr(STDIN_FILENO, TCSANOW, &self.orig_termios);
    }
  }
}
