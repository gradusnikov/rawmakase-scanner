use crate::{
    capture::{Capabilities, Format},
    preview,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub folder: PathBuf,
    pub editor: PathBuf,
    pub auto_open: bool,
    pub add_to_library: bool,
    pub auto_negative: bool,
    pub dpi: u32,
    pub bits: u32,
    pub format: Format,
    pub compress_tiff: bool,
    pub preview: preview::View,
    pub demo: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_direct_usb: Option<bool>,
}

impl Default for Settings {
    fn default() -> Self {
        let home = directories::UserDirs::new();
        let pictures = home
            .as_ref()
            .map(|d| d.picture_dir().unwrap_or(d.home_dir()).to_owned())
            .unwrap_or_else(|| PathBuf::from("Pictures"));
        #[cfg(target_os = "linux")]
        let editor = std::env::var_os("PATH")
            .iter()
            .flat_map(std::env::split_paths)
            .map(|dir| dir.join("rawmakase"))
            .find(|path| path.is_absolute() && path.is_file())
            .unwrap_or_default();
        #[cfg(not(target_os = "linux"))]
        let editor = ["LOCALAPPDATA", "ProgramFiles"]
            .into_iter()
            .filter_map(std::env::var_os)
            .flat_map(|base| [PathBuf::from(&base).join("Programs"), PathBuf::from(base)])
            .map(|base| base.join("RAWmakase/rawmakase.exe"))
            .find(|path| path.is_file())
            .unwrap_or_default();
        Self {
            folder: pictures.join("Film scans"),
            editor,
            auto_open: true,
            add_to_library: false,
            auto_negative: false,
            dpi: 3600,
            bits: 48,
            format: Format::Tiff,
            compress_tiff: false,
            preview: Default::default(),
            demo: false,
            windows_direct_usb: None,
        }
    }
}

pub fn settings_path() -> Option<PathBuf> {
    Some(
        directories::ProjectDirs::from("", "", "RAWmakase Scanner")?
            .config_dir()
            .join("settings.json"),
    )
}

impl Settings {
    #[cfg(any(windows, test))]
    pub fn use_direct_usb(&self, scanapi_installed: bool) -> bool {
        self.windows_direct_usb.unwrap_or(!scanapi_installed)
    }

    // A temporary WIA fallback must not replace the preferred ScanAPI mode.
    pub fn mode(&self, device: Option<&Capabilities>) -> (Format, u32, u32) {
        let Some(device) = device else {
            return (self.format, self.bits, self.dpi);
        };
        let bits = if device.depths.contains(&self.bits) {
            self.bits
        } else {
            device.depths[0]
        };
        let format = if device.supports(self.format, bits) {
            self.format
        } else {
            Format::Tiff
        };
        let dpi = if device.resolutions.contains(&self.dpi) {
            self.dpi
        } else {
            *device
                .resolutions
                .iter()
                .min_by_key(|v| v.abs_diff(3600))
                .unwrap()
        };
        (format, bits, dpi)
    }
}

pub struct Preferences {
    path: Option<PathBuf>,
    seen: Settings,
    pub warning: Option<String>,
    pub unsaved: bool,
}

impl Preferences {
    pub fn open(path: Option<PathBuf>) -> Self {
        let mut prefs = Self {
            path,
            seen: Settings::default(),
            warning: None,
            unsaved: false,
        };
        match prefs.load() {
            Ok((settings, warning)) => {
                prefs.seen = settings;
                prefs.warning = warning;
            }
            Err(err) => {
                prefs.warning = Some(format!("Using defaults. Could not load settings. {err}"))
            }
        }
        prefs
    }

    pub fn settings(&self) -> Settings {
        self.seen.clone()
    }

    fn path(&self) -> Result<&Path> {
        self.path
            .as_deref()
            .context("No user configuration directory available.")
    }

    fn load(&self) -> Result<(Settings, Option<String>)> {
        let path = self.path()?;
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok((Settings::default(), None)),
            Err(e) => return Err(e.into()),
        };
        if let Ok(settings) = serde_json::from_slice(&bytes) {
            return Ok((settings, None));
        }
        let mut file = tempfile::Builder::new()
            .prefix("settings-invalid-")
            .suffix(".json")
            .tempfile_in(path.parent().context("Invalid settings path")?)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.keep()?;
        let (settings, message) = match recover(&bytes) {
            Some(s) => (s, "Recovered settings. Check the import options."),
            None => (Settings::default(), "Damaged settings. Using defaults."),
        };
        self.write(&settings)?;
        Ok((settings, Some(format!("{message} Original backed up."))))
    }

    fn write(&self, settings: &Settings) -> Result<()> {
        let path = self.path()?;
        let parent = path.parent().context("Invalid settings path")?;
        let bytes = serde_json::to_vec_pretty(settings)?;
        anyhow::ensure!(
            serde_json::from_slice::<Settings>(&bytes)? == *settings,
            "Settings did not round-trip."
        );
        std::fs::create_dir_all(parent)?;
        let mut file = NamedTempFile::new_in(parent)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    pub fn changed(&mut self, settings: &Settings) {
        if *settings != self.seen {
            self.seen.clone_from(settings);
            self.save();
        }
    }

    pub fn save(&mut self) {
        self.warning = self
            .write(&self.seen)
            .err()
            .map(|e| format!("Settings not saved. {e}"));
        self.unsaved = self.warning.is_some();
    }
}

// One older Windows build was observed writing these literal bytes instead
// of commas and booleans. Only repair the known pretty-printed field boundaries.
fn recover(bytes: &[u8]) -> Option<Settings> {
    let text = std::str::from_utf8(bytes).ok()?;
    if !text.contains("/t  \"auto_open\": ") {
        return None;
    }
    let mut repaired = text.replace("/t  \"", ",\n  \"");
    for key in [
        "auto_open",
        "add_to_library",
        "auto_negative",
        "compress_tiff",
    ] {
        let prefix = format!("\n  \"{key}\": ");
        for (bad, good) in [("ncar", "true"), ("p/sca", "false")] {
            repaired = repaired.replace(&format!("{prefix}{bad}"), &format!("{prefix}{good}"));
        }
    }
    serde_json::from_str(&repaired).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn restart_preserves_all_choices_and_fallback_is_temporary() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sub/settings.json");
        let mut prefs = Preferences::open(Some(path.clone()));
        let mut settings = Settings {
            folder: dir.path().join("Rolki Łódź"),
            editor: dir.path().join("Editor/RAWmakase.exe"),
            dpi: 7200,
            bits: 48,
            format: Format::DngIr,
            demo: true,
            windows_direct_usb: Some(true),
            auto_open: false,
            add_to_library: true,
            auto_negative: true,
            compress_tiff: true,
            preview: preview::View {
                invert: true,
                auto_levels: true,
            },
        };
        prefs.changed(&settings);
        assert!(!prefs.unsaved, "{:?}", prefs.warning);
        let mut device = crate::capture::probe(true)?;
        device.depths = vec![24];
        device.resolutions = vec![600];
        assert_eq!(settings.mode(Some(&device)), (Format::Tiff, 24, 600));
        settings.preview.auto_levels = false;
        prefs.changed(&settings);
        let restored = Preferences::open(Some(path)).settings();
        assert_eq!(settings, restored);
        device.infrared = true;
        device.depths.push(48);
        device.resolutions.push(7200);
        assert_eq!(restored.mode(Some(&device)), (Format::DngIr, 48, 7200));
        Ok(())
    }

    #[test]
    fn windows_transport_respects_existing_installs_and_explicit_choices() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert!(settings.use_direct_usb(false));
        assert!(!settings.use_direct_usb(true));
        for choice in [true, false] {
            settings.windows_direct_usb = Some(choice);
            let saved = serde_json::to_string(&settings).unwrap();
            let restored: Settings = serde_json::from_str(&saved).unwrap();
            assert_eq!(restored.use_direct_usb(true), choice);
            assert_eq!(restored.use_direct_usb(false), choice);
        }
    }

    #[test]
    fn older_settings_load_and_failed_saves_can_be_retried() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.json");
        fs::write(&path, br#"{"dpi":1800,"format":"Png"}"#)?;
        let mut prefs = Preferences::open(Some(path.clone()));
        let mut settings = prefs.settings();
        assert_eq!(settings.dpi, 1800);
        assert_eq!(settings.format, Format::Tiff);
        assert!(!settings.preview.auto_levels && !settings.demo);
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        settings.bits = 16;
        prefs.changed(&settings);
        assert!(prefs.unsaved && prefs.warning.is_some());
        fs::remove_dir(&path)?;
        prefs.save();
        assert!(!prefs.unsaved && prefs.warning.is_none());
        assert_eq!(Preferences::open(Some(path)).settings(), settings);
        Ok(())
    }

    #[test]
    fn damaged_files_are_backed_up_before_repair() -> Result<()> {
        for damaged in [
            r#"{"folder":"D:\\film","editor":"editor.exe"/t  "auto_open": ncar/t  "add_to_library": ncar/t  "auto_negative": ncar/t  "dpi": 1800/t  "bits": 48,
  "format": "Tiff"/t  "compress_tiff": p/sca
}"#,
            "{",
        ] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("settings.json");
            fs::write(&path, damaged)?;
            let prefs = Preferences::open(Some(path.clone()));
            assert!(prefs.warning.is_some());
            let backup = fs::read_dir(dir.path())?
                .flatten()
                .find(|f| f.path() != path)
                .unwrap();
            assert_eq!(fs::read_to_string(backup.path())?, damaged);
            let next = Preferences::open(Some(path));
            assert!(next.warning.is_none());
            let restored = next.settings();
            if damaged.len() > 1 {
                assert_eq!(restored.dpi, 1800);
                assert!(restored.add_to_library && restored.auto_open && restored.auto_negative);
                assert!(!restored.compress_tiff);
                assert_eq!(restored.folder, PathBuf::from(r"D:\film"));
            } else {
                assert_eq!(restored, Settings::default());
            }
        }
        Ok(())
    }
}
