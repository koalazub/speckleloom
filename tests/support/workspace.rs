use std::{fs, path::PathBuf, process::Command};

use tempfile::TempDir;

pub struct TempWorkspace {
    directory: TempDir,
    home: PathBuf,
    cache: PathBuf,
    temporary: PathBuf,
}

impl TempWorkspace {
    pub fn new() -> Self {
        let directory = tempfile::Builder::new()
            .prefix("prophesee-test-")
            .tempdir()
            .expect("temporary test workspace");
        let home = directory.path().join("home");
        let cache = directory.path().join("cache");
        let temporary = directory.path().join("tmp");
        for path in [&home, &cache, &temporary] {
            fs::create_dir_all(path).expect("create isolated test directory");
        }
        Self {
            directory,
            home,
            cache,
            temporary,
        }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    pub fn apply_environment(&self, command: &mut Command) {
        command
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", &self.cache)
            .env("TMPDIR", &self.temporary);
    }
}
