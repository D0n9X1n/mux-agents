//! The teardown authority: the one maker of fixture folders and the one place that removes them.
#![allow(dead_code)]
use std::io;
use std::path::{Path, PathBuf};

/// A fixture folder's name: `<prefix>g<gate>-<hex>` under a gate, else `<prefix><hex>`.
pub fn root_name(prefix: &str, gate: Option<&str>, hex: &str) -> String {
    match gate {
        Some(gate) => format!("{prefix}g{gate}-{hex}"),
        None => format!("{prefix}{hex}"),
    }
}

pub struct Root {
    path: PathBuf,
}

impl Root {
    pub fn make_in(parent: &Path, prefix: &str, hex: impl FnOnce() -> String) -> io::Result<Root> {
        let path = parent.join(root_name(prefix, None, &hex()));
        std::fs::create_dir(&path)?;
        Ok(Root { path })
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
}
