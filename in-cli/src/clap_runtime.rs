//! Argument matching for the compiler's expansion of clap's derives.
//!
//! `compiler::rust_front::derive_macros` describes each derived command as
//! JSON and generates calls to the operations at the end of this file. They
//! follow clap's outcome for what that expansion supports: which value, flag
//! or subcommand each argument produces, the defaults, a short option joined
//! to its value, `--` ending the options, and a usage error that stops the
//! program. Help and usage text follow clap's layout.

use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

/// One command of a derived command line.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Command {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub about: Option<String>,
    /// Other names the subcommand answers to.
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub args: Vec<Arg>,
    #[serde(default)]
    pub subcommands: Vec<Command>,
    #[serde(default)]
    pub subcommand_required: bool,
}

/// One argument of a command.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Arg {
    pub id: String,
    #[serde(default)]
    pub long: Option<String>,
    #[serde(default)]
    pub short: Option<String>,
    #[serde(default)]
    pub value_name: Option<String>,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub help: Option<String>,
    pub kind: Kind,
    /// Positional arguments carry their zero-based place instead of a name.
    #[serde(default)]
    pub positional: Option<usize>,
    #[serde(default)]
    pub required: bool,
    /// The values an argument with `value_enum` accepts, in variant order.
    #[serde(default)]
    pub variants: Vec<String>,
    /// The width in bits of the float an argument holds, when it holds one.
    #[serde(default)]
    pub float: Option<u32>,
    /// The Rust integer type of the value an argument holds, when it holds one.
    #[serde(default)]
    pub integer: Option<String>,
}

/// What an argument holds.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    /// A boolean that an occurrence sets.
    Flag,
    /// Exactly one value.
    Value,
    /// A value that may be absent.
    Optional,
    /// Every occurrence, in order.
    Multiple,
    /// One of a fixed set of values.
    Enum,
}

/// Why matching stopped before it produced matches. The generated code
/// performs the exit: 0 for help and version, 2 for a usage error.
#[derive(Debug)]
pub(crate) enum Stop {
    /// Help was asked for this command.
    Help(Arc<Command>),
    Version(Arc<Command>),
    Usage(String),
}

/// The outcome of matching a command's arguments.
#[derive(Debug)]
pub(crate) struct Matches {
    spec: Arc<Command>,
    values: BTreeMap<String, Vec<String>>,
    flags: BTreeMap<String, bool>,
    subcommand: Option<(usize, Subcommand)>,
}

/// The matched subcommand's matches: part of the tree that matching returned,
/// or a stored handle once they were stored.
#[derive(Debug)]
enum Subcommand {
    Nested(Box<Matches>),
    Stored(i64),
}

impl Matches {
    fn argument(&self, id: &str) -> Option<&Arg> {
        self.spec.args.iter().find(|arg| arg.id == id)
    }
    /// The first value of an argument, or its default.
    pub(crate) fn value(&self, id: &str) -> String {
        self.values
            .get(id)
            .and_then(|found| found.first().cloned())
            .or_else(|| self.argument(id).and_then(|arg| arg.default.clone()))
            .unwrap_or_default()
    }
    pub(crate) fn present(&self, id: &str) -> bool {
        self.values.get(id).is_some_and(|found| !found.is_empty())
    }
    pub(crate) fn count(&self, id: &str) -> usize {
        self.values.get(id).map_or(0, Vec::len)
    }
    pub(crate) fn at(&self, id: &str, index: usize) -> String {
        self.values
            .get(id)
            .and_then(|found| found.get(index))
            .cloned()
            .unwrap_or_default()
    }
    /// Whether a flag was given, or its default when it is `true`.
    pub(crate) fn flag(&self, id: &str) -> bool {
        self.flags.get(id).copied().unwrap_or_else(|| {
            self.argument(id).and_then(|arg| arg.default.as_deref()) == Some("true")
        })
    }
    /// Which of an argument's accepted values was given.
    pub(crate) fn enum_index(&self, id: &str) -> Option<usize> {
        let value = self.value(id);
        self.argument(id)
            .and_then(|arg| arg.variants.iter().position(|variant| *variant == value))
    }
    /// The bits of an `f64` equal to an argument's float. The text is read as
    /// an `f32` when the argument is 32 bits wide. Matching admits only text
    /// that parses, so a value that fails to parse was never given.
    fn float_bits(&self, id: &str) -> u64 {
        let value = self.value(id);
        if self.argument(id).and_then(|arg| arg.float) == Some(32) {
            return value
                .parse::<f32>()
                .map_or(0, |parsed| f64::from(parsed).to_bits());
        }
        value.parse::<f64>().map_or(0, |parsed| parsed.to_bits())
    }
    /// The value of an argument's integer type, as the 64 bits the engine stores.
    fn int(&self, id: &str) -> i64 {
        integer_bits(
            self.argument(id)
                .and_then(|arg| arg.integer.as_deref())
                .unwrap_or("i64"),
            &self.value(id),
        )
    }
    /// The 32 bits of an argument's `f32`.
    fn float32_bits(&self, id: &str) -> u64 {
        self.value(id)
            .parse::<f32>()
            .map_or(0, |parsed| u64::from(parsed.to_bits()))
    }
    pub(crate) fn subcommand(&self) -> Option<usize> {
        self.subcommand.as_ref().map(|(index, _)| *index)
    }
    #[cfg(test)]
    fn sub_matches(&self) -> Option<&Matches> {
        match &self.subcommand.as_ref()?.1 {
            Subcommand::Nested(matches) => Some(matches.as_ref()),
            Subcommand::Stored(_) => None,
        }
    }
    fn sub_handle(&self) -> Option<i64> {
        match self.subcommand.as_ref()?.1 {
            Subcommand::Nested(_) => None,
            Subcommand::Stored(handle) => Some(handle),
        }
    }
}

fn value_name(arg: &Arg) -> &str {
    arg.value_name.as_deref().unwrap_or(&arg.id)
}

/// clap's usage line for a command.
fn usage(spec: &Command) -> String {
    let options: Vec<&Arg> = spec
        .args
        .iter()
        .filter(|arg| arg.positional.is_none())
        .collect();
    let mut usage = format!("Usage: {}", spec.name);
    if options.iter().any(|arg| !arg.required) {
        usage.push_str(" [OPTIONS]");
    }
    for arg in options.iter().filter(|arg| arg.required) {
        match (&arg.long, &arg.short) {
            (Some(long), _) => usage.push_str(&format!(" --{long} <{}>", value_name(arg))),
            (None, Some(short)) => usage.push_str(&format!(" -{short} <{}>", value_name(arg))),
            (None, None) => {}
        }
    }
    let mut positionals: Vec<&Arg> = spec
        .args
        .iter()
        .filter(|arg| arg.positional.is_some())
        .collect();
    positionals.sort_by_key(|arg| arg.positional);
    for arg in &positionals {
        if arg.kind == Kind::Multiple {
            usage.push_str(&format!(" <{}>...", value_name(arg)));
        } else if arg.required {
            usage.push_str(&format!(" <{}>", value_name(arg)));
        } else {
            usage.push_str(&format!(" [{}]", value_name(arg)));
        }
    }
    if !spec.subcommands.is_empty() {
        usage.push_str(if spec.subcommand_required {
            " <COMMAND>"
        } else {
            " [COMMAND]"
        });
    }
    usage
}

fn stopped(spec: &Command, problem: String) -> Stop {
    Stop::Usage(format!(
        "{problem}\n\n{}\n\nFor more information, try '--help'.",
        usage(spec)
    ))
}

/// How an argument is written in an error: `--path <PATH>` or `-p <PATH>`.
fn spelling(arg: &Arg) -> String {
    match (&arg.long, &arg.short) {
        (Some(long), _) => format!("--{long} <{}>", value_name(arg)),
        (None, Some(short)) => format!("-{short} <{}>", value_name(arg)),
        (None, None) => format!("<{}>", value_name(arg)),
    }
}

fn missing_value(arg: &Arg, spec: &Command) -> Stop {
    stopped(
        spec,
        format!(
            "error: a value is required for '{}' but none was supplied",
            spelling(arg)
        ),
    )
}

/// clap's refusal of a value for an argument, followed by `detail` and the
/// help hint. `detail` starts with a newline or a colon.
fn invalid_value(argument: &Arg, value: &str, detail: &str) -> Stop {
    Stop::Usage(format!(
        "error: invalid value '{value}' for '{}'{detail}\n\nFor more information, try '--help'.",
        spelling(argument)
    ))
}

/// How clap names an argument in an error: `--path <PATH>`, `-p <PATH>`, or
/// `--verbose` for a flag.
fn name(argument: &Arg) -> String {
    if argument.kind == Kind::Flag {
        return match (&argument.long, &argument.short) {
            (Some(long), _) => format!("--{long}"),
            (None, Some(short)) => format!("-{short}"),
            (None, None) => argument.id.clone(),
        };
    }
    spelling(argument)
}

/// clap's refusal of a second occurrence of an argument that takes one value.
fn repeated(spec: &Command, argument: &Arg) -> Stop {
    stopped(
        spec,
        format!(
            "error: the argument '{}' cannot be used multiple times",
            name(argument)
        ),
    )
}

/// Why text is not a value of an argument's integer type, when it is not. The
/// reason is the one the type's own parsing gives, as it is in clap.
fn integer_problem(kind: &str, value: &str) -> Option<String> {
    let parsed = match kind {
        "u8" => value.parse::<u8>().map(|_| ()),
        "u16" => value.parse::<u16>().map(|_| ()),
        "u32" => value.parse::<u32>().map(|_| ()),
        "u64" | "usize" => value.parse::<u64>().map(|_| ()),
        "i8" => value.parse::<i8>().map(|_| ()),
        "i16" => value.parse::<i16>().map(|_| ()),
        "i32" => value.parse::<i32>().map(|_| ()),
        "i64" | "isize" => value.parse::<i64>().map(|_| ()),
        _ => Ok(()),
    };
    parsed.err().map(|error| error.to_string())
}

/// The value of an argument's integer type as the 64 bits the engine stores,
/// or zero when the text does not parse.
fn integer_bits(kind: &str, value: &str) -> i64 {
    let parsed = match kind {
        "u8" => value.parse::<u8>().map(i64::from).ok(),
        "u16" => value.parse::<u16>().map(i64::from).ok(),
        "u32" => value.parse::<u32>().map(i64::from).ok(),
        "u64" | "usize" => value.parse::<u64>().map(|parsed| parsed as i64).ok(),
        "i8" => value.parse::<i8>().map(i64::from).ok(),
        "i16" => value.parse::<i16>().map(i64::from).ok(),
        "i32" => value.parse::<i32>().map(i64::from).ok(),
        "i64" | "isize" => value.parse::<i64>().ok(),
        _ => value.parse::<i64>().ok(),
    };
    parsed.unwrap_or(0)
}

/// Store a value an argument was given. A second occurrence of an argument
/// that takes one value, a value outside those an enumerated argument
/// accepts, text that is not the argument's float and text that is not its
/// integer each stop matching with a usage error, as they do in clap.
fn store_value(
    spec: &Command,
    matches: &mut Matches,
    argument: &Arg,
    value: String,
) -> Result<(), Stop> {
    if argument.kind != Kind::Multiple && matches.values.contains_key(&argument.id) {
        return Err(repeated(spec, argument));
    }
    let detail = if !argument.variants.is_empty() && !argument.variants.contains(&value) {
        Some(format!(
            "\n  [possible values: {}]",
            argument.variants.join(", ")
        ))
    } else if let Some(width) = argument.float {
        let parsed = match width {
            32 => value.parse::<f32>().map(|_| ()),
            _ => value.parse::<f64>().map(|_| ()),
        };
        parsed.err().map(|reason| format!(": {reason}"))
    } else if let Some(kind) = &argument.integer {
        integer_problem(kind, &value).map(|reason| format!(": {reason}"))
    } else {
        None
    };
    if let Some(detail) = detail {
        return Err(invalid_value(argument, &value, &detail));
    }
    matches
        .values
        .entry(argument.id.clone())
        .or_default()
        .push(value);
    Ok(())
}

/// The positional argument that takes the next positional value, when one
/// does. An argument that takes several values takes all that follow it.
fn positional_target<'a>(places: &'a [&'a Arg], filled: usize) -> Option<&'a Arg> {
    places
        .get(filled)
        .or_else(|| {
            places
                .last()
                .filter(|argument| argument.kind == Kind::Multiple)
        })
        .copied()
}

/// clap's help text for a command.
pub(crate) fn help(spec: &Command) -> String {
    let mut text = String::new();
    if let Some(about) = &spec.about {
        text.push_str(about);
        text.push_str("\n\n");
    }
    text.push_str(&usage(spec));
    text.push('\n');
    if !spec.subcommands.is_empty() {
        let width = spec
            .subcommands
            .iter()
            .map(|sub| sub.name.len())
            .chain(std::iter::once("help".len()))
            .max()
            .unwrap_or(0);
        text.push_str("\nCommands:\n");
        for sub in &spec.subcommands {
            text.push_str(&format!(
                "  {:<width$}  {}\n",
                sub.name,
                sub.about.as_deref().unwrap_or("")
            ));
        }
        text.push_str(&format!(
            "  {:<width$}  Print this message or the help of the given subcommand(s)\n",
            "help"
        ));
    }
    // clap describes a positional argument by its value alone: `<NAME>`,
    // `[NAME]` when it may be absent and `[NAME]...` when it takes several.
    let mut positionals: Vec<&Arg> = spec
        .args
        .iter()
        .filter(|arg| arg.positional.is_some())
        .collect();
    positionals.sort_by_key(|arg| arg.positional);
    let arguments: Vec<(String, String)> = positionals
        .iter()
        .map(|arg| {
            let name = value_name(arg);
            let spelling = if arg.kind == Kind::Multiple {
                format!("[{name}]...")
            } else if arg.kind == Kind::Optional || arg.default.is_some() {
                format!("[{name}]")
            } else {
                format!("<{name}>")
            };
            (
                spelling,
                description(arg, arg.help.clone().unwrap_or_default()),
            )
        })
        .collect();
    let mut lines: Vec<(String, String)> = spec
        .args
        .iter()
        .filter(|arg| arg.positional.is_none())
        .map(|arg| {
            let mut spelling = String::new();
            match (&arg.short, &arg.long) {
                (Some(short), Some(long)) => spelling = format!("-{short}, --{long}"),
                (Some(short), None) => spelling = format!("-{short}"),
                (None, Some(long)) => spelling = format!("    --{long}"),
                (None, None) => {}
            }
            if arg.kind != Kind::Flag {
                spelling.push_str(&format!(" <{}>", value_name(arg)));
            }
            (
                spelling,
                description(arg, arg.help.clone().unwrap_or_default()),
            )
        })
        .collect();
    lines.push(("-h, --help".into(), "Print help".into()));
    if spec.version.is_some() {
        lines.push(("-V, --version".into(), "Print version".into()));
    }
    let width = arguments
        .iter()
        .chain(lines.iter())
        .map(|(spelling, _)| spelling.len())
        .max()
        .unwrap_or(0);
    if !arguments.is_empty() {
        text.push_str("\nArguments:\n");
        for (spelling, help) in arguments {
            text.push_str(&format!("  {spelling:<width$}  {help}\n"));
        }
    }
    text.push_str("\nOptions:\n");
    for (spelling, help) in lines {
        text.push_str(&format!("  {spelling:<width$}  {help}\n"));
    }
    text
}

/// An argument's description: its help text, then the values an enumerated
/// argument accepts and its default.
fn description(arg: &Arg, mut help: String) -> String {
    if !arg.variants.is_empty() {
        help.push_str(&format!(" [possible values: {}]", arg.variants.join(", ")));
    }
    if let Some(default) = &arg.default {
        help.push_str(&format!(" [default: {default}]"));
    }
    help
}

/// The next token as the value of an option, when it is one. A token that
/// starts with `-` is another option, unless it is `-` alone.
fn next_value(args: &[String], index: &mut usize) -> Option<String> {
    let next = args.get(*index)?;
    if next.starts_with('-') && next != "-" {
        return None;
    }
    *index += 1;
    Some(next.clone())
}

/// Match a command's arguments the way clap does for what the expansion
/// supports. A subcommand takes every argument that follows it.
pub(crate) fn parse(spec: Arc<Command>, args: &[String]) -> Result<Matches, Stop> {
    let mut matches = Matches {
        spec: spec.clone(),
        values: BTreeMap::new(),
        flags: BTreeMap::new(),
        subcommand: None,
    };
    let mut places: Vec<&Arg> = spec
        .args
        .iter()
        .filter(|arg| arg.positional.is_some())
        .collect();
    places.sort_by_key(|arg| arg.positional);
    let mut filled = 0;
    let mut only_positional = false;
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        index += 1;
        if !only_positional {
            if arg == "--" {
                only_positional = true;
                continue;
            }
            if let Some(long) = arg.strip_prefix("--") {
                let (name, inline) = long
                    .split_once('=')
                    .map_or((long, None), |(name, value)| (name, Some(value)));
                match name {
                    "help" => return Err(Stop::Help(spec.clone())),
                    "version" if spec.version.is_some() => return Err(Stop::Version(spec.clone())),
                    _ => {}
                }
                let Some(argument) = spec
                    .args
                    .iter()
                    .find(|argument| argument.long.as_deref() == Some(name))
                else {
                    return Err(stopped(
                        &spec,
                        format!("error: unexpected argument '{arg}' found"),
                    ));
                };
                if argument.kind == Kind::Flag {
                    if let Some(inline) = inline {
                        return Err(stopped(
                            &spec,
                            format!(
                                "error: unexpected value '{inline}' for '--{name}' found; no more were expected"
                            ),
                        ));
                    }
                    if matches.flags.contains_key(&argument.id) {
                        return Err(repeated(&spec, argument));
                    }
                    matches.flags.insert(argument.id.clone(), true);
                    continue;
                }
                let value = match inline {
                    Some(value) => value.to_string(),
                    None => next_value(args, &mut index)
                        .ok_or_else(|| missing_value(argument, &spec))?,
                };
                store_value(&spec, &mut matches, argument, value)?;
                continue;
            }
            if arg.len() > 1 && arg.starts_with('-') {
                let letters: Vec<char> = arg[1..].chars().collect();
                let mut at = 0;
                while at < letters.len() {
                    let letter = letters[at];
                    match letter {
                        'h' => return Err(Stop::Help(spec.clone())),
                        'V' if spec.version.is_some() => return Err(Stop::Version(spec.clone())),
                        _ => {}
                    }
                    let Some(argument) = spec.args.iter().find(|argument| {
                        argument.short.as_deref() == Some(letter.encode_utf8(&mut [0u8; 4]))
                    }) else {
                        return Err(stopped(
                            &spec,
                            format!("error: unexpected argument '-{letter}' found"),
                        ));
                    };
                    if argument.kind == Kind::Flag {
                        if matches.flags.contains_key(&argument.id) {
                            return Err(repeated(&spec, argument));
                        }
                        matches.flags.insert(argument.id.clone(), true);
                        at += 1;
                        continue;
                    }
                    // The rest of the cluster is the value, with or without `=`.
                    let rest: String = letters[at + 1..].iter().collect();
                    let rest = rest.strip_prefix('=').unwrap_or(&rest);
                    let value = if rest.is_empty() {
                        next_value(args, &mut index)
                            .ok_or_else(|| missing_value(argument, &spec))?
                    } else {
                        rest.to_string()
                    };
                    store_value(&spec, &mut matches, argument, value)?;
                    break;
                }
                continue;
            }
            if let Some((position, subcommand)) =
                spec.subcommands.iter().enumerate().find(|(_, subcommand)| {
                    &subcommand.name == arg || subcommand.aliases.iter().any(|alias| alias == arg)
                })
            {
                let sub = parse(Arc::new(subcommand.clone()), &args[index..])?;
                matches.subcommand = Some((position, Subcommand::Nested(Box::new(sub))));
                break;
            }
            // clap adds `help` to a command that has subcommands. It prints
            // the help of that command, or of the subcommand whose path
            // follows it.
            if arg == "help" && !spec.subcommands.is_empty() {
                let mut target = spec.clone();
                while let Some(name) = args.get(index) {
                    let Some(found) = target.subcommands.iter().find(|subcommand| {
                        &subcommand.name == name
                            || subcommand.aliases.iter().any(|alias| alias == name)
                    }) else {
                        return Err(stopped(
                            &spec,
                            format!("error: unrecognized subcommand '{name}'"),
                        ));
                    };
                    target = Arc::new(found.clone());
                    index += 1;
                }
                return Err(Stop::Help(target));
            }
        }
        // A bare token, and every token after `--`, is a positional value.
        match positional_target(&places, filled) {
            Some(argument) => {
                store_value(&spec, &mut matches, argument, arg.clone())?;
            }
            None if only_positional || spec.subcommands.is_empty() => {
                return Err(stopped(
                    &spec,
                    format!("error: unexpected argument '{arg}' found"),
                ));
            }
            None => {
                return Err(stopped(
                    &spec,
                    format!("error: unrecognized subcommand '{arg}'"),
                ));
            }
        }
        filled += 1;
    }
    if spec.subcommand_required && matches.subcommand.is_none() {
        return Err(stopped(
            &spec,
            format!(
                "error: '{}' requires a subcommand but one was not provided",
                spec.name
            ),
        ));
    }
    let missing: Vec<&Arg> = spec
        .args
        .iter()
        .filter(|arg| arg.required && arg.kind != Kind::Flag && !matches.present(&arg.id))
        .collect();
    if let Some(first) = missing.first() {
        return Err(stopped(
            &spec,
            format!(
                "error: the following required arguments were not provided:\n  {}",
                spelling(first)
            ),
        ));
    }
    // A default is the value an argument takes when it was not given, so an
    // optional or a repeated argument shows it, as in clap.
    for argument in spec.args.iter().filter(|arg| arg.kind != Kind::Flag) {
        if let Some(default) = &argument.default
            && !matches.values.contains_key(&argument.id)
        {
            store_value(&spec, &mut matches, argument, default.clone())?;
        }
    }
    Ok(matches)
}

thread_local! {
    static MATCHES: RefCell<Vec<Option<Box<Matches>>>> = const { RefCell::new(Vec::new()) };
}

/// A JIT worker can read the test's arguments on a different thread.
#[cfg(test)]
static PROCESS_ARGUMENTS: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

/// Store a tree of matches as flat handles: the matched subcommand's matches
/// get a handle of their own.
fn store(matches: Matches) -> i64 {
    MATCHES.with(|slot| {
        let mut slot = slot.borrow_mut();
        store_in(matches, &mut slot)
    })
}

fn store_in(matches: Matches, slot: &mut Vec<Option<Box<Matches>>>) -> i64 {
    let subcommand = matches.subcommand.map(|(position, sub)| match sub {
        Subcommand::Nested(sub) => (position, Subcommand::Stored(store_in(*sub, &mut *slot))),
        stored => (position, stored),
    });
    let stored = Matches {
        subcommand,
        ..matches
    };
    let index = slot
        .iter()
        .position(|place| place.is_none())
        .unwrap_or(slot.len());
    if index == slot.len() {
        slot.push(Some(Box::new(stored)));
    } else {
        slot[index] = Some(Box::new(stored));
    }
    index as i64
}

/// Serialize overrides for the whole invocation, without locking out the reader.
#[cfg(test)]
pub(crate) fn with_process_arguments<T>(arguments: Vec<String>, run: impl FnOnce() -> T) -> T {
    static INVOCATION: std::sync::Mutex<()> = std::sync::Mutex::new(());
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            *PROCESS_ARGUMENTS.lock().unwrap() = None;
        }
    }

    let _invocation = INVOCATION.lock().unwrap_or_else(|err| err.into_inner());
    *PROCESS_ARGUMENTS.lock().unwrap() = Some(arguments);
    let _reset = Reset;
    run()
}

/// The process arguments, with the program's name first. An argument that is
/// not UTF-8 is refused, as clap refuses it.
pub(crate) fn process_arguments() -> Result<Vec<String>, NotUtf8> {
    #[cfg(test)]
    if let Some(arguments) = PROCESS_ARGUMENTS.lock().unwrap().clone() {
        return Ok(arguments);
    }
    std::env::args_os()
        .map(|argument| argument.into_string().map_err(|_| NotUtf8))
        .collect()
}

/// An argument of the process that is not UTF-8.
pub(crate) struct NotUtf8;

/// clap's refusal of an argument that is not UTF-8, with the usage of the
/// command whose description is `spec`.
pub(crate) fn invalid_utf8(spec: &str) -> String {
    let problem = "error: invalid UTF-8 was detected in one or more arguments";
    let Ok(command) = serde_json::from_str::<Command>(spec) else {
        return problem.into();
    };
    match stopped(&command, problem.into()) {
        Stop::Usage(message) => message,
        _ => problem.into(),
    }
}

/// Match a command's description against the process arguments. Returns a
/// handle to the matches, `-1` after help or version was printed, or `-2`
/// after a usage error was printed or the description was unreadable.
pub(crate) fn match_arguments(spec: &str, arguments: &[String]) -> i64 {
    let Ok(command) = serde_json::from_str::<Command>(spec) else {
        return -2;
    };
    let spec = Arc::new(command);
    match parse(spec.clone(), arguments.get(1..).unwrap_or(&[])) {
        Ok(matches) => store(matches),
        // clap prints help to the standard output and errors to the error
        // output.
        // Help was asked for this command or for one of its subcommands.
        Err(Stop::Help(spec)) => {
            print!("{}", help(&spec));
            -1
        }
        Err(Stop::Version(spec)) => {
            println!(
                "{} {}",
                spec.name,
                spec.version.as_deref().unwrap_or_default()
            );
            -1
        }
        Err(Stop::Usage(message)) => {
            eprintln!("{message}");
            -2
        }
    }
}

fn read<T>(matches: i64, id: &str, read: impl FnOnce(&Matches, &str) -> T) -> Option<T> {
    let index = usize::try_from(matches).ok()?;
    MATCHES.with(|slot| {
        slot.borrow()
            .get(index)
            .and_then(|matches| matches.as_ref())
            .map(|matches| read(matches, id))
    })
}

/// The first value of an argument, or its default.
pub(crate) fn value(matches: i64, id: &str) -> String {
    read(matches, id, |matches, id| matches.value(id)).unwrap_or_default()
}

/// One of several values of an argument.
pub(crate) fn value_at(matches: i64, id: &str, index: usize) -> String {
    read(matches, id, |matches, id| matches.at(id, index)).unwrap_or_default()
}

/// Whether an argument was given.
pub(crate) fn present(matches: i64, id: &str) -> bool {
    read(matches, id, |matches, id| matches.present(id)).unwrap_or(false)
}

/// Every value of an argument, in order.
pub(crate) fn values(matches: i64, id: &str) -> Vec<String> {
    let count = read(matches, id, |matches, id| matches.count(id)).unwrap_or(0);
    (0..count)
        .map(|index| read(matches, id, |matches, id| matches.at(id, index)).unwrap_or_default())
        .collect()
}

/// How many values an argument was given.
pub(crate) fn count(matches: i64, id: &str) -> usize {
    read(matches, id, |matches, id| matches.count(id)).unwrap_or(0)
}

/// Whether a flag was given, or is true by default.
pub(crate) fn flag(matches: i64, id: &str) -> bool {
    read(matches, id, |matches, id| matches.flag(id)).unwrap_or(false)
}

/// Which of an argument's accepted values was given, when it was.
pub(crate) fn enum_index(matches: i64, id: &str) -> Option<usize> {
    read(matches, id, |matches, id| matches.enum_index(id)).flatten()
}

/// The value of an argument's integer type, as the 64 bits the engine stores.
pub(crate) fn int(matches: i64, id: &str) -> i64 {
    read(matches, id, |matches, id| matches.int(id)).unwrap_or(0)
}

/// The bits of an `f64` equal to an argument's float value.
pub(crate) fn float_bits(matches: i64, id: &str) -> u64 {
    read(matches, id, |matches, id| matches.float_bits(id)).unwrap_or(0)
}

/// The 32 bits of an argument's `f32` value.
pub(crate) fn float32_bits(matches: i64, id: &str) -> u64 {
    read(matches, id, |matches, id| matches.float32_bits(id)).unwrap_or(0)
}

/// Which subcommand was matched, when one was.
pub(crate) fn subcommand(matches: i64) -> Option<usize> {
    read(matches, "", |matches, _| matches.subcommand()).flatten()
}

/// The handle of the matched subcommand's matches, when one was matched.
pub(crate) fn sub_matches(matches: i64) -> Option<i64> {
    read(matches, "", |matches, _| matches.sub_handle()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(json: &str) -> Arc<Command> {
        Arc::new(serde_json::from_str(json).unwrap())
    }

    fn sample() -> Arc<Command> {
        command(
            r#"{"name":"in","version":"1.0","about":"sample","args":[{"id":"path","long":"path","short":"p","kind":"value","required":true},{"id":"out","long":"out","kind":"optional"},{"id":"verbose","long":"verbose","kind":"flag"},{"id":"mode","long":"mode","kind":"enum","default":"fast","variants":["fast","slow"]},{"id":"many","long":"many","kind":"multiple"}],"subcommands":[{"name":"build","args":[{"id":"target","long":"target","kind":"value","default":"native"}]}],"subcommand_required":true}"#,
        )
    }

    fn words(arguments: &[&str]) -> Vec<String> {
        arguments
            .iter()
            .map(|argument| argument.to_string())
            .collect()
    }

    #[test]
    fn values_flags_defaults_and_subcommands_follow_clap() {
        let matches = parse(
            sample(),
            &words(&[
                "--path",
                "a.in",
                "--out=b.out",
                "--verbose",
                "--mode=slow",
                "--many",
                "x",
                "--many=y",
                "build",
                "--target",
                "jit",
            ]),
        )
        .unwrap();
        assert_eq!(matches.value("path"), "a.in");
        assert_eq!(matches.value("out"), "b.out");
        assert!(matches.flag("verbose"));
        assert_eq!(matches.enum_index("mode"), Some(1));
        assert_eq!(matches.count("many"), 2);
        assert_eq!(matches.at("many", 1), "y");
        assert_eq!(matches.subcommand(), Some(0));
        assert_eq!(
            matches.sub_matches().map(|sub| sub.value("target")),
            Some("jit".to_string())
        );
    }

    #[test]
    fn a_short_option_takes_a_joined_value_and_defaults_apply() {
        let matches = parse(sample(), &words(&["-pa.in", "build"])).unwrap();
        assert_eq!(matches.value("path"), "a.in");
        assert!(!matches.flag("verbose"));
        assert_eq!(matches.enum_index("mode"), Some(0));
        assert!(!matches.present("out"));
        assert_eq!(
            matches.sub_matches().map(|sub| sub.value("target")),
            Some("native".to_string())
        );
    }

    #[test]
    fn two_dashes_end_the_options() {
        let spec = command(
            r#"{"name":"in","args":[{"id":"rest","kind":"multiple","positional":0}],"subcommands":[]}"#,
        );
        let matches = parse(spec, &words(&["--", "--path", "-p"])).unwrap();
        assert_eq!(matches.count("rest"), 2);
        assert_eq!(matches.at("rest", 0), "--path");
    }

    #[test]
    fn a_usage_error_names_the_problem() {
        for (arguments, expected) in [
            (vec!["buld"], "unrecognized subcommand 'buld'"),
            (vec!["--path"], "a value is required for '--path <path>'"),
            (vec!["--other", "x"], "unexpected argument '--other' found"),
            (
                vec!["--path", "a.in", "build", "--target"],
                "a value is required for '--target <target>'",
            ),
            (
                vec![],
                "'in' requires a subcommand but one was not provided",
            ),
        ] {
            let Stop::Usage(message) = parse(sample(), &words(&arguments)).unwrap_err() else {
                panic!("expected a usage error for {arguments:?}");
            };
            assert!(message.contains(expected), "{message}");
            assert!(
                message.contains("For more information, try '--help'."),
                "{message}"
            );
        }
    }

    #[test]
    fn a_value_outside_an_enumerated_argument_is_a_usage_error() {
        for arguments in [
            vec!["--path", "a.in", "--mode=bogus", "build"],
            vec!["--path", "a.in", "--mode", "bogus", "build"],
            // The value is refused when it is read, before any later problem.
            vec!["--mode=bogus"],
        ] {
            let Stop::Usage(message) = parse(sample(), &words(&arguments)).unwrap_err() else {
                panic!("expected a usage error for {arguments:?}");
            };
            assert_eq!(
                message,
                "error: invalid value 'bogus' for '--mode <mode>'\n  [possible values: fast, slow]\n\nFor more information, try '--help'."
            );
        }
        let matches = parse(
            sample(),
            &words(&["--path", "a.in", "--mode=slow", "build"]),
        )
        .unwrap();
        assert_eq!(matches.enum_index("mode"), Some(1));
        // An optional enumerated argument and a positional one check their
        // values the same way.
        let spec = command(
            r#"{"name":"in","args":[{"id":"mode","long":"mode","kind":"optional","variants":["fast","slow"]},{"id":"other","kind":"enum","positional":0,"variants":["fast","slow"]}],"subcommands":[]}"#,
        );
        for (arguments, value, argument) in [
            (vec!["--mode", ""], "", "--mode <mode>"),
            (vec!["--mode=bogus"], "bogus", "--mode <mode>"),
            (vec!["--mode=slow", "bogus"], "bogus", "<other>"),
        ] {
            let Stop::Usage(message) = parse(spec.clone(), &words(&arguments)).unwrap_err() else {
                panic!("expected a usage error for {arguments:?}");
            };
            assert!(
                message.starts_with(&format!("error: invalid value '{value}' for '{argument}'")),
                "{arguments:?}: {message}"
            );
        }
    }

    #[test]
    fn an_option_that_takes_one_value_is_not_given_twice() {
        for (arguments, expected) in [
            (
                vec!["--path", "a.in", "--path=b.in", "build"],
                "the argument '--path <path>' cannot be used multiple times",
            ),
            (
                vec!["--path", "a.in", "--verbose", "--verbose", "build"],
                "the argument '--verbose' cannot be used multiple times",
            ),
        ] {
            let Stop::Usage(message) = parse(sample(), &words(&arguments)).unwrap_err() else {
                panic!("expected a usage error for {arguments:?}");
            };
            assert!(message.contains(expected), "{arguments:?}: {message}");
        }
        // An argument that takes several values is given more than once.
        let matches = parse(
            sample(),
            &words(&["--path", "a.in", "--many", "x", "--many=y", "build"]),
        )
        .unwrap();
        assert_eq!(matches.count("many"), 2);
    }

    #[test]
    fn an_option_needs_its_value_even_when_the_field_is_optional() {
        // A token that starts with `-` is another option, so it is not the
        // value of the option before it.
        let arguments = vec!["--path", "a.in", "--out", "--verbose", "build"];
        let Stop::Usage(message) = parse(sample(), &words(&arguments)).unwrap_err() else {
            panic!("expected a usage error for {arguments:?}");
        };
        assert!(
            message.contains("a value is required for '--out <out>'"),
            "{arguments:?}: {message}"
        );
        // An empty value that was written out is a value.
        let matches = parse(sample(), &words(&["--path", "a.in", "--out=", "build"])).unwrap();
        assert_eq!(matches.value("out"), "");
    }

    #[test]
    fn a_positional_takes_a_bare_token_before_a_subcommand_is_required() {
        let spec = command(
            r#"{"name":"in","args":[{"id":"input","kind":"value","positional":0}],"subcommands":[{"name":"run","args":[],"subcommands":[],"subcommand_required":false}],"subcommand_required":true}"#,
        );
        let matches = parse(spec.clone(), &words(&["a.txt", "run"])).unwrap();
        assert_eq!(matches.value("input"), "a.txt");
        assert_eq!(matches.subcommand(), Some(0));
        // A second bare token is not a positional value and not a subcommand.
        let Stop::Usage(message) = parse(spec, &words(&["a.txt", "b.txt"])).unwrap_err() else {
            panic!("expected a usage error for a second bare token");
        };
        assert!(
            message.contains("unrecognized subcommand 'b.txt'"),
            "{message}"
        );
    }

    #[test]
    fn a_default_is_a_value_an_optional_or_repeated_argument_shows() {
        let spec = command(
            r#"{"name":"in","args":[{"id":"out","long":"out","kind":"optional","default":"fallback"},{"id":"many","long":"many","kind":"multiple","default":"first"},{"id":"chosen","long":"chosen","kind":"enum","default":"fast","variants":["fast","slow"]}],"subcommands":[]}"#,
        );
        let matches = parse(spec.clone(), &[]).unwrap();
        assert!(matches.present("out"));
        assert_eq!(matches.value("out"), "fallback");
        assert_eq!(matches.count("many"), 1);
        assert_eq!(matches.value("many"), "first");
        assert_eq!(matches.enum_index("chosen"), Some(0));
        // A value that was given is kept ahead of the default.
        let matches = parse(spec, &words(&["--out", "given", "--many", "a", "--many=b"])).unwrap();
        assert_eq!(matches.value("out"), "given");
        assert_eq!(matches.count("many"), 2);
    }

    #[test]
    fn help_is_printed_for_the_command_that_was_asked() {
        let Stop::Help(help) = parse(sample(), &words(&["build", "--help"])).unwrap_err() else {
            panic!("expected help for the subcommand");
        };
        assert_eq!(help.name, "build");
        // clap's own `help` command prints the help of the command it names.
        let Stop::Help(help) = parse(sample(), &words(&["help"])).unwrap_err() else {
            panic!("expected help for the command");
        };
        assert_eq!(help.name, "in");
        let Stop::Help(help) = parse(sample(), &words(&["help", "build"])).unwrap_err() else {
            panic!("expected help for the named subcommand");
        };
        assert_eq!(help.name, "build");
        let Stop::Usage(message) = parse(sample(), &words(&["help", "nope"])).unwrap_err() else {
            panic!("expected a usage error for a name that is no subcommand");
        };
        assert!(
            message.contains("unrecognized subcommand 'nope'"),
            "{message}"
        );
    }

    #[test]
    fn an_integer_is_read_as_its_type_and_text_outside_it_is_a_usage_error() {
        let spec = command(
            r#"{"name":"in","args":[{"id":"count","long":"count","kind":"value","integer":"u8"},{"id":"wide","long":"wide","kind":"value","integer":"u64"}],"subcommands":[]}"#,
        );
        for (arguments, expected) in [
            (
                vec!["--count=abc", "--wide=1"],
                "error: invalid value 'abc' for '--count <count>': invalid digit found in string",
            ),
            (
                vec!["--count=300", "--wide=1"],
                "error: invalid value '300' for '--count <count>': number too large to fit in target type",
            ),
            (
                vec!["--count=1", "--wide=-1"],
                "error: invalid value '-1' for '--wide <wide>': invalid digit found in string",
            ),
        ] {
            let Stop::Usage(message) = parse(spec.clone(), &words(&arguments)).unwrap_err() else {
                panic!("expected a usage error for {arguments:?}");
            };
            assert!(message.starts_with(expected), "{arguments:?}: {message}");
        }
        // A value wider than an i64 keeps its bits.
        let matches = parse(
            spec,
            &words(&["--count=200", "--wide=18446744073709551615"]),
        )
        .unwrap();
        assert_eq!(matches.int("count"), 200);
        assert_eq!(matches.int("wide"), -1);
    }

    #[test]
    fn help_describes_positional_arguments() {
        let spec = command(
            r#"{"name":"in","about":"sample","args":[{"id":"input","kind":"value","positional":0,"value_name":"INPUT","help":"File to compile"},{"id":"extra","kind":"multiple","positional":1,"value_name":"EXTRA"}],"subcommands":[]}"#,
        );
        let text = help(&spec);
        let lines: Vec<&str> = text.lines().collect();
        let at = lines
            .iter()
            .position(|line| *line == "Arguments:")
            .unwrap_or_else(|| panic!("{text}"));
        assert!(lines[at + 1].starts_with("  <INPUT> "), "{}", lines[at + 1]);
        assert!(lines[at + 1].ends_with("File to compile"));
        assert!(
            lines[at + 2].starts_with("  [EXTRA]..."),
            "{}",
            lines[at + 2]
        );
        assert_eq!(lines[at + 3], "");
        assert_eq!(lines[at + 4], "Options:");
    }

    #[test]
    fn an_argument_that_is_not_utf8_is_a_usage_error() {
        let text = invalid_utf8(r#"{"name":"sample","args":[],"subcommands":[]}"#);
        assert!(
            text.starts_with(
                "error: invalid UTF-8 was detected in one or more arguments\n\nUsage: sample\n\nFor more information, try '--help'."
            ),
            "{text}"
        );
        // A description that cannot be read still names the problem.
        assert_eq!(
            invalid_utf8("not a description"),
            "error: invalid UTF-8 was detected in one or more arguments"
        );
    }

    #[test]
    fn text_that_is_not_the_arguments_float_is_a_usage_error() {
        let spec = command(
            r#"{"name":"in","args":[{"id":"width","long":"width","kind":"value","default":"390.0","float":32},{"id":"scale","long":"scale","kind":"value","float":64}],"subcommands":[]}"#,
        );
        let Stop::Usage(message) =
            parse(spec.clone(), &words(&["--width=abc", "--scale=2"])).unwrap_err()
        else {
            panic!("expected a usage error for a width that is not a float");
        };
        assert_eq!(
            message,
            "error: invalid value 'abc' for '--width <width>': invalid float literal\n\nFor more information, try '--help'."
        );
        let matches = parse(spec, &words(&["--width=100.5", "--scale=1e3"])).unwrap();
        assert_eq!(matches.float32_bits("width"), u64::from(100.5f32.to_bits()));
        assert_eq!(matches.float_bits("width"), f64::from(100.5f32).to_bits());
        assert_eq!(matches.float_bits("scale"), 1000.0f64.to_bits());
        // A default is read like a value that was given.
        let spec = command(
            r#"{"name":"in","args":[{"id":"width","long":"width","kind":"value","default":"390.0","float":32}],"subcommands":[]}"#,
        );
        let matches = parse(spec, &[]).unwrap();
        assert_eq!(matches.float32_bits("width"), u64::from(390.0f32.to_bits()));
    }

    #[test]
    fn help_follows_claps_layout() {
        let text = help(&sample());
        assert!(
            text.starts_with("sample\n\nUsage: in [OPTIONS] --path <path> <COMMAND>\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "Commands:
  build  
"
            ),
            "{text}"
        );
        assert!(text.contains("  -p, --path <path>"), "{text}");
        assert!(text.contains("      --mode <mode>"), "{text}");
        assert!(text.contains("[default: fast]"), "{text}");
        assert!(
            text.ends_with("  -V, --version      Print version\n"),
            "{text}"
        );
    }
}
