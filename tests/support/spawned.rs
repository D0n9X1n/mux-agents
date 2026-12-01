//! A child this test process spawned and has not reaped: the only thing in tests/ that may be killed (`kill_unreaped`).
//! Every wait consumes it, so a kill after a reap does not compile: a reaped pid may name another process by then.
#![allow(dead_code)] // each crate that includes it uses part of it
use std::io;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus};

pub struct Spawned {
    child: Child,
}

/// What a non-blocking wait saw: the exit (the child is reaped, so nothing is left to kill), or the child still running,
/// handed back.
pub enum Waited {
    Exited(ExitStatus),
    Running(Spawned),
}

impl Spawned {
    pub fn start(command: &mut Command) -> io::Result<Spawned> {
        Ok(Spawned {
            child: command.spawn()?,
        })
    }
    pub fn id(&self) -> u32 {
        self.child.id()
    }
    /// SIGKILL (Windows TerminateProcess) of the unreaped child: its pid cannot have been reused.
    pub fn kill_unreaped(&mut self) -> io::Result<()> {
        self.child.kill()
    }
    pub fn wait(mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }
    /// The child back while it runs; its exit (reaped) once it has ended. An error keeps it, unreaped.
    pub fn try_wait(mut self) -> Result<Waited, (Spawned, io::Error)> {
        match self.child.try_wait() {
            Ok(Some(status)) => Ok(Waited::Exited(status)),
            Ok(None) => Ok(Waited::Running(self)),
            Err(e) => Err((self, e)),
        }
    }
    /// Kills the child if it still runs, then reaps it: the end of every child a harness gives up on.
    pub fn end(mut self) -> io::Result<ExitStatus> {
        let _ = self.child.kill();
        self.child.wait()
    }
    pub fn stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }
    pub fn stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }
    pub fn stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }
    #[cfg(windows)]
    pub fn handle(&self) -> std::os::windows::io::RawHandle {
        use std::os::windows::io::AsRawHandle;
        self.child.as_raw_handle()
    }
}
