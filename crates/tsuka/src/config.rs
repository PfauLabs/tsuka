use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;

use tsuka::{Profile, RULES, rule};

pub(crate) const CONFIG_FILE: &str = "tsuka.toml";

/// `tsuka.toml` in the project directory. An unknown key, profile or rule is an error, never a silent default.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) profile: Option<String>,
    pub(crate) only: Option<Vec<String>>,
    pub(crate) ignore: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) exclude_paths: Vec<String>,
    #[serde(default)]
    pub(crate) rules: BTreeMap<String, RuleConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuleConfig {
    pub(crate) enabled: bool,
}

/// What the command line asks for; `None` leaves the choice to the config file.
#[derive(Debug, Default)]
pub(crate) struct Selection {
    pub(crate) profile: Option<String>,
    pub(crate) only: Option<Vec<String>>,
    pub(crate) ignore: Option<Vec<String>>,
}

impl Config {
    pub(crate) fn load(root: &Path) -> Result<Config, String> {
        let path = root.join(CONFIG_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        let config: Config = toml::from_str(&text).map_err(|error| format!("{CONFIG_FILE}: {error}"))?;
        for name in config.only.iter().chain(&config.ignore).flatten().chain(config.rules.keys()) {
            known_rule(name).map_err(|error| format!("{CONFIG_FILE}: {error}"))?;
        }
        if let Some(profile) = &config.profile {
            parse_profile(profile).map_err(|error| format!("{CONFIG_FILE}: {error}"))?;
        }
        Ok(config)
    }

    /// The rules to run. The command line wins: `--profile` sets the config's `only` aside, and `--only` its
    /// `ignore`. `[rules.<rule>] enabled` adjusts a profile, not an `only` list.
    pub(crate) fn select(&self, cli: &Selection) -> Result<BTreeSet<&'static str>, String> {
        let profiles = match cli.profile.as_ref().or(self.profile.as_ref()) {
            Some(name) => parse_profile(name)?,
            None => Profile::DEFAULT.to_vec(),
        };
        let only = cli.only.as_ref().or(self.only.as_ref().filter(|_| cli.profile.is_none()));
        let ignore = cli.ignore.as_ref().or(self.ignore.as_ref().filter(|_| cli.only.is_none()));
        let mut rules = if let Some(only) = only {
            // An empty list (`--only ""` from an unset variable) would otherwise check nothing and report success.
            if only.is_empty() {
                return Err("`only` names no rule".to_owned());
            }
            only.iter().map(|name| known_rule(name)).collect::<Result<_, _>>()?
        } else {
            let mut rules = expand_profiles(&profiles);
            for (name, config) in &self.rules {
                let name = known_rule(name)?;
                if config.enabled {
                    rules.insert(name);
                } else {
                    rules.remove(name);
                }
            }
            rules
        };
        for name in ignore.into_iter().flatten() {
            rules.remove(known_rule(name)?);
        }
        Ok(rules)
    }
}

fn known_rule(name: &str) -> Result<&'static str, String> {
    rule(name).map(|rule| rule.name).ok_or_else(|| {
        let names: Vec<&str> = RULES.iter().map(|rule| rule.name).collect();
        format!("unknown rule `{name}`; rules are {}", names.join(", "))
    })
}

/// The profiles that `name` stands for.
fn parse_profile(name: &str) -> Result<Vec<Profile>, String> {
    match name {
        "all" => Ok(Profile::ALL.to_vec()),
        _ => Profile::ALL.into_iter().find(|profile| profile.name() == name).map(|profile| vec![profile]).ok_or_else(
            || {
                let names: Vec<&str> = Profile::ALL.iter().map(|profile| profile.name()).collect();
                format!("unknown profile `{name}`; profiles are {} and all", names.join(", "))
            },
        ),
    }
}

fn expand_profiles(profiles: &[Profile]) -> BTreeSet<&'static str> {
    RULES.iter().filter(|rule| profiles.contains(&rule.profile)).map(|rule| rule.name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_wins_over_the_file() {
        let config: Config =
            toml::from_str("profile = \"slop\"\nignore = [\"semantic-clone\"]\n[rules.module-cycle]\nenabled = true\n")
                .unwrap();
        let selected = config.select(&Selection::default()).unwrap();
        assert_eq!(selected.into_iter().collect::<Vec<_>>(), ["module-cycle", "overwide-contract", "time-in-test"]);
        let only = Selection { only: Some(vec!["pass-through".into()]), ..Selection::default() };
        assert_eq!(config.select(&only).unwrap().into_iter().collect::<Vec<_>>(), ["pass-through"]);
        assert!(toml::from_str::<Config>("profiles = \"slop\"").is_err());
    }

    #[test]
    fn optional_rules_run_only_when_named() {
        let selected = |text: &str| toml::from_str::<Config>(text).unwrap().select(&Selection::default()).unwrap();
        assert!(!selected("").contains("pass-through"));
        assert!(selected("").contains("module-cycle"));
        let enabled = selected("[rules.pass-through]\nenabled = true\n");
        assert!(enabled.contains("pass-through") && enabled.contains("module-cycle"));
        assert!(!enabled.contains("undistinguished-error"));
        assert_eq!(selected("profile = \"all\"").len(), RULES.len());
    }

    #[test]
    fn empty_only_list_is_an_error() {
        let empty = Selection { only: Some(Vec::new()), ..Selection::default() };
        assert!(Config::default().select(&empty).is_err());
        let config: Config = toml::from_str("only = []").unwrap();
        assert!(config.select(&Selection::default()).is_err());
    }
}
