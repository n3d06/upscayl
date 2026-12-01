use std::ffi::OsString;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

/// Packaged layout (package.ps1): <exe dir>/resources/{bin,models}.
/// Dev fallback (cargo run/test): the Electron repo's resources/ next to this crate.
fn resource(packaged: &str, dev: &str) -> PathBuf {
    let beside_exe = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("resources").join(packaged)))
        .filter(|p| p.exists());
    let path =
        beside_exe.unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(dev));
    // upscayl-bin resolves a relative -m against its own folder and rejects \\?\ paths, so use absolute() not canonicalize().
    std::path::absolute(&path).unwrap_or(path)
}

pub fn bin_path() -> PathBuf {
    resource("bin/upscayl-bin.exe", "resources/win/bin/upscayl-bin.exe")
}

fn default_models_dir() -> PathBuf {
    resource("models", "resources/models")
}

/// Same list as common/models-list.ts.
pub const BUILTIN_MODELS: [&str; 7] = [
    "upscayl-standard-4x",
    "upscayl-lite-4x",
    "high-fidelity-4x",
    "remacri-4x",
    "ultramix-balanced-4x",
    "ultrasharp-4x",
    "digital-art-4x",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Png,
    Jpg,
    Webp,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::Png, Format::Jpg, Format::Webp];
    pub fn ext(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Jpg => "jpg",
            Format::Webp => "webp",
        }
    }
}

/// upscayl-bin prints progress like "12.34%" on stderr.
pub fn parse_progress(line: &str) -> Option<f32> {
    line.trim().strip_suffix('%')?.trim().parse().ok()
}

/// Formats upscayl-bin can read (same list as renderer/lib/valid-formats.ts).
pub fn is_image(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["png", "jpg", "jpeg", "jfif", "webp"].contains(&e.to_ascii_lowercase().as_str())
    })
}

/// Port of common/check-model-scale.ts.
pub fn model_scale(model: &str) -> u32 {
    let m = model.to_lowercase();
    if m.contains("x2") || m.contains("2x") {
        2
    } else if m.contains("x3") || m.contains("3x") {
        3
    } else {
        4
    }
}

/// Built-in models plus every `<name>.param` in the custom folder.
pub fn list_models(custom_dir: Option<&Path>) -> Vec<String> {
    let mut models: Vec<String> = BUILTIN_MODELS.iter().map(|m| m.to_string()).collect();
    if let Some(entries) = custom_dir.and_then(|d| std::fs::read_dir(d).ok()) {
        let mut custom: Vec<String> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "param"))
            .filter_map(|p| Some(p.file_stem()?.to_string_lossy().into_owned()))
            .filter(|m| !models.contains(m))
            .collect();
        custom.sort();
        models.extend(custom);
    }
    models
}

#[derive(Clone)]
pub struct Job {
    pub model: String,
    pub custom_models_dir: Option<PathBuf>,
    pub scale: u32,
    pub format: Format,
    pub compression: u8,
    pub custom_width: Option<u32>,
    pub tile: Option<u32>,
    pub gpu: Option<String>,
    pub tta: bool,
}

impl Job {
    fn models_dir(&self) -> PathBuf {
        match &self.custom_models_dir {
            Some(d) if !BUILTIN_MODELS.contains(&self.model.as_str()) => d.clone(),
            _ => default_models_dir(),
        }
    }

    /// "4x" or "1920px", as used in output names by the Electron app.
    fn suffix(&self) -> String {
        match self.custom_width {
            Some(w) => format!("{w}px"),
            None => format!("{}x", self.scale),
        }
    }

    pub fn output_file(&self, input: &Path, out_dir: &Path) -> PathBuf {
        let stem = input.file_stem().unwrap_or_default().to_string_lossy();
        out_dir.join(format!(
            "{stem}_upscayl_{}_{}.{}",
            self.suffix(),
            self.model,
            self.format.ext()
        ))
    }

    pub fn batch_dir(&self, out_dir: &Path) -> PathBuf {
        out_dir.join(format!(
            "upscayl_{}_{}_{}",
            self.format.ext(),
            self.model,
            self.suffix()
        ))
    }

    /// Port of get-arguments.ts. `first_of_double` drops -w/-c/-x like getDoubleUpscaleArguments.
    pub fn args(&self, input: &Path, output: &Path, first_of_double: bool) -> Vec<OsString> {
        let mut a: Vec<OsString> = vec!["-i".into(), input.into(), "-o".into(), output.into()];
        if model_scale(&self.model) != self.scale && self.custom_width.is_none() {
            a.extend(["-s".into(), self.scale.to_string().into()]);
        }
        a.extend([
            "-m".into(),
            self.models_dir().into(),
            "-n".into(),
            self.model.clone().into(),
        ]);
        if let Some(g) = &self.gpu {
            a.extend(["-g".into(), g.into()]);
        }
        a.extend(["-f".into(), self.format.ext().into()]);
        if !first_of_double {
            if let Some(w) = self.custom_width {
                a.extend(["-w".into(), w.to_string().into()]);
            }
            a.extend(["-c".into(), self.compression.to_string().into()]);
        }
        if let Some(t) = self.tile {
            a.extend(["-t".into(), t.to_string().into()]);
        }
        if !first_of_double && self.tta {
            a.push("-x".into());
        }
        a
    }
}

/// Port of electron/utils/copy-metadata.ts (exiftool -tagsFromFile), using little_exif instead of exiftool.
pub fn copy_metadata(from: &Path, to: &Path) -> Result<(), String> {
    little_exif::metadata::Metadata::new_from_path(from)
        .and_then(|m| m.write_to_file(to))
        .map_err(|e| e.to_string())
}

/// GPU names upscayl-bin prints, e.g. "[0 NVIDIA GeForce RTX 3050 6GB Laptop GPU]  queueC=2[8] ...".
pub fn parse_gpu(line: &str) -> Option<String> {
    let inner = line.strip_prefix('[')?.split(']').next()?;
    let (id, name) = inner.split_once(' ')?;
    id.parse::<u32>().ok()?;
    Some(format!("{id}: {name}"))
}

/// Port of the error branches in renderer/pages/index.tsx: (title key, description key).
pub fn classify_error(e: &str) -> (&'static str, &'static str) {
    if e.contains("Invalid GPU") {
        ("ERRORS.GPU_ERROR.TITLE", "ERRORS.GPU_ERROR.DESCRIPTION")
    } else if e.contains("write") || e.contains("read") {
        (
            "ERRORS.READ_WRITE_ERROR.TITLE",
            "ERRORS.READ_WRITE_ERROR.DESCRIPTION",
        )
    } else if e.contains("tile size") {
        (
            "ERRORS.TILE_SIZE_ERROR.TITLE",
            "ERRORS.TILE_SIZE_ERROR.DESCRIPTION",
        )
    } else if e.contains("uncaughtException") {
        (
            "ERRORS.EXCEPTION_ERROR.TITLE",
            "ERRORS.EXCEPTION_ERROR.DESCRIPTION",
        )
    } else {
        ("ERRORS.GENERIC_ERROR.TITLE", "")
    }
}

/// Shared between the worker thread and the UI so "Stop" can kill the running pass.
#[derive(Default)]
pub struct Control {
    child: Mutex<Option<Child>>,
    stopped: AtomicBool,
}

impl Control {
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(mut c) = self.child.lock().unwrap().take() {
            c.kill().ok();
            c.wait().ok();
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

/// Blocking: run on a background thread. Calls `on_line` for every stderr line.
pub fn run_pass(
    args: &[OsString],
    control: &Control,
    mut on_line: impl FnMut(&str),
) -> Result<(), String> {
    if control.is_stopped() {
        return Err("Đã dừng".into());
    }
    let bin = bin_path();
    let mut child = Command::new(&bin)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        // CREATE_NO_WINDOW: the release build has no console, so the child would pop one up.
        .creation_flags(0x0800_0000)
        .spawn()
        .map_err(|e| format!("Không chạy được {}: {e}", bin.display()))?;
    let mut stderr = child.stderr.take().unwrap();
    *control.child.lock().unwrap() = Some(child);

    let mut buf = [0u8; 1024];
    let mut line = String::new();
    let mut error = None;
    // Progress lines may end with \r or \n, so split on both by hand.
    while let Ok(n) = stderr.read(&mut buf) {
        if n == 0 {
            break;
        }
        for ch in String::from_utf8_lossy(&buf[..n]).chars() {
            if ch != '\n' && ch != '\r' {
                line.push(ch);
                continue;
            }
            if !line.trim().is_empty() {
                if line.contains("Error") || line.contains("failed") {
                    error = Some(line.clone());
                }
                on_line(&line);
            }
            line.clear();
        }
    }

    // None here means stop() already killed and reaped it.
    let Some(mut child) = control.child.lock().unwrap().take() else {
        return Err("Đã dừng".into());
    };
    let status = child.wait().map_err(|e| e.to_string())?;
    match error {
        Some(e) => Err(e),
        None if !status.success() => Err(format!("upscayl-bin thoát với {status}")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> Job {
        Job {
            model: "ultrasharp-4x".into(),
            custom_models_dir: None,
            scale: 4,
            format: Format::Png,
            compression: 0,
            custom_width: None,
            tile: None,
            gpu: None,
            tta: false,
        }
    }

    fn flags(a: &[OsString]) -> Vec<String> {
        a.iter()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| s.starts_with('-'))
            .collect()
    }

    #[test]
    fn parses_progress() {
        assert_eq!(parse_progress("12.34%"), Some(12.34));
        assert_eq!(parse_progress(" 100.00% "), Some(100.0));
        assert_eq!(parse_progress("[0 NVIDIA] queue C=1"), None);
        assert_eq!(parse_progress("%"), None);
    }

    #[test]
    fn image_filter() {
        assert!(is_image(Path::new("a/cat.JPG")));
        assert!(is_image(Path::new("cat.webp")));
        assert!(!is_image(Path::new("notes.txt")));
        assert!(!is_image(Path::new("folder")));
    }

    #[test]
    fn gpu_lines_and_errors() {
        assert_eq!(
            parse_gpu("[0 NVIDIA GeForce RTX 3050 6GB Laptop GPU]  queueC=2[8]  queueG=0[16]")
                .as_deref(),
            Some("0: NVIDIA GeForce RTX 3050 6GB Laptop GPU")
        );
        assert_eq!(parse_gpu("12.50%"), None);
        assert_eq!(parse_gpu("[warn] something"), None);
        assert_eq!(
            classify_error("vkCreateDevice failed: Invalid GPU").0,
            "ERRORS.GPU_ERROR.TITLE"
        );
        assert_eq!(
            classify_error("Failed to open: could not read").0,
            "ERRORS.READ_WRITE_ERROR.TITLE"
        );
        assert_eq!(classify_error("boom").0, "ERRORS.GENERIC_ERROR.TITLE");
    }

    #[test]
    fn scale_from_name() {
        assert_eq!(model_scale("realesr-animevideov3-x2"), 2);
        assert_eq!(model_scale("foo-3x"), 3);
        assert_eq!(model_scale("ultrasharp-4x"), 4);
    }

    #[test]
    fn output_names() {
        let mut j = job();
        let out = j.output_file(Path::new("C:/a/cat.jpg"), Path::new("D:/out"));
        assert_eq!(out, Path::new("D:/out/cat_upscayl_4x_ultrasharp-4x.png"));
        j.custom_width = Some(1920);
        j.format = Format::Webp;
        assert_eq!(
            j.batch_dir(Path::new("D:/out")),
            Path::new("D:/out/upscayl_webp_ultrasharp-4x_1920px")
        );
    }

    #[test]
    fn args_match_electron() {
        let mut j = job();
        // Model's native scale: no -s.
        assert_eq!(
            flags(&j.args(Path::new("i"), Path::new("o"), false)),
            ["-i", "-o", "-m", "-n", "-f", "-c"]
        );
        j.scale = 2;
        j.tile = Some(256);
        j.gpu = Some("1".into());
        j.tta = true;
        assert_eq!(
            flags(&j.args(Path::new("i"), Path::new("o"), false)),
            ["-i", "-o", "-s", "-m", "-n", "-g", "-f", "-c", "-t", "-x"]
        );
        // First pass of double upscale skips -w/-c/-x; custom width also drops -s.
        j.custom_width = Some(800);
        assert_eq!(
            flags(&j.args(Path::new("i"), Path::new("o"), true)),
            ["-i", "-o", "-m", "-n", "-g", "-f", "-t"]
        );
    }
}

#[cfg(test)]
mod e2e {
    use super::*;

    // Real run against the bundled binary + sample image; needs a GPU.
    #[test]
    #[ignore]
    fn upscales_sample() {
        let input = std::path::absolute("../to_upscale.jpeg").unwrap();
        let mut j = tests_job();
        j.model = "upscayl-lite-4x".into();
        let out = std::env::temp_dir().join("upscayl_gpui_e2e.png");
        let mut last = 0.0;
        run_pass(&j.args(&input, &out, false), &Control::default(), |l| {
            if let Some(p) = parse_progress(l) {
                last = p;
            }
        })
        .unwrap();
        assert!(out.exists() && last > 0.0);
        std::fs::remove_file(out).unwrap();
    }

    #[test]
    fn copies_metadata_between_jpegs() {
        let src = std::path::absolute("../to_upscale.jpeg").unwrap();
        let dst = std::env::temp_dir().join("upscayl_gpui_meta.jpg");
        std::fs::copy(&src, &dst).unwrap();
        // A source without EXIF may be an Err; what matters is the output stays a valid image.
        let _ = copy_metadata(&src, &dst);
        let size = imagesize::size(&dst);
        std::fs::remove_file(&dst).ok();
        assert!(size.is_ok());
    }

    #[test]
    #[ignore]
    fn stop_kills_pass() {
        let input = std::path::absolute("../to_upscale.jpeg").unwrap();
        let out = std::env::temp_dir().join("upscayl_gpui_stop.png");
        let control = std::sync::Arc::new(Control::default());
        let c2 = control.clone();
        let mut stopped = false;
        let r = run_pass(&tests_job().args(&input, &out, false), &control, |_| {
            if !stopped {
                stopped = true;
                let c3 = c2.clone();
                std::thread::spawn(move || c3.stop());
            }
        });
        assert_eq!(r, Err("Đã dừng".into()));
        std::fs::remove_file(out).ok();
    }

    fn tests_job() -> Job {
        Job {
            model: "ultrasharp-4x".into(),
            custom_models_dir: None,
            scale: 4,
            format: Format::Png,
            compression: 0,
            custom_width: None,
            tile: None,
            gpu: None,
            tta: false,
        }
    }
}
