use arrayvec::ArrayVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    env, fs, io, iter,
    path::{Path, PathBuf},
};
use tracing::warn;

pub const MAX_PLAYLIST_TARGETS: usize = 8;
pub const MAX_WORLD_CLOCKS: usize = 3;

#[derive(Deserialize, JsonSchema)]
#[expect(clippy::struct_excessive_bools, reason = "independent user-facing toggles")]
#[serde(default)]
pub struct Config {
    /// The monitor to display on.
    pub monitor: Option<String>,
    /// The layer the app should be on.
    pub layer: Layer,
    /// The corner/edge the application should anchor to.
    pub layer_anchor: LayerAnchor,
    /// The height of the bar in logical pixels.
    pub height: f32,

    /// How many minutes in the future to display in the timeline.
    pub timeline_future_minutes: f32,
    /// How many minutes before the current time to display in the timeline.
    pub timeline_past_minutes: f32,
    /// Favourite playlists to display as buttons.
    pub playlists: ArrayVec<String, MAX_PLAYLIST_TARGETS>,
    /// Whether star ratings should be enabled.
    pub ratings_enabled: bool,
    /// Whether to show synchronized lyrics.
    pub lyrics_enabled: bool,
    /// Whether fallback lyrics are submitted to LRCLIB when they improve on its result.
    pub lyrics_publish_enabled: bool,

    /// Whether to show the weather and calendar module.
    pub weathertime_enabled: bool,
    /// Up to three IANA timezones shown with approximate city weather.
    pub timezones: ArrayVec<String, MAX_WORLD_CLOCKS>,

    /// Whether to show the system status module.
    pub status_enabled: bool,

    /// Web search providers; the first is the unprefixed fallback.
    pub search_providers: Vec<SearchProvider>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            timezones: ["Europe/London", "America/Los_Angeles", "Australia/Sydney"].map(String::from).into(),
            search_providers: vec![SearchProvider {
                name: "DuckDuckGo".into(),
                url: "https://duckduckgo.com/?q={searchTerms}".into(),
                icon: "https://duckduckgo.com/assets/logo_header.v109.svg".into(),
                alias: "!ddg".into(),
            }],
            monitor: None,
            layer: Layer::Top,
            layer_anchor: LayerAnchor::Top,
            height: 50.0,
            timeline_future_minutes: 12.0,
            timeline_past_minutes: 1.5,
            playlists: ArrayVec::new_const(),
            ratings_enabled: false,
            lyrics_enabled: true,
            lyrics_publish_enabled: true,
            weathertime_enabled: true,
            status_enabled: true,
        }
    }
}

#[derive(Clone, Deserialize, JsonSchema, Serialize)]
pub struct SearchProvider {
    /// Display name, such as `DuckDuckGo` or `GitHub`.
    pub name: String,
    /// URL containing one `{searchTerms}` placeholder.
    pub url: String,
    /// URL of the provider icon displayed by the launcher.
    pub icon: String,
    /// Prefix which selects this provider, such as `!gh`.
    pub alias: String,
}

#[derive(Clone, Copy, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Layer {
    Background,
    Bottom,
    Top,
    Overlay,
}

#[derive(Clone, Copy, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LayerAnchor {
    Top,
    Bottom,
}

pub fn directory() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_default()
        .join("cantus")
}

pub fn load() -> Config {
    let system = env::var_os("XDG_CONFIG_DIRS").filter(|paths| !paths.is_empty()).unwrap_or_else(|| "/etc/xdg".into());
    let paths = iter::once(directory())
        .chain(env::split_paths(&system).filter(|path| path.is_absolute()).map(|path| path.join("cantus")));
    load_from(paths)
}

fn load_from(paths: impl Iterator<Item = PathBuf>) -> Config {
    for path in paths.map(|directory| directory.join("cantus.toml")) {
        match load_file(&path) {
            Ok(config) => return config,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                warn!("Falling back to default config: {error}");
                break;
            }
        }
    }
    Config::default()
}

pub fn load_file(path: &Path) -> io::Result<Config> {
    fs::read_to_string(path)
        .and_then(|contents| {
            toml::from_str(&contents).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        })
        .map_err(|error| io::Error::new(error.kind(), format!("Cantus config {}: {error}", path.display())))
}

/// Writes `generated-options.nix` from the configuration schema and defaults.
pub fn generate_nix_options() -> io::Result<()> {
    use core::fmt::Write as _;
    use schemars::generate::SchemaSettings;
    use serde_json::Value;

    fn nix_string(value: &str) -> String {
        serde_json::to_string(value).unwrap().replace("${", "\\${")
    }

    fn nix_type(schema: &Value) -> String {
        if let Some(values) = schema["enum"].as_array() {
            let values = values
                .iter()
                .map(|value| format!("      {}", nix_string(value.as_str().unwrap())))
                .collect::<Vec<_>>()
                .join("\n");
            return format!("lib.types.enum [\n{values}\n    ]");
        }
        match schema["type"].as_str() {
            None => {
                let types = schema["type"].as_array().expect("config type must be explicit");
                assert_eq!(types.len(), 2, "only nullable unions are supported");
                assert!(types.iter().any(|kind| kind == "null"), "union must contain null");
                let mut inner = schema.clone();
                inner["type"] = types.iter().find(|kind| *kind != "null").unwrap().clone();
                format!("lib.types.nullOr ({})", nix_type(&inner))
            }
            Some("string") => "lib.types.str".into(),
            Some("number") => "lib.types.number".into(),
            Some("boolean") => "lib.types.bool".into(),
            Some("array") => {
                let list = format!("lib.types.listOf ({})", nix_type(&schema["items"]));
                if let Some(max) = schema["maxItems"].as_u64() {
                    let operator = if schema["minItems"] == schema["maxItems"] { "==" } else { "<=" };
                    format!("lib.types.addCheck ({list}) (xs: builtins.length xs {operator} {max})")
                } else {
                    list
                }
            }
            Some("object") => "lib.types.attrs".into(),
            Some(kind) => panic!("unsupported config type: {kind}"),
        }
    }

    let schema = SchemaSettings::default()
        .with(|settings| settings.inline_subschemas = true)
        .into_generator()
        .into_root_schema_for::<Config>();
    let mut output = String::from("# Generated from Cantus configuration; do not edit.\n\n{ lib }: {\n");
    for (name, property) in schema.as_value()["properties"].as_object().unwrap() {
        writeln!(
            output,
            "  {name} = lib.mkOption {{\n    type = {};\n    default = builtins.fromJSON {};\n    description = {};\n  }};",
            nix_type(property),
            nix_string(&property["default"].to_string()),
            nix_string(property["description"].as_str().unwrap()),
        ).unwrap();
    }
    output.push_str("}\n");
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/generated-options.nix");
    if !fs::read_to_string(path).is_ok_and(|contents| contents == output) {
        fs::write(path, output)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn config_precedence() {
        let root = tempdir().unwrap();
        let user = root.path().join("user");
        let system = root.path().join("system");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("cantus.toml"), "monitor = 'system'").unwrap();
        let load = || load_from([user.clone(), system.clone()].into_iter()).monitor;
        assert_eq!(load().as_deref(), Some("system"));
        fs::create_dir_all(&user).unwrap();
        fs::write(user.join("cantus.toml"), "monitor = 'user'").unwrap();
        assert_eq!(load().as_deref(), Some("user"));
    }

    #[test]
    fn explicit_config() {
        let root = tempdir().unwrap();
        let path = root.path().join("custom.toml");
        let missing = load_file(&path).err().unwrap();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert!(missing.to_string().contains("custom.toml"));
        fs::write(&path, "monitor = 'explicit'").unwrap();
        assert_eq!(load_file(&path).unwrap().monitor.as_deref(), Some("explicit"));
        fs::write(&path, "monitor = [").unwrap();
        assert_eq!(load_file(&path).err().unwrap().kind(), io::ErrorKind::InvalidData);
    }
}
