// Release build is a GUI app: no console window behind it.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod i18n;
mod settings;
mod theme;
mod upscale;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::ease_out_quint;

use futures::{StreamExt, channel::mpsc};
use gpui::{
    Animation, AnimationExt, AnyElement, App, Application, Bounds, ClickEvent, ClipboardEntry,
    ClipboardItem, Context, Div, ElementId, ExternalPaths, FocusHandle, FontWeight, ImageFormat,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit,
    PathPromptOptions, Pixels, Point, SharedString, Stateful, Window, WindowBounds, WindowOptions,
    canvas, div, img, prelude::*, px, relative, rgb, rgba, size,
};

use settings::{RunKind, Settings, Theme};
use theme::{SANS, SERIF, pal};
use upscale::{Control, Format};

const MAX_LOG: usize = 500;
const TOAST_SECS: u64 = 4;
const ZOOMS: [u32; 5] = [100, 150, 200, 300, 400];
const LENS_ZOOM: f32 = 4.0;
const LENS_W: f32 = 320.;
const LENS_H: f32 = 160.;

const URL_GITHUB: &str = "https://github.com/upscayl/upscayl";
const URL_TEAM: &str = "https://github.com/upscayl";
const URL_DOCS: &str = "https://docs.upscayl.org/";
const URL_DONATE: &str = "https://buymeacoffee.com/fossisthefuture";
const URL_CUSTOM_MODELS: &str = "https://github.com/upscayl/custom-models/blob/main/README.md";
const URL_VIDEO: &str = "https://www.youtube.com/watch?v=3M77flVZlVY";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Drag {
    Scale,
    Compression,
    Compare,
}

#[derive(PartialEq)]
enum Tab {
    Upscayl,
    Settings,
}

enum Status {
    Idle,
    Running {
        pass: usize,
        passes: usize,
        pct: f32,
        converting: bool,
    },
    Done(PathBuf),
    /// Shown as a banner that stays until dismissed.
    Error(String),
}

#[derive(Clone, Copy, PartialEq)]
enum ToastKind {
    Success,
    Info,
}

/// Short-lived note that hides itself after TOAST_SECS.
struct Toast {
    id: usize,
    kind: ToastKind,
    text: SharedString,
}

/// Blocking questions.
enum Confirm {
    ResetSettings,
    SuggestJpg,
}

#[derive(Clone, Copy, PartialEq)]
enum Variant {
    Primary,
    Secondary,
    Selected,
    Ghost,
    Danger,
}

/// Number/text inputs (GPUI has no text input widget, so these take digits from on_key_down).
#[derive(Clone, Copy, PartialEq)]
enum Field {
    GpuId,
    Tile,
    Width,
}

struct AppView {
    s: Settings,
    focus: FocusHandle,
    tab: Tab,
    batch: bool,
    /// An image file, or a folder in batch mode.
    input: Option<PathBuf>,
    input_size: Option<(u32, u32)>,
    status: Status,
    control: Option<Arc<Control>>,
    started: Option<Instant>,
    logs: Vec<SharedString>,
    gpus: Vec<String>,
    models: Vec<String>,
    model_menu: bool,
    sidebar: bool,
    more_open: bool,
    compare: f32,
    dragging: Option<Drag>,
    /// Element bounds, written during prepaint so mouse positions can be mapped to values.
    bounds: Rc<RefCell<HashMap<Drag, Bounds<Pixels>>>>,
    mouse: Option<Point<Pixels>>,
    toast: Option<Toast>,
    toast_seq: usize,
    confirm: Option<Confirm>,
    editing: Option<Field>,
    onboarding_step: usize,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl AppView {
    fn new(cx: &mut Context<Self>) -> Self {
        let s = Settings::load();
        theme::set(s.theme);
        let mut view = Self {
            s,
            focus: cx.focus_handle(),
            tab: Tab::Upscayl,
            batch: false,
            input: None,
            input_size: None,
            status: Status::Idle,
            control: None,
            started: None,
            logs: Vec::new(),
            gpus: Vec::new(),
            models: Vec::new(),
            model_menu: false,
            sidebar: true,
            more_open: false,
            compare: 0.5,
            dragging: None,
            bounds: Default::default(),
            mouse: None,
            toast: None,
            toast_seq: 0,
            confirm: None,
            editing: None,
            onboarding_step: 0,
        };
        view.refresh_models();
        view
    }

    fn t(&self, key: &str) -> SharedString {
        i18n::t(&self.s.language, key).into()
    }

    fn log(&mut self, msg: impl Into<SharedString>) {
        self.logs.push(msg.into());
        if self.logs.len() > MAX_LOG {
            self.logs.remove(0);
        }
    }

    fn toast(&mut self, kind: ToastKind, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.toast_seq += 1;
        let id = self.toast_seq;
        let text = text.into();
        self.log(text.clone());
        self.toast = Some(Toast { id, kind, text });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(TOAST_SECS))
                .await;
            this.update(cx, |v, cx| {
                // A newer toast may have replaced this one; leave it alone.
                if v.toast.as_ref().is_some_and(|t| t.id == id) {
                    v.toast = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// System notification, like electron/utils/show-notification.ts.
    fn notify_os(&self, title: &str, body: &str) {
        if self.s.notifications_off {
            return;
        }
        let (title, body) = (title.to_string(), body.to_string());
        std::thread::spawn(move || {
            notify_rust::Notification::new()
                .appname("Upscayl")
                .summary(&title)
                .body(&body)
                .show()
                .ok();
        });
    }

    fn save(&mut self) {
        if let Err(e) = self.s.save() {
            self.log(format!("Settings not saved: {e}"));
        }
    }

    fn change(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Settings)) {
        f(&mut self.s);
        theme::set(self.s.theme);
        self.save();
        cx.notify();
    }

    fn refresh_models(&mut self) {
        self.models = upscale::list_models(self.s.custom_models_dir.as_deref());
        if !self.models.contains(&self.s.model) {
            self.s.model = Settings::default().model;
        }
    }

    fn model_name(&self, id: &str) -> String {
        let key = format!("APP.MODEL_SELECTION.MODELS.{id}.NAME");
        let name = i18n::t(&self.s.language, &key);
        if name == key { id.to_string() } else { name }
    }

    fn running(&self) -> bool {
        matches!(self.status, Status::Running { .. })
    }

    fn set_input(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        // Swapping the input mid-run would pair the old result with the new input.
        if self.running() {
            return;
        }
        if path.is_dir() {
            self.batch = true;
            self.input_size = None;
        } else if upscale::is_image(&path) {
            self.batch = false;
            self.input_size = imagesize::size(&path)
                .ok()
                .map(|s| (s.width as u32, s.height as u32));
        } else {
            let msg = self.t("ERRORS.INVALID_IMAGE_ERROR.DESCRIPTION");
            self.toast(ToastKind::Info, msg, cx);
            return;
        }
        self.input = Some(path);
        self.status = Status::Idle;
        self.compare = 0.5;
        self.more_open = false;
        cx.notify();
    }

    /// Port of paste-image.ts: clipboard image bytes go to a temp file, a copied file path is used as is.
    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(item) = cx.read_from_clipboard() {
            for entry in item.entries() {
                match entry {
                    ClipboardEntry::Image(image) => {
                        let ext = match image.format {
                            ImageFormat::Png => "png",
                            ImageFormat::Jpeg => "jpg",
                            ImageFormat::Webp => "webp",
                            _ => continue,
                        };
                        let path = std::env::temp_dir()
                            .join(format!("upscayl-paste-{}.{ext}", unix_now()));
                        match std::fs::write(&path, &image.bytes) {
                            Ok(()) => self.set_input(path, cx),
                            Err(e) => {
                                let msg = i18n::td(
                                    &self.s.language,
                                    "ERRORS.READ_WRITE_ERROR.DESCRIPTION",
                                    &e.to_string(),
                                );
                                self.toast(ToastKind::Info, msg, cx);
                            }
                        }
                        return;
                    }
                    ClipboardEntry::String(s) => {
                        let path = PathBuf::from(s.text().trim().trim_matches('"'));
                        if path.exists() {
                            self.set_input(path, cx);
                            return;
                        }
                    }
                }
            }
        }
        let msg = self.t("ERRORS.INVALID_IMAGE_ERROR.CLIPBOARD_DESCRIPTION");
        self.toast(ToastKind::Info, msg, cx);
    }

    fn on_key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        if k.modifiers.control && k.key == "v" {
            self.paste(cx);
            return;
        }
        let Some(field) = self.editing else { return };
        match k.key.as_str() {
            "enter" | "escape" | "tab" => self.editing = None,
            "backspace" => match field {
                Field::GpuId => {
                    self.s.gpu_id.pop();
                }
                Field::Tile => self.s.tile /= 10,
                Field::Width => self.s.custom_width /= 10,
            },
            key if key.chars().count() == 1 => {
                let c = key.chars().next().unwrap();
                match field {
                    Field::GpuId
                        if (c.is_ascii_digit() || c == ',') && self.s.gpu_id.len() < 16 =>
                    {
                        self.s.gpu_id.push(c)
                    }
                    Field::Tile | Field::Width if c.is_ascii_digit() => {
                        let v = if field == Field::Tile {
                            &mut self.s.tile
                        } else {
                            &mut self.s.custom_width
                        };
                        *v = (*v * 10 + c.to_digit(10).unwrap()).min(99_999);
                    }
                    _ => return,
                }
            }
            _ => return,
        }
        self.save();
        cx.notify();
    }

    fn prompt(
        &mut self,
        dirs: bool,
        cx: &mut Context<Self>,
        on_pick: impl FnOnce(&mut Self, PathBuf, &mut Context<Self>) + 'static,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: !dirs,
            directories: dirs,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            // Ok(Ok(Some(paths))) = user picked; anything else = cancelled or failed.
            if let Ok(Ok(Some(mut paths))) = rx.await {
                if let Some(p) = paths.pop() {
                    this.update(cx, |v, cx| on_pick(v, p, cx)).ok();
                }
            }
        })
        .detach();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.input.clone() else {
            let msg = self.t("ERRORS.NO_IMAGE_ERROR.DESCRIPTION");
            self.toast(ToastKind::Info, msg, cx);
            return;
        };
        if self.running() {
            return;
        }
        let job = self.s.job();
        let out_dir = match &self.s.output_dir {
            Some(d) => d.clone(),
            None if self.batch => input.clone(),
            None => input.parent().map(Path::to_path_buf).unwrap_or_default(),
        };
        let kind = if self.batch {
            RunKind::Batch
        } else if self.s.double {
            RunKind::Double
        } else {
            RunKind::Image
        };

        let (target, passes): (PathBuf, Vec<Vec<OsString>>) = if self.batch {
            let dir = job.batch_dir(&out_dir);
            if let Err(e) = std::fs::create_dir_all(&dir) {
                self.status = Status::Error(format!("write {}: {e}", dir.display()));
                cx.notify();
                return;
            }
            let args = job.args(&input, &dir, false);
            (dir, vec![args])
        } else {
            let out = job.output_file(&input, &out_dir);
            if out.exists() && !self.s.overwrite {
                self.status = Status::Done(out);
                let msg = self.t("GPUI.ALREADY_DONE");
                self.toast(ToastKind::Info, msg, cx);
                return;
            }
            let passes = if self.s.double {
                vec![job.args(&input, &out, true), job.args(&out, &out, false)]
            } else {
                vec![job.args(&input, &out, false)]
            };
            (out, passes)
        };

        let total = passes.len();
        let control = Arc::new(Control::default());
        self.control = Some(control.clone());
        self.started = Some(Instant::now());
        self.status = Status::Running {
            pass: 1,
            passes: total,
            pct: 0.0,
            converting: false,
        };
        self.toast = None;
        self.more_open = false;
        self.log(format!(
            "Upscayl: {} → {}",
            input.display(),
            target.display()
        ));
        cx.notify();

        let copy_meta = self.s.copy_metadata;
        let batch = self.batch;
        let (src, dst) = (input.clone(), target.clone());
        let (tx, mut rx) = mpsc::unbounded::<(usize, String)>();
        // Blocking process I/O runs off the UI thread; tx drops when it ends, closing rx.
        let worker = cx.background_executor().spawn(async move {
            for (i, args) in passes.iter().enumerate() {
                upscale::run_pass(args, &control, |line| {
                    tx.unbounded_send((i, line.to_string())).ok();
                })?;
            }
            // Ok(Some(e)) = upscaled fine, but metadata copy failed.
            if !copy_meta {
                return Ok(None);
            }
            if !batch {
                return Ok(upscale::copy_metadata(&src, &dst).err());
            }
            // Batch: like batch-upscayl.ts, copy for each output whose name matches an input file.
            let mut err = None;
            for out in std::fs::read_dir(&dst).into_iter().flatten().flatten() {
                let original = src.join(out.file_name());
                if original.exists() {
                    if let Err(e) = upscale::copy_metadata(&original, &out.path()) {
                        err = Some(e);
                    }
                }
            }
            Ok::<Option<String>, String>(err)
        });
        cx.spawn(async move |this, cx| {
            while let Some((i, line)) = rx.next().await {
                this.update(cx, |v, cx| {
                    if let Some(pct) = upscale::parse_progress(&line) {
                        v.status = Status::Running {
                            pass: i + 1,
                            passes: total,
                            pct,
                            converting: false,
                        };
                    } else {
                        if line.contains("Resizing") {
                            if let Status::Running { converting, .. } = &mut v.status {
                                *converting = true;
                            }
                        }
                        if let Some(gpu) = upscale::parse_gpu(&line) {
                            if !v.gpus.contains(&gpu) {
                                v.gpus.push(gpu);
                            }
                        }
                        v.log(line);
                    }
                    cx.notify();
                })
                .ok();
            }
            let result = worker.await;
            this.update(cx, |v, cx| v.finish(result, kind, target, cx))
                .ok();
        })
        .detach();
    }

    fn finish(
        &mut self,
        result: Result<Option<String>, String>,
        kind: RunKind,
        target: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let stopped = self.control.take().is_some_and(|c| c.is_stopped());
        let ms = self
            .started
            .take()
            .map_or(0, |s| s.elapsed().as_millis() as u64);
        match result {
            _ if stopped => {
                self.status = Status::Idle;
                let msg = self.t("GPUI.STOPPED");
                self.toast(ToastKind::Info, msg, cx);
            }
            Ok(meta_err) => {
                self.s.stats.record(kind, ms, unix_now());
                self.save();
                let name = target
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                self.status = Status::Done(target);
                self.notify_os("Upscayled", "Image upscayled successfully!");
                let (kind, msg) = match meta_err {
                    Some(e) => (
                        ToastKind::Info,
                        i18n::td(&self.s.language, "ERRORS.METADATA_ERROR.DESCRIPTION", &e),
                    ),
                    None => (
                        ToastKind::Success,
                        i18n::td(&self.s.language, "GPUI.SAVED", &name),
                    ),
                };
                self.toast(kind, msg, cx);
            }
            Err(e) => {
                self.log(format!("Error: {e}"));
                self.notify_os("Upscayl Failure", "Failed to upscale image!");
                self.status = Status::Error(e);
            }
        }
        cx.notify();
    }

    fn drag_to(&mut self, kind: Drag, x: Pixels) {
        let Some(b) = self.bounds.borrow().get(&kind).copied() else {
            return;
        };
        if b.size.width <= px(0.) {
            return;
        }
        let f = ((x - b.origin.x) / b.size.width).clamp(0.0, 1.0);
        match kind {
            Drag::Scale => self.s.scale = 1 + (f * 15.0).round() as u32,
            Drag::Compression => self.s.compression = (f * 100.0).round() as u8,
            Drag::Compare => self.compare = f,
        }
    }

    fn end_drag(&mut self) {
        if let Some(kind) = self.dragging.take() {
            if kind != Drag::Compare {
                self.save();
            }
        }
    }

    // ---------- widgets that need state ----------

    fn slider(&self, kind: Drag, frac: f32, cx: &mut Context<Self>) -> Div {
        let p = pal();
        let bounds = self.bounds.clone();
        div()
            .relative()
            .h(px(20.))
            .w_full()
            .flex()
            .items_center()
            .cursor_pointer()
            .child(
                canvas(
                    move |b, _, _| {
                        bounds.borrow_mut().insert(kind, b);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .h(px(4.))
                    .w_full()
                    .rounded_full()
                    .bg(rgb(p.hover))
                    .child(
                        div()
                            .h_full()
                            .w(relative(frac))
                            .rounded_full()
                            .bg(rgb(p.accent)),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(relative(frac))
                    .ml(px(-8.))
                    .size(px(16.))
                    .rounded_full()
                    .border_2()
                    .border_color(rgb(p.accent))
                    .bg(rgb(p.surface)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.dragging = Some(kind);
                    this.drag_to(kind, e.position.x);
                    cx.notify();
                }),
            )
    }

    fn field(
        &self,
        id: &'static str,
        field: Field,
        text: String,
        placeholder: SharedString,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = pal();
        let editing = self.editing == Some(field);
        div()
            .id(id)
            .flex()
            .items_center()
            .px_3()
            .py_1p5()
            .rounded_lg()
            .border_1()
            .border_color(rgb(if editing { p.accent } else { p.border }))
            .bg(rgb(p.surface))
            .cursor_text()
            .child(if text.is_empty() && !editing {
                div().text_color(rgb(p.muted)).child(placeholder)
            } else {
                div().child(text)
            })
            .when(editing, |d| {
                d.child(div().w(px(1.5)).h(px(14.)).bg(rgb(p.accent)))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    this.editing = Some(field);
                    this.focus.focus(window);
                    // Keep the root's "click elsewhere ends editing" handler from firing.
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
    }

    fn choice<T: PartialEq + Copy + 'static>(
        &self,
        id: &'static str,
        options: &[(T, SharedString)],
        current: T,
        cx: &mut Context<Self>,
        set: fn(&mut Settings, T),
    ) -> Div {
        div()
            .flex()
            .flex_wrap()
            .gap_1()
            .children(options.iter().enumerate().map(|(i, (value, label))| {
                let value = *value;
                let v = if value == current {
                    Variant::Selected
                } else {
                    Variant::Secondary
                };
                button((id, i), label.clone(), v).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| this.change(cx, |s| set(s, value)),
                ))
            }))
    }

    fn setting_toggle(
        &self,
        id: &'static str,
        title: &str,
        desc: &str,
        on: bool,
        cx: &mut Context<Self>,
        flip: fn(&mut Settings),
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                toggle(id, self.t(title), on).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.change(cx, flip)),
                ),
            )
            .when(!desc.is_empty(), |d| d.child(muted(self.t(desc))))
    }

    // ---------- sidebar ----------

    fn render_upscayl_tab(&mut self, cx: &mut Context<Self>) -> Div {
        let p = pal();
        let running = self.running();
        let builtin: Vec<String> = self
            .models
            .iter()
            .filter(|m| upscale::BUILTIN_MODELS.contains(&m.as_str()))
            .cloned()
            .collect();
        let custom: Vec<String> = self
            .models
            .iter()
            .filter(|m| !upscale::BUILTIN_MODELS.contains(&m.as_str()))
            .cloned()
            .collect();
        let model_item = |this: &Self, m: &String, cx: &mut Context<Self>| {
            let m2 = m.clone();
            let selected = *m == this.s.model;
            let desc_key = format!("APP.MODEL_SELECTION.MODELS.{m}.DESCRIPTION");
            let desc = i18n::t(&this.s.language, &desc_key);
            div()
                .id(SharedString::from(format!("model-{m}")))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .rounded_md()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(this.model_name(m))
                        .when(desc != desc_key, |d| d.child(muted(desc))),
                )
                .when(selected, |d| {
                    d.child(div().text_color(rgb(p.accent)).child("✓"))
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.model_menu = false;
                    let m = m2.clone();
                    this.change(cx, |s| s.model = m);
                }))
        };
        let builtin_items: Vec<_> = builtin.iter().map(|m| model_item(self, m, cx)).collect();
        let custom_items: Vec<_> = custom.iter().map(|m| model_item(self, m, cx)).collect();

        let step4 = match self.input_size {
            Some((w, h)) if !self.batch => {
                let (tw, th) = self.s.target_size(w, h);
                format!(
                    "{}{w}x{h}{}{tw}x{th}",
                    self.t("APP.SCALE_SELECTION.FROM_TITLE"),
                    self.t("APP.SCALE_SELECTION.TO_TITLE")
                )
            }
            _ => String::new(),
        };
        let scale = self.s.scale;

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                toggle("batch", self.t("APP.BATCH_MODE.TITLE"), self.batch).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        if !this.running() {
                            this.batch = !this.batch;
                            this.input = None;
                            this.input_size = None;
                            this.status = Status::Idle;
                            cx.notify();
                        }
                    },
                )),
            )
            .when(self.batch, |d| {
                d.child(muted(self.t("APP.BATCH_MODE.DESCRIPTION")))
            })
            .child(step(self.t("APP.FILE_SELECTION.TITLE")))
            .child(
                button(
                    "pick",
                    self.t(if self.batch {
                        "APP.FILE_SELECTION.BATCH_MODE_TYPE"
                    } else {
                        "APP.FILE_SELECTION.SINGLE_MODE_TYPE"
                    }),
                    Variant::Secondary,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    let batch = this.batch;
                    this.prompt(batch, cx, |v, p, cx| v.set_input(p, cx));
                })),
            )
            .when_some(self.input.as_ref(), |d, path| {
                d.child(muted(path.display().to_string()))
            })
            .child(step(self.t("APP.MODEL_SELECTION.TITLE")))
            .child(muted(self.t("APP.MODEL_SELECTION.DESCRIPTION")))
            .child(
                div()
                    .id("model")
                    .flex()
                    .justify_between()
                    .items_center()
                    .px_3()
                    .py_1p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(if self.model_menu { p.accent } else { p.border }))
                    .bg(rgb(p.surface))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .child(self.model_name(&self.s.model))
                    .child(div().text_color(rgb(p.muted)).child(if self.model_menu {
                        "▴"
                    } else {
                        "▾"
                    }))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.model_menu = !this.model_menu;
                        cx.notify();
                    })),
            )
            .when(self.model_menu, |d| {
                d.child(appear(
                    div()
                        .flex()
                        .flex_col()
                        .p_1()
                        .rounded_lg()
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.bg))
                        .shadow_lg()
                        .children(builtin_items)
                        .when(!custom_items.is_empty(), |d| {
                            d.child(
                                div().px_3().pt_2().pb_1().child(muted(
                                    self.t("APP.MODEL_SELECTION.IMPORTED_CUSTOM_MODELS"),
                                )),
                            )
                            .children(custom_items)
                        }),
                    "model-menu",
                ))
            })
            .when(!self.batch, |d| {
                d.child(self.setting_toggle(
                    "double",
                    "APP.DOUBLE_UPSCAYL.TITLE",
                    "",
                    self.s.double,
                    cx,
                    |s| s.double = !s.double,
                ))
                .when(self.s.double, |d| {
                    d.child(muted(self.t("APP.DOUBLE_UPSCAYL.DESCRIPTION")))
                })
            })
            .child(div().mt_1().child(if self.s.use_custom_width {
                format!(
                    "{} ({}px)",
                    self.t("SETTINGS.CUSTOM_INPUT_RESOLUTION.TITLE"),
                    self.s.custom_width
                )
            } else {
                format!("{} ({scale}x)", self.t("SETTINGS.IMAGE_SCALE.TITLE"))
            }))
            .when(!self.s.use_custom_width, |d| {
                d.child(self.slider(Drag::Scale, (scale - 1) as f32 / 15.0, cx))
                    .when(scale > 4, |d| {
                        d.child(muted(self.t("SETTINGS.IMAGE_SCALE.DESCRIPTION")))
                    })
                    .when(scale > 5, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(rgb(p.danger))
                                .child(self.t("SETTINGS.IMAGE_SCALE.WARNING")),
                        )
                    })
            })
            .child(step(self.t("APP.OUTPUT_PATH_SELECTION.TITLE")))
            .child(muted(match &self.s.output_dir {
                Some(d) => d.display().to_string().into(),
                None if self.batch => self.t("APP.OUTPUT_PATH_SELECTION.DEFAULT_FOLDER_PATH"),
                None => self.t("APP.OUTPUT_PATH_SELECTION.DEFAULT_IMG_PATH"),
            }))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            "out",
                            self.t("APP.OUTPUT_PATH_SELECTION.BUTTON_TITLE"),
                            Variant::Secondary,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.prompt(true, cx, |v, p, cx| {
                                    v.change(cx, |s| s.output_dir = Some(p))
                                });
                            },
                        )),
                    )
                    .when(self.s.output_dir.is_some(), |d| {
                        d.child(
                            button("out-clear", self.t("GPUI.CLEAR"), Variant::Ghost).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.change(cx, |s| s.output_dir = None)
                                }),
                            ),
                        )
                    }),
            )
            .child(step(self.t("APP.SCALE_SELECTION.TITLE")))
            .when(!step4.is_empty(), |d| d.child(muted(step4)))
            .child(
                button(
                    "go",
                    self.t(if running {
                        "APP.SCALE_SELECTION.IN_PROGRESS_BUTTON_TITLE"
                    } else {
                        "APP.SCALE_SELECTION.START_BUTTON_TITLE"
                    }),
                    Variant::Primary,
                )
                .when(running || self.input.is_none(), |b| b.opacity(0.6))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start(cx))),
            )
    }

    fn render_settings_tab(&mut self, cx: &mut Context<Self>) -> Div {
        let p = pal();
        let mut langs: Vec<(&'static str, SharedString)> = i18n::LOCALES
            .iter()
            .map(|(code, name, _)| (*code, SharedString::from(*name)))
            .collect();
        langs.sort_by(|a, b| a.1.cmp(&b.1));
        let current_lang = self.s.language.clone();
        let lang_items = langs.iter().map(|(code, name)| {
            let code = *code;
            button(
                SharedString::from(format!("lang-{code}")),
                name.clone(),
                if code == current_lang {
                    Variant::Selected
                } else {
                    Variant::Secondary
                },
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.change(cx, |s| s.language = code.into())
            }))
        });
        let themes = [
            (Theme::Dark, SharedString::from("Dark")),
            (Theme::Light, SharedString::from("Light")),
        ];
        let formats: Vec<(Format, SharedString)> = Format::ALL
            .iter()
            .map(|f| (*f, f.ext().to_uppercase().into()))
            .collect();
        let auto = self.t("GPUI.AUTO");
        let logs_text = self.logs.join("\n");
        let system_info = [
            format!("OS: Windows ({})", std::env::consts::ARCH),
            format!(
                "CPU threads: {}",
                std::thread::available_parallelism().map_or(0, |n| n.get())
            ),
            format!("App: {}", env!("CARGO_PKG_VERSION")),
        ]
        .into_iter()
        .chain(self.gpus.iter().map(|g| format!("GPU {g}")))
        .collect::<Vec<_>>();
        let mailto = format!(
            "mailto:support@upscayl.org?subject=Upscayl%20Issue&body=Upscayl%20GPUI%20{}",
            env!("CARGO_PKG_VERSION")
        );

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading(self.t("SETTINGS.LANGUAGE.TITLE")))
            .child(div().flex().flex_wrap().gap_1().children(lang_items))
            .child(heading(self.t("SETTINGS.THEME.TITLE")))
            .child(self.choice("theme", &themes, self.s.theme, cx, |s, v| s.theme = v))
            .child(heading(self.t("SETTINGS.IMAGE_FORMAT.TITLE")))
            .child(self.choice("fmt", &formats, self.s.format, cx, |s, v| s.format = v))
            .child(heading(format!(
                "{} ({}%)",
                self.t("SETTINGS.IMAGE_COMPRESSION.TITLE"),
                self.s.compression
            )))
            .child(self.slider(Drag::Compression, self.s.compression as f32 / 100.0, cx))
            .child(muted(self.t("SETTINGS.IMAGE_COMPRESSION.DESCRIPTION")))
            .child(heading(self.t("SETTINGS.COPY_METADATA.TITLE")))
            .child(
                toggle(
                    "meta",
                    self.t("SETTINGS.COPY_METADATA.DESCRIPTION"),
                    self.s.copy_metadata,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    let on = !this.s.copy_metadata;
                    this.change(cx, |s| s.copy_metadata = on);
                    if on && this.s.format != Format::Jpg {
                        this.confirm = Some(Confirm::SuggestJpg);
                    }
                })),
            )
            .when(self.s.copy_metadata && self.s.format != Format::Jpg, |d| {
                d.child(muted(self.t("WARNING.METADATA_FORMAT.DESCRIPTION")))
            })
            .child(heading(self.t("SETTINGS.CUSTOM_INPUT_RESOLUTION.TITLE")))
            .child(self.setting_toggle(
                "cw",
                "SETTINGS.CUSTOM_INPUT_RESOLUTION.DESCRIPTION",
                "",
                self.s.use_custom_width,
                cx,
                |s| s.use_custom_width = !s.use_custom_width,
            ))
            .when(self.s.use_custom_width, |d| {
                d.child(self.field(
                    "cw-field",
                    Field::Width,
                    self.s.custom_width.to_string(),
                    "1920".into(),
                    cx,
                ))
            })
            .child(heading(self.t("SETTINGS.CUSTOM_TILE_SIZE.TITLE")))
            .child(self.field(
                "tile-field",
                Field::Tile,
                if self.s.tile == 0 {
                    String::new()
                } else {
                    self.s.tile.to_string()
                },
                auto.clone(),
                cx,
            ))
            .child(muted(self.t("SETTINGS.CUSTOM_TILE_SIZE.DESCRIPTION")))
            .child(heading(self.t("SETTINGS.GPU_ID_INPUT.TITLE")))
            .child(self.field("gpu-field", Field::GpuId, self.s.gpu_id.clone(), auto, cx))
            .child(muted(self.t("SETTINGS.GPU_ID_INPUT.DESCRIPTION")))
            .child(muted(
                self.t("SETTINGS.GPU_ID_INPUT.ADDITIONAL_DESCRIPTION"),
            ))
            .child(heading(self.t("SETTINGS.TTA_MODE.TITLE")))
            .child(self.setting_toggle(
                "tta",
                "SETTINGS.TTA_MODE.TITLE",
                "SETTINGS.TTA_MODE.DESCRIPTION",
                self.s.tta,
                cx,
                |s| s.tta = !s.tta,
            ))
            .child(heading(self.t("SETTINGS.OVERWRITE_TOGGLE.TITLE")))
            .child(self.setting_toggle(
                "ow",
                "SETTINGS.OVERWRITE_TOGGLE.TITLE",
                "SETTINGS.OVERWRITE_TOGGLE.DESCRIPTION",
                self.s.overwrite,
                cx,
                |s| s.overwrite = !s.overwrite,
            ))
            .child(heading(self.t("SETTINGS.SAVE_OUTPUT_FOLDER.TITLE")))
            .child(self.setting_toggle(
                "remember",
                "SETTINGS.SAVE_OUTPUT_FOLDER.TITLE",
                "SETTINGS.SAVE_OUTPUT_FOLDER.DESCRIPTION",
                self.s.remember_output,
                cx,
                |s| s.remember_output = !s.remember_output,
            ))
            .child(heading(self.t("SETTINGS.TURN_OFF_NOTIFICATIONS.TITLE")))
            .child(self.setting_toggle(
                "notif",
                "SETTINGS.TURN_OFF_NOTIFICATIONS.TITLE",
                "SETTINGS.TURN_OFF_NOTIFICATIONS.DESCRIPTION",
                self.s.notifications_off,
                cx,
                |s| s.notifications_off = !s.notifications_off,
            ))
            .child(heading(self.t("SETTINGS.CUSTOM_MODELS.TITLE")))
            .child(muted(self.t("SETTINGS.CUSTOM_MODELS.DESCRIPTION")))
            .child(link(
                "cm-link",
                self.t("SETTINGS.CUSTOM_MODELS.LINK_TITLE"),
                URL_CUSTOM_MODELS,
            ))
            .when_some(self.s.custom_models_dir.as_ref(), |d, path| {
                d.child(muted(path.display().to_string()))
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            "cm",
                            self.t("SETTINGS.CUSTOM_MODELS.BUTTON_FOLDER"),
                            Variant::Secondary,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.prompt(true, cx, |v, p, cx| {
                                    v.s.custom_models_dir = Some(p);
                                    v.refresh_models();
                                    v.save();
                                    cx.notify();
                                });
                            },
                        )),
                    )
                    .when(self.s.custom_models_dir.is_some(), |d| {
                        d.child(
                            button("cm-clear", self.t("GPUI.CLEAR"), Variant::Ghost).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.s.custom_models_dir = None;
                                    this.refresh_models();
                                    this.save();
                                    cx.notify();
                                }),
                            ),
                        )
                    }),
            )
            .child(heading(self.t("SETTINGS.SYSTEM_INFO.TITLE")))
            .child(
                div()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.bg))
                    .text_xs()
                    .children(system_info.into_iter().map(|l| div().child(l))),
            )
            .child(heading(self.t("SETTINGS.SUPPORT.TITLE")))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        button(
                            "docs",
                            self.t("SETTINGS.SUPPORT.DOCS_BUTTON_TITLE"),
                            Variant::Secondary,
                        )
                        .on_click(|_, _, cx| cx.open_url(URL_DOCS)),
                    )
                    .child(
                        button(
                            "email",
                            self.t("SETTINGS.SUPPORT.EMAIL_BUTTON_TITLE"),
                            Variant::Secondary,
                        )
                        .on_click(move |_, _, cx| cx.open_url(&mailto)),
                    ),
            )
            .child(muted(self.t("SETTINGS.DONATE.DESCRIPTION")))
            .child(
                button(
                    "donate",
                    self.t("SETTINGS.DONATE.BUTTON_TITLE"),
                    Variant::Secondary,
                )
                .on_click(|_, _, cx| cx.open_url(URL_DONATE)),
            )
            .child(
                div().mt_2().child(
                    button(
                        "reset",
                        self.t("SETTINGS.RESET_SETTINGS.BUTTON_TITLE"),
                        Variant::Danger,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.confirm = Some(Confirm::ResetSettings);
                        cx.notify();
                    })),
                ),
            )
            .child(
                div()
                    .mt_3()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(div().font_family(SERIF).text_base().child("Logs"))
                    .child(
                        button(
                            "copy-logs",
                            self.t("SETTINGS.LOG_AREA.BUTTON_TITLE"),
                            Variant::Ghost,
                        )
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(logs_text.clone()));
                                let msg = this.t("SETTINGS.LOG_AREA.ON_COPY");
                                this.toast(ToastKind::Success, msg, cx);
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .id("logs")
                    .h(px(200.))
                    .overflow_y_scroll()
                    .p_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.bg))
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .when(self.logs.is_empty(), |d| {
                        d.child(self.t("SETTINGS.LOG_AREA.NO_LOGS"))
                    })
                    .children(self.logs.iter().cloned()),
            )
    }

    // ---------- main pane ----------

    fn render_main(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let content: AnyElement = match (&self.input, &self.status) {
            (None, _) => self.empty_state().into_any_element(),
            (Some(path), Status::Done(out)) if self.batch => center(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_family(SERIF)
                            .text_xl()
                            .child(self.t("APP.PROGRESS.BATCH.DONE_TITLE")),
                    )
                    .child(muted(format!(
                        "{} {}",
                        self.t("APP.PROGRESS.BATCH.SELECTED_FOLDER_TITLE"),
                        path.display()
                    )))
                    .child(muted(out.display().to_string())),
            )
            .into_any_element(),
            (Some(path), _) if self.batch => center(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_family(SERIF)
                            .text_xl()
                            .child(self.t("APP.PROGRESS.BATCH.SELECTED_FOLDER_TITLE")),
                    )
                    .child(muted(path.display().to_string())),
            )
            .into_any_element(),
            (Some(input), Status::Done(out)) => {
                if self.s.lens_view {
                    self.lens_view(input.clone(), out.clone(), cx)
                        .into_any_element()
                } else {
                    self.compare_view(input.clone(), out.clone(), cx)
                        .into_any_element()
                }
            }
            (Some(input), _) => img(input.clone())
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
        };

        let done = match &self.status {
            Status::Done(out) => Some(out.clone()),
            _ => None,
        };
        let show_more = self.input.is_some() && !self.batch && !self.running();

        div()
            .flex_1()
            .h_full()
            .relative()
            .overflow_hidden()
            .child(content)
            .child(
                div()
                    .absolute()
                    .top_3()
                    .right_3()
                    .flex()
                    .gap_2()
                    .when_some(done, |d, out| {
                        d.child(
                            button(
                                "reveal",
                                self.t("APP.PROGRESS.BATCH.OPEN_UPSCAYLED_FOLDER_TITLE"),
                                Variant::Secondary,
                            )
                            .on_click(move |_, _, cx| cx.reveal_path(&out)),
                        )
                    })
                    .when(show_more, |d| {
                        d.child(
                            button(
                                "more",
                                "⋯",
                                if self.more_open {
                                    Variant::Selected
                                } else {
                                    Variant::Secondary
                                },
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    this.more_open = !this.more_open;
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
            .when(self.more_open && show_more, |d| {
                d.child(self.more_options(cx))
            })
            .child(
                div().absolute().top_3().left_3().child(
                    button(
                        "side",
                        if self.sidebar { "‹" } else { "›" },
                        Variant::Secondary,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.sidebar = !this.sidebar;
                        cx.notify();
                    })),
                ),
            )
            .child(self.render_notices(cx))
            .into_any_element()
    }

    fn empty_state(&self) -> Div {
        let p = pal();
        let (title, desc) = if self.batch {
            (
                "APP.RIGHT_PANE_INFO.SELECT_FOLDER",
                "APP.RIGHT_PANE_INFO.SELECT_FOLDER_DESCRIPTION",
            )
        } else {
            (
                "APP.RIGHT_PANE_INFO.SELECT_IMAGE",
                "APP.RIGHT_PANE_INFO.SELECT_IMAGES_DESCRIPTION",
            )
        };
        center(
            div()
                .w(px(440.))
                .p_8()
                .rounded_2xl()
                .border_1()
                .border_color(rgb(p.border))
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(div().font_family(SERIF).text_2xl().child(self.t(title)))
                .child(div().text_center().child(muted(self.t(desc))))
                .when(!self.batch, |d| {
                    d.child(muted(self.t("APP.RIGHT_PANE_INFO.PASTE_IMAGE_DESCRIPTION")))
                }),
        )
    }

    /// Port of more-options-drawer.tsx: reset image, view type, zoom, usage stats.
    fn more_options(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = pal();
        let st = &self.s.stats;
        let secs = |ms: u64| format!("{:.1}s", ms as f64 / 1000.0);
        let last_used = st.last_used.map_or("-".to_string(), |t| {
            let ago = unix_now().saturating_sub(t);
            match ago {
                0..=59 => format!("{ago}s"),
                60..=3599 => format!("{}m", ago / 60),
                3600..=86_399 => format!("{}h", ago / 3600),
                _ => format!("{}d", ago / 86_400),
            }
        });
        let stats = [
            (
                "APP.MORE_OPTIONS_DRAWER.TOTAL_UPSCAYLS",
                st.total.to_string(),
            ),
            (
                "APP.MORE_OPTIONS_DRAWER.TOTAL_IMAGE_UPSCAYLS",
                st.image.to_string(),
            ),
            (
                "APP.MORE_OPTIONS_DRAWER.TOTAL_BATCH_UPSCAYLS",
                st.batch.to_string(),
            ),
            (
                "APP.MORE_OPTIONS_DRAWER.TOTAL_DOUBLE_UPSCAYLS",
                st.double.to_string(),
            ),
            (
                "APP.MORE_OPTIONS_DRAWER.AVERAGE_UPSCAYL_TIME",
                secs(st.average_ms),
            ),
            (
                "APP.MORE_OPTIONS_DRAWER.LAST_UPSCAYL_DURATION",
                secs(st.last_ms),
            ),
            ("APP.MORE_OPTIONS_DRAWER.LAST_USED_AT", last_used),
        ];
        let views = [
            (false, self.t("APP.MORE_OPTIONS_DRAWER.SLIDER_VIEW_TITLE")),
            (true, self.t("APP.MORE_OPTIONS_DRAWER.LENS_VIEW_TITLE")),
        ];
        let zooms: Vec<(u32, SharedString)> =
            ZOOMS.iter().map(|z| (*z, format!("{z}%").into())).collect();

        div()
            .id("more-panel")
            .absolute()
            .top(px(56.))
            .right_3()
            .w(px(300.))
            .p_4()
            .rounded_xl()
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.sidebar))
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_2()
            .text_sm()
            .occlude()
            .child(
                button(
                    "reset-img",
                    self.t("APP.MORE_OPTIONS_DRAWER.RESET_BUTTON_TITLE"),
                    Variant::Secondary,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.input = None;
                    this.input_size = None;
                    this.status = Status::Idle;
                    this.more_open = false;
                    cx.notify();
                })),
            )
            .child(self.choice("view", &views, self.s.lens_view, cx, |s, v| s.lens_view = v))
            .when(!self.s.lens_view, |d| {
                d.child(muted(self.t("APP.MORE_OPTIONS_DRAWER.ZOOM_AMOUNT_TITLE")))
                    .child(self.choice("zoom", &zooms, self.s.zoom, cx, |s, v| s.zoom = v))
            })
            .child(div().h(px(1.)).bg(rgb(p.border)).my_1())
            .children(stats.into_iter().map(|(k, v)| {
                div()
                    .flex()
                    .justify_between()
                    .child(muted(self.t(k)))
                    .child(div().text_xs().child(v))
            }))
    }

    /// Original on the left of the divider, result on the right, like slider-view.tsx. Zoom keeps the point under the mouse fixed.
    fn compare_view(&self, input: PathBuf, output: PathBuf, cx: &mut Context<Self>) -> Div {
        let p = pal();
        let bounds = self.bounds.clone();
        let c = self.compare.max(0.001);
        let z = self.s.zoom as f32 / 100.0;
        let b = self.bounds.borrow().get(&Drag::Compare).copied();
        // Stage = the zoomed image area, positioned inside the container.
        let (left, top, clip) = match (b, self.mouse) {
            (Some(b), Some(m)) if z > 1.0 && b.size.width > px(0.) => {
                let (mx, my) = (m.x - b.origin.x, m.y - b.origin.y);
                let (left, top) = (mx * (1.0 - z), my * (1.0 - z));
                // Divider sits at c of the container; express it as a fraction of the stage.
                let clip = ((b.size.width * c - left) / (b.size.width * z)).clamp(0.001, 1.0);
                (left, top, clip)
            }
            _ => (px(0.), px(0.), c),
        };
        let z = if left == px(0.) && top == px(0.) && clip == c {
            1.0
        } else {
            z
        };

        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .cursor_ew_resize()
            .child(
                canvas(
                    move |b, _, _| {
                        bounds.borrow_mut().insert(Drag::Compare, b);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(relative(z))
                    .h(relative(z))
                    .child(
                        img(output)
                            .absolute()
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .h_full()
                            .w(relative(clip))
                            .overflow_hidden()
                            .child(
                                // Width 1/clip of the clipped box = full stage width, so both images line up.
                                img(input)
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .h_full()
                                    .w(relative(1.0 / clip))
                                    .object_fit(ObjectFit::Contain),
                            ),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .h_full()
                    .left(relative(c))
                    .ml(px(-1.))
                    .w(px(2.))
                    .bg(rgb(p.text)),
            )
            .child(
                div()
                    .absolute()
                    .left(relative(c))
                    .top(relative(0.5))
                    .ml(px(-18.))
                    .mt(px(-18.))
                    .size(px(36.))
                    .rounded_full()
                    .border_2()
                    .border_color(rgb(0xffffff))
                    .bg(rgb(p.accent))
                    .text_color(rgb(p.on_accent))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .child("◀▶"),
            )
            .child(
                div()
                    .absolute()
                    .top_3()
                    .left(px(64.))
                    .child(tag(self.t("APP.SLIDER.ORIGINAL_TITLE"))),
            )
            .child(
                div()
                    .absolute()
                    .bottom_20()
                    .right_3()
                    .child(tag(self.t("APP.SLIDER.UPSCAYLED_TITLE"))),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                this.mouse = Some(e.position);
                if this.s.zoom > 100 {
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.dragging = Some(Drag::Compare);
                    this.drag_to(Drag::Compare, e.position.x);
                    cx.notify();
                }),
            )
    }

    /// Port of lens-view.tsx: original image, and a lens at the cursor showing original | upscaled at 4x.
    fn lens_view(&self, input: PathBuf, output: PathBuf, cx: &mut Context<Self>) -> Div {
        let p = pal();
        let bounds = self.bounds.clone();
        let b = self.bounds.borrow().get(&Drag::Compare).copied();

        // Where the image actually sits inside the container with object-fit: contain.
        let lens = match (b, self.mouse, self.input_size) {
            (Some(b), Some(m), Some((iw, ih))) if b.size.width > px(0.) && iw > 0 && ih > 0 => {
                let (bw, bh) = (b.size.width / px(1.), b.size.height / px(1.));
                let fit = (bw / iw as f32).min(bh / ih as f32);
                let (dw, dh) = (iw as f32 * fit, ih as f32 * fit);
                let (ox, oy) = ((bw - dw) / 2.0, (bh - dh) / 2.0);
                let (mx, my) = ((m.x - b.origin.x) / px(1.), (m.y - b.origin.y) / px(1.));
                let (fx, fy) = ((mx - ox) / dw, (my - oy) / dh);
                ((0.0..=1.0).contains(&fx) && (0.0..=1.0).contains(&fy))
                    .then_some((mx, my, fx, fy, dw, dh))
            }
            _ => None,
        };

        let half = |src: PathBuf, fx: f32, fy: f32, dw: f32, dh: f32| {
            let (zw, zh) = (dw * LENS_ZOOM, dh * LENS_ZOOM);
            div()
                .relative()
                .w(px(LENS_W / 2.))
                .h_full()
                .overflow_hidden()
                .child(
                    img(src)
                        .absolute()
                        .left(px(LENS_W / 4. - fx * zw))
                        .top(px(LENS_H / 2. - fy * zh))
                        .w(px(zw))
                        .h(px(zh))
                        .object_fit(ObjectFit::Fill),
                )
        };

        div()
            .relative()
            .size_full()
            .cursor_crosshair()
            .child(
                canvas(
                    move |b, _, _| {
                        bounds.borrow_mut().insert(Drag::Compare, b);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                img(input.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            )
            .when_some(lens, |d, (mx, my, fx, fy, dw, dh)| {
                d.child(
                    div()
                        .absolute()
                        .left(px(mx - LENS_W / 2.))
                        .top(px(my - LENS_H - 16.))
                        .w(px(LENS_W))
                        .h(px(LENS_H))
                        .flex()
                        .rounded_lg()
                        .overflow_hidden()
                        .border_2()
                        .border_color(rgb(p.accent))
                        .shadow_lg()
                        .child(half(input, fx, fy, dw, dh))
                        .child(div().w(px(2.)).h_full().bg(rgb(p.accent)))
                        .child(half(output, fx, fy, dw, dh)),
                )
            })
            .child(
                div()
                    .absolute()
                    .bottom_20()
                    .left(px(64.))
                    .flex()
                    .gap_2()
                    .child(tag(self.t("APP.MODEL_SELECTION.BEFORE")))
                    .child(tag(self.t("APP.MODEL_SELECTION.AFTER"))),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                this.mouse = Some(e.position);
                cx.notify();
            }))
    }

    /// Bottom stack: error banner (sticky) > progress card (while running) > toast (auto-hide).
    fn render_notices(&mut self, cx: &mut Context<Self>) -> Div {
        let p = pal();
        let card = || {
            div()
                .w(px(460.))
                .px_4()
                .py_3()
                .rounded_xl()
                .border_1()
                .shadow_lg()
                .flex()
                .items_center()
                .gap_3()
        };

        let notice: Option<AnyElement> = match &self.status {
            Status::Error(e) => {
                let (title_key, desc_key) = upscale::classify_error(e);
                let desc = if desc_key.is_empty() {
                    e.clone()
                } else {
                    i18n::td(&self.s.language, desc_key, e)
                };
                Some(
                    appear(
                        card()
                            .bg(rgb(p.danger_soft))
                            .border_color(rgb(p.danger))
                            .child(
                                div()
                                    .text_color(rgb(p.danger))
                                    .font_weight(FontWeight::BOLD)
                                    .child("!"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(self.t(title_key)),
                                    )
                                    .child(div().text_xs().text_color(rgb(p.muted)).child(desc)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        button(
                                            "err-docs",
                                            self.t("ERRORS.OPEN_DOCS_BUTTON_TITLE"),
                                            Variant::Ghost,
                                        )
                                        .on_click(|_, _, cx| cx.open_url(URL_DOCS)),
                                    )
                                    .child(
                                        button("err-log", self.t("GPUI.SHOW_LOGS"), Variant::Ghost)
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, _, cx| {
                                                    this.sidebar = true;
                                                    this.tab = Tab::Settings;
                                                    cx.notify();
                                                },
                                            )),
                                    ),
                            )
                            .child(
                                button("err-close", "✕", Variant::Ghost).on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| {
                                        this.status = Status::Idle;
                                        cx.notify();
                                    },
                                )),
                            ),
                        "error-banner",
                    )
                    .into_any_element(),
                )
            }
            Status::Running {
                pass,
                passes,
                pct,
                converting,
            } => {
                let title = if self.batch {
                    self.t("APP.PROGRESS_BAR.BATCH_UPSCAYL_IN_PROGRESS_TITLE")
                } else if *converting {
                    self.t("APP.PROGRESS.SCALING_CONVERTING_TITLE")
                } else {
                    self.t("APP.PROGRESS_BAR.IN_PROGRESS_TITLE")
                };
                let title = if *passes > 1 {
                    format!(
                        "{title} · {}",
                        i18n::td(&self.s.language, "GPUI.PASS", &format!("{pass}/{passes}"))
                    )
                } else {
                    title.to_string()
                };
                Some(
                    appear(
                        card()
                            .bg(rgb(p.sidebar))
                            .border_color(rgb(p.border))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(div().flex().justify_between().child(title).child(
                                        div().text_color(rgb(p.muted)).child(format!("{pct:.0}%")),
                                    ))
                                    .child(
                                        div()
                                            .h(px(4.))
                                            .w_full()
                                            .rounded_full()
                                            .bg(rgb(p.hover))
                                            .child(
                                                div()
                                                    .h_full()
                                                    .w(relative(pct / 100.0))
                                                    .rounded_full()
                                                    .bg(rgb(p.accent)),
                                            ),
                                    ),
                            )
                            .child(
                                button(
                                    "stop",
                                    self.t("APP.PROGRESS_BAR.STOP_BUTTON_TITLE"),
                                    Variant::Danger,
                                )
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, _, _| {
                                        if let Some(c) = &this.control {
                                            c.stop();
                                        }
                                    },
                                )),
                            ),
                        "progress",
                    )
                    .into_any_element(),
                )
            }
            _ => self.toast.as_ref().map(|t| {
                let success = t.kind == ToastKind::Success;
                let card = card()
                    .bg(rgb(p.sidebar))
                    .border_color(rgb(p.border))
                    .child(
                        div()
                            .text_color(rgb(if success { p.accent } else { p.muted }))
                            .child(if success { "✓" } else { "i" }),
                    )
                    .child(div().flex_1().min_w_0().child(t.text.clone()));
                // Keyed by toast id so a replacing toast animates in again.
                appear(card, ("toast", t.id)).into_any_element()
            }),
        };

        div()
            .absolute()
            .bottom_5()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .children(notice)
    }

    // ---------- modals ----------

    fn render_modal(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.s.onboarded {
            return Some(self.onboarding(cx));
        }
        let confirm = self.confirm.as_ref()?;
        let (title, body, cancel, ok): (SharedString, SharedString, SharedString, SharedString) =
            match confirm {
                Confirm::ResetSettings => (
                    self.t("SETTINGS.RESET_SETTINGS.BUTTON_TITLE"),
                    self.t("GPUI.RESET_CONFIRM"),
                    self.t("GPUI.CANCEL"),
                    self.t("SETTINGS.RESET_SETTINGS.BUTTON_TITLE"),
                ),
                Confirm::SuggestJpg => (
                    self.t("SETTINGS.COPY_METADATA.SUGGEST_JPG_TITLE"),
                    self.t("SETTINGS.COPY_METADATA.SUGGEST_JPG_DESCRIPTION"),
                    self.t("SETTINGS.COPY_METADATA.KEEP_CURRENT_FORMAT")
                        .replace("{format}", &self.s.format.ext().to_uppercase())
                        .into(),
                    self.t("SETTINGS.COPY_METADATA.CHANGE_TO_JPG"),
                ),
            };
        let ok_variant = if matches!(confirm, Confirm::ResetSettings) {
            Variant::Danger
        } else {
            Variant::Primary
        };
        let actions = div()
            .flex()
            .justify_end()
            .gap_2()
            .child(
                button("cancel", cancel, Variant::Secondary).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.confirm = None;
                        cx.notify();
                    },
                )),
            )
            .child(button("ok", ok, ok_variant).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    match this.confirm.take() {
                        Some(Confirm::ResetSettings) => {
                            this.s = this.s.reset();
                            theme::set(this.s.theme);
                            this.refresh_models();
                            this.save();
                        }
                        Some(Confirm::SuggestJpg) => this.change(cx, |s| s.format = Format::Jpg),
                        None => {}
                    }
                    cx.notify();
                },
            )));
        let body = div()
            .text_sm()
            .text_color(rgb(pal().muted))
            .child(body)
            .into_any_element();
        Some(modal(
            title,
            body,
            actions,
            cx.listener(|this, _: &ClickEvent, _, cx| {
                this.confirm = None;
                cx.notify();
            }),
        ))
    }

    /// Port of onboarding-dialog.tsx (4 steps; the video opens in the browser).
    fn onboarding(&mut self, cx: &mut Context<Self>) -> Div {
        let step = self.onboarding_step;
        let key = |k: &str| format!("ONBOARDING_DIALOG.STEP_{}.{k}", step + 1);
        let title = self.t(&key("TITLE"));
        let desc = self.t(&key("DESCRIPTION"));
        let mut langs: Vec<(&'static str, SharedString)> = i18n::LOCALES
            .iter()
            .map(|(code, name, _)| (*code, SharedString::from(*name)))
            .collect();
        langs.sort_by(|a, b| a.1.cmp(&b.1));
        let current = self.s.language.clone();
        let themes = [
            (Theme::Dark, SharedString::from("Dark")),
            (Theme::Light, SharedString::from("Light")),
        ];

        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_sm().text_color(rgb(pal().muted)).child(desc))
            .when(step == 1, |d| {
                d.child(heading(self.t("SETTINGS.LANGUAGE.TITLE")))
                    .child(div().flex().flex_wrap().gap_1().children(langs.iter().map(
                        |(code, name)| {
                            let code = *code;
                            button(
                                SharedString::from(format!("ob-lang-{code}")),
                                name.clone(),
                                if code == current {
                                    Variant::Selected
                                } else {
                                    Variant::Secondary
                                },
                            )
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    this.change(cx, |s| s.language = code.into())
                                },
                            ))
                        },
                    )))
                    .child(heading(self.t("SETTINGS.THEME.TITLE")))
                    .child(self.choice("ob-theme", &themes, self.s.theme, cx, |s, v| s.theme = v))
                    .child(muted(self.t("ONBOARDING_DIALOG.SETTINGS_NOTE")))
            })
            .when(step == 2, |d| {
                d.child(
                    button("ob-video", "▶ YouTube", Variant::Secondary)
                        .on_click(|_, _, cx| cx.open_url(URL_VIDEO)),
                )
            })
            .into_any_element();

        let last = step == 3;
        let actions = div()
            .flex()
            .justify_between()
            .child(muted(format!("{}/4", step + 1)))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .when(step > 0, |d| {
                        d.child(
                            button(
                                "ob-back",
                                self.t("ONBOARDING_DIALOG.BACK_BUTTON_TITLE"),
                                Variant::Secondary,
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    this.onboarding_step -= 1;
                                    cx.notify();
                                },
                            )),
                        )
                    })
                    .child(
                        button(
                            "ob-next",
                            self.t(if last {
                                "ONBOARDING_DIALOG.GET_STARTED_BUTTON_TITLE"
                            } else {
                                "ONBOARDING_DIALOG.NEXT_BUTTON_TITLE"
                            }),
                            Variant::Primary,
                        )
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                if last {
                                    this.change(cx, |s| s.onboarded = true);
                                } else {
                                    this.onboarding_step += 1;
                                    cx.notify();
                                }
                            },
                        )),
                    ),
            );
        // Onboarding can't be dismissed by clicking outside, like the Electron dialog.
        modal(
            title,
            body,
            actions,
            |_: &ClickEvent, _: &mut Window, _: &mut App| {},
        )
    }
}

// ---------- stateless widgets ----------

fn modal(
    title: SharedString,
    body: AnyElement,
    actions: Div,
    on_scrim: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let p = pal();
    div().absolute().inset_0().child(
        div()
            .id("scrim")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(p.scrim))
            .occlude()
            .on_click(on_scrim)
            .child(appear(
                div()
                    .id("dialog")
                    .w(px(480.))
                    .p_6()
                    .rounded_2xl()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.bg))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_3()
                    // Clicks inside the card must not reach the scrim.
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(div().font_family(SERIF).text_xl().child(title))
                    .child(body)
                    .child(div().mt_2().child(actions)),
                "dialog-in",
            )),
    )
}

fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    variant: Variant,
) -> Stateful<Div> {
    let p = pal();
    let (bg, hover, border, fg) = match variant {
        Variant::Primary => (p.accent, p.accent_hover, p.accent, p.on_accent),
        Variant::Secondary => (p.surface, p.hover, p.border, p.text),
        Variant::Selected => (p.accent_soft, p.accent_soft, p.accent, p.text),
        Variant::Ghost => (p.bg, p.hover, p.bg, p.muted),
        Variant::Danger => (p.danger_soft, p.danger_soft, p.danger, p.danger),
    };
    div()
        .id(id)
        .px_3()
        .py_1p5()
        .rounded_lg()
        .border_1()
        .border_color(rgb(border))
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .cursor_pointer()
        .hover(move |s| s.bg(rgb(hover)))
        .when(variant == Variant::Primary, |d| {
            d.font_weight(FontWeight::SEMIBOLD).flex().justify_center()
        })
        .child(label.into())
}

fn link(id: &'static str, label: SharedString, url: &'static str) -> Stateful<Div> {
    let p = pal();
    div()
        .id(id)
        .text_xs()
        .text_color(rgb(p.accent))
        .cursor_pointer()
        .hover(|s| s.underline())
        .child(label)
        .on_click(move |_, _, cx| cx.open_url(url))
}

fn toggle(id: &'static str, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    let p = pal();
    // Pill switch, like Claude's settings toggles.
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .child(
            div()
                .w(px(32.))
                .h(px(18.))
                .flex_none()
                .p(px(2.))
                .rounded_full()
                .bg(rgb(if on { p.accent } else { p.hover }))
                .child(
                    // Id carries `on`, so each flip restarts the slide from the old side.
                    div()
                        .size(px(14.))
                        .rounded_full()
                        .bg(rgb(0xffffff))
                        .with_animation(
                            (id, on as usize),
                            Animation::new(Duration::from_millis(160))
                                .with_easing(ease_out_quint()),
                            move |knob, t| knob.ml(px(14. * if on { t } else { 1. - t })),
                        ),
                ),
        )
        // min_w_0 lets long labels wrap instead of being clipped.
        .child(div().flex_1().min_w_0().child(label.into()))
}

/// Fade in while rising a few pixels: modals, toasts, menus.
fn appear<E: Styled + IntoElement + 'static>(
    el: E,
    id: impl Into<ElementId>,
) -> gpui::AnimationElement<E> {
    el.with_animation(
        id,
        Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
        |el, t| el.opacity(t).mt(px(8. * (1. - t))),
    )
}

/// Step header like "Step 1" with a blue dot, serif like Claude's headings.
fn step(title: SharedString) -> Div {
    let p = pal();
    div()
        .mt_3()
        .flex()
        .items_center()
        .gap_2()
        .child(div().size(px(8.)).rounded_full().bg(rgb(p.accent)))
        .child(div().font_family(SERIF).text_base().child(title))
}

fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .mt_3()
        .font_family(SERIF)
        .text_base()
        .child(text.into())
}

fn muted(text: impl Into<SharedString>) -> Div {
    div()
        .text_xs()
        .text_color(rgb(pal().muted))
        .child(text.into())
}

fn tag(text: SharedString) -> Div {
    let p = pal();
    div()
        .px_2()
        .py_0p5()
        .rounded_md()
        .bg(rgb(p.sidebar))
        .text_xs()
        .text_color(rgb(p.muted))
        .child(text)
}

fn center(child: impl IntoElement) -> Div {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(child)
}

impl Render for AppView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let tab_body = match self.tab {
            Tab::Upscayl => self.render_upscayl_tab(cx),
            Tab::Settings => self.render_settings_tab(cx),
        };
        let tab_btn = |id: &'static str, label: SharedString, active: bool| {
            div()
                .id(id)
                .flex_1()
                .flex()
                .justify_center()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_color(rgb(if active { p.text } else { p.muted }))
                .when(active, |d| d.bg(rgb(p.surface)))
                .hover(|s| s.text_color(rgb(p.text)))
                .child(label)
        };
        let year = 1970 + unix_now() / 31_556_952;
        let sidebar = div()
            .id("sidebar")
            .w(px(330.))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .bg(rgb(p.sidebar))
            .border_r_1()
            .border_color(rgb(p.border))
            .text_sm()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_start()
                    .child(
                        div()
                            .child(div().font_family(SERIF).text_2xl().child(self.t("TITLE")))
                            .child(muted(format!(
                                "{} · {}",
                                self.t("HEADER.DESCRIPTION"),
                                env!("CARGO_PKG_VERSION")
                            ))),
                    )
                    .child(
                        button("star", "★", Variant::Ghost)
                            .on_click(|_, _, cx| cx.open_url(URL_GITHUB)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .p_1()
                    .rounded_lg()
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .child(
                        tab_btn("tab-up", self.t("APP.TITLE"), self.tab == Tab::Upscayl).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.tab = Tab::Upscayl;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        tab_btn(
                            "tab-set",
                            self.t("SETTINGS.TITLE"),
                            self.tab == Tab::Settings,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.tab = Tab::Settings;
                                cx.notify();
                            },
                        )),
                    ),
            )
            .child(tab_body)
            .child(
                div()
                    .mt_4()
                    .flex()
                    .flex_col()
                    .items_center()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(format!("{} {year} - Upscayl", self.t("FOOTER.COPYRIGHT")))
                    .child(div().flex().child(self.t("FOOTER.TITLE")).child(link(
                        "team",
                        self.t("FOOTER.LINK_TITLE"),
                        URL_TEAM,
                    ))),
            );
        let modal = self.render_modal(cx);

        div()
            .size_full()
            .relative()
            .flex()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .bg(rgb(p.bg))
            .font_family(SANS)
            .text_color(rgb(p.text))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(rgb(p.accent_soft)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    this.set_input(path.clone(), cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    if this.editing.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if let Some(kind) = this.dragging {
                    if e.pressed_button == Some(MouseButton::Left) {
                        this.drag_to(kind, e.position.x);
                    } else {
                        this.end_drag();
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.end_drag();
                    cx.notify();
                }),
            )
            .when(self.sidebar, |d| d.child(sidebar))
            .child(self.render_main(cx))
            .children(modal)
    }
}

fn main() {
    Application::new().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1240.), px(860.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(AppView::new);
                // Root needs focus to receive Ctrl+V and field typing.
                view.read(cx).focus.focus(window);
                view
            },
        )
        .unwrap();
        cx.activate(true);
    });
}
