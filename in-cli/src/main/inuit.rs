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

/// The `inuit` program: the one `named`, when that file exists, or else the
/// first file called `inuit` in the directories of `paths`.
///
/// The caller reads `INUIT_BIN` and `PATH` and passes them in, so the lookup
/// itself changes nothing and the tests of this file do not touch the
/// environment while they run side by side.
fn inuit_program(
    named: Option<std::ffi::OsString>,
    paths: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    if let Some(named) = named {
        let named = std::path::PathBuf::from(named);
        return named.is_file().then_some(named);
    }
    std::env::split_paths(&paths?)
        .map(|dir| dir.join("inuit"))
        .find(|program| program.is_file())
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

    #[test]
    fn a_named_program_is_taken_only_when_it_exists() {
        let missing = std::env::temp_dir().join("inuit-that-is-not-here");
        assert_eq!(inuit_program(Some(missing.into_os_string()), None), None);
    }

    #[test]
    fn the_first_inuit_on_the_path_is_taken() {
        let folder = std::env::temp_dir().join(format!("inuit-lookup-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join("inuit");
        std::fs::write(&program, b"").unwrap();
        let paths = std::env::join_paths([&folder]).unwrap();
        let found = inuit_program(None, Some(paths));
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(found, Some(program));
        assert_eq!(inuit_program(None, None), None);
    }

    #[test]
    fn without_the_program_the_command_says_how_to_get_it() {
        assert!(no_inuit_program().to_string().contains("INUIT_BIN"));
    }
}
