//! Load environment variables from a dotenv file before reading config.

use std::path::{Path, PathBuf};

use anyhow::Context;

/// Parse `--env-file PATH` / `-e PATH` from process args, then load that file.
/// If no flag is given, loads `.env` from the current working directory when present.
pub fn load_from_args() -> anyhow::Result<()> {
    let path = parse_env_file_arg(std::env::args().skip(1))?;
    load_path(path.as_deref())
}

fn parse_env_file_arg(args: impl Iterator<Item = String>) -> anyhow::Result<Option<PathBuf>> {
    let mut env_file: Option<PathBuf> = None;
    let mut it = args;
    while let Some(arg) = it.next() {
        if arg == "--env-file" || arg == "-e" {
            let p = it
                .next()
                .context("--env-file requires a path argument")?;
            env_file = Some(PathBuf::from(p));
        }
    }
    Ok(env_file)
}

fn load_path(path: Option<&Path>) -> anyhow::Result<()> {
    if let Some(p) = path {
        dotenvy::from_path(p)
            .with_context(|| format!("load env file {}", p.display()))?;
        eprintln!("loaded environment from {}", p.display());
        return Ok(());
    }
    if Path::new(".env").is_file() {
        dotenvy::dotenv().context("load .env from current directory")?;
        eprintln!("loaded environment from .env");
    }
    Ok(())
}
