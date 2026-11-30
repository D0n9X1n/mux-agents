//! A child this test process spawned and has not reaped: the only thing in tests/ that may be killed with `.kill()`.
#![allow(dead_code)] // each crate that includes it uses part of it
use std::io;
use std::process::{Child, Command, ExitStatus};

pub struct Spawned {
    child: Child,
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
    pub fn kill(&mut self) -> io::Result<()> {
        self.child.kill()
    }
    // red: still borrows, so a kill after it compiles.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }
}
