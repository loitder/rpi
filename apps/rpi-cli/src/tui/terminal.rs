use crossterm::{
    cursor::Show,
    event::{
        DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture,
    },
    execute,
};
use std::io;

pub(super) struct Terminal {
    pub inner: ratatui::DefaultTerminal,
    restored: bool,
}

impl Terminal {
    pub fn enter() -> io::Result<Self> {
        // try_init installs Ratatui's restoration hook, chaining the previous hook.
        let inner = match ratatui::try_init() {
            Ok(inner) => inner,
            Err(error) => {
                let _ = ratatui::try_restore();
                return Err(error);
            }
        };
        let mut terminal = Self {
            inner,
            restored: false,
        };
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = execute!(
                io::stdout(),
                DisableFocusChange,
                DisableMouseCapture,
                DisableBracketedPaste,
                Show
            );
            hook(info);
        }));
        if let Err(error) = execute!(
            io::stdout(),
            EnableBracketedPaste,
            EnableMouseCapture,
            EnableFocusChange
        ) {
            terminal.restore();
            return Err(error);
        }
        Ok(terminal)
    }

    pub fn restore(&mut self) {
        if !self.restored {
            self.restored = true;
            let _ = execute!(
                io::stdout(),
                DisableFocusChange,
                DisableMouseCapture,
                DisableBracketedPaste,
                Show
            );
            let _ = ratatui::try_restore();
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn guard_restores_the_pty_after_return_error_and_unwind() {
        if let Ok(mode) = std::env::var("RPI_CLI_TERMINAL_FIXTURE") {
            let exercise = || -> io::Result<()> {
                let _terminal = Terminal::enter()?;
                match mode.as_str() {
                    "unwind" => panic!("terminal unwind fixture"),
                    "error" => Err(io::Error::other("terminal I/O fixture")),
                    _ => Ok(()),
                }
            };
            let result = exercise();
            assert_eq!(result.is_err(), mode == "error");
            return;
        }
        let script = r#"
import errno, fcntl, os, pty, select, struct, subprocess, sys, termios, time
for mode in ['return', 'error', 'unwind']:
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 100, 0, 0))
    before = termios.tcgetattr(slave)
    env = dict(os.environ, RPI_CLI_TERMINAL_FIXTURE=mode)
    child = subprocess.Popen([sys.argv[1], '--exact', 'tui::terminal::tests::guard_restores_the_pty_after_return_error_and_unwind', '--nocapture'], stdin=slave, stdout=slave, stderr=slave, env=env)
    output = bytearray()
    try:
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if select.select([master], [], [], 0.02)[0]:
                try:
                    output.extend(os.read(master, 65536))
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
            if child.poll() is not None:
                break
        assert child.poll() is not None, 'terminal fixture timed out: ' + mode
        assert (child.returncode != 0) == (mode == 'unwind'), repr(output)
        # macOS may set PENDIN until the next cooked input read.
        after = termios.tcgetattr(slave)
        after[3] &= ~getattr(termios, 'PENDIN', 0)
        before[3] &= ~getattr(termios, 'PENDIN', 0)
        assert after == before, 'terminal mode was not restored: ' + mode
        assert b'\x1b[?1049h' in output and b'\x1b[?1049l' in output, 'alternate screen was not restored: ' + mode
        assert b'\x1b[?2004h' in output and b'\x1b[?2004l' in output, 'paste mode was not restored: ' + mode
        assert b'\x1b[?1006h' in output and b'\x1b[?1006l' in output, 'mouse capture was not restored: ' + mode
        assert b'\x1b[?1004h' in output and b'\x1b[?1004l' in output, 'focus reporting was not restored: ' + mode
        if mode == 'unwind':
            assert b'terminal unwind fixture' in output, 'original panic hook was not chained'
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()
        os.close(master)
        os.close(slave)
"#;
        let output = Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(std::env::current_exe().unwrap())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
