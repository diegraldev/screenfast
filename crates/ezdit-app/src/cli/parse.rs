//! Hand-rolled argument parsing for the headless CLI (no new dependencies).

use std::collections::{HashMap, HashSet};

/// Flags that never take a value; `--json` is also extracted globally.
pub(crate) const BOOL_FLAGS: &[&str] = &[
    "json",
    "yes",
    "no-place",
    "captions-srt",
    "help",
    "audio",
    "video",
    "place",
];

/// CLI errors with deterministic process exit codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CliError {
    /// Usage problem (missing/invalid argument): exit 2.
    Usage(String),
    /// Runtime problem (missing project, IO, encode): exit 1.
    Error(String),
}

impl CliError {
    /// Process exit code for this error.
    #[must_use]
    pub(crate) fn exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) => 2,
            Self::Error(_) => 1,
        }
    }

    /// Short machine code for `--json` error envelopes.
    #[must_use]
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Usage(_) => "usage",
            Self::Error(_) => "error",
        }
    }

    /// Human-readable message.
    #[must_use]
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Usage(message) | Self::Error(message) => message,
        }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for CliError {}

/// Shorthand constructors used across the CLI modules.
pub(crate) fn usage(message: impl Into<String>) -> CliError {
    CliError::Usage(message.into())
}

/// Runtime-error constructor.
pub(crate) fn error(message: impl Into<String>) -> CliError {
    CliError::Error(message.into())
}

/// Parsed arguments for one command invocation.
#[derive(Clone, Debug, Default)]
pub(crate) struct Args {
    /// Positional arguments, in order.
    pub(crate) positionals: Vec<String>,
    /// `--flag value` / `--flag=value` pairs.
    pub(crate) flags: HashMap<String, String>,
    /// Bare boolean flags.
    pub(crate) bools: HashSet<String>,
}

impl Args {
    /// Parses `tokens` (already stripped of globals and subcommand words).
    pub(crate) fn parse(tokens: &[String]) -> Result<Self, CliError> {
        let mut args = Args::default();
        let mut index = 0_usize;
        let mut positional_only = false;
        while index < tokens.len() {
            let token = &tokens[index];
            if positional_only {
                args.positionals.push(token.clone());
                index += 1;
                continue;
            }
            if token == "--" {
                positional_only = true;
                index += 1;
                continue;
            }
            if let Some(long) = token.strip_prefix("--") {
                if long.is_empty() {
                    positional_only = true;
                    index += 1;
                    continue;
                }
                let (name, inline_value) = match long.split_once('=') {
                    Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
                    None => (long.to_owned(), None),
                };
                if BOOL_FLAGS.contains(&name.as_str()) {
                    if inline_value.is_some() {
                        return Err(usage(format!(
                            "--{name} does not take a value; run `screenfast --help` for usage"
                        )));
                    }
                    args.bools.insert(name);
                    index += 1;
                    continue;
                }
                let value = match inline_value {
                    Some(value) => {
                        index += 1;
                        value
                    }
                    None => {
                        let next = tokens.get(index + 1).ok_or_else(|| {
                            usage(format!(
                                "--{name} needs a value; run `screenfast --help` for usage"
                            ))
                        })?;
                        if next.starts_with("--") {
                            return Err(usage(format!(
                                "--{name} needs a value; run `screenfast --help` for usage"
                            )));
                        }
                        index += 2;
                        next.clone()
                    }
                };
                args.flags.insert(name, value);
                continue;
            }
            if token.starts_with('-') && token.len() > 1 && token != "-" {
                // Negative numbers (e.g. --start -1) reach us as values only, so any
                // free-standing short flag here is either help/version (handled by the
                // global scan) or a mistake. Keep `-1.5`-style numbers as positionals
                // for robustness instead of erroring.
                let is_number = token[1..]
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_digit());
                if is_number {
                    args.positionals.push(token.clone());
                    index += 1;
                    continue;
                }
                return Err(usage(format!(
                    "unknown flag {token}; run `screenfast --help` for usage"
                )));
            }
            args.positionals.push(token.clone());
            index += 1;
        }
        Ok(args)
    }

    /// Returns the value of `--name`, if present.
    #[must_use]
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.flags.get(name).map(String::as_str)
    }

    /// Returns true when `--name` was given.
    #[must_use]
    pub(crate) fn has(&self, name: &str) -> bool {
        self.bools.contains(name) || self.flags.contains_key(name)
    }

    /// Requires at least `count` positionals.
    pub(crate) fn require_positionals(&self, count: usize, what: &str) -> Result<(), CliError> {
        if self.positionals.len() < count {
            return Err(usage(format!(
                "{what} is required; run `screenfast --help` for usage"
            )));
        }
        Ok(())
    }
}

/// Parses `--flag` as `f64`, producing a usage error on garbage.
pub(crate) fn opt_f64(args: &Args, name: &str) -> Result<Option<f64>, CliError> {
    match args.get(name) {
        Some(raw) => parse_f64(name, raw).map(Some),
        None => Ok(None),
    }
}

/// Parses a required `--flag` as `f64`.
pub(crate) fn req_f64(args: &Args, name: &str) -> Result<f64, CliError> {
    let raw = args.get(name).ok_or_else(|| {
        usage(format!(
            "--{name} is required; run `screenfast --help` for usage"
        ))
    })?;
    parse_f64(name, raw)
}

/// Parses `--flag` as `u32`.
pub(crate) fn opt_u32(args: &Args, name: &str) -> Result<Option<u32>, CliError> {
    match args.get(name) {
        Some(raw) => raw
            .trim()
            .parse::<u32>()
            .map(Some)
            .map_err(|_| usage(format!("--{name} must be a whole number, got `{raw}`"))),
        None => Ok(None),
    }
}

/// Parses `--flag` as a boolean (`true|false|yes|no|1|0|on|off`).
pub(crate) fn opt_bool(args: &Args, name: &str) -> Result<Option<bool>, CliError> {
    match args.get(name) {
        Some(raw) => parse_bool(name, raw).map(Some),
        None => Ok(None),
    }
}

fn parse_f64(name: &str, raw: &str) -> Result<f64, CliError> {
    let value: f64 = raw
        .trim()
        .parse()
        .map_err(|_| usage(format!("--{name} must be a number, got `{raw}`")))?;
    if !value.is_finite() {
        return Err(usage(format!(
            "--{name} must be a finite number, got `{raw}`"
        )));
    }
    Ok(value)
}

fn parse_bool(name: &str, raw: &str) -> Result<bool, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" | "on" => Ok(true),
        "false" | "no" | "0" | "off" => Ok(false),
        _ => Err(usage(format!(
            "--{name} must be true or false, got `{raw}`"
        ))),
    }
}

/// Validates that a seconds value is non-negative.
pub(crate) fn non_negative(name: &str, value: f64) -> Result<f64, CliError> {
    if value < 0.0 {
        return Err(usage(format!("--{name} must be >= 0, got {value}")));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn parses_flags_values_bools_and_positionals() {
        let args = Args::parse(&tokens(&[
            "move", "c1", "--start", "1.5", "--json", "--at=2",
        ]))
        .unwrap();
        assert_eq!(args.positionals.first().map(String::as_str), Some("move"));
        assert_eq!(args.get("start"), Some("1.5"));
        assert_eq!(args.get("at"), Some("2"));
        assert!(args.has("json"));
    }

    #[test]
    fn missing_flag_value_is_a_usage_error() {
        let error = Args::parse(&tokens(&["--start"])).unwrap_err();
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn bool_flags_reject_values_and_numbers_stay_positional() {
        assert!(Args::parse(&tokens(&["--yes=true"])).is_err());
        let args = Args::parse(&tokens(&["-1.5"])).unwrap();
        assert_eq!(args.positionals.first().map(String::as_str), Some("-1.5"));
    }

    #[test]
    fn numeric_helpers_report_usage() {
        let args = Args::parse(&tokens(&["--start", "abc", "--mute", "maybe"])).unwrap();
        assert_eq!(opt_f64(&args, "start").unwrap_err().exit_code(), 2);
        assert_eq!(opt_bool(&args, "mute").unwrap_err().exit_code(), 2);
        assert_eq!(req_f64(&args, "missing").unwrap_err().exit_code(), 2);
    }
}
