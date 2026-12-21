//! `in inuit`: draws a screen with Inuit, the renderer of `.inui` files.
//!
//! Inuit is a project of its own, `softwarecorporation/inuit`. This command
//! runs its `inuit` program, which reads a screen in the Crepus format, draws
//! it, and writes a picture and an element tree. The program is found through
//! `INUIT_BIN`, or on the `PATH`.

use crate::{InError, Result};
use clap::Subcommand;

/// What to do with Inuit.
#[derive(Subcommand, Debug)]
pub enum InuitCommand {
    /// Draw a screen to a picture and an element tree.
    #[command(about = "Draw a screen to a picture and an element tree")]
    Render {
        /// The screen: an `.inui` file, or a View IR file in JSON.
        path: String,
        /// A JSON file with the values the screen's bindings name.
        #[arg(long)]
        context: Option<String>,
        /// Where to write the picture, as a PNG file.
        #[arg(long)]
        snap: Option<String>,
        /// Where to write the element tree, as a JSON file.
        #[arg(long)]
        tree: Option<String>,
        /// A TrueType or OpenType font to draw with, instead of the system font.
        #[arg(long)]
        font: Option<String>,
        /// The width of the screen, in points.
        #[arg(long, default_value_t = 390.0)]
        width: f32,
        /// The height of the screen, in points.
        #[arg(long, default_value_t = 844.0)]
        height: f32,
        /// Device pixels in a point.
        #[arg(long, default_value_t = 2.0)]
        scale: f32,
    },
}

/// The `inuit` program: the one `named`, when that is a path to a file that
/// can be run, or else the first file called `inuit` in the directories of
/// `paths` that can be run.
///
/// A name without a directory in it is not taken as the named program: it
/// would be checked beside the current directory and run from the path, which
/// may hold a different file. It is looked up on the path under its own name
/// first, so that `inuit-debug` names a program of its own, and then the file
/// called `inuit` is looked up.
///
/// The caller reads `INUIT_BIN` and `PATH` and passes them in, so the lookup
/// itself changes nothing and the tests of this file do not touch the
/// environment while they run side by side.
fn inuit_program(
    named: Option<std::ffi::OsString>,
    paths: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    let named = named.filter(|named| !named.is_empty());
    if let Some(named) = named.as_ref().filter(|named| {
        let named = std::path::Path::new(named);
        named.is_absolute() || named.components().count() > 1
    }) {
        let named = std::path::PathBuf::from(named);
        if runnable(&named) {
            return Some(named);
        }
    }
    let directories: Vec<std::path::PathBuf> = std::env::split_paths(&paths?).collect();
    let bare = named.filter(|named| {
        std::path::Path::new(named).components().count() == 1
            && !std::path::Path::new(named).is_absolute()
    });
    if let Some(found) = bare.and_then(|bare| {
        directories
            .iter()
            .map(|dir| dir.join(&bare))
            .find(|program| runnable(program))
    }) {
        return Some(found);
    }
    directories
        .iter()
        .map(|dir| dir.join("inuit"))
        .find(|program| runnable(program))
}

/// True when a file can be run: it is a file, and on a Unix system the user
/// of this process may execute it. A file that carries a permission to run
/// only for its group or for others is not taken, because the launch would
/// then be refused, and the program called `inuit` is looked up instead.
fn runnable(path: &std::path::Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(not(unix))]
    return true;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `path` is a valid string of the C kind, and `access` only
        // reads it and answers for the user of this process.
        unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
    }
}

/// The error for a machine that has no `inuit` program.
fn no_inuit_program() -> InError {
    InError::Message(
        "`inuit` was not found. Build Inuit and put its `inuit` program on the PATH, or \
         name it with INUIT_BIN."
            .to_string(),
    )
}

/// Runs `inuit render` with the flags the command was given.
pub(crate) fn cmd_inuit(command: InuitCommand) -> Result<()> {
    let program = inuit_program(std::env::var_os("INUIT_BIN"), std::env::var_os("PATH"))
        .ok_or_else(no_inuit_program)?;
    let InuitCommand::Render {
        path,
        context,
        snap,
        tree,
        font,
        width,
        height,
        scale,
    } = command;
    let mut invocation = std::process::Command::new(&program);
    invocation.arg("render").arg(&path);
    for (flag, value) in [
        ("--context", context),
        ("--snap", snap),
        ("--tree", tree),
        ("--font", font),
    ] {
        if let Some(value) = value {
            invocation.arg(flag).arg(value);
        }
    }
    invocation
        .arg("--width")
        .arg(width.to_string())
        .arg("--height")
        .arg(height.to_string())
        .arg("--scale")
        .arg(scale.to_string());
    let status = invocation
        .status()
        .map_err(|err| InError::Message(format!("run `{}`: {err}", program.display())))?;
    if !status.success() {
        return Err(InError::Message(format!(
            "`inuit render {path}` ended with {status}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_program(folder: &std::path::Path, name: &str) -> std::path::PathBuf {
        let program = folder.join(name);
        std::fs::write(&program, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        program
    }

    #[test]
    fn a_named_program_is_taken_only_when_it_can_be_run() {
        let missing = std::env::temp_dir().join("inuit-that-is-not-here");
        assert_eq!(
            inuit_program(Some(missing.clone().into_os_string()), None),
            None
        );
        // A path that exists but cannot be run is not taken either.
        let folder = std::env::temp_dir().join(format!("inuit-named-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let dormant = folder.join("inuit");
        std::fs::write(&dormant, b"").unwrap();
        let found = inuit_program(Some(dormant.into_os_string()), None);
        std::fs::remove_dir_all(&folder).unwrap();
        // Only a Unix system refuses a file that has no permission to run.
        #[cfg(unix)]
        assert_eq!(
            found, None,
            "a file without a permission to run is not taken"
        );
        #[cfg(not(unix))]
        let _ = missing;
    }

    #[test]
    fn a_bare_name_is_looked_up_on_the_path() {
        let folder = std::env::temp_dir().join(format!("inuit-bare-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let program = empty_program(&folder, "inuit");
        let paths = std::env::join_paths([&folder]).unwrap();
        let found = inuit_program(Some("inuit".into()), Some(paths.clone()));
        let direct = inuit_program(None, Some(paths));
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(found, direct);
        assert_eq!(direct, Some(program));
        assert_eq!(inuit_program(None, None), None);
    }

    #[test]
    fn a_bare_name_of_its_own_is_looked_up_before_inuit() {
        let folder = std::env::temp_dir().join(format!("inuit-own-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let other = empty_program(&folder, "inuit");
        let named = empty_program(&folder, "inuit-debug");
        let paths = std::env::join_paths([&folder]).unwrap();
        let found = inuit_program(Some("inuit-debug".into()), Some(paths.clone()));
        // A bare name that the path does not hold gives way to `inuit`.
        let fallback = inuit_program(Some("inuit-release".into()), Some(paths));
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(
            found,
            Some(named),
            "a bare name is looked up under its own name"
        );
        assert_eq!(fallback, Some(other));
    }

    #[test]
    fn the_first_program_that_can_be_run_is_taken() {
        let first = std::env::temp_dir().join(format!("inuit-first-{}", std::process::id()));
        let second = std::env::temp_dir().join(format!("inuit-second-{}", std::process::id()));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(first.join("inuit"), b"").unwrap();
        let runnable = empty_program(&second, "inuit");
        let paths = std::env::join_paths([&first, &second]).unwrap();
        let found = inuit_program(None, Some(paths));
        std::fs::remove_dir_all(&first).unwrap();
        std::fs::remove_dir_all(&second).unwrap();
        assert_eq!(found, Some(runnable));
    }

    #[test]
    fn without_the_program_the_command_says_how_to_get_it() {
        assert!(no_inuit_program().to_string().contains("INUIT_BIN"));
    }
}
