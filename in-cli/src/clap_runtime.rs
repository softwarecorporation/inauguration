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
    Help,
    Version,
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

/// Store a value an argument was given. A value outside those an enumerated
/// argument accepts, or text that is not the argument's float, stops matching
/// with a usage error, as it does in clap.
fn store_value(matches: &mut Matches, argument: &Arg, value: String) -> Result<(), Stop> {
    if !argument.variants.is_empty() && !argument.variants.contains(&value) {
        return Err(invalid_value(
            argument,
            &value,
            &format!("\n  [possible values: {}]", argument.variants.join(", ")),
        ));
    }
    if let Some(width) = argument.float {
        let parsed = match width {
            32 => value.parse::<f32>().map(|_| ()),
            _ => value.parse::<f64>().map(|_| ()),
        };
        if let Err(reason) = parsed {
            return Err(invalid_value(argument, &value, &format!(": {reason}")));
        }
    }
    matches
        .values
        .entry(argument.id.clone())
        .or_default()
        .push(value);
    Ok(())
}

/// clap's refusal of a value for an argument, followed by `detail` and the
/// help hint. `detail` starts with a newline or a colon.
fn invalid_value(argument: &Arg, value: &str, detail: &str) -> Stop {
    Stop::Usage(format!(
        "error: invalid value '{value}' for '{}'{detail}\n\nFor more information, try '--help'.",
        spelling(argument)
    ))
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
    text.push_str("\nOptions:\n");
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
            let mut help = arg.help.clone().unwrap_or_default();
            if arg.kind == Kind::Enum {
                help.push_str(&format!(" [possible values: {}]", arg.variants.join(", ")));
            }
            if let Some(default) = &arg.default {
                help.push_str(&format!(" [default: {default}]"));
            }
            (spelling, help)
        })
        .collect();
    lines.push(("-h, --help".into(), "Print help".into()));
    if spec.version.is_some() {
        lines.push(("-V, --version".into(), "Print version".into()));
    }
    let width = lines
        .iter()
        .map(|(spelling, _)| spelling.len())
        .max()
        .unwrap_or(0);
    for (spelling, help) in lines {
        text.push_str(&format!("  {spelling:<width$}  {help}\n"));
    }
    text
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
    let mut positionals = Vec::new();
    let mut only_positional = false;
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        index += 1;
        if only_positional {
            positionals.push(arg.clone());
            continue;
        }
        if arg == "--" {
            only_positional = true;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = long
                .split_once('=')
                .map_or((long, None), |(name, value)| (name, Some(value)));
            match name {
                "help" => return Err(Stop::Help),
                "version" if spec.version.is_some() => return Err(Stop::Version),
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
                matches.flags.insert(argument.id.clone(), true);
                continue;
            }
            // clap lets an optional argument stand alone with an empty value.
            let alone = argument.kind == Kind::Optional
                && args.get(index).is_none_or(|next| next.starts_with('-'));
            let value = match inline {
                Some(value) => value.to_string(),
                None if alone => String::new(),
                None => match args.get(index) {
                    Some(next) => {
                        index += 1;
                        next.clone()
                    }
                    None => return Err(missing_value(argument, &spec)),
                },
            };
            store_value(&mut matches, argument, value)?;
            continue;
        }
        if arg.len() > 1 && arg.starts_with('-') {
            let letters: Vec<char> = arg[1..].chars().collect();
            let mut at = 0;
            while at < letters.len() {
                let letter = letters[at];
                match letter {
                    'h' => return Err(Stop::Help),
                    'V' if spec.version.is_some() => return Err(Stop::Version),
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
                    matches.flags.insert(argument.id.clone(), true);
                    at += 1;
                    continue;
                }
                // The rest of the cluster is the value, with or without `=`.
                let rest: String = letters[at + 1..].iter().collect();
                let rest = rest.strip_prefix('=').unwrap_or(&rest);
                let value = if rest.is_empty() {
                    match args.get(index) {
                        Some(next) => {
                            index += 1;
                            next.clone()
                        }
                        None => return Err(missing_value(argument, &spec)),
                    }
                } else {
                    rest.to_string()
                };
                store_value(&mut matches, argument, value)?;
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
        if !spec.subcommands.is_empty() {
            return Err(stopped(
                &spec,
                format!("error: unrecognized subcommand '{arg}'"),
            ));
        }
        positionals.push(arg.clone());
    }
    let mut places: Vec<&Arg> = spec
        .args
        .iter()
        .filter(|arg| arg.positional.is_some())
        .collect();
    places.sort_by_key(|arg| arg.positional);
    for (place, value) in positionals.into_iter().enumerate() {
        let target = places.get(place).or_else(|| {
            places
                .last()
                .filter(|argument| argument.kind == Kind::Multiple)
        });
        let Some(argument) = target else {
            return Err(stopped(
                &spec,
                format!("error: unexpected argument '{value}' found"),
            ));
        };
        store_value(&mut matches, argument, value)?;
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
    Ok(matches)
}

thread_local! {
    static MATCHES: RefCell<Vec<Option<Box<Matches>>>> = const { RefCell::new(Vec::new()) };
}

/// Process arguments substituted for the real ones by a test. The JIT may
/// execute on another thread, so this is process-wide; one test uses it.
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

/// Replace the process arguments for the rest of the calling test.
#[cfg(test)]
pub(crate) fn set_process_arguments(arguments: Option<Vec<String>>) {
    *PROCESS_ARGUMENTS.lock().unwrap() = arguments;
}

/// The process arguments, with the program's name first.
pub(crate) fn process_arguments() -> Vec<String> {
    #[cfg(test)]
    if let Some(arguments) = PROCESS_ARGUMENTS.lock().unwrap().clone() {
        return arguments;
    }
    std::env::args().collect()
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
        Err(Stop::Help) => {
            print!("{}", help(&spec));
            -1
        }
        Err(Stop::Version) => {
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
