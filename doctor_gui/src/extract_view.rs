//! Extract panel: mirrors `doctor_cli extract`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::v_flex;
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    input::InputState,
    radio::RadioGroup,
};
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, Task,
    Window, div,
};

use crate::jobs::{ExtractParams, run_extract};
use crate::widgets::{error_alert, hint, path_row};

#[derive(Clone, Copy, PartialEq)]
enum SourceMode {
    File,
    Dir,
}

/// Shared state between the worker thread and the polling task.
#[derive(Clone, Default)]
pub struct ExtractSnapshot {
    pub done: bool,
    pub lines: Vec<String>,
    pub error: Option<String>,
}

fn nonempty(value: String) -> Option<String> {
    if value.trim().is_empty() {
        None
    } else {
        Some(value)
    }
}

pub struct ExtractView {
    mode: SourceMode,
    json_input: Entity<InputState>,
    dir_input: Entity<InputState>,
    out_input: Entity<InputState>,
    builtin_input: Entity<InputState>,
    running: bool,
    lines: Vec<String>,
    error: Option<String>,
    poll_task: Option<Task<()>>,
}

impl ExtractView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let json_input = cx.new(|cx| InputState::new(window, cx).placeholder("crate.json"));
        let dir_input = cx.new(|cx| InputState::new(window, cx).placeholder("json/ 目录"));
        let out_input = cx.new(|cx| InputState::new(window, cx).placeholder("units.jsonl"));
        let builtin_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("library/core/src（可选）"));
        Self {
            mode: SourceMode::File,
            json_input,
            dir_input,
            out_input,
            builtin_input,
            running: false,
            lines: Vec::new(),
            error: None,
            poll_task: None,
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let params = ExtractParams {
            json: match self.mode {
                SourceMode::File => nonempty(self.json_input.read(cx).value().to_string()),
                SourceMode::Dir => None,
            },
            json_dir: match self.mode {
                SourceMode::File => None,
                SourceMode::Dir => nonempty(self.dir_input.read(cx).value().to_string()),
            },
            out: self.out_input.read(cx).value().to_string(),
            builtin_docs: nonempty(self.builtin_input.read(cx).value().to_string()),
        };

        // Pre-launch validation mirrors the CLI's required-flag errors.
        if params.json.is_none() && params.json_dir.is_none() {
            self.error = Some("missing --json or --json-dir".to_string());
            cx.notify();
            return;
        }
        if params.out.trim().is_empty() {
            self.error = Some("missing --out".to_string());
            cx.notify();
            return;
        }

        self.running = true;
        self.lines.clear();
        self.error = None;

        let snapshot = Arc::new(Mutex::new(ExtractSnapshot::default()));
        let work_snapshot = Arc::clone(&snapshot);
        let poll_snapshot = Arc::clone(&snapshot);
        std::thread::spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| run_extract(&params)));
            let mut snap = work_snapshot.lock().unwrap();
            match result {
                Ok(Ok(lines)) => snap.lines = lines,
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
                        panel.lines = snapshot.lines;
                        panel.error = snapshot.error;
                    })
                    .ok();
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
            }
        }));
        cx.notify();
    }

    fn render_body(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = v_flex()
            .gap_3()
            .p_4()
            .child(div().text_lg().child("提取 (extract)"))
            .child(
                RadioGroup::horizontal("extract-mode")
                    .children(["rustdoc JSON 文件 (--json)", "JSON 目录 (--json-dir)"])
                    .selected_index(Some(self.mode as usize))
                    .on_change(cx.listener(|this, value, _, cx| {
                        this.mode = if *value == 0 {
                            SourceMode::File
                        } else {
                            SourceMode::Dir
                        };
                        cx.notify();
                    })),
            );

        body = match self.mode {
            SourceMode::File => body.child(path_row(
                "JSON 文件",
                self.json_input.clone(),
                "extract-json-browse",
                false,
                cx,
            )),
            SourceMode::Dir => body.child(path_row(
                "JSON 目录",
                self.dir_input.clone(),
                "extract-dir-browse",
                true,
                cx,
            )),
        };

        body = body
            .child(path_row(
                "输出 units.jsonl",
                self.out_input.clone(),
                "extract-out-browse",
                false,
                cx,
            ))
            .child(path_row(
                "内置文档目录",
                self.builtin_input.clone(),
                "extract-builtin-browse",
                true,
                cx,
            ))
            .child(hint(
                "keyword_docs.rs / attribute_docs.rs 所在目录，可留空",
                cx,
            ));

        if self.running {
            body = body.child(div().text_sm().child("提取中…"));
        } else {
            body = body.child(
                Button::new("extract-start")
                    .primary()
                    .label("开始提取")
                    .icon(IconName::Scissors)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.start(cx);
                    })),
            );
        }

        if let Some(error) = self.error.clone() {
            body = body.child(error_alert(error));
        }
        body.children(self.lines.iter().map(|line| hint(line, cx)))
    }
}

impl Render for ExtractView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_body(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use gpui_kit::TestAppContext;
    use gpui_kit::test::{TestAppContextExt, TestWindowExt};

    use super::*;
    use crate::test_support::open_root;

    /// Real rustdoc JSON fixture, tracked at the repository root.
    const RYU_JSON: &[u8] = include_bytes!("../../samples/ryu.json");

    /// Opens the panel in a headless window; the inputs carry no element ids,
    /// so form fields are filled through the entities directly.
    fn build_panel(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<ExtractView>) {
        open_root(cx, |window, cx| cx.new(|cx| ExtractView::new(window, cx)))
    }

    fn fill(
        view: &Entity<ExtractView>,
        window: &mut Window,
        cx: &mut gpui_kit::App,
        json: &str,
        out: &str,
    ) {
        view.update(cx, |panel, cx| {
            panel.json_input.update(cx, |state, cx| {
                state.set_value(json.to_string(), window, cx);
            });
            panel.out_input.update(cx, |state, cx| {
                state.set_value(out.to_string(), window, cx);
            });
        });
    }

    #[gpui_kit::test]
    async fn extract_full_flow_runs_worker_and_delivers_result(mut cx: &mut TestAppContext) {
        let dir = tempfile::TempDir::new().unwrap();
        let json = dir.path().join("ryu.json");
        fs::write(&json, RYU_JSON).unwrap();
        let out = dir.path().join("units.jsonl");
        let out_string = out.display().to_string();

        let (handle, view) = build_panel(&mut cx);
        cx.update_window(handle, |_, window, cx| {
            fill(&view, window, cx, &json.display().to_string(), &out_string);
            window.render_frame(cx);
            window.click("extract-start", cx);
        })
        .unwrap();

        // The worker runs on a real thread; the polling task delivers its
        // result through the test clock.
        cx.wait_for(handle, Duration::from_secs(5), |_, cx| {
            let view = view.read(cx);
            !view.running && (view.error.is_some() || !view.lines.is_empty())
        })
        .await;

        let error = cx.read(|cx| view.read(cx).error.clone());
        assert!(error.is_none(), "worker failed: {error:?}");
        let lines = cx.read(|cx| view.read(cx).lines.clone());
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("extracted "), "got {:?}", lines[0]);
        assert!(lines[0].ends_with(&out_string));
        assert!(!fs::read(&out).unwrap().is_empty());
    }

    #[gpui_kit::test]
    fn extract_start_without_source_reports_cli_style_error(mut cx: &mut TestAppContext) {
        let (handle, view) = build_panel(&mut cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("extract-start", cx);
        })
        .unwrap();

        let error = cx.read(|cx| view.read(cx).error.clone());
        assert_eq!(error.as_deref(), Some("missing --json or --json-dir"));
    }

    #[gpui_kit::test]
    fn extract_browse_buttons_are_rendered(mut cx: &mut TestAppContext) {
        let (handle, _view) = build_panel(&mut cx);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // Existence only: clicking would open a blocking rfd dialog.
            assert!(window.try_find("extract-json-browse").is_some());
            assert!(window.try_find("extract-out-browse").is_some());
            assert!(window.try_find("extract-builtin-browse").is_some());
        })
        .unwrap();
    }
}
