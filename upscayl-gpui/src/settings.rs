use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::upscale::{Format, Job};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Dark,
    Light,
}

/// Mirrors userStatsAtom in renderer/atoms/user-settings-atom.ts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    pub total: u64,
    pub batch: u64,
    pub image: u64,
    pub double: u64,
    pub average_ms: u64,
    pub last_ms: u64,
    /// Unix seconds.
    pub last_used: Option<u64>,
}

impl Stats {
    pub fn record(&mut self, kind: RunKind, ms: u64, now: u64) {
        self.average_ms = (self.average_ms * self.total + ms) / (self.total + 1);
        self.total += 1;
        match kind {
            RunKind::Batch => self.batch += 1,
            RunKind::Image => self.image += 1,
            RunKind::Double => self.double += 1,
        }
        self.last_ms = ms;
        self.last_used = Some(now);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RunKind {
    Batch,
    Image,
    Double,
}

/// Mirrors renderer/atoms/user-settings-atom.ts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: String,
    pub theme: Theme,
    pub model: String,
    pub double: bool,
    pub scale: u32,
    pub format: Format,
    pub compression: u8,
    pub use_custom_width: bool,
    pub custom_width: u32,
    /// 0 = let upscayl-bin decide.
    pub tile: u32,
    /// Free text like the Electron input: "" (auto), "0", or "0,1" for multi-GPU.
    pub gpu_id: String,
    pub tta: bool,
    pub overwrite: bool,
    pub remember_output: bool,
    pub output_dir: Option<PathBuf>,
    pub custom_models_dir: Option<PathBuf>,
    pub copy_metadata: bool,
    pub notifications_off: bool,
    pub onboarded: bool,
    pub lens_view: bool,
    /// Slider-view zoom in percent.
    pub zoom: u32,
    pub stats: Stats,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: "en".into(),
            theme: Theme::Dark,
            model: "upscayl-standard-4x".into(),
            double: false,
            scale: 4,
            format: Format::Png,
            compression: 0,
            use_custom_width: false,
            custom_width: 1920,
            tile: 0,
            gpu_id: String::new(),
            tta: false,
            overwrite: false,
            remember_output: false,
            output_dir: None,
            custom_models_dir: None,
            copy_metadata: false,
            notifications_off: false,
            onboarded: false,
            lens_view: false,
            zoom: 100,
            stats: Stats::default(),
        }
    }
}

impl Settings {
    fn path() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| ".".into());
        base.join("upscayl-gpui").join("settings.json")
    }

    /// Missing or unreadable file falls back to defaults.
    pub fn load() -> Self {
        let mut s: Self = std::fs::read(Self::path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if !s.remember_output {
            s.output_dir = None;
        }
        s
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::path();
        let mut s = self.clone();
        if !s.remember_output {
            s.output_dir = None;
        }
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&path, serde_json::to_vec_pretty(&s).unwrap()).map_err(|e| e.to_string())
    }

    /// "Reset Upscayl": defaults, but keep what isn't a preference.
    pub fn reset(&self) -> Self {
        Self {
            onboarded: true,
            stats: self.stats.clone(),
            ..Self::default()
        }
    }

    pub fn job(&self) -> Job {
        let gpu = self.gpu_id.trim();
        Job {
            model: self.model.clone(),
            custom_models_dir: self.custom_models_dir.clone(),
            scale: self.scale,
            format: self.format,
            compression: self.compression,
            // 0 would make upscayl-bin fail; treat an emptied field as "off".
            custom_width: (self.use_custom_width && self.custom_width > 0)
                .then_some(self.custom_width),
            tile: (self.tile > 0).then_some(self.tile),
            gpu: (!gpu.is_empty()).then(|| gpu.to_string()),
            tta: self.tta,
        }
    }

    /// Output size shown in step 4, like the Electron sidebar.
    pub fn target_size(&self, w: u32, h: u32) -> (u32, u32) {
        if self.use_custom_width {
            let cw = self.custom_width;
            return (cw, (h as u64 * cw as u64 / w.max(1) as u64) as u32);
        }
        let f = if self.double {
            self.scale * self.scale
        } else {
            self.scale
        };
        (w * f, h * f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_roundtrip_and_partial_file() {
        let s = Settings {
            scale: 8,
            format: Format::Webp,
            gpu_id: "0,1".into(),
            ..Default::default()
        };
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        // Older/partial files keep defaults for missing keys.
        let p: Settings = serde_json::from_str(r#"{"scale":2}"#).unwrap();
        assert_eq!(p.scale, 2);
        assert_eq!(p.model, "upscayl-standard-4x");
    }

    #[test]
    fn target_sizes() {
        let mut s = Settings::default();
        assert_eq!(s.target_size(256, 256), (1024, 1024));
        s.double = true;
        assert_eq!(s.target_size(256, 256), (4096, 4096));
        s.use_custom_width = true;
        s.custom_width = 1000;
        assert_eq!(s.target_size(500, 250), (1000, 500));
    }

    #[test]
    fn job_maps_auto_values() {
        let mut s = Settings::default();
        let j = s.job();
        assert_eq!((j.tile, j.gpu), (None, None));
        s.tile = 256;
        s.gpu_id = " 0,1 ".into();
        let j = s.job();
        assert_eq!((j.tile, j.gpu.as_deref()), (Some(256), Some("0,1")));
    }

    #[test]
    fn stats_average_and_reset_keeps_them() {
        let mut s = Settings::default();
        s.stats.record(RunKind::Image, 1000, 1);
        s.stats.record(RunKind::Double, 3000, 2);
        assert_eq!(
            (s.stats.total, s.stats.average_ms, s.stats.last_ms),
            (2, 2000, 3000)
        );
        s.scale = 8;
        let r = s.reset();
        assert_eq!((r.scale, r.stats.total, r.onboarded), (4, 2, true));
    }
}
