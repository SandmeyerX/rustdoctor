//! Translate panel: mirrors `doctor_cli translate`, including interrupt
//! semantics (cancel stops at an item boundary and flushes completed records).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::v_flex;
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    collapsible::Collapsible,
    input::InputState,
    progress::Progress,
    radio::RadioGroup,
};
use gpui_kit::{
    AppContext as _, Context, Empty, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Task, Window, div,
};

use crate::jobs::{
    DEFAULT_ENDPOINT, DEFAULT_MAX_CHARS, DEFAULT_MAX_TOKENS, DEFAULT_MODEL, DEFAULT_PREFIX,
    DEFAULT_TEMPERATURE, TranslateParams, run_translate,
};
use crate::widgets::{error_alert, hint, labeled_row, path_row};

#[derive(Clone, Copy, PartialEq)]
enum Backend {
    Mock,
    OpenAi,
    Hy2Mt,
}

impl Backend {
    fn as_str(self) -> &'static str {
        match self {
            Backend::Mock => "mock",
            Backend::OpenAi => "openai",
            Backend::Hy2Mt => "hy2-mt",
        }
    }
}

/// Shared state between the worker thread and the polling task.
#[derive(Clone, Default)]
pub struct TranslateSnapshot {
    pub done: bool,
    pub written: usize,
    pub total: usize,
    pub current_path: String,
    pub message: Option<String>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
}

fn nonempty(value: String) -> Option<String> {
    if value.trim().is_empty() {
        None
    } else {
        Some(value)
    }
}

/// Parses an optional numeric form field. Empty input yields `None` (the
/// caller applies the CLI default); invalid text errors like the CLI with
/// `invalid --<flag>`.
fn parse_field<T>(text: &str, flag: &'static str) -> Result<Option<T>, String>
where
    T: std::str::FromStr,
{
    if text.trim().is_empty() {
        return Ok(None);
    }
    text.parse::<T>()
        .map(Some)
        .map_err(|_| format!("invalid --{flag}"))
}

pub struct TranslateView {
    units_input: Entity<InputState>,
    out_input: Entity<InputState>,
    existing_input: Entity<InputState>,
    limit_input: Entity<InputState>,
    backend: Backend,
    prefix_input: Entity<InputState>,
    endpoint_input: Entity<InputState>,
    model_input: Entity<InputState>,
    api_key_input: Entity<InputState>,
    temperature_input: Entity<InputState>,
    max_tokens_input: Entity<InputState>,
    max_chars_input: Entity<InputState>,
    advanced_open: bool,
    running: bool,
    written: usize,
    total: usize,
    current_path: String,
    message: Option<String>,
    warnings: Vec<String>,
    error: Option<String>,
    cancel_flag: Option<Arc<AtomicBool>>,
    poll_task: Option<Task<()>>,
}

impl TranslateView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let units_input = cx.new(|cx| InputState::new(window, cx).placeholder("units.jsonl"));
        let out_input = cx.new(|cx| InputState::new(window, cx).placeholder("translations.jsonl"));
        let existing_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("旧 translations.jsonl（可选）"));
        let limit_input = cx.new(|cx| InputState::new(window, cx).placeholder("不限（--limit N）"));
        let prefix_input = cx.new(|cx| InputState::new(window, cx).placeholder(DEFAULT_PREFIX));
        let endpoint_input = cx.new(|cx| InputState::new(window, cx).placeholder(DEFAULT_ENDPOINT));
        let model_input = cx.new(|cx| InputState::new(window, cx).placeholder(DEFAULT_MODEL));
        let api_key_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("留空回落 OPENAI_API_KEY"));
        let temperature_input = cx.new(|cx| InputState::new(window, cx).placeholder("0.2"));
        let max_tokens_input = cx.new(|cx| InputState::new(window, cx).placeholder("4096"));
        let max_chars_input = cx.new(|cx| InputState::new(window, cx).placeholder("6000"));
        Self {
            units_input,
            out_input,
            existing_input,
            limit_input,
            backend: Backend::Mock,
            prefix_input,
            endpoint_input,
            model_input,
            api_key_input,
            temperature_input,
            max_tokens_input,
            max_chars_input,
            advanced_open: false,
            running: false,
            written: 0,
            total: 0,
            current_path: String::new(),
            message: None,
            warnings: Vec::new(),
            error: None,
            cancel_flag: None,
            poll_task: None,
        }
    }

    /// Reads and validates every form field; error strings mirror the CLI's.
    fn build_params(&self, cx: &Context<Self>) -> Result<TranslateParams, String> {
        let units = nonempty(self.units_input.read(cx).value().to_string());
        let out = nonempty(self.out_input.read(cx).value().to_string());
        if units.is_none() {
            return Err("missing --units".to_string());
        }
        if out.is_none() {
            return Err("missing --out".to_string());
        }

        Ok(TranslateParams {
            units: units.expect("checked above"),
            out: out.expect("checked above"),
            existing: nonempty(self.existing_input.read(cx).value().to_string()),
            backend: self.backend.as_str().to_string(),
            prefix: nonempty(self.prefix_input.read(cx).value().to_string())
                .unwrap_or_else(|| DEFAULT_PREFIX.to_string()),
            endpoint: nonempty(self.endpoint_input.read(cx).value().to_string())
                .unwrap_or_else(|| DEFAULT_ENDPOINT.to_string()),
            model: nonempty(self.model_input.read(cx).value().to_string())
                .unwrap_or_else(|| DEFAULT_MODEL.to_string()),
            api_key: nonempty(self.api_key_input.read(cx).value().to_string()),
            temperature: parse_field::<f32>(
                self.temperature_input.read(cx).value().as_ref(),
                "temperature",
            )?
            .unwrap_or(DEFAULT_TEMPERATURE),
            max_tokens: parse_field::<u32>(
                self.max_tokens_input.read(cx).value().as_ref(),
                "max-tokens",
            )?
            .unwrap_or(DEFAULT_MAX_TOKENS),
            max_chars: parse_field::<usize>(
                self.max_chars_input.read(cx).value().as_ref(),
                "max-chars",
            )?
            .unwrap_or(DEFAULT_MAX_CHARS),
            limit: parse_field::<usize>(self.limit_input.read(cx).value().as_ref(), "limit")?,
        })
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let params = match self.build_params(cx) {
            Ok(params) => params,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };

        self.running = true;
        self.written = 0;
        self.total = 0;
        self.current_path.clear();
        self.message = None;
        self.warnings.clear();
        self.error = None;

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(Arc::clone(&cancel));

        let snapshot = Arc::new(Mutex::new(TranslateSnapshot::default()));
        let work_snapshot = Arc::clone(&snapshot);
        let poll_snapshot = Arc::clone(&snapshot);
        std::thread::spawn(move || {
            let mut progress = |done: usize, total: usize, path: &str| {
                let mut snap = work_snapshot.lock().unwrap();
                snap.written = done;
                snap.total = total;
                snap.current_path = path.to_string();
            };
            let result = catch_unwind(AssertUnwindSafe(|| {
                run_translate(&params, &mut progress, &cancel)
            }));
            let mut snap = work_snapshot.lock().unwrap();
            match result {
                Ok(Ok(outcome)) => {
                    snap.message = Some(outcome.message);
                    snap.warnings = outcome.warnings;
                }
                Ok(Err(error)) => snap.error = Some(error),
                Err(_) => snap.error = Some("worker panicked".to_string()),
            }
            snap.done = true;
        });

        self.poll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let snapshot = poll_snapshot.lock().unwrap().clone();
                if snapshot.done {
                    // Move the final state out instead of cloning field by field.
                    this.update(cx, move |panel, _| {
                        panel.running = false;
                        panel.written = snapshot.written;
                        panel.total = snapshot.total;
                        panel.current_path.clear();
                        panel.message = snapshot.message;
                        panel.warnings = snapshot.warnings;
                        panel.error = snapshot.error;
                    })
                    .ok();
                    return;
                }
                let (written, total, current_path) = {
                    let snapshot = poll_snapshot.lock().unwrap();
                    (
                        snapshot.written,
                        snapshot.total,
                        snapshot.current_path.clone(),
                    )
                };
                this.update(cx, |panel, _| {
                    panel.written = written;
                    panel.total = total;
                    panel.current_path = current_path;
                })
                .ok();
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
            }
        }));
        cx.notify();
    }

    fn cancel(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(flag) = self.cancel_flag.clone() {
            flag.store(true, Ordering::SeqCst);
        }
        cx.notify();
    }

    fn advanced_section(&mut self, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_2()
            .pt_2()
            .child(labeled_row("prefix", self.prefix_input.clone(), Empty))
            .child(labeled_row("endpoint", self.endpoint_input.clone(), Empty))
            .child(labeled_row("model", self.model_input.clone(), Empty))
            .child(labeled_row("api-key", self.api_key_input.clone(), Empty))
            .child(labeled_row(
                "temperature",
                self.temperature_input.clone(),
                Empty,
            ))
            .child(labeled_row(
                "max-tokens",
                self.max_tokens_input.clone(),
                Empty,
            ))
            .child(labeled_row(
                "max-chars",
                self.max_chars_input.clone(),
                Empty,
            ))
    }

    fn advanced_toggle(&mut self, cx: &mut Context<Self>) -> Button {
        Button::new("translate-advanced")
            .secondary()
            .label(if self.advanced_open {
                "收起高级选项"
            } else {
                "展开高级选项（openai / hy2-mt）"
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.advanced_open = !this.advanced_open;
                cx.notify();
            }))
    }

    fn render_body(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = v_flex()
            .gap_3()
            .p_4()
            .child(div().text_lg().child("翻译 (translate)"))
            .child(path_row(
                "units.jsonl",
                self.units_input.clone(),
                "translate-units-browse",
                false,
                cx,
            ))
            .child(path_row(
                "输出 translations",
                self.out_input.clone(),
                "translate-out-browse",
                false,
                cx,
            ))
            .child(path_row(
                "existing（复用）",
                self.existing_input.clone(),
                "translate-existing-browse",
                false,
                cx,
            ))
            .child(labeled_row("limit", self.limit_input.clone(), Empty))
            .child(
                RadioGroup::horizontal("translate-backend")
                    .children(["mock", "openai", "hy2-mt"])
                    .selected_index(Some(self.backend as usize))
                    .on_change(cx.listener(|this, value, _, cx| {
                        this.backend = match *value {
                            0 => Backend::Mock,
                            1 => Backend::OpenAi,
                            _ => Backend::Hy2Mt,
                        };
                        cx.notify();
                    })),
            );

        body = body.child(self.advanced_toggle(cx));
        body = body.child(
            Collapsible::new()
                .open(self.advanced_open)
                .content(self.advanced_section(cx)),
        );

        if self.running {
            // Counts stay small; f32 precision is ample for a progress bar.
            #[allow(clippy::cast_precision_loss)]
            let fraction = if self.total > 0 {
                self.written as f32 / self.total as f32
            } else {
                0.0
            };
            body = body
                .child(Progress::new("translate-progress").value(fraction))
                .child(div().text_sm().child(format!(
                    "{}/{} {}",
                    self.written, self.total, self.current_path
                )))
                .child(
                    Button::new("translate-cancel")
                        .secondary()
                        .label("取消")
                        .icon(IconName::Square)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel(window, cx);
                        })),
                );
        } else {
            body = body.child(
                Button::new("translate-start")
                    .primary()
                    .label("开始翻译")
                    .icon(IconName::Languages)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.start(cx);
                    })),
            );
        }

        if let Some(error) = self.error.clone() {
            body = body.child(error_alert(error));
        }
        if let Some(message) = self.message.clone() {
            body = body.child(hint(message, cx));
        }
        for warning in self.warnings.clone() {
            body = body.child(hint(warning, cx));
        }
        body
    }
}

impl Render for TranslateView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_body(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::TestAppContext;
    use gpui_kit::test::{TestAppContextExt, TestWindowExt};

    use super::*;
    use crate::test_support::open_root;

    fn build_panel(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<TranslateView>) {
        open_root(cx, |window, cx| cx.new(|cx| TranslateView::new(window, cx)))
    }

    /// Fill the two required fields (units + out); backend defaults to mock.
    fn fill(
        view: &Entity<TranslateView>,
        window: &mut Window,
        cx: &mut gpui_kit::App,
        units: &str,
        out: &str,
    ) {
        view.update(cx, |panel, cx| {
            panel.units_input.update(cx, |state, cx| {
                state.set_value(units.to_string(), window, cx);
            });
            panel.out_input.update(cx, |state, cx| {
                state.set_value(out.to_string(), window, cx);
            });
        });
    }

    #[gpui_kit::test]
    async fn translate_mock_backend_full_flow(mut cx: &mut TestAppContext) {
        let dir = tempfile::TempDir::new().unwrap();
        let units = dir.path().join("units.jsonl");
        crate::test_support::write_units_jsonl(
            &units,
            &[
                ("u1", "This is sample doc one."),
                ("u2", "This is sample doc two."),
                ("u3", "This is sample doc three."),
            ],
        );
        let out = dir.path().join("translations.jsonl");
        let out_string = out.display().to_string();

        let (handle, view) = build_panel(&mut cx);
        cx.update_window(handle, |_, window, cx| {
            fill(&view, window, cx, &units.display().to_string(), &out_string);
            window.render_frame(cx);
            window.click("translate-start", cx);
        })
        .unwrap();

        cx.wait_for(handle, Duration::from_secs(5), |_, cx| {
            let view = view.read(cx);
            !view.running && (view.error.is_some() || view.message.is_some())
        })
        .await;

        let error = cx.read(|cx| view.read(cx).error.clone());
        assert!(error.is_none(), "worker failed: {error:?}");
        let message = cx.read(|cx| view.read(cx).message.clone());
        assert_eq!(
            message.as_deref(),
            Some(format!("translated 3, reused 0, failed 0 -> {out_string}").as_str())
        );

        let records = doctor_core::map::read_translations(std::path::Path::new(&out)).unwrap();
        assert_eq!(records.len(), 3);
        assert!(records.iter().all(|record| record.status == "ok"));
    }

    #[gpui_kit::test]
    fn translate_advanced_toggle_flips_state(mut cx: &mut TestAppContext) {
        let (handle, view) = build_panel(&mut cx);
        assert!(!cx.read(|cx| view.read(cx).advanced_open));

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("translate-advanced", cx);
        })
        .unwrap();
        assert!(cx.read(|cx| view.read(cx).advanced_open));

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("translate-advanced", cx);
        })
        .unwrap();
        assert!(!cx.read(|cx| view.read(cx).advanced_open));
    }
}
