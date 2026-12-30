use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, Value};

pub(crate) enum Choice<'a> {
    Default(&'a str, Option<&'a str>),
    Backup(&'a str),
    Automatic(bool),
    Delegate(&'a str),
    Effort(&'a str, &'a str),
    Output(&'a str, u32),
    ToolDisplay(super::ToolDisplay),
    Reading(super::Reading),
    Keys(&'a std::collections::BTreeMap<String, String>),
    SummaryDisplay(super::SummaryDisplay),
    Compaction(Option<&'a str>, Option<&'a super::compaction::Policy>),
}

pub(super) fn profile_path(path: &Path, profile: &str) -> PathBuf {
    path.with_file_name("profiles")
        .join(format!("{profile}.toml"))
}

pub(crate) fn active_path(path: &Path) -> PathBuf {
    std::env::var("KAZI_PROFILE")
        .map(|name| profile_path(path, &name))
        .unwrap_or_else(|_| path.to_owned())
}

fn replace(item: &mut Item, mut value: Value) {
    if let Some(old) = item.as_value() {
        *value.decor_mut() = old.decor().clone();
    }
    *item = Item::Value(value);
}

fn ensure_ui(doc: &mut DocumentMut) -> io::Result<()> {
    if doc.get("ui").is_none() {
        doc["ui"] = Item::Table(toml_edit::Table::new());
    } else if !doc["ui"].is_table_like() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Expected a [ui] table",
        ));
    }
    Ok(())
}

fn set_ui(doc: &mut DocumentMut, key: &str, value: &str) -> io::Result<()> {
    ensure_ui(doc)?;
    replace(&mut doc["ui"][key], value.into());
    Ok(())
}

/// Patch only known preference leaves. Preserve unknown keys, inline
/// tables, comments and layout, just as for a single display setting.
fn update_reading(parent: &mut Item, key: &str, settings: &toml_edit::Table) -> io::Result<()> {
    if parent.get(key).is_none() {
        parent[key] = if parent.is_inline_table() {
            Item::Value(Value::InlineTable(toml_edit::InlineTable::new()))
        } else {
            Item::Table(toml_edit::Table::new())
        };
    } else if !parent[key].is_table_like() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Expected a reading settings table",
        ));
    }
    let dst = &mut parent[key];
    for (name, item) in settings {
        if let Some(table) = item.as_table() {
            update_reading(dst, name, table)?;
        } else if let Some(value) = item.as_value() {
            replace(&mut dst[name], value.clone());
        }
    }
    Ok(())
}

pub(crate) fn save(path: &Path, choice: Choice<'_>) -> io::Result<()> {
    let path = path.canonicalize()?;
    let permissions = fs::metadata(&path)?.permissions();
    if permissions.readonly() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let source = fs::read_to_string(&path)?;
    let mut doc = source.parse::<DocumentMut>().map_err(io::Error::other)?;
    match choice {
        Choice::Keys(values) => {
            ensure_ui(&mut doc)?;
            if !doc["ui"].get("keys").is_some_and(Item::is_table_like) {
                doc["ui"]["keys"] = if doc["ui"].is_inline_table() {
                    Item::Value(Value::InlineTable(toml_edit::InlineTable::new()))
                } else {
                    Item::Table(toml_edit::Table::new())
                };
            }
            let table = doc["ui"]["keys"].as_table_like_mut().unwrap();
            let stale: Vec<_> = table
                .iter()
                .filter(|(k, _)| !values.contains_key(*k))
                .map(|(k, _)| k.to_owned())
                .collect();
            for key in stale {
                table.remove(&key);
            }
            for (key, value) in values {
                replace(&mut doc["ui"]["keys"][key.as_str()], value.as_str().into());
            }
        }
        Choice::Reading(reading) => {
            ensure_ui(&mut doc)?;
            let s = toml::to_string(&reading).map_err(io::Error::other)?;
            let patch = s.parse::<DocumentMut>().map_err(io::Error::other)?;
            update_reading(&mut doc["ui"], "reading", patch.as_table())?;
        }
        Choice::ToolDisplay(mode) => set_ui(&mut doc, "tools", mode.as_str())?,
        Choice::SummaryDisplay(mode) => set_ui(&mut doc, "summaries", mode.as_str())?,
        Choice::Compaction(route, policy) => {
            if let Some(p) = policy {
                let encoded = toml::to_string(p).map_err(io::Error::other)?;
                let patch = encoded.parse::<DocumentMut>().map_err(io::Error::other)?;
                let dst = match route {
                    Some(r) => &mut doc["compaction"]["routes"][r],
                    None => &mut doc["compaction"],
                };
                for (k, v) in patch.iter() {
                    if let Some(value) = v.as_value() {
                        replace(&mut dst[k], value.clone());
                    }
                }
            } else if let Some(key) = route {
                if let Some(table) = doc
                    .get_mut("compaction")
                    .and_then(|c| c.get_mut("routes"))
                    .and_then(Item::as_table_like_mut)
                {
                    table.remove(key);
                }
            }
        }
        Choice::Default(provider, model) => {
            replace(&mut doc["provider"], provider.into());
            if let Some(model) = model {
                replace(&mut doc["providers"][provider]["model"], model.into());
            }
        }
        Choice::Backup(id) => {
            replace(&mut doc["agent"]["fallback"], id.into());
            replace(&mut doc["agent"]["auto_fallback"], false.into());
        }
        Choice::Automatic(enabled) => {
            replace(&mut doc["agent"]["auto_fallback"], enabled.into());
        }
        Choice::Delegate(id) => {
            replace(&mut doc["agent"]["delegate_model"], id.into());
        }
        Choice::Effort(route, value) => {
            replace(&mut doc["models"][route]["reasoning_effort"], value.into());
        }
        Choice::Output(route, value) => {
            replace(
                &mut doc["models"][route]["max_output_tokens"],
                i64::from(value).into(),
            );
        }
    }
    let mut text = doc.to_string();
    if source.contains("\r\n") && !source.replace("\r\n", "").contains('\n') {
        text = text.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    toml::from_str::<toml::Value>(&text).map_err(io::Error::other)?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&temp)?;
    let result = (|| {
        file.set_permissions(permissions)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if fs::read_to_string(&path)? != source {
            return Err(io::Error::other("Configuration changed. Please try again."));
        }
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_display_preserves_profile_comments_and_legacy_precedence() {
        use crate::config::{load_profiled, ToolDisplay};
        let dir = std::env::temp_dir().join(format!("kazi-tools-profile-{}", std::process::id()));
        let base = dir.join("config.toml");
        let profile = profile_path(&base, "work");
        fs::create_dir_all(profile.parent().unwrap()).unwrap();
        let original = "[ui]\ntools='hidden'\ntheme='nord'\n";
        fs::write(&base, original).unwrap();
        fs::write(
            &profile,
            "[ui] # use work settings\r\ndetails = true # legacy\r\n",
        )
        .unwrap();
        let read = || load_profiled(Some(&base), Some("work")).unwrap().0.ui;
        assert_eq!(read().tools, ToolDisplay::Detailed);
        save(&profile, Choice::ToolDisplay(ToolDisplay::Smart)).unwrap();
        assert_eq!(read().tools, ToolDisplay::Smart);
        let text = fs::read_to_string(&profile).unwrap();
        assert!(text.contains("details = true # legacy\r\n"));
        assert!(text.contains("[ui] # use work settings\r\n"));
        assert!(text.contains("tools = \"smart\"\r\n"));
        fs::write(&profile, text.replace("\"smart\"", "\"smart\" # keep")).unwrap();
        save(&profile, Choice::ToolDisplay(ToolDisplay::Compact)).unwrap();
        assert_eq!(read().tools, ToolDisplay::Compact);
        assert_eq!(read().theme.as_deref(), Some("nord"));
        let text = fs::read_to_string(&profile).unwrap();
        assert!(text.contains("tools = \"compact\" # keep\r\n"), "{text}");
        assert_eq!(fs::read_to_string(&base).unwrap(), original);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reading_save_round_trips_partial_profile_and_preserves_other_ui_keys() {
        use crate::config::{
            load_profiled, Density, Fields, Reading, Stats, SummaryDisplay, Timestamps, ToolDisplay,
        };
        let dir = std::env::temp_dir().join(format!("kazi-reading-profile-{}", std::process::id()));
        let base = dir.join("config.toml");
        let profile = profile_path(&base, "work");
        fs::create_dir_all(profile.parent().unwrap()).unwrap();
        let original =
            "[ui]\nsummaries='hidden'\ntools='compact'\n[ui.reading.fields]\nusage=false\n";
        fs::write(&base, original).unwrap();
        fs::write(
            &profile,
            "[ui.reading.stats]\r\nelapsed = false # leave comment\r\nextra=1\r\n",
        )
        .unwrap();
        let read = || load_profiled(Some(&base), Some("work")).unwrap().0.ui;
        assert_eq!(
            read().reading,
            Reading {
                fields: Fields {
                    usage: false,
                    ..Default::default()
                },
                ..Default::default()
            }
        );
        let prefs = Reading {
            density: Density::Compact,
            timestamps: Timestamps::Full,
            stats: Stats {
                elapsed: true,
                input: true,
                cache: true,
                ..Default::default()
            },
            fields: Fields {
                project: false,
                model: false,
                ..Default::default()
            },
        };
        save(&profile, Choice::Reading(prefs)).unwrap();
        assert_eq!(read().reading, prefs);
        assert_eq!(read().summaries, SummaryDisplay::Hidden);
        assert_eq!(read().tools, ToolDisplay::Compact);
        let text = fs::read_to_string(&profile).unwrap();
        assert!(
            text.contains("true # leave comment\r\n") && text.contains("extra=1"),
            "{text}"
        );
        save(&profile, Choice::Reading(Reading::default())).unwrap();
        assert_eq!(read().reading, Reading::default());
        assert_eq!(fs::read_to_string(&base).unwrap(), original);
        fs::write(
            &profile,
            "ui={reading={fields={project=true}}, theme='mono'}\n",
        )
        .unwrap();
        save(&profile, Choice::Reading(prefs)).unwrap();
        assert_eq!(read().reading, prefs);
        assert_eq!(read().theme.as_deref(), Some("mono"));
        let invalid = "[ui]\nreading=false\n";
        fs::write(&profile, invalid).unwrap();
        assert!(save(&profile, Choice::Reading(prefs)).is_err());
        assert_eq!(fs::read_to_string(&profile).unwrap(), invalid);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn profile_summary_preference_preserves_tools_and_comments() {
        use crate::config::{load_profiled, SummaryDisplay, ToolDisplay};
        let dir =
            std::env::temp_dir().join(format!("kazi-summaries-profile-{}", std::process::id()));
        let base = dir.join("config.toml");
        let profile = profile_path(&base, "work");
        fs::create_dir_all(profile.parent().unwrap()).unwrap();
        let original = "[ui]\nsummaries='hidden'\ntools='compact'\n";
        fs::write(&base, original).unwrap();
        fs::write(&profile, "# local\r\n").unwrap();
        let read = || load_profiled(Some(&base), Some("work")).unwrap().0.ui;
        assert_eq!(read().summaries, SummaryDisplay::Hidden);
        save(&profile, Choice::SummaryDisplay(SummaryDisplay::Expanded)).unwrap();
        assert_eq!(read().summaries, SummaryDisplay::Expanded);
        let text = fs::read_to_string(&profile).unwrap();
        fs::write(
            &profile,
            text.replace("\"expanded\"", "\"expanded\" # note"),
        )
        .unwrap();
        save(&profile, Choice::SummaryDisplay(SummaryDisplay::Auto)).unwrap();
        assert_eq!(read().summaries, SummaryDisplay::Auto);
        assert_eq!(read().tools, ToolDisplay::Compact);
        let text = fs::read_to_string(&profile).unwrap();
        assert!(text.contains("# local\r\n"));
        assert!(text.contains("summaries = \"auto\" # note\r\n"), "{text}");
        assert_eq!(fs::read_to_string(&base).unwrap(), original);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn profile_edits_preserve_comments_and_do_not_change_the_base() {
        let root = std::env::temp_dir().join(format!("kazi-model-{}", std::process::id()));
        let path = root.join("config.toml");
        let profile = profile_path(&path, "work");
        fs::create_dir_all(profile.parent().unwrap()).unwrap();
        let source = "[providers.\"my.gateway\"]\ntype='openai'\nmodel='old'\n";
        fs::write(&path, source).unwrap();
        fs::write(&profile, "[agent]\r\nfallback = 'old' # note\r\n").unwrap();
        let model = "remote-magpie/auto/deepseek-v4.1-flash";
        save(&profile, Choice::Default("my.gateway", Some(model))).unwrap();
        save(&profile, Choice::Backup("my.gateway/other")).unwrap();
        save(&profile, Choice::Automatic(true)).unwrap();
        let route = format!("my.gateway/{model}");
        save(&profile, Choice::Effort(&route, "none")).unwrap();
        save(&profile, Choice::Output(&route, 12000)).unwrap();
        let cfg = crate::config::load_profiled(Some(&path), Some("work"))
            .unwrap()
            .0;
        assert!(cfg.agent.auto_fallback);
        let tuning = cfg.tuning_for("my.gateway", model);
        assert_eq!(tuning.reasoning_effort.as_deref(), Some("none"));
        assert_eq!(tuning.max_tokens, Some(12000));
        assert_eq!(cfg.provider.as_deref(), Some("my.gateway"));
        assert_eq!(cfg.providers["my.gateway"].model.as_deref(), Some(model));
        assert_eq!(cfg.agent.fallback.as_deref(), Some("my.gateway/other"));
        assert!(fs::read_to_string(&profile).unwrap().contains("# note\r\n"));
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
        fs::remove_dir_all(root).unwrap();
    }
}
