//! TOML preset loading, saving, and validation (`beamsen.toml` / user config dir).

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::capture::CaptureTarget;
use crate::compose::{CropRect, LayoutMode, SourceSpec};

const LOCAL_CONFIG_NAME: &str = "beamsen.toml";

/// Top-level TOML file structure.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct PresetFile {
    #[serde(default)]
    pub presets: BTreeMap<String, PresetConfig>,
}

/// One named preset entry under `[presets.<name>]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PresetConfig {
    pub layout: Option<LayoutMode>,
    pub fps: Option<u32>,
    pub max_width: Option<u32>,
    pub quality: Option<u8>,
    pub bitrate_kbps: Option<u32>,
    pub codec: Option<String>,
    pub port: Option<u16>,
    pub tls: Option<bool>,
    #[serde(default)]
    pub sources: Vec<PresetSource>,
}

/// One source entry under `[[presets.<name>.sources]]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PresetSource {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portal: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crop: Option<String>,
}

impl PresetSource {
    pub fn to_source_spec(&self) -> Result<SourceSpec> {
        let crop = self
            .crop
            .as_deref()
            .map(str::parse::<CropRect>)
            .transpose()?;

        let mut target: Option<CaptureTarget> = None;
        if let Some(title) = &self.window {
            target = Some(CaptureTarget::WindowTitle(title.clone()));
        }
        if let Some(idx) = self.window_index {
            if target.is_some() {
                bail!("Preset source cannot specify more than one of window/window_index/monitor/portal");
            }
            target = Some(CaptureTarget::WindowIndex(idx));
        }
        if let Some(idx) = self.monitor {
            if target.is_some() {
                bail!("Preset source cannot specify more than one of window/window_index/monitor/portal");
            }
            target = Some(CaptureTarget::MonitorIndex(idx));
        }
        if self.portal == Some(true) {
            if target.is_some() {
                bail!("Preset source cannot specify more than one of window/window_index/monitor/portal");
            }
            target = Some(CaptureTarget::Portal);
        }

        let target = target.ok_or_else(|| {
            anyhow::anyhow!(
                "Preset source must set one of `window`, `window_index`, `monitor`, or `portal = true`"
            )
        })?;

        Ok(SourceSpec { target, crop })
    }

    pub fn from_source_spec(spec: &SourceSpec) -> Self {
        let crop = spec.crop.map(|c| c.to_string());
        match &spec.target {
            CaptureTarget::WindowHandle(hwnd) => Self {
                window: Some(format!("hwnd:{}", *hwnd)),
                crop,
                ..Default::default()
            },
            CaptureTarget::WindowTitle(title) => Self {
                window: Some(title.clone()),
                crop,
                ..Default::default()
            },
            CaptureTarget::WindowIndex(idx) => Self {
                window_index: Some(*idx),
                crop,
                ..Default::default()
            },
            CaptureTarget::MonitorIndex(idx) => Self {
                monitor: Some(*idx),
                crop,
                ..Default::default()
            },
            CaptureTarget::Portal => Self {
                portal: Some(true),
                crop,
                ..Default::default()
            },
        }
    }

    pub fn summary(&self) -> String {
        let base = if let Some(w) = &self.window {
            format!("window:{w:?}")
        } else if let Some(wi) = self.window_index {
            format!("window-index:{wi}")
        } else if let Some(m) = self.monitor {
            format!("monitor:{m}")
        } else if self.portal == Some(true) {
            "portal".to_string()
        } else {
            "unknown".to_string()
        };
        match &self.crop {
            Some(c) => format!("{base}@{c}"),
            None => base,
        }
    }
}

/// Resolve the config file path for reading:
/// explicit `--config` > `./beamsen.toml` (if present) > OS user config file.
pub fn resolve_read_path(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    let local = PathBuf::from(LOCAL_CONFIG_NAME);
    if local.exists() {
        return Ok(local);
    }
    default_user_config_path()
}

/// Resolve the config file path for writing:
/// explicit `--config` > `./beamsen.toml` (if it already exists) > OS user config file.
pub fn resolve_write_path(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    let local = PathBuf::from(LOCAL_CONFIG_NAME);
    if local.exists() {
        return Ok(local);
    }
    default_user_config_path()
}

pub fn default_user_config_path() -> Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = env::var_os("APPDATA") {
            return Ok(PathBuf::from(appdata).join("beamsen").join("presets.toml"));
        }
        if let Some(profile) = env::var_os("USERPROFILE") {
            return Ok(PathBuf::from(profile)
                .join(".config")
                .join("beamsen")
                .join("presets.toml"));
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = env::var_os("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Ok(PathBuf::from(xdg).join("beamsen").join("presets.toml"));
        }
        if let Some(home) = env::var_os("HOME") {
            return Ok(PathBuf::from(home)
                .join(".config")
                .join("beamsen")
                .join("presets.toml"));
        }
    }
    Ok(PathBuf::from(LOCAL_CONFIG_NAME))
}

/// Directory storing the persistent local TLS Root CA (`ca-cert.pem` / `ca-key.pem`).
pub fn tls_ca_dir() -> Result<PathBuf> {
    let base = default_user_config_path()?;
    Ok(base
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join("tls"))
        .unwrap_or_else(|| PathBuf::from("tls")))
}

pub fn load_file(path: &Path) -> Result<PresetFile> {
    if !path.exists() {
        return Ok(PresetFile::default());
    }
    let text = fs::read_to_string(path)
        .with_context(|| format!("Failed to read preset file {}", path.display()))?;
    toml::from_str(&text)
        .with_context(|| format!("Failed to parse TOML in {}", path.display()))
}

pub fn load_preset(path: &Path, name: &str) -> Result<PresetConfig> {
    if !path.exists() {
        bail!(
            "Preset '{name}' not found because {} does not exist yet.\n\
             Create one with `beamsen preset init` or `beamsen share ... --save-preset {name}`.",
            path.display()
        );
    }
    let file = load_file(path)?;
    file.presets.get(name).cloned().ok_or_else(|| {
        let available: Vec<&str> = file.presets.keys().map(String::as_str).collect();
        if available.is_empty() {
            anyhow::anyhow!("Preset '{name}' not found in {} (no presets defined)", path.display())
        } else {
            anyhow::anyhow!(
                "Preset '{name}' not found in {}. Available presets: {}",
                path.display(),
                available.join(", ")
            )
        }
    })
}

pub fn save_preset(path: &Path, name: &str, preset: PresetConfig) -> Result<()> {
    let mut file = load_file(path)?;
    file.presets.insert(name.to_string(), preset);
    write_file(path, &file)
}

pub fn delete_preset(path: &Path, name: &str) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let mut file = load_file(path)?;
    let removed = file.presets.remove(name).is_some();
    if removed {
        write_file(path, &file)?;
    }
    Ok(removed)
}

pub fn write_starter_file(path: &Path) -> Result<()> {
    if path.exists() {
        bail!("Preset file already exists at {}", path.display());
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory {}", parent.display()))?;
    }
    let starter = r#"# beamsen presets — launch with: beamsen share --preset <name>

[presets.meet-companion]
layout = "stack"
fps = 30
max_width = 960
quality = 65
port = 8080

[[presets.meet-companion.sources]]
window = "Meet"
crop = "0,0,100%,60%"

[[presets.meet-companion.sources]]
window = "Discord"
crop = "72%,0,28%,100%"

[presets.discord-chat]
layout = "stack"
fps = 30
max_width = 960
quality = 70

[[presets.discord-chat.sources]]
window = "Discord"
crop = "72%,0,28%,100%"
"#;
    fs::write(path, starter)
        .with_context(|| format!("Failed to write starter preset file {}", path.display()))
}

fn write_file(path: &Path, file: &PresetFile) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory {}", parent.display()))?;
    }
    let serialized =
        toml::to_string_pretty(file).context("Failed to serialize presets to TOML")?;
    fs::write(path, serialized)
        .with_context(|| format!("Failed to write preset file {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_preset_toml() {
        let mut file = PresetFile::default();
        let spec1 = SourceSpec {
            target: CaptureTarget::WindowTitle("Meet".into()),
            crop: Some("0,0,100%,60%".parse().unwrap()),
        };
        let spec2 = SourceSpec {
            target: CaptureTarget::WindowTitle("Discord".into()),
            crop: Some("72%,0,28%,100%".parse().unwrap()),
        };
        file.presets.insert(
            "meet".into(),
            PresetConfig {
                layout: Some(LayoutMode::Stack),
                fps: Some(30),
                max_width: Some(960),
                quality: Some(65),
                bitrate_kbps: None,
                codec: Some("jpeg".into()),
                port: Some(8080),
                tls: Some(false),
                sources: vec![
                    PresetSource::from_source_spec(&spec1),
                    PresetSource::from_source_spec(&spec2),
                ],
            },
        );

        let toml_text = toml::to_string_pretty(&file).unwrap();
        let parsed: PresetFile = toml::from_str(&toml_text).unwrap();
        let loaded = &parsed.presets["meet"];
        assert_eq!(loaded.layout, Some(LayoutMode::Stack));
        assert_eq!(loaded.fps, Some(30));
        assert_eq!(loaded.sources.len(), 2);

        let roundtrip_spec = loaded.sources[1].to_source_spec().unwrap();
        assert_eq!(roundtrip_spec.crop.unwrap().to_string(), "72%,0,28%,100%");
    }
}
