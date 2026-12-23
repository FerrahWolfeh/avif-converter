//! Named sets of encoding options, from the user's config file:
//!
//! ```toml
//! [presets.phone]
//! quality = 60
//! grid = "auto"
//! ```
//!
//! Keys are the long option names. Options that delete or write over files
//! can't be in a preset: those have to be typed.

use std::path::{Path, PathBuf};

use clap::parser::ValueSource;
use clap::{ArgMatches, Args, Command, FromArgMatches};
use color_eyre::eyre::{bail, eyre, Result};
use toml::{Table, Value};

use super::EncodeArgs;

const KEYS: [&str; 8] = [
    "quality",
    "speed",
    "bit-depth",
    "grid",
    "name-type",
    "remove-alpha",
    "threads",
    "priority",
];

fn config_path() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(Path::new(&std::env::var_os("HOME")?).join(".config")))?;
    Some(dir.join("avif-converter/config.toml"))
}

/// Fills in what `--preset` names, if given. `matches` tells which options
/// were typed: those win.
pub fn apply(args: &mut EncodeArgs, matches: &ArgMatches) -> Result<()> {
    let Some(name) = args.preset.clone() else {
        return Ok(());
    };
    let path = config_path().ok_or_else(|| eyre!("--preset: no HOME to find the config in"))?;
    let config = std::fs::read_to_string(&path)
        .map_err(|e| eyre!("--preset reads {}: {e}", path.display()))?;
    merge(args, matches, &config, &name).map_err(|e| eyre!("{}: {e}", path.display()))
}

fn merge(args: &mut EncodeArgs, typed: &ArgMatches, config: &str, name: &str) -> Result<()> {
    let config: Table = config.parse()?;
    let empty = Table::new();
    let presets = match config.get("presets") {
        Some(Value::Table(presets)) => presets,
        Some(_) => bail!("`presets` must be a table"),
        None => &empty,
    };
    let Some(preset) = presets.get(name) else {
        let names: Vec<_> = presets.keys().map(String::as_str).collect();
        bail!("no preset `{name}` (there are: {})", names.join(", "));
    };
    let Value::Table(preset) = preset else {
        bail!("preset `{name}` must be a table");
    };

    // Through clap, for the same checks as on the command line.
    let mut flags = Vec::new();
    for (key, value) in preset {
        if !KEYS.contains(&key.as_str()) {
            bail!("preset `{name}`: `{key}` isn't one of {}", KEYS.join(", "));
        }
        match value {
            Value::Boolean(true) => flags.push(format!("--{key}")),
            Value::Boolean(false) => {}
            Value::Integer(n) => flags.push(format!("--{key}={n}")),
            Value::String(s) => flags.push(format!("--{key}={s}")),
            _ => bail!("preset `{name}`: `{key}` must be a number, text or true/false"),
        }
    }
    let set = EncodeArgs::augment_args(Command::new("preset").no_binary_name(true))
        .try_get_matches_from(flags)
        .map_err(|e| {
            let text = e.to_string();
            let line = text.lines().next().unwrap_or_default();
            eyre!("preset `{name}`: {}", line.trim_start_matches("error: "))
        })?;
    let from = EncodeArgs::from_arg_matches(&set)?;

    let given =
        |matches: &ArgMatches, id| matches.value_source(id) == Some(ValueSource::CommandLine);
    macro_rules! take {
        ($($field:ident),*) => {
            $(if given(&set, stringify!($field)) && !given(typed, stringify!($field)) {
                args.$field = from.$field;
            })*
        };
    }
    take!(
        quality,
        speed,
        bit_depth,
        grid,
        name_type,
        remove_alpha,
        threads,
        priority
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
        [presets.phone]
        quality = 60
        speed = 6
        bit-depth = 8
        grid = "1024"
        name-type = "md5"
        remove-alpha = true
        threads = 3
        priority = "min"
        [presets.bad]
        quality = 200
        [presets.deletes]
        replace = true
    "#;

    fn run(typed: &[&str], name: &str) -> Result<EncodeArgs> {
        let matches = EncodeArgs::augment_args(Command::new("x").no_binary_name(true))
            .try_get_matches_from(typed)
            .unwrap();
        let mut args = EncodeArgs::from_arg_matches(&matches).unwrap();
        merge(&mut args, &matches, CONFIG, name)?;
        Ok(args)
    }

    #[test]
    fn every_key_applies_and_typed_options_win() {
        use crate::encoders::avif::encode::GridMode;
        let a = run(&[], "phone").unwrap();
        assert_eq!((a.quality, a.speed, a.bit_depth), (60, 6, 8));
        assert_eq!((a.grid, a.threads), (GridMode::MaxTile(1024), 3));
        assert!(a.remove_alpha && matches!(a.name_type, crate::name_fun::Name::MD5));
        assert_eq!(a.priority, crate::cli::ThreadNice::Min);
        // Typed, even at its default value.
        assert_eq!(run(&["-q", "70"], "phone").unwrap().quality, 70);
    }

    #[test]
    fn bad_presets_are_explained() {
        let error = |name| run(&[], name).unwrap_err().to_string();
        assert!(error("nope").contains("bad, deletes, phone"));
        assert!(error("bad").contains("200"));
        assert!(error("deletes").contains("`replace`"));
    }
}
