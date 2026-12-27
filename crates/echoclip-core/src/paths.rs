//! Where EchoClip keeps its data, shared by the desktop app and `--mcp` mode.

use std::ffi::OsString;
use std::path::PathBuf;

/// Overrides the data directory.
pub const DATA_DIR_ENV: &str = "ECHOCLIP_DATA_DIR";
/// Overrides the database file, taking precedence over [`DATA_DIR_ENV`].
pub const DB_PATH_ENV: &str = "ECHOCLIP_DB_PATH";
pub const DB_FILE_NAME: &str = "echoclip.db";

#[derive(Debug, thiserror::Error)]
pub enum PathError {
    #[error("no data directory found; set {DATA_DIR_ENV} or pass --data-dir")]
    NoDataDir,
    #[error("{0} needs a path")]
    MissingValue(&'static str),
    #[error("unknown argument {0:?}")]
    UnknownArgument(OsString),
}

/// Locations given on the command line, which win over the environment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathOverrides {
    pub db: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
}

impl PathOverrides {
    /// Reads `--db <path>` and `--data-dir <path>`, ignoring `--mcp`. Anything
    /// else is rejected, so that a typo cannot silently select the default data.
    pub fn from_args(args: impl IntoIterator<Item = OsString>) -> Result<Self, PathError> {
        let mut overrides = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (flag, slot) = match arg.to_str() {
                Some("--mcp") => continue,
                Some("--db") => ("--db", &mut overrides.db),
                Some("--data-dir") => ("--data-dir", &mut overrides.data_dir),
                _ => return Err(PathError::UnknownArgument(arg)),
            };
            let value = args
                .next()
                .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))
                .ok_or(PathError::MissingValue(flag))?;
            *slot = Some(value.into());
        }
        Ok(overrides)
    }
}

type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

fn env_path(env: Env<'_>, name: &str) -> Option<PathBuf> {
    env(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// `%LOCALAPPDATA%\EchoClip`.
#[cfg(windows)]
fn platform_data_dir(env: Env<'_>) -> Option<PathBuf> {
    env_path(env, "LOCALAPPDATA")
        .or_else(|| env_path(env, "USERPROFILE").map(|home| home.join("AppData").join("Local")))
        .map(|base| base.join("EchoClip"))
}

/// `$XDG_DATA_HOME/echoclip`, or `~/.local/share/echoclip`.
#[cfg(not(windows))]
fn platform_data_dir(env: Env<'_>) -> Option<PathBuf> {
    env_path(env, "XDG_DATA_HOME")
        // The XDG specification says to ignore relative values.
        .filter(|path| path.is_absolute())
        .or_else(|| env_path(env, "HOME").map(|home| home.join(".local").join("share")))
        .map(|base| base.join("echoclip"))
}

/// The data directory: `--data-dir`, then [`DATA_DIR_ENV`], then the OS default.
pub fn resolve_data_dir(overrides: &PathOverrides, env: Env<'_>) -> Result<PathBuf, PathError> {
    overrides
        .data_dir
        .clone()
        .or_else(|| env_path(env, DATA_DIR_ENV))
        .or_else(|| platform_data_dir(env))
        .ok_or(PathError::NoDataDir)
}

/// The database file: `--db`, then `--data-dir`, then [`DB_PATH_ENV`], then
/// [`DB_FILE_NAME`] inside [`resolve_data_dir`].
pub fn resolve_db_path(overrides: &PathOverrides, env: Env<'_>) -> Result<PathBuf, PathError> {
    let explicit = overrides
        .db
        .clone()
        .or_else(|| {
            let dir = overrides.data_dir.as_ref()?;
            Some(dir.join(DB_FILE_NAME))
        })
        .or_else(|| env_path(env, DB_PATH_ENV));
    match explicit {
        Some(path) => Ok(path),
        None => Ok(resolve_data_dir(overrides, env)?.join(DB_FILE_NAME)),
    }
}

/// [`resolve_data_dir`] for this process's environment.
pub fn default_data_dir() -> Result<PathBuf, PathError> {
    resolve_data_dir(&PathOverrides::default(), &|name| std::env::var_os(name))
}

/// [`resolve_db_path`] for this process's environment.
pub fn default_db_path() -> Result<PathBuf, PathError> {
    resolve_db_path(&PathOverrides::default(), &|name| std::env::var_os(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<PathOverrides, PathError> {
        PathOverrides::from_args(args.iter().map(OsString::from))
    }

    fn db_path(args: &[&str], vars: &[(&str, &str)]) -> Result<PathBuf, PathError> {
        resolve_db_path(&parse(args)?, &|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        })
    }

    #[test]
    fn flags_win_over_environment() {
        let both = [(DB_PATH_ENV, "env.db"), (DATA_DIR_ENV, "env-dir")];
        let found = |args: &[&str], vars| db_path(args, vars).expect("path");
        let in_dir = |dir: &str| PathBuf::from(dir).join(DB_FILE_NAME);

        assert_eq!(
            found(&["--mcp", "--db", "flag.db", "--data-dir", "d"], &both),
            PathBuf::from("flag.db")
        );
        assert_eq!(found(&["--data-dir", "d", "--mcp"], &both), in_dir("d"));
        assert_eq!(found(&["--mcp"], &both), PathBuf::from("env.db"));
        assert_eq!(found(&[], &both[1..]), in_dir("env-dir"));
    }

    #[cfg(windows)]
    #[test]
    fn os_default_is_local_app_data() {
        let expected = PathBuf::from(r"C:\Local")
            .join("EchoClip")
            .join(DB_FILE_NAME);
        let vars = [("LOCALAPPDATA", r"C:\Local"), (DB_PATH_ENV, "")];
        assert_eq!(db_path(&[], &vars).expect("path"), expected);
    }

    #[cfg(not(windows))]
    #[test]
    fn os_default_follows_xdg() {
        let xdg = [("XDG_DATA_HOME", "/xdg"), ("HOME", "/home/u")];
        assert_eq!(
            db_path(&[], &xdg).expect("path"),
            PathBuf::from("/xdg/echoclip/echoclip.db")
        );
        for vars in [
            [("XDG_DATA_HOME", ""), ("HOME", "/home/u")],
            [("XDG_DATA_HOME", "relative"), ("HOME", "/home/u")],
        ] {
            assert_eq!(
                db_path(&[], &vars).expect("path"),
                PathBuf::from("/home/u/.local/share/echoclip/echoclip.db")
            );
        }
    }

    #[test]
    fn bad_arguments_and_missing_directories_are_errors() {
        assert!(matches!(
            parse(&["--db"]),
            Err(PathError::MissingValue("--db"))
        ));
        assert!(matches!(
            parse(&["--data-dir", "--mcp"]),
            Err(PathError::MissingValue("--data-dir"))
        ));
        assert!(matches!(
            parse(&["--dbb", "x"]),
            Err(PathError::UnknownArgument(_))
        ));
        assert!(matches!(db_path(&[], &[]), Err(PathError::NoDataDir)));
    }
}
